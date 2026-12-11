import { createOperationSession } from './operation-session.mjs';
import { messageFor } from './workspace-session.mjs';

export function createWorktreeAddSession(invoke, onChange = () => {}, reload = () => {}) {
  const operation = createOperationSession('add', invoke, onChange, reload);
  const state = Object.assign(operation.state, {
    form: 'closed', workspaceId: null, repositories: [], catalogEmpty: false,
    catalogFailed: false, formError: '', review: null, decision: null,
  });
  let members = new Set();
  let request = 0;

  async function loadRepositories() {
    if (state.form !== 'edit') return;
    const current = ++request;
    state.form = 'loading';
    state.formError = '';
    state.catalogFailed = false;
    onChange();
    try {
      const repositories = await invoke('list_repositories');
      if (current !== request) return;
      state.catalogEmpty = repositories.length === 0;
      state.repositories = repositories.filter(repo => !members.has(repo.id));
    } catch (error) {
      if (current !== request) return;
      state.catalogFailed = true;
      state.formError = messageFor(error, 'Could not load managed repositories.');
    } finally {
      if (current === request) {
        state.form = 'edit';
        onChange();
      }
    }
  }

  function open(workspaceId, memberIds) {
    if (!workspaceId || state.form !== 'closed' || state.requestId) return;
    members = new Set(memberIds);
    state.workspaceId = workspaceId;
    state.repositories = [];
    state.catalogEmpty = false;
    state.review = null;
    state.form = 'edit';
    return loadRepositories();
  }

  async function review(repositoryId, branch) {
    if (state.form !== 'edit' || !branch || !state.repositories.some(repo => repo.id === repositoryId)) return;
    const current = ++request;
    state.form = 'reviewing';
    state.formError = '';
    onChange();
    try {
      const result = await invoke('review_worktree_add', {workspaceId:state.workspaceId, repositoryId, branch});
      if (current !== request) {
        await invoke('cancel_worktree_add_review', {token:result.token});
        return;
      }
      state.review = result;
      state.form = 'review';
    } catch (error) {
      if (current !== request) return;
      state.formError = messageFor(error, 'Could not review the worktree.');
      state.form = 'edit';
    } finally {
      if (current === request) onChange();
    }
  }

  async function close() {
    const current = ++request;
    const previous = state.review;
    const deferred = state.decision;
    state.decision = null;
    state.form = 'closed';
    state.review = null;
    state.workspaceId = null;
    onChange();
    if (!previous || deferred) return;
    try {
      await invoke('cancel_worktree_add_review', {token:previous.token});
    } catch (error) {
      if (current !== request) return;
      state.affectedWorkspaceId = previous.workspaceId;
      state.feedback = messageFor(error, 'Could not discard the worktree review.');
      state.failed = true;
      onChange();
    }
  }

  async function showOutcome(promise) {
    const current = request;
    const result = await promise;
    if (current === request && result?.status === 'awaitingConsent') {
      state.decision = {id:result.id, token:result.token};
      state.workspaceId = result.summary.workspaceId;
      state.review = result.summary;
      state.form = 'review';
      state.formError = '';
      onChange();
    }
  }

  function submit(acceptPointers) {
    if (state.form !== 'review' || !state.review || state.requestId) return;
    const review = state.review;
    const decision = state.decision;
    if (review.pointerCheckout?.kind === 'pointers' && !acceptPointers && !decision) return;
    state.decision = null;
    state.review = null;
    state.workspaceId = null;
    state.form = 'closed';
    if (decision) return showOutcome(operation.run('decide_worktree_pointers', {...decision, accept:acceptPointers}, review));
    return showOutcome(operation.run('confirm_worktree_add', {token:review.token, acceptPointers}, review));
  }

  return { state, open, review, close, confirm: () => { if (!state.decision) return submit(false); },
    acceptPointers: () => { if (state.review?.pointerCheckout?.kind === 'pointers') return submit(true); },
    declinePointers: () => state.decision ? submit(false) : close(), loadRepositories,
    dismissFeedback: operation.dismissFeedback, loadOperations: operation.loadOperations, resume: id => showOutcome(operation.resume(id)), pause: operation.pause };
}
