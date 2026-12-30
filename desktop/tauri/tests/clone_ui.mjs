import assert from 'node:assert/strict';
import test from 'node:test';
import { createCloneSession } from '../frontend/clone-session.mjs';

test('a rebuild uses only the native saved origin and awaits explicit confirmation even for HTTPS', async () => {
  const calls = [];
  const session = createCloneSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'review_repository_rebuild') return {token:'review',repositoryId:'api',rebuild:true,sourceKind:'remote',source:'https://example.test/api.git'};
    if (command === 'confirm_repository_clone') return null;
    if (command === 'list_clone_operations') return [];
    if (command === 'get_operation_progress') return '';
    throw Error(command);
  });
  await session.rebuild('api');
  assert.equal(session.state.form, 'review');
  await session.confirm();
  assert.deepEqual(calls, [['review_repository_rebuild', {repositoryId:'api'}]]);
  session.acknowledgeRebuild(true);
  await session.confirm();
  assert.equal(calls[1][0], 'confirm_repository_clone');
  assert.equal(calls[1][1].token, 'review');
  assert.equal(session.state.form, 'closed');
});

const review = { token: 'review1', repositoryId: 'api', sourceKind: 'remote', source: 'git@github.com:org/api.git', destination: 'D:/bare/api.git' };
const op = { id: 'op1', repositoryId: 'api', source: review.source, destination: review.destination, detail: 'Clone interrupted', canResume: true };
function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

test('closing a pending review discards a late token without altering a new form', async () => {
  const pending = deferred();
  const discarded = [];
  const session = createCloneSession(async (command, args) => {
    if (command === 'review_repository_clone') {
      assert.deepEqual(args, { sourceKind: 'remote', source: review.source, repositoryId: 'api' });
      return pending.promise;
    }
    assert.equal(command, 'cancel_clone_review');
    discarded.push(args.token);
  });
  session.open();
  const first = session.review(review.source, 'api');
  await session.close();
  session.open();
  pending.resolve(review);
  await first;
  assert.equal(session.state.form, 'edit');
  assert.equal(session.state.review, null);
  assert.deepEqual(discarded, ['review1']);
});

test('canceling an approved review discards its token without starting a clone', async () => {
  const calls = [];
  const session = createCloneSession(async (command, args) => {
    calls.push([command, args]);
    return command === 'review_repository_clone' ? review : null;
  });
  session.open();
  await session.review(review.source, 'api');
  assert.deepEqual(session.state.review, review);
  await session.close();
  assert.deepEqual(calls[1], ['cancel_clone_review', {token: review.token}]);
  assert.equal(calls.length, 2);
  assert.equal(session.state.form, 'closed');
});

test('confirmation uses the token once, requests a pause for that clone and refreshes the catalog', async () => {
  const completion = deferred();
  const lateProgress = deferred();
  const calls = [];
  let reloads = 0;
  const session = createCloneSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'review_repository_clone') return review;
    if (command === 'confirm_repository_clone') return completion.promise;
    if (command === 'get_operation_progress') return lateProgress.promise;
    if (command === 'list_clone_operations') return [];
  }, () => {}, () => { reloads++; });
  session.open();
  await session.review(review.source, 'api');
  const applying = session.confirm();
  await session.confirm();
  const confirm = calls.find(([command]) => command === 'confirm_repository_clone');
  assert.ok(confirm[1].requestId);
  assert.equal(confirm[1].token, 'review1');
  await session.pause();
  assert.match(session.state.feedback, /Pausing/);
  assert.deepEqual(calls.find(([command]) => command === 'pause_operation')[1], { requestId: confirm[1].requestId });
  completion.resolve();
  await applying;
  lateProgress.resolve('Old progress');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(calls.filter(([command]) => command === 'confirm_repository_clone').length, 1);
  assert.match(session.state.feedback, /api/);
  assert.doesNotMatch(session.state.feedback, /Old progress/);
  assert.equal(reloads, 1);
});

test('a failed clone exposes its journal; resume refreshes both recovery and repository catalog', async () => {
  let ops = [op];
  let reloads = 0;
  const session = createCloneSession(async (command, args) => {
    if (command === 'review_repository_clone') return review;
    if (command === 'confirm_repository_clone') throw Error('Publish was interrupted');
    if (command === 'get_operation_progress') return null;
    if (command === 'list_clone_operations') return ops;
    assert.equal(command, 'resume_repository_clone');
    assert.equal(args.id, op.id);
    ops = [];
  }, () => {}, () => { reloads++; });
  session.open();
  await session.review(review.source, 'api');
  await session.confirm();
  assert.match(session.state.feedback, /interrupted/);
  assert.deepEqual(session.state.operations, [op]);
  await session.resume(op.id);
  assert.equal(reloads, 2);
  assert.deepEqual(session.state.operations, []);
  assert.match(session.state.feedback, /api/);
});

test('a previous recovery list cannot replace a newer list or enable unreadable records', async () => {
  const old = deferred();
  const unreadable = { ...op, canResume: false };
  const responses = [old.promise, [unreadable]];
  const session = createCloneSession(async command => {
    assert.equal(command, 'list_clone_operations');
    return responses.shift();
  });
  const first = session.loadOperations();
  await session.loadOperations();
  old.resolve([op]);
  await first;
  await session.resume(op.id);
  assert.deepEqual(session.state.operations, [unreadable]);
});


test('remote is the default on each open, and an explicit local review carries its source kind', async () => {
  const calls = [];
  const selected = 'D:/src/api';
  const session = createCloneSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'choose_clone_source') return selected;
    if (command === 'review_repository_clone') return { ...review, source: selected, sourceKind: 'local' };
  });
  session.open();
  assert.equal(session.state.sourceKind, 'remote');
  assert.equal(await session.chooseSource(), null);
  assert.equal(calls.length, 0);
  session.setSourceKind('local');
  assert.equal(await session.chooseSource(), selected);
  await session.review(selected, 'api');
  assert.deepEqual(calls.at(-1), ['review_repository_clone', { sourceKind: 'local', source: selected, repositoryId: 'api' }]);
  await session.close();
  session.open();
  assert.equal(session.state.sourceKind, 'remote');
});

test('a source suggests a portable repository ID for HTTPS, both SSH URL forms and local folders', async () => {
  const { suggestedRepositoryId } = await import('../frontend/clone-view.mjs');
  for (const url of [
    'https://github.com/org/My-API.git',
    'ssh://git@example.test:2222/company/My-API.git',
    'git@example.test:My-API.git',
    'git@example.test:org/My-API.git',
  ]) {
    assert.equal(suggestedRepositoryId(url, 'remote'), 'my-api');
  }
  assert.equal(suggestedRepositoryId('https://example.test', 'remote'), '');
  assert.equal(suggestedRepositoryId('D:/some directory/My-API.git', 'local'), 'my-api');
});

const https = { ...review, source: 'https://github.com/org/api.git' };
function httpsFixture(attempt) {
  const calls = [];
  let reloads = 0;
  const session = createCloneSession(async (cmd, args) => {
    calls.push([cmd, args]);
    if (cmd === 'review_repository_clone') return https;
    if (cmd === 'clone_https_repository') return attempt(args);
    if (cmd === 'list_clone_operations') return [];
    if (['cancel_clone_review', 'pause_operation', 'get_operation_progress'].includes(cmd)) return;
    throw Error('Unexpected ' + cmd);
  }, () => {}, () => { reloads++; });
  session.open();
  return {session, calls, reloads:() => reloads};
}

test('HTTPS submit starts one anonymous-first clone with no account or extra confirmation', async () => {
  const fx = httpsFixture(() => ({status:'cloned'}));
  await fx.session.review(https.source, 'api');
  const runs = fx.calls.filter(([cmd]) => cmd === 'clone_https_repository');
  assert.equal(runs.length, 1);
  assert.deepEqual(Object.keys(runs[0][1]).sort(), ['requestId', 'token']);
  assert.equal(runs[0][1].token, https.token);
  assert.equal(fx.session.state.form, 'closed');
  assert.match(fx.session.state.feedback, /Cloned api/);
  assert.equal(fx.reloads(), 1);
});

test('private HTTPS clone waits for a choice and continues the same review', async () => {
  const accounts = [{id:'team',name:'Team'},{id:'personal',name:'Personal'}];
  const fx = httpsFixture(args => args.connectionId ? {status:'cloned'} :
    {status:'accountRequired', accounts, message:'Choose an account for this repository.'});
  await fx.session.review(https.source, 'api');
  assert.equal(fx.session.state.form, 'account');
  assert.deepEqual(fx.session.state.accounts, accounts);
  assert.doesNotMatch(fx.session.state.feedback, /Cloned/);
  assert.equal(fx.session.state.review.source, https.source);
  await fx.session.continueWith('team');
  const requests = fx.calls.filter(([cmd]) => cmd === 'clone_https_repository').map(([,args]) => args);
  assert.deepEqual(requests.map(r => [r.token, r.connectionId]), [[https.token,undefined],[https.token,'team']]);
  assert.notEqual(requests[0].requestId, requests[1].requestId);
  assert.equal(fx.session.state.form,'closed');
});

test('canceling the HTTPS dialog pauses its request, discards the review, and ignores a late account prompt', async () => {
  const paused = deferred();
  const fx = httpsFixture(() => paused.promise);
  const pending = fx.session.review(https.source, 'api');
  await new Promise(resolve => setImmediate(resolve));
  assert.ok(fx.session.state.requestId);
  const requestId = fx.session.state.requestId;
  await fx.session.close();
  paused.resolve({status:'accountRequired',accounts:[],message:'Add connection'});
  await pending;
  assert.equal(fx.session.state.form,'closed');
  assert.deepEqual(fx.calls.find(([cmd]) => cmd==='pause_operation')[1],{requestId});
  assert.deepEqual(fx.calls.find(([cmd]) => cmd==='cancel_clone_review')[1],{token:https.token});
});

test('transport failure stays in the editable dialog and never opens the account picker', async () => {
  const fx = httpsFixture(() => { throw Error('TLS certificate could not be verified'); });
  await fx.session.review(https.source,'api');
  assert.equal(fx.session.state.form,'edit');
  assert.match(fx.session.state.formError,/TLS/);
  assert.deepEqual(fx.session.state.accounts,[]);
});
