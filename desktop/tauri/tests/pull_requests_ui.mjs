import assert from 'node:assert/strict';
import test from 'node:test';
import { createPullRequestSession } from '../frontend/pull-requests-session.mjs';

test('explicit inspection binds workspace and connection, leaving local refresh offline', async () => {
  const calls = [];
  const s = createPullRequestSession(async (cmd,args) => {
    if (cmd === 'begin_pull_request_inspection') return 'token-' + calls.length;
    calls.push([cmd,args]); return {workspaceId:args.workspaceId,rows:[{observedAt:calls.length}]};
  },()=>{});
  s.reset('left'); s.reset('left','engineering');
  assert.deepEqual(calls,[]);
  await s.inspect(); await s.inspect();
  assert.deepEqual(calls[1],['inspect_workspace_pull_requests',{workspaceId:'left',connectionId:'engineering',requestId:'token-1'}]);
  assert.equal(s.state.result.rows[0].observedAt,2);
});
test('switches invalidate late results and failures without replacing previous observations on refresh failure', async () => {
  let resolve,reject;
  const s = createPullRequestSession(async command => {
    if (command === 'begin_pull_request_inspection') return 'token';
    if (command === 'cancel_pull_request_inspection') return;
    return new Promise((yes,no)=>{resolve=yes;reject=no;});
  },()=>{});
  s.reset('left'); const pending = s.inspect(); await Promise.resolve(); s.reset('right');
  resolve({workspaceId:'left',rows:[]}); await pending;
  assert.equal(s.state.result,null);
  const stale = s.inspect(); await Promise.resolve(); s.reset('right','other'); reject(new Error('old')); await stale;
  assert.equal(s.state.error,'');
  const success = s.inspect(); await Promise.resolve(); resolve({workspaceId:'right',rows:[]}); await success;
  const failure = s.inspect(); await Promise.resolve(); reject(new Error('Unavailable')); await failure;
  assert.equal(s.state.result.workspaceId,'right'); assert.equal(s.state.error,'Unavailable');
});

test('switching workspaces or accounts cancels only the outstanding provider request', async () => {
  const inspections = [], cancelled = [];
  let sequence = 0;
  const session = createPullRequestSession((command,args) => {
    if (command === 'begin_pull_request_inspection') return Promise.resolve(String(++sequence));
    if (command === 'cancel_pull_request_inspection') {
      cancelled.push(args.requestId);
      return Promise.resolve();
    }
    return new Promise(resolve => inspections.push({args,resolve}));
  }, () => {});
  session.reset('alpha');
  const first = session.inspect();
  await Promise.resolve();
  session.reset('alpha', 'other');
  const second = session.inspect();
  await Promise.resolve();
  session.reset('beta');
  assert.equal(cancelled.length, 2);
  assert.deepEqual(cancelled, inspections.map(({args}) => args.requestId));
  assert.ok(cancelled[0] && cancelled[1] && cancelled[0] !== cancelled[1]);
  for (const {args,resolve} of inspections) resolve({workspaceId:args.workspaceId, rows:[]});
  await Promise.all([first,second]);
  assert.equal(session.state.result,null);
});

test('leaving while the backend reserves an inspection never starts provider work', async () => {
  const calls = [];
  let releaseReservation;
  const session = createPullRequestSession((command, args) => {
    calls.push([command,args]);
    if (command === 'begin_pull_request_inspection') {
      return new Promise(resolve => { releaseReservation = resolve; });
    }
    return Promise.resolve();
  }, () => {});
  session.reset('alpha');
  const inspect = session.inspect();
  session.reset('beta');
  releaseReservation('late');
  await inspect;
  assert.deepEqual(calls, [
    ['begin_pull_request_inspection', undefined],
    ['cancel_pull_request_inspection', {requestId:'late'}],
  ]);
  assert.equal(session.state.loading,false);
  assert.equal(session.state.result,null);
});
