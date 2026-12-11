import test from 'node:test';
import assert from 'node:assert/strict';
import { createConnectionsSession, connectionInput } from '../frontend/connections-session.mjs';

const connection = {id:'1', name:'Team', provider:'github', installation:'https://github.com', username:'', workspace:'', account:'octo', gitRepositories:[]};
const repo = 'https://github.com/team/api.git';

test('provider changes drop inapplicable fields and scope the Cloud installation', () => {
  const fields = {name:' Team ', installation:'https://enterprise.example', username:'me@example.test', workspace:'project', token:' disposable '};
  assert.deepEqual(connectionInput('github', fields), {...fields, provider:'github', name:'Team', username:'', workspace:''});
  assert.equal(connectionInput('bitbucket-cloud', fields).installation, 'https://bitbucket.org');
  assert.equal(connectionInput('bitbucket-server', fields).workspace, '');
});

test('saving checks identity and separate grant mutations update only their repository', async () => {
  const calls = [];
  const s = createConnectionsSession(async (cmd, args) => {
    calls.push([cmd,args]);
    if (cmd === 'save_connection' || cmd === 'verify_connection' || cmd === 'revoke_repository_git') return connection;
    if (cmd === 'authorize_repository_git') return {...connection,gitRepositories:[repo]};
    if (cmd === 'remove_connection') return;
    throw Error('Unexpected command');
  });
  await s.save({...connection, token:'disposable-secret'});
  assert.doesNotMatch(JSON.stringify(s.state),/disposable-secret/);
  assert.deepEqual(s.state.rows[0].gitRepositories,[]);
  await s.verify(connection.id);
  await s.grant(connection.id,repo);
  assert.deepEqual(calls.at(-1), ['authorize_repository_git',{connectionId:'1',repositoryUrl:repo}]);
  assert.deepEqual(s.state.rows[0].gitRepositories,[repo]);
  await s.revoke(connection.id,repo);
  await s.remove(connection.id);
  assert.deepEqual(s.state.rows,[]);
});

test('late refresh cannot resurrect removed connections and secret input is never shown on failure', async () => {
  let resolve;
  let reads = 0;
  const s=createConnectionsSession(async cmd=>{
    if (cmd === 'list_connections') return reads++ === 0 ? new Promise(done=>resolve=done) : [];
    if (cmd === 'save_connection') throw Error('rejected test-secret');
  });
  const listing=s.load();
  await s.remove('1');
  resolve([connection]);
  await listing;
  assert.equal(s.state.rows.length,0);
  assert.equal(await s.save({token:'test-secret'}),false);
  assert.doesNotMatch(JSON.stringify(s.state), /test-secret/);
});

for (const listFirst of [true, false]) {
  test(`an overlapping save keeps both connections when the ${listFirst ? 'list' : 'save'} returns first`, async () => {
    const newConnection = {...connection, id:'2', name:'New account'};
    let finishOldList, finishSave;
    let reads = 0;
    const session = createConnectionsSession(async command => {
      if (command === 'list_connections') {
        if (reads++ === 0) return new Promise(resolve => { finishOldList = resolve; });
        return [connection, newConnection];
      }
      if (command === 'save_connection') return new Promise(resolve => { finishSave = resolve; });
      throw Error('Unexpected command');
    });

    const listing = session.load();
    const saving = session.save({...newConnection, token:'disposable'});
    if (listFirst) {
      finishOldList([connection]);
      await listing;
      finishSave(newConnection);
      await saving;
    } else {
      finishSave(newConnection);
      await saving;
      finishOldList([connection]);
      await listing;
    }

    assert.equal(reads, 2);
    assert.deepEqual(session.state.rows.map(row => row.id).sort(), ['1', '2']);
  });
}
