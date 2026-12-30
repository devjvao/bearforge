import { displayFolder, displayPathMessage, messageFor, pathIssueSummary } from './workspace-session.mjs';

const reviewCommands = new Map([
  ['backup', 'choose_recovery_backup'],
  ['locate', 'choose_workspace_relocation'],
  ['recreate', 'review_missing_checkout'],
  ['release', 'review_checkout_release'],
  ['remove', 'review_workspace_removal'],
]);

const reviewRequests = {
  backup: { begin: 'begin_recovery_backup_review', cancel: 'cancel_recovery_backup_review' },
  repair: { begin: 'begin_recovery_review', cancel: 'cancel_recovery_review_request' },
};

function removalError(error, folder) {
  if (error?.issue) return displayPathMessage(pathIssueSummary(error.issue));
  return displayFolder(folder) + ' — ' + displayPathMessage(messageFor(error, 'Could not remove the workspace. Start the review again.'));
}

export function createDriftRecoverySession(invoke, onChange = () => {}, applyRepair, canApply = () => true) {
  const state = { target: null, loading: false, applying: false, review: null, error: '', errorCode: '' };
  let request = 0;
  let activeRequest = null;
  let reservation = Promise.resolve();

  async function revoke(token) {
    if (!token) return;
    try { await invoke('cancel_recovery_review', { token }); }
    catch { /* A superseding picker or confirmation may have consumed the token. */ }
  }

  async function cancelRequest(command, requestId) {
    try { await invoke(command, { requestId }); }
    catch { /* The review may already have finished. */ }
  }

  function close() {
    if (!state.target || state.applying) return;
    void revoke(state.review?.token);
    if (activeRequest) {
      void cancelRequest(activeRequest.command, activeRequest.id);
      activeRequest = null;
    }
    ++request;
    Object.assign(state, { target: null, loading: false, review: null, error: '', errorCode: '' });
    onChange();
  }

  async function open(kind, args) {
    if (state.target) return;
    const current = ++request;
    Object.assign(state, { target: { kind, ...args }, loading: true, review: null, error: '', errorCode: '', checkedMissing: false });
    onChange();

    const command = reviewCommands.get(kind);
    try {
      const { begin, cancel } = reviewRequests[kind === 'backup' ? 'backup' : 'repair'];
      // Reserve in order so a delayed allocation cannot replace a newer review.
      const start = reservation.then(() => current === request ? invoke(begin) : null);
      reservation = start.catch(() => {});
      const requestId = await start;
      if (current !== request) {
        if (requestId !== null) void cancelRequest(cancel, requestId);
        return;
      }
      activeRequest = { command: cancel, id: requestId };
      const review = await invoke(command, { ...args, requestId });
      if (current !== request) {
        await revoke(review?.token);
        return;
      }
      activeRequest = null;
      if ((kind === 'backup' || kind === 'locate') && review === null) {
        close();
        return;
      }
      const matches = kind === 'backup'
        ? review?.scope === args.scope && (!args.repositoryId ||
          (review.repositoryId ?? review.repositories?.[0]?.repositoryId) === args.repositoryId)
        : review?.workspaceId === args.workspaceId &&
          (!['recreate', 'release'].includes(kind) || review.repositoryId === args.repositoryId) &&
          (kind !== 'remove' || (review.folder === args.expectedFolder && review.deleteFolder === args.deleteFolder));
      if (!matches) {
        await revoke(review?.token);
        throw new Error('Could not match the selected recovery target. Start the review again.');
      }
      state.review = review;
    } catch (error) {
      if (current !== request) return;
      state.errorCode = error?.code ?? '';
      state.error = kind === 'remove'
        ? removalError(error, args.expectedFolder)
        : messageFor(error, 'Could not review recovery. Start the review again.');
    } finally {
      if (current === request) {
        activeRequest = null;
        state.loading = false;
        onChange();
      }
    }
  }

  function changeRemovalMode() {
    const { target, review, applying, error } = state;
    if (target?.kind !== 'remove' || !review || applying || error) return;
    // Replace the token and all evidence without closing the dialog. A review
    // for keeping the folder must never enable the deletion confirmation.
    void revoke(review.token);
    state.target = null;
    return open('remove', {
      workspaceId: target.workspaceId, expectedFolder: target.expectedFolder, deleteFolder: !target.deleteFolder,
    });
  }

  function reviewRelease() {
    const { target, review, applying, error } = state;
    if (target?.kind !== 'recreate' || !review?.canReviewRelease || applying || error) return;
    void revoke(review.token);
    state.target = null;
    return open('release', {workspaceId:target.workspaceId, repositoryId:target.repositoryId});
  }

  function acknowledgeMissing(value) {
    if (state.target?.kind !== 'release' || !state.review || state.applying) return;
    state.checkedMissing = value === true;
    onChange();
  }

  async function confirm() {
    const { review, target, applying } = state;
    if (!target || target.kind === 'backup' || applying || review?.canConfirm !== true || !review.token || !applyRepair || !canApply()) return;
    if (target.kind === 'release' && !state.checkedMissing) return;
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
      state.errorCode = error?.code ?? '';
      state.error = target.kind === 'remove'
        ? removalError(error, target.expectedFolder)
        : messageFor(error, 'Could not finish recovery. Open Operations and recovery to check for a pending repair.');
      state.applying = false;
      onChange();
    }
  }

  return {
    state,
    locate: workspaceId => open('locate', { workspaceId }),
    recreate: (workspaceId, repositoryId) => open('recreate', { workspaceId, repositoryId }),
    remove: workspace => open('remove', { workspaceId: workspace.id, expectedFolder: workspace.folder, deleteFolder: false }),
    changeRemovalMode,
    reviewRelease,
    acknowledgeMissing,
    backup: (scope, repositoryId) => open('backup', { scope, ...(repositoryId ? { repositoryId } : {}) }),
    canApply,
    confirm,
    close,
  };
}
