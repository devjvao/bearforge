import assert from 'node:assert/strict';
import test from 'node:test';
import { createDriftRecoverySession } from '../frontend/drift-recovery-session.mjs';
import { backupGuidance, bindDriftRecoveryView, canLocateOriginal, canReviewMissingCheckout } from '../frontend/drift-recovery-view.mjs';
import { createStorageSession } from '../frontend/storage-session.mjs';
import { createWorkspaceSession } from '../frontend/workspace-session.mjs';

test('only relevant path issues expose a recovery review', () => {
  assert.equal(canLocateOriginal({ asset: 'workspace', kind: 'replaced' }), true);
  assert.equal(canLocateOriginal({ asset: 'storage', kind: 'missing' }), false);
  assert.equal(canReviewMissingCheckout({ issue: { asset: 'checkout', kind: 'stale_registration' } }), true);
  assert.equal(canReviewMissingCheckout({ issue: { asset: 'checkout', kind: 'branch_changed' } }), false);
  assert.equal(canReviewMissingCheckout({ issue: { asset: 'bare', kind: 'missing' } }), false);
  assert.match(backupGuidance({ asset: 'bare', kind: 'missing' }), /verified backup.*operation journals/i);
  assert.equal(backupGuidance({ asset: 'checkout', kind: 'missing' }), '');
});

test('Locate original requests a read-only folder review and closes on picker cancellation', async () => {
  const calls = [];
  const session = createDriftRecoverySession(async (command, args) => {
    calls.push([command, args]);
    return null;
  });
  await session.locate('saved');
  assert.deepEqual(calls, [['choose_workspace_relocation', { workspaceId: 'saved' }]]);
  assert.equal(session.state.target, null);
  assert.equal(session.state.error, '');
});

test('closing a review suppresses stale errors and later results from another workspace', async () => {
  const old = Promise.withResolvers();
  const current = Promise.withResolvers();
  const calls = [];
  const session = createDriftRecoverySession((command, args) => {
    calls.push([command, args]);
    return args.workspaceId === 'old' ? old.promise : current.promise;
  });
  const first = session.locate('old');
  session.close();
  const next = session.recreate('new', 'frontend');
  old.reject({ message: 'Late failure.' });
  await first;
  assert.equal(session.state.loading, true);
  assert.equal(session.state.error, '');
  const facts = { workspaceId: 'new', repositoryId: 'frontend', expectedBranch: 'release' };
  current.resolve(facts);
  await next;
  assert.equal(session.state.review, facts);
  assert.equal(session.state.loading, false);
  assert.deepEqual(calls, [
    ['choose_workspace_relocation', { workspaceId: 'old' }],
    ['review_missing_checkout', { workspaceId: 'new', repositoryId: 'frontend' }],
  ]);
});

test('a ready recovery review submits its token only once', async () => {
  const pending = Promise.withResolvers();
  const applied = [];
  const session = createDriftRecoverySession(async () => ({
    workspaceId: 'saved', repositoryId: 'api', token: 'native-review', canConfirm: true,
  }), () => {}, async (review, kind) => {
    applied.push([review.token, kind]);
    return pending.promise;
  });
  await session.recreate('saved', 'api');
  const first = session.confirm();
  await session.confirm();
  session.close();
  assert.equal(session.state.applying, true);
  assert.deepEqual(applied, [['native-review', 'recreate']]);
  pending.resolve(true);
  await first;
  assert.equal(session.state.target, null);
});

test('closing a review revokes its token even when the response arrives late', async () => {
  const pending = Promise.withResolvers();
  const cancelled = [];
  const session = createDriftRecoverySession((command, args) => {
    if (command === 'cancel_recovery_review') cancelled.push(args.token);
    else return pending.promise;
  });
  const opening = session.locate('saved');
  session.close();
  pending.resolve({ workspaceId: 'saved', canConfirm: true, token: 'late-token' });
  await opening;
  assert.deepEqual(cancelled, ['late-token']);
  assert.equal(session.state.target, null);
});

test('a backup review is scoped to the selected asset and stays read-only', async () => {
  const calls = [];
  const session = createDriftRecoverySession(async (command, args) => {
    calls.push([command, args]);
    return { scope: 'repository', repositoryId: 'api', token: 'unexpected', canConfirm: true };
  }, () => {}, () => assert.fail('backup review applied a repair'));
  await session.backup('repository', 'api');
  assert.equal(session.state.review.scope, 'repository');
  await session.confirm();
  assert.deepEqual(calls, [['choose_recovery_backup', { scope: 'repository', repositoryId: 'api' }]]);
});

test('a structured missing registry error is displayed on Workspaces and Storage', async () => {
  const message = 'The saved registry is missing. Preserve pending operation journals and check a verified backup.';
  const invoke = async () => { throw { code: 'registry_missing', message }; };
  const workspaces = createWorkspaceSession(invoke);
  const storage = createStorageSession(invoke);
  await Promise.all([workspaces.loadWorkspaces(), storage.load()]);
  assert.equal(workspaces.state.listError, message);
  assert.equal(storage.state.error, message);
  assert.equal(storage.state.readFailed, true);
});

class Element {
  constructor(tag = '') {
    this.tagName = tag.toUpperCase();
    this.children = [];
    this.listeners = {};
    this.textContent = '';
    this.open = false;
    this.hidden = false;
  }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; }
  addEventListener(name, action) { this.listeners[name] = action; }
  showModal() { this.open = true; }
  close() { this.open = false; }
  get text() { return [this.textContent, ...this.children.map(child => child.text ?? child)].join(' '); }
}

test('both review dialogs show preservation facts and blockers without confirmation', () => {
  const oldDocument = globalThis.document;
  globalThis.document = { createElement: tag => new Element(tag) };
  try {
    const names = ['dialog', 'title', 'loading', 'error', 'facts', 'close', 'confirm', 'pause'];
    const elements = Object.fromEntries(names.map(name => [`drift-recovery-${name}`, new Element()]));
    const session = { state: {}, confirm() {}, close() { this.state.target = null; } };
    const render = bindDriftRecoveryView(elements, session);
    const facts = elements['drift-recovery-facts'];
    session.state.target = { kind: 'locate', workspaceId: 'saved' };
    session.state.review = {
      workspaceId: 'saved', savedPath: 'D:\\Old', observedPath: 'D:\\Moved',
      savedIdentity: 'vol/file', observedIdentity: 'vol/file', identityMatch: true,
      members: [{ repositoryId: 'backend', savedPath: 'D:\\Old\\backend', observedPath: 'D:\\Moved\\backend',
        expectedBranch: 'main', expectedHead: 'saved-oid', observedBranch: 'topic', observedHead: 'live-oid',
        blockers: ['Checked out on another branch.'] }],
      preserves: ['Local files remain in the original folder.'], cannotRecover: ['Work held only in the missing folder.'],
    };
    render();
    assert.equal(elements['drift-recovery-dialog'].open, true);
    assert.match(facts.text, /Saved workspace folder.*D:\\Old.*Selected folder.*D:\\Moved/);
    assert.match(facts.text, /identity.*vol\/file/i);
    assert.match(facts.text, /backend.*main.*saved-oid.*topic.*live-oid.*Checked out on another branch/);
    assert.match(facts.text, /Local files remain.*Work held only/);

    session.state.review = {
      ...session.state.review,
      observedPath: 'D:\\Replacement', observedIdentity: 'vol/other', identityMatch: false,
      members: [{ repositoryId: 'backend', savedPath: 'D:\\Old\\backend', observedPath: 'D:\\Replacement\\backend',
        expectedBranch: 'main', blockers: ['Choose a verified original location before reviewing checkouts.'] }],
    };
    render();
    assert.match(facts.text, /Different directory identity.*Checkout path under selected folder.*D:\\Replacement\\backend/);
    assert.match(facts.text, /Observed branch Unavailable.*Observed commit Unavailable/);

    session.state.target = { kind: 'recreate', workspaceId: 'saved', repositoryId: 'frontend' };
    session.state.review = {
      workspaceId: 'saved', repositoryId: 'frontend', savedPath: 'D:\\Old\\frontend',
      barePath: 'D:\\Storage\\frontend.git', expectedBranch: 'release', expectedHead: 'tip-oid',
      workspaceIdentityVerified: true, bareIdentityVerified: false,
      registrations: [{ path: 'D:\\Other\\frontend', branch: 'release', head: 'other-oid', locked: true, stale: true }],
      blockers: ['A surviving registration needs separate recovery.'], preserves: ['Bare refs and objects.'],
      cannotRecover: ['Uncommitted files from the missing checkout.'],
    };
    render();
    assert.match(facts.text, /Saved checkout.*D:\\Old\\frontend.*D:\\Storage\\frontend.git/);
    assert.match(facts.text, /Workspace identity.*Verified.*Bare repository identity.*Unverified/);
    assert.match(facts.text, /release.*tip-oid.*D:\\Other\\frontend.*release.*other-oid.*Locked.*Stale/);
    assert.match(facts.text, /surviving registration.*Bare refs.*Uncommitted files/i);
    assert.equal(elements['drift-recovery-confirm'].hidden, true);
    assert.equal(facts.children.some(element => element.tagName === 'BUTTON'), false);
    elements['drift-recovery-close'].listeners.click();
    render();
    assert.equal(elements['drift-recovery-dialog'].open, false);
  } finally {
    if (oldDocument === undefined) delete globalThis.document;
    else globalThis.document = oldDocument;
  }
});
