import { messageFor } from './workspace-session.mjs';

export const providerNames = {github:'GitHub', 'bitbucket-cloud':'Bitbucket Cloud', 'bitbucket-server':'Bitbucket Server / Data Center'};

export function connectionInput(provider, fields) {
  return {
    provider, name:fields.name.trim(),
    installation:provider === 'bitbucket-cloud' ? 'https://bitbucket.org' : fields.installation.trim(),
    username:provider === 'github' ? '' : fields.username.trim(),
    workspace:provider === 'bitbucket-cloud' ? fields.workspace.trim() : '',
    token:fields.token,
  };
}

export function createConnectionsSession(invoke, changed = () => {}) {
  const state = {rows:[], loading:false, pending:'', error:'', listError:'', feedback:''};
  let revision = 0;

  async function load() {
    const current = ++revision;
    state.loading = true;
    state.listError = '';
    changed();
    try {
      const rows = await invoke('list_connections');
      if (current === revision) state.rows = rows;
    } catch (err) {
      if (current === revision) state.listError = messageFor(err, 'Could not read saved connections.');
    } finally {
      if (current === revision) {
        state.loading = false;
        changed();
      }
    }
  }

  async function change(command, args, success, secret = '') {
    if (state.pending) return false;
    ++revision;
    state.loading = false;
    state.pending = command;
    state.feedback = state.error = '';
    changed();
    try {
      const record = await invoke(command, args);
      ++revision;
      state.loading = false;
      state.rows = state.rows.filter(row => row.id !== (record?.id ?? args.connectionId));
      if (record) state.rows = [...state.rows, record].sort((a,b) => a.name.localeCompare(b.name));
      state.feedback = success;
      if (state.listError) await load();
      return record ?? true;
    } catch (err) {
      const message = messageFor(err, 'The connection action could not finish.');
      state.error = secret && message.includes(secret) ? 'The provider could not verify these credentials.' : message;
      return false;
    } finally {
      state.pending = '';
      changed();
    }
  }

  function clearMessage() {
    state.error = state.feedback = '';
    changed();
  }
  return {
    state, load, clearMessage,
    save: input => change('save_connection', {input}, 'Connection verified and saved.', input.token),
    verify: connectionId => change('verify_connection', {connectionId}, 'Provider API access verified.'),
    remove: connectionId => change('remove_connection', {connectionId}, 'Connection removed.'),
    grant: (connectionId, repositoryUrl) => change('authorize_repository_git', {connectionId,repositoryUrl}, 'Git access verified and saved.'),
    revoke: (connectionId, repositoryUrl) => change('revoke_repository_git', {connectionId,repositoryUrl}, 'Git access revoked.'),
  };
}
