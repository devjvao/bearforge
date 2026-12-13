import assert from 'node:assert/strict';
import test from 'node:test';
import { setImmediate as afterTurn } from 'node:timers/promises';
import { createDriftRecoverySession } from '../frontend/drift-recovery-session.mjs';
import { bindDriftRecoveryView } from '../frontend/drift-recovery-view.mjs';
import { createOperationSession } from '../frontend/operation-session.mjs';

class Element {
  constructor() {
    this.children = [];
    this.listeners = {};
    this.open = false;
    this.hidden = true;
  }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; }
  addEventListener(name, callback) { this.listeners[name] = callback; }
  showModal() { this.open = true; }
  close() { this.open = false; }
}

test('a paused repair is dismissible while its follow-up reads are pending', async () => {
  const completion = Promise.withResolvers();
  const pendingList = Promise.withResolvers();
  const reload = Promise.withResolvers();
  const pauses = [];
  const review = { workspaceId: 'saved', repositoryId: 'api', token: 'review', canConfirm: true };
  const paused = 'Checkout recovery was paused.';
  const invoke = async (command, args) => {
    switch (command) {
      case 'begin_recovery_review': return 'review-request';
      case 'review_missing_checkout': return review;
      case 'confirm_recovery_repair': return completion.promise;
      case 'pause_operation': pauses.push(args.requestId); return pauses.length > 1;
      case 'get_operation_progress': return 'Reading checkout metadata…';
      case 'list_recovery_operations': return pendingList.promise;
      case 'cancel_recovery_review': return;
      default: throw new Error('Unexpected command ' + command);
    }
  };
  const oldDocument = globalThis.document;
  globalThis.document = { createElement: () => new Element() };
  let confirmation;
  try {
    const names = ['dialog', 'title', 'loading', 'error', 'resume-hint', 'review-status', 'facts', 'close', 'confirm', 'pause'];
    const elements = Object.fromEntries(names.map(name => ['drift-recovery-' + name, new Element()]));
    const by = name => elements['drift-recovery-' + name];
    const operations = createOperationSession('repair', invoke, () => render(), () => reload.promise);
    const session = createDriftRecoverySession(invoke, () => render(), async review => {
      const result = await operations.run('confirm_recovery_repair', { token: review.token }, review);
      if (result === undefined) throw new Error(operations.state.feedback);
    });
    const render = bindDriftRecoveryView(elements, session, {
      progress: () => operations.state.feedback,
      pause: operations.pause,
      pausing: () => operations.state.pausing,
      canPause: () => operations.state.pauseReady,
      active: () => operations.state.requestId !== null,
      pending: target => !operations.state.operationsLoading && operations.state.operations.some(record =>
        record.canResume && record.kind === target.kind && record.workspaceId === target.workspaceId &&
        record.repositoryId === target.repositoryId),
    });
    await session.recreate('saved', 'api');
    confirmation = session.confirm();
    assert.equal(by('close').disabled, true);
    assert.equal(by('pause').hidden, false);
    assert.equal(by('pause').disabled, true);
    by('pause').listeners.click();
    assert.deepEqual(pauses, []);
    await afterTurn();
    assert.equal(by('pause').disabled, false);
    by('pause').listeners.click();
    assert.deepEqual(pauses, [operations.state.requestId]);
    await afterTurn();
    assert.equal(by('pause').disabled, false);
    assert.doesNotMatch(operations.state.feedback, /^Pausing/);
    by('pause').listeners.click();
    await afterTurn();
    assert.deepEqual(pauses, [operations.state.requestId, operations.state.requestId]);
    assert.match(operations.state.feedback, /^Pausing/);
    assert.equal(by('pause').disabled, true);

    completion.reject(new Error(paused));
    const settled = await Promise.race([confirmation.then(() => true), afterTurn(false)]);
    assert.equal(settled, true, 'the repair outcome must precede follow-up reads');
    assert.equal(operations.state.operationsLoading, true);
    assert.equal(by('dialog').open, true);
    assert.equal(by('pause').hidden, true);
    assert.equal(by('close').disabled, false);
    assert.equal(by('error').textContent, paused);
    assert.equal(by('resume-hint').hidden, true);

    pendingList.resolve([{ id: 'journal', kind: 'recreate', workspaceId: 'saved', repositoryId: 'api', canResume: true }]);
    await afterTurn();
    assert.equal(by('resume-hint').hidden, false);
    by('close').listeners.click();
    assert.equal(by('dialog').open, false);
  } finally {
    completion.resolve(null);
    pendingList.resolve([]);
    reload.resolve();
    await confirmation;
    if (oldDocument === undefined) delete globalThis.document;
    else globalThis.document = oldDocument;
  }
});
