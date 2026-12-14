import { messageFor } from './workspace-session.mjs';

export function createWorkspaceRootSession(invoke, onChange) {
  return createFolderSettingSession(invoke, onChange, 'workspace_root', {
    location: 'workspace root', folder: 'workspace root folder', review: 'workspace root review',
  });
}

export function createStorageSession(invoke, onChange) {
  return createFolderSettingSession(invoke, onChange, 'bare_storage', {
    location: 'storage location', folder: 'storage folder', review: 'storage review',
  });
}

function createFolderSettingSession(invoke, onChange = () => {}, resource, labels) {
  const state = {
    status: null, review: null, phase: 'idle', loading: false,
    readFailed: false, readErrorCode: '', error: '', errorIssue: null,
  };
  let request = 0;

  function load() {
    if (state.phase !== 'idle' || state.review) return;
    state.errorIssue = null;
    return readStatus('');
  }

  async function readStatus(saveError) {
    const current = ++request;
    state.loading = true;
    state.error = saveError;
    state.readErrorCode = '';
    onChange();
    try {
      const status = await invoke(`get_${resource}`);
      if (current === request) {
        state.status = status;
        state.readFailed = false;
      }
    } catch (error) {
      if (current === request) {
        state.readFailed = true;
        state.readErrorCode = error?.code ?? '';
        const readError = messageFor(error, `Could not check the saved ${labels.location}.`);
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
    state.errorIssue = null;
    onChange();
    try {
      state.review = await invoke(`choose_${resource}`) ?? null;
    } catch (error) {
      state.error = messageFor(error, `Could not select a ${labels.folder}.`);
      state.errorIssue = error?.issue ?? null;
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
      if (save) state.status = await invoke(`confirm_${resource}`, { token });
      else await invoke(`cancel_${resource}`, { token });
    } catch (error) {
      state.error = messageFor(error, save ? `Could not save this ${labels.location}.` : `Could not cancel the ${labels.review}.`);
      state.errorIssue = error?.issue ?? null;
      if (save) await readStatus(state.error);
    } finally {
      state.phase = 'idle';
      state.review = null;
      onChange();
    }
  }

  return { state, load, choose, confirm: () => finish(true), cancel: () => finish(false) };
}
