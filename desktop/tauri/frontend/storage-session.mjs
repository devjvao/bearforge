import { messageFor } from './workspace-session.mjs';

export function createStorageSession(invoke, onChange = () => {}) {
  const state = { status: null, review: null, phase: 'idle', loading: false, readFailed: false, readErrorCode: '', error: '' };
  let request = 0;

  function load() {
    if (state.phase !== 'idle' || state.review) return;
    return readStatus('');
  }

  async function readStatus(saveError) {
    const current = ++request;
    state.loading = true;
    state.error = saveError;
    state.readErrorCode = '';
    onChange();
    try {
      const status = await invoke('get_bare_storage');
      if (current === request) {
        state.status = status;
        state.readFailed = false;
      }
    } catch (error) {
      if (current === request) {
        state.readFailed = true;
        state.readErrorCode = error?.code ?? '';
        const readError = messageFor(error, 'Could not check the saved storage location.');
        state.error = saveError ? `${saveError} ${readError}` : readError;
      }
    } finally {
      if (current === request) {
        state.loading = false;
        onChange();
      }
    }
  }

  async function choose() {
    if (state.phase !== 'idle' || state.loading || state.review || state.readFailed || !state.status) return;
    state.phase = 'choosing';
    state.error = '';
    onChange();
    try {
      state.review = await invoke('choose_bare_storage');
    } catch (error) {
      state.error = messageFor(error, 'Could not select a storage folder.');
    } finally {
      state.phase = 'idle';
      onChange();
    }
  }

  async function finish(save) {
    if (!state.review || state.phase !== 'idle') return;
    const { token } = state.review;
    state.phase = save ? 'saving' : 'canceling';
    onChange();
    try {
      if (save) state.status = await invoke('confirm_bare_storage', { token });
      else await invoke('cancel_bare_storage', { token });
    } catch (error) {
      state.error = messageFor(error, save ? 'Could not save this storage location.' : 'Could not cancel the storage review.');
      if (save) await readStatus(state.error);
    } finally {
      state.phase = 'idle';
      state.review = null;
      onChange();
    }
  }

  return { state, load, choose, confirm: () => finish(true), cancel: () => finish(false) };
}
