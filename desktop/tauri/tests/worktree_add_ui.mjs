import assert from 'node:assert/strict';
import test from 'node:test';
import { createWorktreeAddSession } from '../frontend/worktree-add-session.mjs';
import { bindWorktreeAddView } from '../frontend/worktree-add-view.mjs';

const reviewed = { token: 'review', workspaceId: 'w', workspaceFolder: 'D:/work', repositoryId: 'api', branch: 'feature/UPPER', branchSource: 'origin', commit: 'a'.repeat(40), destination: 'D:/work/api' };
const pending = { ...reviewed, id: 'operation', canResume: true };
const candidates = (...repositoryIds) => ({repositoryIds, catalogEmpty:repositoryIds.length === 0});

test('a local-only choice is explicit for each single or batch review', async () => {
  const calls = [];
  const add = createWorktreeAddSession(async (cmd, args) => {
    if (cmd === 'list_worktree_add_candidates') return candidates('api','web');
    if (cmd === 'begin_worktree_add_batch_review') return 'request';
    if (cmd.startsWith('review_worktree_add')) {
      calls.push([cmd,args.offline]);
      return { ...reviewed, offline:args.offline, entries:args.entries };
    }
  });
  const entries = ['api','web'].map(repositoryId => ({repositoryId,branch:'release'}));
  await add.open('w');
  await add.reviewEntries(entries, true);
  await add.editReview();
  await add.reviewEntries(entries.slice(0,1),true);
  await add.close();
  await add.open('w');
  await add.review('api','main');
  assert.deepEqual(calls,[['review_worktree_add_batch',true],['review_worktree_add',true],['review_worktree_add',undefined]]);
});

test('review explains the fast-forward and identifies the current commit', () => {
  const elements = new Proxy({}, {get: (values,key) => values[key] ??= {
    hidden:true, addEventListener() {}, replaceChildren() {}, focus() {}, showModal() {this.open=true;}, getClientRects(){return [];},
  }});
  const state = {form:'review',repositories:[],review:{...reviewed,previousCommit:'b'.repeat(40)}};
  const render = bindWorktreeAddView(elements,{state});
  render();
  assert.match(elements['add-review-source'].textContent,/fast-forward/i);
  assert.match(elements['add-review-source'].textContent,/bbbbbbb/);
  state.review = {...reviewed, branchSource:'local', offline:true};
  render();
  assert.match(elements['add-review-source'].textContent,/offline|local branches only/i);
});

test('review renders the pointer count, affected paths, cache behavior and deferred inspection', () => {
  const elements = new Proxy({}, {get: (values, key) => values[key] ??= {
    hidden:true, addEventListener() {}, replaceChildren() {}, focus() {}, showModal() { this.open = true; },
    close() { this.open = false; }, getClientRects() { return []; },
  }});
  const state = {form:'review', repositories:[], review:{...reviewed, pointerCheckout:{kind:'pointers', paths:['ui/logo.bin'], count:12}}};
  const render = bindWorktreeAddView(elements, {state});
  render();
  const warning = elements['add-pointer-warning'];
  assert.equal(warning.hidden, false);
  assert.match(warning.textContent, /12 Git LFS files/);
  assert.match(warning.textContent, /text pointer.*object ID and size/);
  assert.match(warning.textContent, /cached assets/);
  assert.match(warning.textContent, /ui\/logo\.bin/);
  assert.match(warning.textContent, /additional paths omitted/i);
  state.decision = {id:'operation'};
  state.results = [{status:'notStarted'}];
  render();
  assert.equal(elements['add-pointer-follow-up'].hidden, false);
  state.results = [{status:'completed'}];
  render();
  assert.equal(elements['add-pointer-follow-up'].hidden, true);
  state.review.pointerCheckout = {kind:'deferred'};
  render();
  assert.match(warning.textContent, /after fetching.*ask/i);
  state.review.pointerCheckout = {kind:'none'};
  render();
  assert.equal(warning.hidden, true);
  state.form = 'closed';
  state.review = null;
  render();
  assert.equal(elements['add-review-status'].textContent, '');
  state.form = 'edit';
  render();
  assert.equal(elements['add-review-status'].textContent, '');
});

test('a pointer-only checkout needs explicit consent and reopening a deferred warning does not accept it', async () => {
  const warning = {kind:'pointers', count:1, paths:['nested/asset.bin']};
  let review = {...reviewed, pointerCheckout:warning};
  const calls = [];
  const add = createWorktreeAddSession(async (cmd,args) => {
    calls.push([cmd,args]);
    if (cmd === 'list_worktree_add_candidates') return candidates('api');
    if (cmd === 'review_worktree_add') return review;
    if (cmd === 'list_worktree_add_operations') return [pending];
    if (cmd === 'resume_worktree_add' || cmd === 'confirm_worktree_add' && review.pointerCheckout.kind === 'deferred')
      return {status:'awaitingConsent', id:'operation', token:'decision', summary:{...reviewed, pointerCheckout:warning}};
  });
  await add.open('w', []);
  await add.review('api', reviewed.branch);
  await add.confirm();
  assert.equal(calls.some(([cmd]) => cmd === 'confirm_worktree_add'), false);
  await add.acceptPointers();
  assert.equal(calls.find(([cmd]) => cmd === 'confirm_worktree_add')[1].acceptPointers, true);
  review = {...reviewed, pointerCheckout:{kind:'deferred'}};
  await add.open('w', []);
  await add.review('api', reviewed.branch);
  await add.confirm();
  assert.deepEqual(add.state.review.pointerCheckout, warning);
  await add.declinePointers();
  assert.equal(calls.find(([cmd]) => cmd === 'decide_worktree_pointers')[1].accept, false);
  assert.equal(calls.find(([cmd]) => cmd === 'decide_worktree_pointers')[1].token, 'decision');
  await add.resume('operation');
  assert.deepEqual(add.state.review.pointerCheckout, warning);
  assert.equal(calls.filter(([cmd]) => cmd === 'decide_worktree_pointers').length, 1);
});

test('Add uses the saved workspace candidates and submits the exact branch; cancel discards its token', async () => {
  const calls = [];
  const add = createWorktreeAddSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'list_worktree_add_candidates') return candidates('api');
    if (command === 'review_worktree_add') return reviewed;
    assert.equal(command, 'cancel_worktree_add_review');
  });
  await add.open('w');
  assert.deepEqual(calls[0], ['list_worktree_add_candidates', {workspaceId:'w'}]);
  assert.deepEqual(add.state.repositories.map(r => r.id), ['api']);
  await add.review('tools', 'main');
  assert.equal(calls.length, 1);
  await add.review('api', 'feature/UPPER');
  assert.deepEqual(calls[1], ['review_worktree_add', {workspaceId:'w', repositoryId:'api', branch:'feature/UPPER'}]);
  assert.equal(add.state.review, reviewed);
  await add.close();
  assert.deepEqual(calls[2], ['cancel_worktree_add_review', {token:'review'}]);
  assert.equal(add.state.form, 'closed');
});

test('closing a workspace during branch lookup discards a late review and preserves the next workspace', async () => {
  const result = Promise.withResolvers();
  const discarded = [];
  const add = createWorktreeAddSession(async (command,args) => {
    if (command === 'list_worktree_add_candidates') return candidates('api');
    if (command === 'review_worktree_add') return result.promise;
    if (command === 'cancel_worktree_add_review') discarded.push(args.token);
  });
  await add.open('w', []);
  const slow = add.review('api', 'main');
  await add.close();
  await add.open('next', []);
  result.resolve(reviewed);
  await slow;
  assert.deepEqual(discarded, ['review']);
  assert.equal(add.state.workspaceId, 'next');
  assert.equal(add.state.form, 'edit');
  assert.equal(add.state.review, null);
});

test('an unreadable catalog can retry and a branch without a starting commit can be corrected before confirmation', async () => {
  let lists = 0;
  const add = createWorktreeAddSession(async (command, args) => {
    if (command === 'list_worktree_add_candidates' && !lists++) throw Error('Could not read the catalog');
    if (command === 'list_worktree_add_candidates') return candidates('api');
    if (args.branch === 'unborn') throw Error('The bare repository has no local HEAD commit.');
    return reviewed;
  });
  await add.open('w', []);
  assert.match(add.state.formError, /catalog/);
  await add.loadRepositories();
  await add.review('api','unborn');
  assert.match(add.state.formError, /no local HEAD commit/);
  assert.equal(add.state.form, 'edit');
  await add.review('api', reviewed.branch);
  assert.equal(add.state.review?.token, reviewed.token);
});

test('picker discards late candidates and preserves the native empty-catalog distinction', async () => {
  const older = Promise.withResolvers();
  const calls = [];
  const add = createWorktreeAddSession(async (command, {workspaceId}) => {
    calls.push([command, workspaceId]);
    if (workspaceId === 'older') return older.promise;
    if (workspaceId === 'complete') return {repositoryIds:[], catalogEmpty:false};
    return candidates();
  });
  const pending = add.open('older');
  await add.close();
  await add.open('complete');
  older.resolve(candidates('tools'));
  await pending;
  assert.equal(add.state.workspaceId, 'complete');
  assert.deepEqual(add.state.repositories, []);
  assert.equal(add.state.catalogEmpty, false);
  await add.close();
  await add.open('empty');
  assert.equal(add.state.catalogEmpty, true);
  assert.deepEqual(calls, [
    ['list_worktree_add_candidates', 'older'],
    ['list_worktree_add_candidates', 'complete'],
    ['list_worktree_add_candidates', 'empty'],
  ]);
});

test('retrying an origin lookup reviews the new local branch when the remote confirms it is missing', async () => {
  let available = false;
  const review = { ...reviewed, branchSource: 'newLocal' };
  const add = createWorktreeAddSession(async (command, args) => {
    if (command === 'list_worktree_add_candidates') return candidates('api');
    if (command === 'review_worktree_add') {
      assert.deepEqual(args, {workspaceId:'w', repositoryId:'api', branch:reviewed.branch});
      if (!available) throw Error('Origin is unavailable.');
      return review;
    }
  });
  await add.open('w', []);
  await add.review('api', reviewed.branch);
  assert.equal(add.state.form, 'edit');
  assert.match(add.state.formError, /unavailable/);

  assert.equal(add.state.review, null);
  available = true;
  await add.review('api', reviewed.branch);
  assert.equal(add.state.form, 'review');
  assert.equal(add.state.formError, '');
  assert.equal(add.state.review.branchSource, 'newLocal');
  assert.equal(add.state.review.commit, reviewed.commit);
});

test('confirmation runs once, pause is scoped to the request, and resume refreshes the affected workspace', async () => {
  const result = Promise.withResolvers();
  const calls = [];
  const reloads = [];
  let ops = [pending];
  const add = createWorktreeAddSession(async (command,args) => {
    calls.push([command,args]);
    if (command === 'list_worktree_add_candidates') return candidates('api');
    if (command === 'review_worktree_add') return reviewed;
    if (command === 'confirm_worktree_add') return result.promise;
    if (command === 'get_operation_progress') return 'Adding linked worktree';
    if (command === 'list_worktree_add_operations') return ops;
    if (command === 'resume_worktree_add') ops = [];
  }, () => {}, id => reloads.push(id));
  await add.open('w', []);
  await add.review('api', reviewed.branch);
  const applying = add.confirm();
  await add.confirm();
  const request = calls.find(([cmd]) => cmd === 'confirm_worktree_add')[1];
  assert.equal(request.token, 'review');
  await add.pause();
  assert.deepEqual(calls.find(([cmd]) => cmd === 'pause_operation')[1], {requestId: request.requestId});
  result.reject(Error('Interrupted'));
  await applying;
  assert.deepEqual(add.state.operations, [pending]);
  assert.match(add.state.feedback, /Interrupted/);
  await add.resume(pending.id);
  assert.deepEqual(reloads, ['w','w']);
  assert.deepEqual(add.state.operations, []);
  assert.match(add.state.feedback, /api/);
  assert.equal(calls.filter(([cmd]) => cmd === 'confirm_worktree_add').length, 1);
});

const batchEntries = [
  {repositoryId:'api', branch:'feature/UPPER'},
  {repositoryId:'tools', branch:'topic/multi'},
  {repositoryId:'web', branch:'topic/ui'},
];
const batchCandidates = candidates(...batchEntries.map(row => row.repositoryId));
const batchReview = {
  token:'batch-review',
  entries:batchEntries.map(({repositoryId, branch}) => ({
    workspaceId:reviewed.workspaceId, workspaceFolder:reviewed.workspaceFolder,
    repositoryId, branch, branchSource:reviewed.branchSource, commit:reviewed.commit,
    destination:`${reviewed.workspaceFolder}/${repositoryId}`, pointerCheckout:{kind:'none'},
  })),
};

test('leaving a batch review stops its native request and cancels a late token', async () => {
  const result = Promise.withResolvers();
  const started = Promise.withResolvers();
  const calls = [];
  const add = createWorktreeAddSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'list_worktree_add_candidates') return batchCandidates;
    if (command === 'begin_worktree_add_batch_review') return 'request';
    if (command === 'review_worktree_add_batch') {
      started.resolve(args);
      return result.promise;
    }
    assert.ok(['cancel_worktree_add_batch_request', 'cancel_worktree_add_batch_review'].includes(command));
  });
  await add.open('w', []);
  await add.reviewEntries([batchEntries[0], batchEntries[0]]);
  assert.equal(calls.length, 1);
  const slow = add.reviewEntries(batchEntries);
  assert.deepEqual(await started.promise, {workspaceId:'w', entries:batchEntries, requestId:'request'});
  await add.close();
  assert.deepEqual(calls.at(-1), ['cancel_worktree_add_batch_request', {requestId:'request'}]);
  await add.open('next', []);
  result.resolve(batchReview);
  await slow;
  assert.deepEqual(calls.at(-1), ['cancel_worktree_add_batch_review', {token:batchReview.token}]);
  assert.equal(add.state.workspaceId, 'next');
  assert.equal(add.state.review, null);
});

test('leaving during batch request allocation cancels the late request without starting review', async () => {
  const allocation = Promise.withResolvers();
  const calls = [];
  const add = createWorktreeAddSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'list_worktree_add_candidates') return batchCandidates;
    if (command === 'begin_worktree_add_batch_review') return allocation.promise;
  });
  await add.open('w');
  const starting = add.reviewEntries(batchEntries);
  await add.close();
  allocation.resolve('late');
  await starting;
  assert.deepEqual(calls, [
    ['list_worktree_add_candidates', {workspaceId:'w'}],
    ['begin_worktree_add_batch_review', undefined],
    ['cancel_worktree_add_batch_request', {requestId:'late'}],
  ]);
});

test('partial batch consent opens while follow-up reads are unresolved and keeps per-row outcomes after declining', async () => {
  const reload = Promise.withResolvers();
  const list = Promise.withResolvers();
  const calls = [];
  const warning = {kind:'pointers', count:1, paths:['media/hero.png']};
  const entries = batchReview.entries.map((row, index) => ({
    ...row, pointerCheckout:index === 1 ? {kind:'deferred'} : row.pointerCheckout,
  }));
  const stopped = {status:'stopped', entries:[
    {...entries[0], status:'completed'},
    {...entries[1], status:'awaitingConsent', id:'operation', token:'consent', pointerCheckout:warning},
    {...entries[2], status:'notStarted'},
  ]};
  const add = createWorktreeAddSession(async (command, args) => {
    calls.push([command,args]);
    if (command === 'list_worktree_add_candidates') return batchCandidates;
    if (command === 'begin_worktree_add_batch_review') return 'request';
    if (command === 'review_worktree_add_batch') return {...batchReview, entries};
    if (command === 'confirm_worktree_add_batch') return stopped;
    if (command === 'list_worktree_add_operations') return list.promise;
    if (command === 'decide_worktree_pointers') return {status:'declined'};
  }, () => {}, () => reload.promise);
  await add.open('w', []);
  await add.reviewEntries(batchEntries);
  await add.confirm();
  assert.equal(add.state.operationsLoading, true);
  assert.equal(add.state.requestId, null);
  assert.equal(add.state.form, 'review');
  assert.equal(add.state.review.repositoryId, 'tools');
  assert.deepEqual(add.state.review.pointerCheckout, warning);
  assert.match(add.state.feedback, /1 of 3 worktrees added.*Git LFS/);
  await add.declinePointers();
  const [{id, token, accept}] = calls.filter(([cmd]) => cmd === 'decide_worktree_pointers').map(([, args]) => args);
  assert.deepEqual({id, token, accept}, {id:'operation', token:'consent', accept:false});
  assert.deepEqual(add.state.results.map(row => row.status), ['completed', 'declined', 'notStarted']);
  assert.match(add.state.feedback, /1 of 3 worktrees added.*did not start/);
  assert.equal(calls.filter(([cmd]) => cmd === 'confirm_worktree_add_batch').length, 1);
  list.resolve([]);
  reload.reject(Error('Status refresh failed'));
});

test('known batch pointers require explicit consent and a refused confirmation discards the batch review', async () => {
  const calls = [];
  const entries = batchReview.entries.map((row, index) => ({
    ...row, pointerCheckout:index === 1 ? {kind:'pointers', count:1, paths:['asset.bin']} : row.pointerCheckout,
  }));
  const add = createWorktreeAddSession(async (command, args) => {
    calls.push([command,args]);
    if (command === 'list_worktree_add_candidates') return batchCandidates;
    if (command === 'begin_worktree_add_batch_review') return 'request';
    if (command === 'review_worktree_add_batch') return {...batchReview, entries};
    if (command === 'list_worktree_add_operations') return [];
    if (command === 'confirm_worktree_add_batch') throw { code:'staleReview', message:'The registry changed. Review the worktrees again.' };
  });
  await add.open('w', []);
  await add.reviewEntries(batchEntries);
  await add.confirm();
  assert.equal(calls.some(([cmd]) => cmd === 'confirm_worktree_add_batch'), false);
  await add.acceptPointers();
  const request = calls.find(([cmd]) => cmd === 'confirm_worktree_add_batch')[1];
  assert.equal(request.acceptPointers, true);
  assert.equal(request.token, batchReview.token);
  assert.match(add.state.feedback, /Review the worktrees again/);
  assert.deepEqual(calls.at(-1), ['cancel_worktree_add_batch_review', {token:batchReview.token}]);
});

test('late batch LFS consent stays in recovery after navigation closes the prompt context', async () => {
  const completion = Promise.withResolvers();
  const [first, second, third] = batchReview.entries;
  const summary = {...second, pointerCheckout:{kind:'pointers', count:1, paths:['asset.bin']}};
  const add = createWorktreeAddSession(async command => {
    if (command === 'list_worktree_add_candidates') return batchCandidates;
    if (command === 'begin_worktree_add_batch_review') return 'request';
    if (command === 'review_worktree_add_batch') return batchReview;
    if (command === 'confirm_worktree_add_batch') return completion.promise;
    if (command === 'list_worktree_add_operations') return [{...summary, id:'operation', canResume:true}];
    if (command === 'resume_worktree_add') return {status:'awaitingConsent', id:'operation', token:'decision', summary};
  });
  await add.open('w');
  await add.reviewEntries(batchEntries);
  const confirming = add.confirm();
  assert.equal(add.state.form, 'closed');
  await add.close();
  completion.resolve({status:'stopped', entries:[
    {...first, status:'completed'},
    {...summary, status:'awaitingConsent', id:'operation', token:'decision'},
    {...third, status:'notStarted'},
  ]});
  await confirming;
  assert.equal(add.state.form, 'closed');
  assert.equal(add.state.decision, null);
  assert.equal(add.state.operations[0].id, 'operation');
  await add.resume('operation');
  assert.equal(add.state.review, summary);
});

test('latest resumable journal evidence updates failed continuation and registration', async () => {
  const oldRead = Promise.withResolvers();
  const calls = [];
  const [first, second] = batchReview.entries;
  const record = {...second, id:'operation', canResume:true, registered:false};
  const error = {code:'worktree_add_cancelled', message:'Checkout verification was interrupted.'};
  let lists = 0;
  const add = createWorktreeAddSession(async command => {
    calls.push(command);
    if (command === 'list_worktree_add_candidates') return batchCandidates;
    if (command === 'begin_worktree_add_batch_review') return 'request';
    if (command === 'review_worktree_add_batch') return {token:batchReview.token, entries:[first, second]};
    if (command === 'confirm_worktree_add_batch') return {status:'stopped', entries:[
      {...first, status:'completed'},
      {...second, status:'pending', id:record.id, registered:false, error},
    ]};
    if (command === 'resume_worktree_add') throw Error('Finishing was interrupted.');
    if (command === 'list_worktree_add_operations') {
      switch (++lists) {
        case 1: return [record];
        case 2: return oldRead.promise;
        case 3: return [{id:record.id, canResume:false}];
        case 4: return [{...record, branch:'different/checkout', registered:true}];
        default: return [{...record, registered:true}];
      }
    }
  });
  await add.open('w');
  await add.reviewEntries(batchEntries.slice(0,2));
  await add.confirm();
  assert.match(add.state.feedback, /1 of 2 worktrees added.*Checkout verification was interrupted.*Resume the pending worktree/);
  await add.resume(record.id);
  assert.equal(add.state.results[1].status, 'unverified');
  assert.equal(add.state.results[1].registered, undefined);
  await add.loadOperations();
  assert.equal(add.state.results[1].status, 'unverified');
  await add.loadOperations();
  assert.equal(add.state.results[1].status, 'unverified');
  await add.loadOperations();
  assert.equal(add.state.results[1].status, 'pending');
  assert.equal(add.state.results[1].registered, true);
  assert.match(add.state.feedback, /Finishing was interrupted.*Resume the pending worktree/);
  oldRead.resolve([]);
  await oldRead.promise;
  assert.equal(add.state.results[1].status, 'pending');
  assert.equal(calls.filter(command => command === 'resume_worktree_add').length, 1);
});

test('a failed discard in another workspace does not reuse prior batch outcomes', async () => {
  const add = createWorktreeAddSession(async command => {
    if (command === 'list_worktree_add_candidates') return batchCandidates;
    if (command === 'begin_worktree_add_batch_review') return 'request';
    if (command === 'review_worktree_add_batch') return batchReview;
    if (command === 'confirm_worktree_add_batch') return {status:'completed',
      entries:batchReview.entries.map(row => ({...row, status:'completed'}))};
    if (command === 'list_worktree_add_operations') return [];
    if (command === 'review_worktree_add') return {...reviewed,workspaceId:'next'};
    if (command === 'cancel_worktree_add_review') throw Error('Could not discard this review.');
  });
  await add.open('w');
  await add.reviewEntries(batchEntries);
  await add.confirm();
  assert.equal(add.state.results.length, 3);
  await add.open('next');
  await add.review('api','main');
  await add.close();
  assert.equal(add.state.affectedWorkspaceId, 'next');
  assert.equal(add.state.results, null);
  assert.equal(add.state.feedback, 'Could not discard this review.');
});

test('a native unverified checkpoint stays unverified when a journal with the same ID can be resumed', async () => {
  const [first, second] = batchReview.entries;
  const operation = {...second, id:'operation', canResume:true, registered:true};
  let listed = [];
  let resumed;
  const add = createWorktreeAddSession(async (command, args) => {
    if (command === 'list_worktree_add_candidates') return batchCandidates;
    if (command === 'begin_worktree_add_batch_review') return 'request';
    if (command === 'review_worktree_add_batch') return {token:batchReview.token, entries:[first, second]};
    if (command === 'confirm_worktree_add_batch') return {status:'stopped', entries:[
      {...first, status:'completed'},
      {...second, id:operation.id, status:'unverified', canResume:false, error:{message:'The reviewed checkpoint changed.'}},
    ]};
    if (command === 'list_worktree_add_operations') return listed;
    if (command === 'resume_worktree_add') {
      resumed = args.id;
      listed = [];
      return {status:'completed'};
    }
  });
  await add.open('w');
  await add.reviewEntries(batchEntries.slice(0,2));
  await add.confirm();
  listed = [operation];
  await add.loadOperations();
  assert.equal(add.state.results[1].status, 'unverified');
  assert.equal(add.state.results[1].registered, undefined);
  assert.match(add.state.feedback, /The reviewed checkpoint changed/);
  assert.deepEqual(add.state.operations, [operation]);
  await add.resume(operation.id);
  assert.equal(resumed, operation.id);
  assert.equal(add.state.results, null);
  assert.equal(add.state.feedback, 'Added tools.');
});
