import { createOperationSession } from './operation-session.mjs';
import { messageFor } from './workspace-session.mjs';

function cancelCommand(review) {
  return review.entries ? 'cancel_worktree_add_batch_review' : 'cancel_worktree_add_review';
}

export function createWorktreeAddSession(invoke, onChange = () => {}, reload = () => {}, captureReloadContext) {
  const operation = createOperationSession('add', invoke, onChange, reload, captureReloadContext);
  const state = Object.assign(operation.state, {
    form: 'closed', workspaceId: null, repositories: [], catalogEmpty: false,
    catalogFailed: false, formError: '', review: null, decision: null,
  });
  let request = 0;
  let batchReviewRequest = null;

  async function loadRepositories() {
    if (state.form !== 'edit') return;
    const current = ++request;
    const workspaceId = state.workspaceId;
    state.form = 'loading';
    state.formError = '';
    state.catalogFailed = false;
    onChange();
    try {
      const result = await invoke('list_worktree_add_candidates', {workspaceId});
      if (current !== request) return;
      state.catalogEmpty = result.catalogEmpty;
      state.repositories = result.repositoryIds.map(id => ({id}));
    } catch (error) {
      if (current !== request) return;
      state.catalogFailed = true;
      state.repositories = [];
      state.formError = messageFor(error, 'Could not load managed repositories.');
    } finally {
      if (current === request) {
        state.form = 'edit';
        onChange();
      }
    }
  }

  function open(workspaceId) {
    if (!workspaceId || state.form !== 'closed' || state.requestId) return;
    state.workspaceId = workspaceId;
    state.repositories = [];
    state.catalogEmpty = false;
    state.review = null;
    state.form = 'edit';
    return loadRepositories();
  }

  async function reviewEntries(entries, offline = false) {
    if (state.form !== 'edit' || !entries.length) return;
    const eligible = new Set(state.repositories.map(repo => repo.id));
    if (!entries.every(entry => entry.branch && eligible.delete(entry.repositoryId))) return;
    const batch = entries.length > 1;
    const mode = offline ? {offline:true} : {};
    const current = ++request;
    const workspaceId = state.workspaceId;
    state.form = 'reviewing';
    state.formError = '';
    onChange();
    try {
      let result;
      if (batch) {
        const requestId = await invoke('begin_worktree_add_batch_review');
        if (current !== request) {
          await invoke('cancel_worktree_add_batch_request', {requestId});
          return;
        }
        batchReviewRequest = requestId;
        result = await invoke('review_worktree_add_batch', {workspaceId, entries, requestId, ...mode});
      } else {
        result = await invoke('review_worktree_add', {workspaceId, ...entries[0], ...mode});
      }
      if (current !== request) {
        await invoke(cancelCommand(result), {token:result.token});
        return;
      }
      state.review = result;
      state.form = 'review';
    } catch (error) {
      if (current !== request) return;
      state.formError = messageFor(error, batch ? 'Could not review the worktrees.' : 'Could not review the worktree.');
      state.form = 'edit';
    } finally {
      if (current === request) {
        batchReviewRequest = null;
        onChange();
      }
    }
  }

  function editReview() {
    if (state.form !== 'review' || state.decision) return;
    return leaveReview('edit');
  }

  function close() {
    if (state.form === 'closed') {
      ++request;
      return;
    }
    return leaveReview('closed');
  }

  async function leaveReview(form) {
    const current = ++request;
    const previous = state.review;
    const deferred = state.decision;
    const workspaceId = state.workspaceId;
    const requestId = batchReviewRequest;
    batchReviewRequest = null;
    state.decision = null;
    state.form = form;
    state.review = null;
    if (form === 'closed') state.workspaceId = null;
    onChange();
    if ((!previous || deferred) && requestId === null) return;
    try {
      if (requestId !== null) await invoke('cancel_worktree_add_batch_request', {requestId});
      else await invoke(cancelCommand(previous), {token:previous.token});
    } catch (error) {
      if (current !== request) return;
      const message = messageFor(error, 'Could not discard the worktree review.');
      if (form === 'edit') state.formError = message;
      else {
        state.affectedWorkspaceId = workspaceId;
        state.results = null;
        state.started = Date.now();
        state.feedback = message;
        state.failed = true;
      }
      onChange();
    }
  }

  async function showOutcome(run) {
    const current = request;
    const result = await run();
    if (current !== request) return;
    const awaiting = result?.entries?.find(entry => entry.status === 'awaitingConsent');
    const decision = result?.status === 'awaitingConsent' ? result : awaiting;
    if (!decision) return;
    const summary = decision.summary ?? decision;
    state.decision = {id:decision.id, token:decision.token};
    state.workspaceId = summary.workspaceId;
    state.review = summary;
    state.form = 'review';
    state.formError = '';
    onChange();
  }

  function hasPointers() {
    const review = state.review;
    return (review?.entries ?? [review]).some(entry => entry?.pointerCheckout?.kind === 'pointers');
  }

  async function submit(acceptPointers) {
    if (state.form !== 'review' || !state.review || state.requestId) return;
    const review = state.review;
    const decision = state.decision;
    if (hasPointers() && !acceptPointers && !decision) return;
    const workspaceId = state.workspaceId;
    state.decision = null;
    state.review = null;
    state.workspaceId = null;
    state.form = 'closed';
    if (decision) return showOutcome(() => operation.run('decide_worktree_pointers', {...decision, accept:acceptPointers}, review));
    const command = review.entries ? 'confirm_worktree_add_batch' : 'confirm_worktree_add';
    return showOutcome(async () => {
      const result = await operation.run(command, {token:review.token, acceptPointers}, {...review, workspaceId});
      if (result === undefined) {
        try {
          await invoke(cancelCommand(review), {token:review.token});
        } catch {
          // The confirmation failure remains the actionable diagnostic.
        }
      }
      return result;
    });
  }

  return { state, open, reviewEntries, review: (repositoryId, branch) => reviewEntries([{repositoryId, branch}]),
    close, editReview, hasPointers, confirm: () => { if (!state.decision) return submit(false); },
    acceptPointers: () => { if (hasPointers()) return submit(true); },
    declinePointers: () => state.decision ? submit(false) : close(), loadRepositories,
    reviewAbandon: operation.reviewAbandon, cancelAbandon: operation.cancelAbandon, confirmAbandon: operation.confirmAbandon,
    dismissFeedback: operation.dismissFeedback, loadOperations: operation.loadOperations, resume: id => showOutcome(() => operation.resume(id)), pause: operation.pause };
}
