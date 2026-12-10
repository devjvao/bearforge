import { messageFor } from './workspace-session.mjs';

export function createPullRequestSession(invoke, changed) {
  const state = {workspaceId:null, connectionId:null, result:null, loading:false, error:''};
  let generation = 0;
  let activeRequest;

  function cancel() {
    ++generation;
    if (activeRequest) {
      void invoke('cancel_pull_request_inspection', {requestId:activeRequest}).catch(() => {});
      activeRequest = undefined;
    }
    state.loading = false;
  }

  function reset(workspaceId, connectionId = null) {
    if (workspaceId === state.workspaceId && connectionId === state.connectionId) return;
    cancel();
    Object.assign(state, {workspaceId, connectionId, loading:false, result:null, error:''});
  }
  async function inspect() {
    if (!state.workspaceId || state.loading) return;
    const request = ++generation;
    const {workspaceId,connectionId} = state;
    state.loading = true;
    state.error = '';
    changed();
    try {
      // Reserve the backend token before allowing any provider requests.
      const requestId = await invoke('begin_pull_request_inspection');
      if (request !== generation) {
        await invoke('cancel_pull_request_inspection', {requestId});
        return;
      }
      activeRequest = requestId;
      const result = await invoke('inspect_workspace_pull_requests', {workspaceId, connectionId, requestId});
      if (request !== generation) return;
      if (result.workspaceId !== workspaceId) throw new Error('The workspace changed. Inspect pull requests again.');
      state.result = result;
    } catch (error) {
      if (request === generation) state.error = messageFor(error, 'Could not inspect pull requests.');
    } finally {
      if (request === generation) { activeRequest = undefined; state.loading = false; changed(); }
    }
  }
  function open(repositoryId, number) {
    return invoke('open_pull_request', {workspaceId:state.workspaceId, repositoryId, number});
  }
  return {state,reset,cancel,inspect,open};
}
