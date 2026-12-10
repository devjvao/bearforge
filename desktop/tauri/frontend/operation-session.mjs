import { messageFor } from './workspace-session.mjs';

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
};

export function createOperationSession(kind, invoke, onChange, reload) {
  const workflow = workflows[kind];
  const state = {
    operations: [], operationsLoading: false, operationsError: '',
    requestId: null, pausing: false, feedback: '', failed: false,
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
    const requestId = crypto.randomUUID();
    state.requestId = requestId;
    state.started = Date.now();
    state.affectedWorkspaceId = record.workspaceId ?? null;
    state.pausing = false;
    state.failed = false;
    const subject = kind === 'import' ? String(record.rows.length) + (record.rows.length === 1 ? ' repository' : ' repositories') : record.repositoryId;
    if (kind === 'import' && command !== workflow.resume) state.results = null;
    state.feedback = (command === workflow.resume ? 'Resuming' : workflow.starting) + ' ' + subject + '…';
    onChange();

    let timer;
    async function poll() {
      try {
        const progress = await invoke('get_operation_progress', { requestId });
        if (state.requestId === requestId && !state.pausing && progress && state.feedback !== progress) {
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
      if (command === 'clone_https_repository' && result.status === 'accountRequired') {
        state.feedback = '';
        return result;
      }
      if (kind === 'import') {
        state.results = result.rows;
        const completed = result.rows.filter(row => row.status === 'completed').length;
        state.failed = completed !== result.rows.length;
        state.feedback = completed + ' of ' + result.rows.length + ' repositories imported.';
      } else {
        state.feedback = workflow.done + ' ' + subject + '.';
      }
      return result;
    } catch (error) {
      state.feedback = messageFor(error, 'The ' + workflow.label + ' could not finish.');
      state.failed = true;
    } finally {
      clearTimeout(timer);
      state.requestId = null;
      state.pausing = false;
      await Promise.all([loadOperations(), reload(record.workspaceId, record.repositoryId, !state.failed)]);
    }
  }

  function resume(id) {
    if (state.requestId || state.operationsLoading || state.operationsError) return;
    const operation = state.operations.find(record => record.id === id && (record.canResume ?? (kind === 'import' && record.rows?.some(row => row.status !== 'completed'))));
    if (operation) return run(workflow.resume, { id }, operation);
  }

  async function pause() {
    const requestId = state.requestId;
    if (!requestId || state.pausing) return;
    state.pausing = true;
    state.feedback = 'Pausing the ' + workflow.label + '…';
    onChange();
    try {
      await invoke('pause_operation', { requestId });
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
    if (kind === 'import') state.results = null;
    onChange();
  }

  return { state, run, resume, pause, loadOperations, dismissFeedback };
}
