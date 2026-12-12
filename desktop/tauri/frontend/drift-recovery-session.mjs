import { messageFor } from './workspace-session.mjs';

const reviewCommands = new Map([
  ['backup', 'choose_recovery_backup'],
  ['locate', 'choose_workspace_relocation'],
]);

export function createDriftRecoverySession(invoke, onChange = () => {}, applyRepair) {
  const state = { target: null, loading: false, applying: false, review: null, error: '' };
  let request = 0;
  let backupRequestId = null;
  let backupStart = Promise.resolve();

  async function revoke(token) {
    if (!token) return;
    try { await invoke('cancel_recovery_review', { token }); }
    catch { /* A superseding picker or confirmation may have consumed the token. */ }
  }

  async function cancelBackup(requestId) {
    try { await invoke('cancel_recovery_backup_review', { requestId }); }
    catch { /* The backup review may already have finished. */ }
  }

  function close() {
    if (!state.target || state.applying) return;
    void revoke(state.review?.token);
    if (backupRequestId !== null) {
      void cancelBackup(backupRequestId);
      backupRequestId = null;
    }
    ++request;
    Object.assign(state, { target: null, loading: false, review: null, error: '' });
    onChange();
  }

  async function open(kind, args) {
    if (state.target) return;
    const current = ++request;
    Object.assign(state, { target: { kind, ...args }, loading: true, review: null, error: '' });
    onChange();

    const command = reviewCommands.get(kind) ?? 'review_missing_checkout';
    try {
      let payload = args;
      if (kind === 'backup') {
        // Reserve tokens in order so a delayed allocation cannot replace a newer review.
        const start = backupStart.then(() => current === request ? invoke('begin_recovery_backup_review') : null);
        backupStart = start.catch(() => {});
        const requestId = await start;
        if (current !== request) {
          if (requestId !== null) void cancelBackup(requestId);
          return;
        }
        backupRequestId = requestId;
        payload = { ...args, requestId };
      }
      const review = await invoke(command, payload);
      if (current !== request) {
        await revoke(review?.token);
        return;
      }
      backupRequestId = null;
      if (kind !== 'recreate' && review === null) {
        close();
        return;
      }
      const matches = kind === 'backup'
        ? review?.scope === args.scope && (!args.repositoryId ||
          (review.repositoryId ?? review.repositories?.[0]?.repositoryId) === args.repositoryId)
        : review?.workspaceId === args.workspaceId && (kind !== 'recreate' || review.repositoryId === args.repositoryId);
      if (!matches) {
        await revoke(review?.token);
        throw new Error('Could not match the selected recovery target. Start the review again.');
      }
      state.review = review;
    } catch (error) {
      if (current !== request) return;
      state.error = messageFor(error, 'Could not review recovery. Start the review again.');
    } finally {
      if (current === request) {
        backupRequestId = null;
        state.loading = false;
        onChange();
      }
    }
  }

  async function confirm() {
    const { review, target, applying } = state;
    if (!target || target.kind === 'backup' || applying || !review?.canConfirm || !review.token || !applyRepair) return;
    state.applying = true;
    state.error = '';
    onChange();
    try {
      await applyRepair(review, target.kind);
      state.review = null;
      state.applying = false;
      close();
    } catch (error) {
      void revoke(review.token);
      state.review = { ...review, token: null };
      state.error = messageFor(error, 'Could not finish recovery. Open Operations and recovery to check for a pending repair.');
      state.applying = false;
      onChange();
    }
  }

  return {
    state,
    locate: workspaceId => open('locate', { workspaceId }),
    recreate: (workspaceId, repositoryId) => open('recreate', { workspaceId, repositoryId }),
    backup: (scope, repositoryId) => open('backup', { scope, ...(repositoryId ? { repositoryId } : {}) }),
    confirm,
    close,
  };
}
