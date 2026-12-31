import { displayFolder, displayPathMessage, messageFor, pathIssueSummary } from './workspace-session.mjs';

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

function addResultMessage(rows, error) {
  const count = rows.filter(row => row.status === 'completed').length;
  const detail = messageFor(error ?? rows.find(row => row.error)?.error, '');
  const notStarted = rows.some(row => row.status === 'notStarted');
  let action = '';
  if (rows.some(row => row.status === 'awaitingConsent')) {
    action = 'Review the Git LFS pointer files for the current checkout.';
  } else if (rows.some(row => row.status === 'pending')) {
    action = notStarted
      ? 'Resume the pending worktree before reviewing the worktrees that did not start.'
      : 'Resume the pending worktree in Operations and recovery.';
  } else if (notStarted) {
    action = 'Review the worktrees that did not start before adding them.';
  }
  return [`${count} of ${rows.length} worktrees added.`, detail, action].filter(Boolean).join(' ');
}

function sameAddCheckout(entry, record) {
  return entry.workspaceId === record.workspaceId && entry.repositoryId === record.repositoryId &&
    entry.branch === record.branch && entry.destination === record.destination;
}

export function createOperationSession(kind, invoke, onChange, reload, captureReloadContext = () => {}) {
  const workflow = workflows[kind];
  const archive = kind === 'add' || kind === 'import';
  const reviewCommand = archive ? 'review_operation_archive' : 'review_clone_abandon';
  const cancelCommand = archive ? 'cancel_operation_archive' : 'cancel_clone_abandon';
  const confirmCommand = archive ? 'confirm_operation_archive' : 'confirm_clone_abandon';
  const state = {
    operations: [], operationsLoading: false, operationsError: '',
    requestId: null, pauseReady: false, pausing: false, feedback: '', failed: false,
    affectedWorkspaceId: null, removing: false, started: 0,
  };
  let listRequest = 0;
  let batchAddError;

  async function loadOperations() {
    const current = ++listRequest;
    state.operationsLoading = true;
    state.operationsError = '';
    onChange();
    try {
      const result = await invoke(workflow.list);
      if (current === listRequest) {
        state.operations = result;
        if (kind === 'add' && !state.requestId && state.results) reconcileAddOperations(result);
      }
    } catch (error) {
      if (current === listRequest) state.operationsError = messageFor(error, 'Could not load pending operations.');
    } finally {
      if (current === listRequest) {
        state.operationsLoading = false;
        onChange();
      }
    }
  }

  function reconcileAddOperations(records) {
    const resumable = new Map(records.filter(record => record.canResume === true).map(record => [record.id, record]));
    const entries = state.results.map(entry => {
      // A native refusal means the checkpoint was not verified for this batch.
      if (entry.canResume === false || !entry.id || !['unverified', 'pending'].includes(entry.status)) return entry;
      const operation = resumable.get(entry.id);
      const matches = operation && sameAddCheckout(entry, operation);
      const status = matches ? 'pending' : 'unverified';
      const registered = matches ? operation.registered : undefined;
      if (status === entry.status && registered === entry.registered) return entry;
      return {...entry, status, registered};
    });
    if (entries.some((entry, index) => entry !== state.results[index])) {
      state.results = entries;
      state.feedback = addResultMessage(entries, batchAddError);
    }
  }

  async function run(command, args, record) {
    if (state.requestId) return;
    const reloadContext = captureReloadContext();
    const requestId = crypto.randomUUID();
    state.requestId = requestId;
    state.started = Date.now();
    state.affectedWorkspaceId = record.workspaceId ?? null;
    state.removing = kind === 'repair' && record.kind === 'remove';
    state.repairError = null;
    state.pausing = false;
    state.pauseReady = kind !== 'repair';
    state.failed = false;
    let subject = record.repositoryId || 'workspace location';
    const batch = kind === 'add' && command === 'confirm_worktree_add_batch';
    const continuingAdd = kind === 'add' && state.results?.some(row =>
      row.canResume !== false && row.id && row.id === args.id && sameAddCheckout(row, record));
    if (kind === 'add') {
      batchAddError = undefined;
      if (!continuingAdd) state.results = null;
    }
    if (batch) subject = `${record.entries.length} worktrees`;
    if (kind === 'import') {
      const count = record.rows.length;
      subject = `${count} ${count === 1 ? 'repository' : 'repositories'}`;
    }
    if (kind === 'import' && command !== workflow.resume) state.results = null;
    if (state.removing) {
      state.feedback = command === workflow.resume ? 'Resuming workspace deletion…' : 'Removing workspace…';
    } else {
      state.feedback = (command === workflow.resume ? 'Resuming' : workflow.starting) + ' ' + subject + '…';
    }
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
          state.feedback = state.removing ? displayPathMessage(progress) : progress;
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
        batchAddError = result.error;
        state.feedback = addResultMessage(state.results, batchAddError);
        return result;
      }
      if (continuingAdd) {
        const status = result?.status ?? 'completed';
        state.results = state.results.map(row => row.id === args.id ? {...row, status, error:undefined} : row);
        completed = status === 'completed';
        state.feedback = addResultMessage(state.results);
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
      } else if (kind === 'repair' && record.kind === 'release') {
        state.feedback = 'Released ' + record.repositoryId + '. Files and Git metadata were kept. The branch is available for Add worktree.';
      } else if (state.removing) {
        const folder = displayFolder(record.folder ?? record.destination ?? '');
        state.feedback = record.deleteFolder === false
          ? 'Workspace removed. Files and Git worktree registrations kept at ' + folder + '.'
          : 'Workspace removed and folder deleted' + (folder ? ' at ' + folder : '') + '.';
      } else {
        state.feedback = workflow.done + ' ' + subject + '.';
      }
      return result;
    } catch (error) {
      if (kind === 'repair') state.repairError = error;
      const detail = messageFor(error, state.removing ? 'Workspace removal could not finish.' : 'The ' + workflow.label + ' could not finish.');
      if (continuingAdd) {
        const issue = typeof error?.message === 'string' ? error : {message:detail};
        state.results = state.results.map(row => row.id === args.id ? {...row, status:'unverified', registered:undefined, error:issue} : row);
        state.feedback = addResultMessage(state.results);
      } else if (state.removing) {
        state.feedback = displayPathMessage(error?.issue ? pathIssueSummary(error.issue) : detail);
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
      const reloadRecord = () => reload(record.workspaceId, record.repositoryId, succeeded, reloadContext, record.kind);
      if (kind === 'repair') {
        // Release the review when the native repair has reported its outcome.
        void Promise.allSettled([reloadRecord(), loadOperations()]);
      } else if (kind === 'add') {
        void Promise.allSettled([loadOperations(), Promise.resolve().then(reloadRecord)]);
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
    if (kind === 'repair' || state.abandon || state.requestId || state.operationsLoading || state.operationsError) return;
    const operation = state.operations.find(record => record.id === id && (archive ? record.canArchive : record.canAbandon));
    if (!operation) return;
    const pending = { review: null, confirming: false, workspaceId: operation.workspaceId };
    state.abandon = pending;
    onChange();
    try {
      const review = await invoke(reviewCommand, archive ? { kind, id } : { id });
      if (state.abandon !== pending) {
        await invoke(cancelCommand, { token: review.token });
        return;
      }
      pending.review = review;
    } catch (error) {
      if (state.abandon !== pending) return;
      state.abandon = null;
      state.started = Date.now();
      state.failed = true;
      state.feedback = messageFor(error, 'Could not review this ' + workflow.label + '.');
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
        await invoke(cancelCommand, { token: review.token });
      } catch (error) {
        state.started = Date.now();
        state.failed = true;
        state.feedback = messageFor(error, 'Could not discard the operation review.');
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
      const result = await invoke(confirmCommand, { token: pending.review.token });
      state.failed = false;
      if (archive) {
        state.results = null;
        state.feedback = 'Stopped the ' + workflow.label + '. Files and registrations were kept. Saved record at ' + displayFolder(result);
      } else {
        state.feedback = 'Abandoned clone of ' + pending.review.repositoryId + '. ' +
          (result.length ? 'Preserved on disk: ' + result.map(displayFolder).join(', ') + '.' : 'No staging or destination folder was present.') +
          (pending.review.registered ? ' The repository remains in the catalog.' : '');
      }
    } catch (error) {
      state.failed = true;
      state.feedback = messageFor(error, archive ? 'Could not archive this operation.' : 'Could not abandon this clone.');
      await invoke(cancelCommand, { token: pending.review.token }).catch(() => {});
    } finally {
      state.abandon = null;
      await Promise.all([loadOperations(), reload(pending.workspaceId, undefined, !state.failed)]);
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
      else state.feedback = state.removing ? 'Pausing workspace removal…' : 'Pausing the ' + workflow.label + '…';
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
