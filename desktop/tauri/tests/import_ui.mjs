import assert from 'node:assert/strict';
import test from 'node:test';
import { createImportSession } from '../frontend/import-session.mjs';

const rows = [
  {id:'A',fullName:'team/alpha',repositoryId:'alpha'},
  {id:'B',fullName:'team/beta',repositoryId:'beta'},
  {id:'C',fullName:'team/beta-old',repositoryId:'beta-old',disabledReason:'Already managed'},
];
test('import retains hidden selections, rejects disabled rows, and confirms the reviewed token', async () => {
  const calls = [];
  const session = createImportSession(async (name,args) => {
    calls.push([name,args]);
    if (name === 'begin_repository_discovery') return 'id';
    if (name === 'discover_repositories') return {token:'discovery',rows};
    if (name === 'review_repository_import') return {token:'review',rows:rows.slice(0,2)};
    if (name === 'confirm_repository_import') return {id:'batch',rows:[
      {repositoryId:'alpha',status:'completed'},{repositoryId:'beta',status:'failed',error:'Failed to read remote.'}
    ]};
    if (name === 'list_import_operations') return [{id:'batch',rows:[{repositoryId:'beta',status:'failed'}]}];
    if (name === 'resume_repository_import') return {id:'batch',rows:[{repositoryId:'beta',status:'completed'}]};
  }, () => {}, () => {});
  session.open('github');
  assert.equal(calls.length,0);
  await session.discover();
  session.select(['A'],true);
  session.setRepositoryId('A','owner-alpha');
  session.state.query = 'BETa';
  session.selectMatches(true);
  assert.deepEqual([...session.state.selected],['A','B']);
  await session.review();
  assert.deepEqual(calls.find(([name])=>name === 'review_repository_import')[1], {
    discoveryToken:'discovery', selections:[{id:'A',repositoryId:'owner-alpha'},{id:'B',repositoryId:'beta'}],
  });
  session.back();
  assert.equal(session.state.query,'BETa');
  assert.deepEqual([...session.state.selected],['A','B']);
  await session.review();
  assert.deepEqual(calls.filter(([name])=>name === 'review_repository_import')[1][1].selections, [
    {id:'A',repositoryId:'owner-alpha'},{id:'B',repositoryId:'beta'},
  ]);
  await session.confirm();
  assert.equal(calls.find(([name])=>name === 'confirm_repository_import')[1].token,'review');
  assert.equal(session.state.results[1].status,'failed');
  await session.resume('batch');
  assert.equal(session.state.failed,false);
});

test('deselecting matches preserves hidden selections and their reviewed local IDs', async () => {
  let reviewed;
  const session = createImportSession(async (command, args) => {
    if (command === 'begin_repository_discovery') return 'id';
    if (command === 'discover_repositories') return {token:'discovery',rows};
    if (command === 'review_repository_import') {
      reviewed = args.selections;
      return {token:'review',rows:[rows[0]]};
    }
  }, () => {}, () => {});
  session.open('github');
  await session.discover();
  session.selectMatches(true);
  session.setRepositoryId('A','owner-alpha');
  session.state.query = 'beta';
  session.selectMatches(false);
  assert.deepEqual([...session.state.selected], ['A']);
  session.state.query = 'no matches';
  session.selectMatches(false);
  await session.review();
  assert.deepEqual(reviewed, [{id:'A',repositoryId:'owner-alpha'}]);
});
test('changing connection and closing suppress late discoveries and cancel late reviews', async () => {
  let resolve, cancelled;
  const session = createImportSession((name,args) => {
    if (name === 'begin_repository_discovery') return Promise.resolve('id');
    if (name === 'cancel_repository_discovery') return Promise.resolve();
    if (name === 'cancel_import_review') { cancelled = args.token; return Promise.resolve(); }
    return new Promise(done=>{resolve=done;});
  },()=>{},()=>{});
  session.open('one');
  const first = session.discover();
  await Promise.resolve();
  session.selectConnection('two');
  resolve({token:'one',rows}); await first;
  assert.equal(session.state.discovery,null);
  const second = session.discover();
  await Promise.resolve();
  resolve({token:'two',rows}); await second;
  session.select(['A'],true);
  const review = session.review();
  session.close();
  resolve({token:'late',rows}); await review;
  assert.equal(cancelled,'late');
  assert.equal(session.state.open,false);
});

test('changing accounts and closing the form cancel the specific native discoveries', async () => {
  const outstanding = [], stopped = [];
  let sequence = 0;
  const session = createImportSession((command,args) => {
    if (command === 'begin_repository_discovery') return Promise.resolve(String(++sequence));
    if (command === 'cancel_repository_discovery') {
      stopped.push(args.requestId);
      return Promise.resolve();
    }
    return new Promise(resolve => outstanding.push({args,resolve}));
  }, () => {}, () => {});
  session.open('one');
  const first = session.discover();
  await Promise.resolve();
  session.selectConnection('two');
  const second = session.discover();
  await Promise.resolve();
  session.close();
  assert.equal(stopped.length,2);
  assert.deepEqual(stopped, outstanding.map(({args}) => args.requestId));
  assert.notEqual(stopped[0],stopped[1]);
  outstanding.forEach(({resolve}) => resolve({token:'obsolete',rows}));
  await Promise.all([first,second]);
  assert.equal(session.state.discovery,null);
});

test('oversized review keeps search and selection available to reduce the batch', async () => {
  let attempts = 0;
  const session = createImportSession(async (command,args) => {
    if (command === 'begin_repository_discovery') return 'request';
    if (command === 'discover_repositories') { attempts++; return {token:'catalog',rows}; }
    if (command === 'review_repository_import') {
      if (args.selections.length > 1) throw new Error('Import in smaller batches.');
      return {token:'review',rows:[rows[0]]};
    }
  }, () => {}, () => {});
  session.open('account'); await session.discover();
  session.select(['A','B'],true); session.state.query='alpha';
  await session.review();
  assert.match(session.state.error,/smaller batches/);
  assert.deepEqual([...session.state.selected],['A','B']);
  assert.equal(session.state.query,'alpha');
  session.select(['B'],false); await session.review();
  assert.equal(session.state.review.token,'review');
  assert.equal(attempts,1);
});

test('closing Import before the request is reserved never starts discovery', async () => {
  const calls = [];
  let ready;
  const session = createImportSession((command,args) => {
    calls.push([command,args]);
    if (command === 'begin_repository_discovery') return new Promise(resolve => { ready = resolve; });
    return Promise.resolve();
  }, () => {}, () => {});
  session.open('account');
  const pending = session.discover();
  session.close();
  ready('late');
  await pending;
  assert.deepEqual(calls, [
    ['begin_repository_discovery', undefined],
    ['cancel_repository_discovery', {requestId:'late'}],
  ]);
});
