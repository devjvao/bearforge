import assert from 'node:assert/strict';
import test from 'node:test';
import { createWorktreeAddSession } from '../frontend/worktree-add-session.mjs';
import { bindWorktreeAddView } from '../frontend/worktree-add-view.mjs';

const reviewed = { token: 'review', workspaceId: 'w', workspaceFolder: 'D:/work', repositoryId: 'api', branch: 'feature/UPPER', branchSource: 'origin', commit: 'a'.repeat(40), destination: 'D:/work/api' };
const pending = { ...reviewed, id: 'operation', canResume: true };

test('review renders the pointer count, affected paths, cache behavior and deferred inspection', () => {
  const elements = new Proxy({}, {get: (values, key) => values[key] ??= {
    hidden:true, addEventListener() {}, replaceChildren() {}, focus() {}, showModal() { this.open = true; },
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
  state.review.pointerCheckout = {kind:'deferred'};
  render();
  assert.match(warning.textContent, /after fetching.*ask/i);
  state.review.pointerCheckout = {kind:'none'};
  render();
  assert.equal(warning.hidden, true);
});

test('a pointer-only checkout needs explicit consent and reopening a deferred warning does not accept it', async () => {
  const warning = {kind:'pointers', count:1, paths:['nested/asset.bin']};
  let review = {...reviewed, pointerCheckout:warning};
  const calls = [];
  const add = createWorktreeAddSession(async (cmd,args) => {
    calls.push([cmd,args]);
    if (cmd === 'list_repositories') return [{id:'api'}];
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

test('Add lists only repositories outside the workspace and submits the exact branch; cancel discards its token', async () => {
  const calls = [];
  const add = createWorktreeAddSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'list_repositories') return [{id:'tools'}, {id:'api'}];
    if (command === 'review_worktree_add') return reviewed;
    assert.equal(command, 'cancel_worktree_add_review');
  });
  await add.open('w', ['tools']);
  assert.deepEqual(add.state.repositories.map(r => r.id), ['api']);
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
    if (command === 'list_repositories') return [{id:'api'}];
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
    if (command === 'list_repositories' && !lists++) throw Error('Could not read the catalog');
    if (command === 'list_repositories') return [{id:'api'}];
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

test('retrying an origin lookup reviews the new local branch when the remote confirms it is missing', async () => {
  let available = false;
  const review = { ...reviewed, branchSource: 'newLocal' };
  const add = createWorktreeAddSession(async (command, args) => {
    if (command === 'list_repositories') return [{ id:'api' }];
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
    if (command === 'list_repositories') return [{id:'api'}];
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
