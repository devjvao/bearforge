import { createOperationSession } from './operation-session.mjs';
import { messageFor } from './workspace-session.mjs';

export function createWorktreeAddSession(invoke, onChange = () => {}, reload = () => {}) {
  const operation = createOperationSession('add', invoke, onChange, reload);
  const state = Object.assign(operation.state, {
    form: 'closed', workspaceId: null, repositories: [], catalogEmpty: false,
    catalogFailed: false, formError: '', review: null,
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
    state.form = 'closed';
    state.review = null;
    state.workspaceId = null;
    onChange();
    if (!previous) return;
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

  function confirm() {
    if (state.form !== 'review' || !state.review || state.requestId) return;
    const review = state.review;
    state.review = null;
    state.workspaceId = null;
    state.form = 'closed';
    return operation.run('confirm_worktree_add', {token:review.token}, review);
  }

  return { state, open, review, close, confirm, loadRepositories,
    dismissFeedback: operation.dismissFeedback, loadOperations: operation.loadOperations, resume: operation.resume, pause: operation.pause };
}
