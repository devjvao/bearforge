import { messageFor } from './workspace-session.mjs';

export function createAdvisorySession(invoke, onChange = () => {}) {
  const state = { checking: false, canceled: false, result: null, error: '' };
  let scope = null;
  let target;
  let active = null;
  let tokenStart = Promise.resolve();

  function cancelToken(requestId) {
    void invoke('cancel_advisory_scan', { requestId }).catch(() => {});
  }

  function invalidate() {
    if (active?.id != null) cancelToken(active.id);
    active = null;
    state.checking = false;
    state.canceled = false;
    state.result = null;
    state.error = '';
  }

  function setTarget(nextScope, nextTarget) {
    if (scope === nextScope && target === nextTarget) return;
    invalidate();
    scope = nextScope;
    target = nextTarget;
  }

  function cancel() {
    if (!active) return;
    invalidate();
    state.canceled = true;
    onChange();
  }

  async function check() {
    if (!scope || !target || active) return;
    const request = { id: null };
    const args = scope === 'workspace' ? { scope, workspaceId: target } : { scope };
    active = request;
    state.checking = true;
    state.canceled = false;
    state.result = null;
    state.error = '';
    onChange();
    try {
      // An older, delayed token allocation must not cancel the next view's scan.
      const start = tokenStart.then(() => active === request ? invoke('begin_advisory_scan') : null);
      tokenStart = start.catch(() => {});
      request.id = await start;
      if (active !== request) {
        if (request.id !== null) cancelToken(request.id);
        return;
      }
      const result = await invoke('scan_path_advisories', { ...args, requestId: request.id });
      if (active === request) state.result = result;
    } catch (error) {
      if (active === request) state.error = messageFor(error, 'Could not check the local folders.');
    } finally {
      if (active === request) {
        active = null;
        state.checking = false;
        onChange();
      }
    }
  }

  return { state, setTarget, check, cancel };
}
