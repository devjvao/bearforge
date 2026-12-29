import { createOperationSession } from './operation-session.mjs';
import { messageFor } from './workspace-session.mjs';

export function importMatches(rows, query) {
  const needle = query.trim().toLowerCase();
  return rows.filter(row => row.fullName.toLowerCase().includes(needle));
}

export function createImportSession(invoke, changed, reload) {
  const operation = createOperationSession('import', invoke, changed, reload);
  const empty = () => ({open:false, connectionId:'', query:'', discovery:null, selected:new Set(), repositoryIds:new Map(),
    review:null, pending:'', error:''});
  const state = Object.assign(operation.state, empty());
  let generation = 0;
  let activeDiscovery;
  function cancelDiscovery() {
    if (!activeDiscovery) return;
    void invoke('cancel_repository_discovery', {requestId:activeDiscovery}).catch(() => {});
    activeDiscovery = undefined;
  }

  function discard(review) {
    if (review) void invoke('cancel_import_review', {token:review.token}).catch(() => {});
  }
  function close() {
    ++generation;
    cancelDiscovery();
    discard(state.review);
    Object.assign(state, empty());
    changed();
  }
  function open(connectionId) {
    if (state.open || state.requestId) return;
    Object.assign(state, empty(), {open:true, connectionId});
    changed();
  }
  function selectConnection(connectionId) {
    if (!state.open || state.connectionId === connectionId) return;
    ++generation;
    cancelDiscovery();
    discard(state.review);
    Object.assign(state, empty(), {open:true, connectionId});
    changed();
  }
  async function discover() {
    if (!state.open || !state.connectionId || state.pending || state.review) return;
    const current = ++generation;
    Object.assign(state, {discovery:null, query:'', selected:new Set(), repositoryIds:new Map(), error:'', pending:'discover'});
    changed();
    try {
      const requestId = await invoke('begin_repository_discovery');
      if (current !== generation) {
        await invoke('cancel_repository_discovery', {requestId});
        return;
      }
      activeDiscovery = requestId;
      const discovery = await invoke('discover_repositories', {connectionId:state.connectionId, requestId});
      if (current === generation) state.discovery = discovery;
    } catch (error) {
      if (current === generation) state.error = messageFor(error, 'Could not discover repositories.');
    } finally {
      if (current === generation) { activeDiscovery = undefined; state.pending = ''; changed(); }
    }
  }
  function select(ids, checked) {
    if (!state.discovery || state.pending || state.review) return;
    const eligible = new Set(state.discovery.rows.filter(row => !row.disabledReason).map(row => row.id));
    for (const id of ids) {
      if (checked && eligible.has(id)) state.selected.add(id);
      else state.selected.delete(id);
    }
    changed();
  }

  function matches() {
    return importMatches(state.discovery?.rows ?? [], state.query);
  }

  function selectMatches(checked) {
    select(matches().map(row => row.id), checked);
  }
  function repositoryId(row) {
    return state.repositoryIds.get(row.id) ?? row.repositoryId;
  }
  function setRepositoryId(id, value) {
    if (state.pending || state.review || !state.discovery?.rows.some(row => row.id === id && !row.disabledReason)) return;
    state.repositoryIds.set(id, value);
    state.error = '';
    changed();
  }
  async function review() {
    if (state.pending || state.review || !state.discovery || !state.selected.size) return;
    const current = ++generation;
    state.pending = 'review'; state.error = '';
    changed();
    try {
      const selections = state.discovery.rows.filter(row => state.selected.has(row.id))
        .map(row => ({id:row.id, repositoryId:repositoryId(row)}));
      const result = await invoke('review_repository_import', {discoveryToken:state.discovery.token, selections});
      if (current === generation) state.review = result;
      else discard(result);
    } catch (error) {
      if (current === generation) state.error = messageFor(error, 'Could not review this import.');
    } finally {
      if (current === generation) { state.pending = ''; changed(); }
    }
  }
  function back() {
    discard(state.review);
    state.review = null;
    changed();
  }
  function confirm() {
    if (!state.review || state.requestId) return;
    const {token,rows} = state.review;
    state.review = null;
    close();
    return operation.run('confirm_repository_import', {token}, {rows});
  }
  return {...operation, open, close, selectConnection, discover, select, matches, selectMatches, repositoryId, setRepositoryId, review, back, confirm};
}
