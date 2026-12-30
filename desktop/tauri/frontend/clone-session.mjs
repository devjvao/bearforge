import { createOperationSession } from './operation-session.mjs';
import { messageFor } from './workspace-session.mjs';

export function isHttpsSource(kind, source) {
  return kind === 'remote' && /^https:\/\//i.test(source.trim());
}

export function createCloneSession(invoke, onChange = () => {}, reloadCatalog = () => {}) {
  const operation = createOperationSession('clone', invoke, onChange, reloadCatalog);
  const state = Object.assign(operation.state, {
    form: 'closed', sourceKind: 'remote', review: null, formError: '', accounts: [],
  });
  let formRequest = 0;

  function open() {
    if (state.form !== 'closed' || state.requestId) return;
    formRequest++;
    state.form = 'edit';
    state.rebuilding = false;
    state.sourceKind = 'remote';
    state.formError = '';
    onChange();
  }

  async function rebuild(repositoryId) {
    if (state.form !== 'closed' || state.requestId) return;
    const current = ++formRequest;
    Object.assign(state, {form:'reviewing', rebuilding:true, rebuildChecked:false, review:null, formError:''});
    onChange();
    try {
      const result = await invoke('review_repository_rebuild', {repositoryId});
      if (current !== formRequest || result?.repositoryId !== repositoryId || result.rebuild !== true || !result.token) {
        if (result?.token) await invoke('cancel_clone_review', {token:result.token});
        if (current !== formRequest) return;
        throw new Error('The selected repository changed. Review the missing repository again.');
      }
      state.review = result;
      state.sourceKind = result.sourceKind;
      state.form = 'review';
    } catch (error) {
      if (current !== formRequest) return;
      state.form = 'blocked';
      state.formError = messageFor(error, 'Could not review this missing repository.');
    }
    onChange();
  }

  function acknowledgeRebuild(value) {
    if (!state.rebuilding || !state.review || state.form !== 'review') return;
    state.rebuildChecked = value === true;
    onChange();
  }

  function setSourceKind(kind) {
    if (state.form !== 'edit' || state.sourceKind === kind || !['remote', 'local'].includes(kind)) return;
    state.sourceKind = kind;
    state.formError = '';
    onChange();
  }

  async function chooseSource() {
    if (state.form !== 'edit' || state.sourceKind !== 'local') return null;
    const current = ++formRequest;
    state.form = 'choosing';
    state.formError = '';
    onChange();
    try {
      const path = await invoke('choose_clone_source');
      return current === formRequest ? path : null;
    } catch (error) {
      if (current === formRequest) state.formError = messageFor(error, 'Could not choose a repository.');
      return null;
    } finally {
      if (current === formRequest) {
        state.form = 'edit';
        onChange();
      }
    }
  }

  async function review(source, repositoryId) {
    if (state.form !== 'edit') return;
    const current = ++formRequest;
    state.form = 'reviewing';
    state.formError = '';
    onChange();
    try {
      const result = await invoke('review_repository_clone', { sourceKind: state.sourceKind, source, repositoryId });
      if (current !== formRequest) {
        await invoke('cancel_clone_review', { token: result.token });
        return;
      }
      state.review = result;
      if (isHttpsSource(state.sourceKind, source)) await cloneHttps();
      else state.form = 'review';
    } catch (error) {
      if (current !== formRequest) return;
      state.formError = messageFor(error, 'Could not review the clone.');
      state.form = 'edit';
    } finally {
      if (current === formRequest) onChange();
    }
  }

  async function cloneHttps(connectionId) {
    const current = formRequest;
    const review = state.review;
    state.form = 'cloning';
    state.formError = '';
    const args = { token: review.token };
    if (connectionId) args.connectionId = connectionId;
    const result = await operation.run('clone_https_repository', args, review);
    if (current !== formRequest) return;
    if (result?.status === 'accountRequired') {
      state.form = 'account';
      state.accounts = result.accounts;
      state.formError = result.message;
    } else {
      state.review = null;
      state.accounts = [];
      state.form = result?.status === 'cloned' ? 'closed' : 'edit';
      if (state.form === 'edit') {
        state.formError = state.feedback;
        await invoke('cancel_clone_review', { token: review.token }).catch(() => {});
      }
    }
    onChange();
  }

  function continueWith(connectionId) {
    if (state.form === 'account' && connectionId && !state.requestId) return cloneHttps(connectionId);
  }

  async function discard(nextForm) {
    const current = ++formRequest;
    const previous = state.review;
    if (state.form === 'cloning' && state.requestId) void operation.pause();
    state.accounts = [];
    state.form = nextForm;
    state.formError = '';
    state.review = null;
    onChange();
    if (!previous) return;
    try {
      await invoke('cancel_clone_review', { token: previous.token });
    } catch (error) {
      if (current !== formRequest) return;
      state.feedback = messageFor(error, 'Could not discard the clone review.');
      state.failed = true;
      onChange();
    }
  }

  function confirm() {
    if (state.form !== 'review' || !state.review || state.requestId) return;
    if (state.rebuilding && !state.rebuildChecked) return;
    const review = state.review;
    state.form = 'closed';
    state.review = null;
    return operation.run('confirm_repository_clone', { token: review.token }, review);
  }

  return { state, open, rebuild, acknowledgeRebuild, close: () => discard('closed'), edit: () => discard('edit'), setSourceKind, chooseSource, review, confirm, continueWith,
    pause: operation.pause, dismissFeedback: operation.dismissFeedback, loadOperations: operation.loadOperations, resume: operation.resume,
    reviewAbandon: operation.reviewAbandon, cancelAbandon: operation.cancelAbandon, confirmAbandon: operation.confirmAbandon };
}
