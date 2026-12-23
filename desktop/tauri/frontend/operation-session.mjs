import { displayFolder, messageFor } from './workspace-session.mjs';

const workflows = {
  clone: {
    list: 'list_clone_operations', resume: 'resume_repository_clone',
    starting: 'Cloning', done: 'Cloned', label: 'clone',
  },
  import: {
    list: 'list_import_operations', resume: 'resume_repository_import',
    starting: 'Importing', done: 'Imported', label: 'import',
  },
  add: {
    list: 'list_worktree_add_operations', resume: 'resume_worktree_add',
    starting: 'Adding', done: 'Added', label: 'worktree addition',
  },
  repair: {
    list: 'list_recovery_operations', resume: 'resume_recovery_repair',
    starting: 'Repairing', done: 'Recovered', label: 'repair',
  },
};

function addResultMessage(rows, detail = '') {
  const count = rows.filter(row => row.status === 'completed').length;
  return `${count} of ${rows.length} worktrees added.${detail ? ' ' + detail : ''}`;
}

export function createOperationSession(kind, invoke, onChange, reload, captureReloadContext = () => {}) {
  const workflow = workflows[kind];
  const state = {
    operations: [], operationsLoading: false, operationsError: '',
    requestId: null, pauseReady: false, pausing: false, feedback: '', failed: false,
    affectedWorkspaceId: null, started: 0,
  };
  let listRequest = 0;

  async function loadOperations() {
    const current = ++listRequest;
    state.operationsLoading = true;
    state.operationsError = '';
    onChange();
    try {
      const result = await invoke(workflow.list);
      if (current === listRequest) state.operations = result;
    } catch (error) {
      if (current === listRequest) state.operationsError = messageFor(error, 'Could not load pending operations.');
    } finally {
      if (current === listRequest) {
        state.operationsLoading = false;
        onChange();
      }
    }
  }

  async function run(command, args, record) {
    if (state.requestId) return;
    const reloadContext = captureReloadContext();
    const requestId = crypto.randomUUID();
    state.requestId = requestId;
    state.started = Date.now();
    state.affectedWorkspaceId = record.workspaceId ?? null;
    state.pausing = false;
    state.pauseReady = kind !== 'repair';
    state.failed = false;
    let subject = record.repositoryId || 'workspace location';
    const batch = kind === 'add' && command === 'confirm_worktree_add_batch';
    const continuingAdd = kind === 'add' && state.results?.some(row => row.id && row.id === args.id);
    if (kind === 'add' && !continuingAdd) state.results = null;
    if (batch) subject = `${record.entries.length} worktrees`;
    if (kind === 'import') {
      const count = record.rows.length;
      subject = `${count} ${count === 1 ? 'repository' : 'repositories'}`;
    }
    if (kind === 'import' && command !== workflow.resume) state.results = null;
    state.feedback = (command === workflow.resume ? 'Resuming' : workflow.starting) + ' ' + subject + '…';
    onChange();

    let timer;
    let completed = true;
    let imported = false;
    let added = false;
    async function poll() {
      try {
        const progress = await invoke('get_operation_progress', { requestId });
        if (state.requestId === requestId && !state.pausing && progress && (!state.pauseReady || state.feedback !== progress)) {
          state.pauseReady = true;
          state.feedback = progress;
          onChange();
        }
      } catch {
        // Confirmation or recovery returns the authoritative outcome.
      }
      if (state.requestId === requestId) timer = setTimeout(poll, 400);
    }

    try {
      const completion = invoke(command, { ...args, requestId });
      void poll();
      const result = await completion;
      if (batch) {
        const awaiting = result.entries.some(row => row.status === 'awaitingConsent');
        state.results = result.entries;
        added = result.entries.some(row => row.status === 'completed' || row.registered);
        completed = result.status === 'completed';
        state.failed = !completed && !awaiting;
        const detail = awaiting ? 'Review the Git LFS pointer files to continue.'
          : messageFor(result.error, result.entries.some(row => row.status === 'notStarted')
            ? 'Review the worktrees that did not start before adding them.' : '');
        state.feedback = addResultMessage(state.results, detail);
        return result;
      }
      if (continuingAdd) {
        const status = result?.status ?? 'completed';
        state.results = state.results.map(row => row.id === args.id ? {...row, status, error:undefined} : row);
        completed = status === 'completed';
        const detail = status === 'awaitingConsent' ? 'Review the Git LFS pointer files to continue.'
          : state.results.some(row => row.status === 'notStarted') ? 'Review the worktrees that did not start before adding them.' : '';
        state.feedback = addResultMessage(state.results, detail);
        return result;
      }
      if (kind === 'add' && (result?.status === 'awaitingConsent' || result?.status === 'declined')) {
        completed = false;
        state.feedback = result.status === 'declined' ? 'Worktree addition declined. Existing files were preserved.' : 'Review the Git LFS pointer files to continue.';
        return result;
      }
      if (command === 'clone_https_repository' && result.status === 'accountRequired') {
        completed = false;
        state.feedback = '';
        return result;
      }
      if (kind === 'import') {
        state.results = result.rows;
        const completed = result.rows.filter(row => row.status === 'completed').length;
        imported = completed > 0;
        state.failed = completed !== result.rows.length;
        state.feedback = completed + ' of ' + result.rows.length + ' repositories imported.';
      } else {
        state.feedback = workflow.done + ' ' + subject + '.';
      }
      return result;
    } catch (error) {
      const detail = messageFor(error, 'The ' + workflow.label + ' could not finish.');
      if (continuingAdd) {
        state.results = state.results.map(row => row.id === args.id ? {...row, status:'unverified', error} : row);
        state.feedback = addResultMessage(state.results, detail);
      } else {
        state.feedback = detail;
      }
      state.failed = true;
    } finally {
      clearTimeout(timer);
      state.requestId = null;
      state.pauseReady = false;
      state.pausing = false;
      const succeeded = added || imported || (completed && !state.failed);
      const reloadRecord = () => reload(record.workspaceId, record.repositoryId, succeeded, reloadContext);
      if (kind === 'repair') {
        // Release the review when the native repair has reported its outcome.
        void Promise.allSettled([reloadRecord(), loadOperations()]);
      } else if (kind === 'add') {
        const failedRows = continuingAdd && state.failed ? state.results : null;
        const checkPending = loadOperations().then(() => {
          if (!failedRows || failedRows !== state.results || state.operationsLoading || state.operationsError) return;
          if (!state.operations.some(row => row.id === args.id)) return;
          state.results = failedRows.map(row => row.id === args.id ? {...row, status:'pending'} : row);
          onChange();
        });
        void Promise.allSettled([checkPending, Promise.resolve().then(reloadRecord)]);
      } else {
        await Promise.all([loadOperations(), reloadRecord()]);
      }
    }
  }

  function resume(id) {
    if (state.requestId || state.operationsLoading || state.operationsError) return;
    const operation = state.operations.find(record => record.id === id && (record.canResume ?? (kind === 'import' && record.rows?.some(row => row.status !== 'completed'))));
    if (operation) return run(workflow.resume, kind === 'repair' ? { id, kind: operation.kind } : { id }, operation);
  }

  async function reviewAbandon(id) {
    if (kind !== 'clone' || state.abandon || state.requestId || state.operationsLoading || state.operationsError) return;
    if (!state.operations.some(record => record.id === id && record.canAbandon)) return;
    const pending = { review: null, confirming: false };
    state.abandon = pending;
    onChange();
    try {
      const review = await invoke('review_clone_abandon', { id });
      if (state.abandon !== pending) {
        await invoke('cancel_clone_abandon', { token: review.token });
        return;
      }
      pending.review = review;
    } catch (error) {
      if (state.abandon !== pending) return;
      state.abandon = null;
      state.started = Date.now();
      state.failed = true;
      state.feedback = messageFor(error, 'Could not review this clone.');
      await loadOperations();
    }
    onChange();
  }

  async function cancelAbandon() {
    if (!state.abandon || state.abandon.confirming) return;
    const review = state.abandon.review;
    state.abandon = null;
    onChange();
    if (review) {
      try {
        await invoke('cancel_clone_abandon', { token: review.token });
      } catch (error) {
        state.started = Date.now();
        state.failed = true;
        state.feedback = messageFor(error, 'Could not discard the clone review.');
        onChange();
      }
    }
  }

  async function confirmAbandon() {
    const pending = state.abandon;
    if (!pending?.review || pending.confirming) return;
    pending.confirming = true;
    state.started = Date.now();
    onChange();
    try {
      const paths = await invoke('confirm_clone_abandon', { token: pending.review.token });
      state.failed = false;
      state.feedback = 'Abandoned clone of ' + pending.review.repositoryId + '. ' +
        (paths.length ? 'Preserved on disk: ' + paths.map(displayFolder).join(', ') + '.' : 'No staging or destination folder was present.') +
        (pending.review.registered ? ' The repository remains in the catalog.' : '');
    } catch (error) {
      state.failed = true;
      state.feedback = messageFor(error, 'Could not abandon this clone.');
    } finally {
      state.abandon = null;
      await Promise.all([loadOperations(), reload(undefined, undefined, !state.failed)]);
    }
  }

  async function pause() {
    const requestId = state.requestId;
    if (!requestId || state.pausing || !state.pauseReady) return;
    state.pausing = true;
    onChange();
    try {
      const accepted = await invoke('pause_operation', { requestId });
      if (state.requestId !== requestId) return;
      if (accepted === false) state.pausing = false;
      else state.feedback = 'Pausing the ' + workflow.label + '…';
      onChange();
    } catch (error) {
      if (state.requestId !== requestId) return;
      state.pausing = false;
      state.feedback = messageFor(error, 'Could not pause the ' + workflow.label + '.');
      onChange();
    }
  }

  function dismissFeedback() {
    if (state.requestId) return;
    state.feedback = '';
    if (kind === 'import' || kind === 'add') state.results = null;
    onChange();
  }

  return { state, run, resume, pause, loadOperations, dismissFeedback, reviewAbandon, cancelAbandon, confirmAbandon };
}
