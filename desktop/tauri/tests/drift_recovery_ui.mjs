import assert from 'node:assert/strict';
import test from 'node:test';
import { createDriftRecoverySession } from '../frontend/drift-recovery-session.mjs';
import { backupGuidance, bindDriftRecoveryView, canLocateOriginal, canReviewMissingCheckout, canReviewRegistryBackup } from '../frontend/drift-recovery-view.mjs';
import { createStorageSession } from '../frontend/storage-session.mjs';
import { createWorkspaceSession } from '../frontend/workspace-session.mjs';

const saved = { id: 'saved', folder: 'D:/Work' };
const removal = {
  workspaceId: saved.id, folder: saved.folder, deleteFolder: false,
  members: [{ repositoryId: 'api', branch: 'topic', path: saved.folder + '/api', head: null, blockers: [] }],
  blockers: [], canConfirm: true, token: 'keep',
};

test('removal starts by keeping files and a new deletion review replaces its token', async () => {
  const calls = [];
  const applied = [];
  const pending = Promise.withResolvers();
  let id = 0;
  const session = createDriftRecoverySession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'begin_recovery_review') return String(++id);
    if (command === 'review_workspace_removal') return args.deleteFolder ? pending.promise : removal;
  }, undefined, review => applied.push(review.token));
  await session.remove(saved);
  const checking = session.changeRemovalMode();
  await session.confirm();
  assert.equal(session.state.review, null);
  pending.resolve({ ...removal, deleteFolder: true, token: 'delete' });
  await checking;
  await session.confirm();
  assert.deepEqual(applied, ['delete']);
  assert.deepEqual(calls, [
    ['begin_recovery_review', undefined],
    ['review_workspace_removal', { workspaceId: 'saved', expectedFolder: 'D:/Work', deleteFolder: false, requestId: '1' }],
    ['cancel_recovery_review', { token: 'keep' }],
    ['begin_recovery_review', undefined],
    ['review_workspace_removal', { workspaceId: 'saved', expectedFolder: 'D:/Work', deleteFolder: true, requestId: '2' }],
  ]);
});

test('removal rejects a token for any other workspace, folder or mode', async () => {
  for (const mismatch of [{ workspaceId: 'another' }, { folder: 'D:/Moved' }, { deleteFolder: true }]) {
    const revoked = [];
    const session = createDriftRecoverySession(async (command, args) => {
      if (command === 'begin_recovery_review') return 'id';
      if (command === 'review_workspace_removal') return { ...removal, ...mismatch };
      if (command === 'cancel_recovery_review') revoked.push(args.token);
    }, undefined, () => assert.fail('wrong review applied'));
    await session.remove(saved);
    await session.confirm();
    assert.deepEqual(revoked, ['keep']);
    assert.equal(session.state.review, null);
    assert.match(session.state.error, /D:\/Work.*match/);
  }
});

test('a blocked deletion cannot reuse unregister consent and returning requires another review', async () => {
  const applied = [];
  let number = 0;
  const session = createDriftRecoverySession(async (command, args) => {
    if (command === 'begin_recovery_review') return String(++number);
    if (command === 'review_workspace_removal') return args.deleteFolder
      ? { ...removal, deleteFolder: true, blockers: ['Untracked file'], canConfirm: false, token: undefined }
      : { ...removal, token: args.requestId };
  }, undefined, review => applied.push(review.token));
  await session.remove(saved);
  await session.changeRemovalMode();
  await session.confirm();
  assert.deepEqual(applied, []);
  await session.changeRemovalMode();
  await session.confirm();
  assert.deepEqual(applied, ['3']);
});

test('an edit after review invalidates the deletion token and shows the affected path', async () => {
  const revoked = [];
  let applied = 0;
  const session = createDriftRecoverySession(async (command, args) => {
    if (command === 'begin_recovery_review') return 'review';
    if (command === 'review_workspace_removal') return args.deleteFolder ? { ...removal, deleteFolder: true, token: 'delete' } : removal;
    if (command === 'cancel_recovery_review') revoked.push(args.token);
  }, undefined, () => {
    applied++;
    throw { code: 'workspace_removal_blocked', message: 'Unstaged file at \\\\?\\D:\\Work\\api\\new.txt.' };
  });
  await session.remove(saved);
  await session.changeRemovalMode();
  await session.confirm();
  await session.confirm();
  assert.equal(applied, 1);
  assert.equal(session.state.errorCode, 'workspace_removal_blocked');
  assert.equal(session.state.error, 'D:/Work — Unstaged file at D:\\Work\\api\\new.txt.');
  assert.deepEqual(revoked, ['keep', 'delete']);
});

test('only relevant path issues expose a recovery review', () => {
  assert.equal(canLocateOriginal({ asset: 'workspace', kind: 'replaced' }), true);
  assert.equal(canLocateOriginal({ asset: 'storage', kind: 'missing' }), false);
  assert.equal(canReviewMissingCheckout({ issue: { asset: 'checkout', kind: 'stale_registration' } }), true);
  assert.equal(canReviewMissingCheckout({ issue: { asset: 'checkout', kind: 'registration_unverified' } }), true);
  assert.equal(canReviewMissingCheckout({ issue: { asset: 'checkout', kind: 'status_unavailable' } }), false);
  assert.equal(canReviewMissingCheckout({ issue: { asset: 'checkout', kind: 'branch_changed' } }), false);
  assert.equal(canReviewMissingCheckout({ issue: { asset: 'bare', kind: 'missing' } }), false);
  assert.match(backupGuidance({ asset: 'bare', kind: 'missing' }), /verified backup.*operation journals/i);
  assert.equal(backupGuidance({ asset: 'checkout', kind: 'missing' }), '');
  assert.equal(canReviewRegistryBackup('registry_io'), true);
});

test('Locate original requests a read-only folder review and closes on picker cancellation', async () => {
  const calls = [];
  const session = createDriftRecoverySession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'begin_recovery_review') return 'review-request';
    return null;
  });
  await session.locate('saved');
  assert.deepEqual(calls, [
    ['begin_recovery_review', undefined],
    ['choose_workspace_relocation', { workspaceId: 'saved', requestId: 'review-request' }],
  ]);
  assert.equal(session.state.target, null);
  assert.equal(session.state.error, '');
});

test('closing a review suppresses stale errors and later results from another workspace', async () => {
  const old = Promise.withResolvers();
  const current = Promise.withResolvers();
  const started = Promise.withResolvers();
  let nextId = 0;
  const calls = [];
  const session = createDriftRecoverySession((command, args) => {
    calls.push([command, args]);
    if (command === 'begin_recovery_review') return String(++nextId);
    if (command === 'cancel_recovery_review_request') return;
    if (args.workspaceId === 'old') {
      started.resolve();
      return old.promise;
    }
    return current.promise;
  });
  const first = session.locate('old');
  await started.promise;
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
    ['begin_recovery_review', undefined],
    ['choose_workspace_relocation', { workspaceId: 'old', requestId: '1' }],
    ['cancel_recovery_review_request', { requestId: '1' }],
    ['begin_recovery_review', undefined],
    ['review_missing_checkout', { workspaceId: 'new', repositoryId: 'frontend', requestId: '2' }],
  ]);
});

test('a missing Git link has a separate release review and requires checking for a moved checkout', async () => {
  assert.ok(canReviewMissingCheckout({ issue: { asset:'checkout', kind:'invalid_git' } }));
  const applied = [];
  const base = { workspaceId:'saved', repositoryId:'api' };
  const session = createDriftRecoverySession(async (command, args) => {
    if (command === 'begin_recovery_review') return 'request';
    if (command === 'review_missing_checkout') return {...base, canReviewRelease:true, canConfirm:false};
    assert.equal(command, 'review_checkout_release');
    assert.deepEqual(args, {...base, requestId:'request'});
    return {...base, token:'release', canConfirm:true, retainedPath:'/saved/git/metadata'};
  }, () => {}, async (review, kind) => applied.push([review.token, kind]));
  await session.recreate('saved', 'api');
  await session.confirm();
  await session.reviewRelease();
  await session.confirm();
  assert.deepEqual(applied, []);
  session.acknowledgeMissing(true);
  await session.confirm();
  assert.deepEqual(applied, [['release', 'release']]);
});

test('a ready recovery review submits its token only once', async () => {
  const pending = Promise.withResolvers();
  const applied = [];
  const session = createDriftRecoverySession(async command => command === 'begin_recovery_review' ? 'review-request' : ({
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

test('a failed repair revokes the review before discarding its token and keeps the native error', async () => {
  const review = { workspaceId: 'saved', repositoryId: 'api', token: 'native-review', canConfirm: true };
  const failure = 'A repository operation is already running.';
  const revoked = [];
  const session = createDriftRecoverySession(async (command, args) => {
    if (command === 'begin_recovery_review') return 'review-request';
    if (command === 'review_missing_checkout') return review;
    revoked.push([command, args?.token, session.state.review?.token]);
    throw Error('The review is no longer available.');
  }, () => {}, async () => { throw { message: failure }; });
  await session.recreate('saved', 'api');
  await session.confirm();
  assert.deepEqual(revoked, [['cancel_recovery_review', 'native-review', 'native-review']]);
  assert.deepEqual(session.state.review, { ...review, token: null });
  assert.equal(session.state.error, failure);
  assert.equal(session.state.applying, false);
  session.close();
  assert.equal(revoked.length, 1);
});

test('closing a review revokes its token even when the response arrives late', async () => {
  const started = Promise.withResolvers();
  const pending = Promise.withResolvers();
  const cancelled = [];
  const session = createDriftRecoverySession((command, args) => {
    if (command === 'begin_recovery_review') return 'review-request';
    if (command === 'cancel_recovery_review_request') return;
    if (command === 'cancel_recovery_review') cancelled.push(args.token);
    else {
      started.resolve();
      return pending.promise;
    }
  });
  const opening = session.locate('saved');
  await started.promise;
  session.close();
  pending.resolve({ workspaceId: 'saved', canConfirm: true, token: 'late-token' });
  await opening;
  assert.deepEqual(cancelled, ['late-token']);
  assert.equal(session.state.target, null);
});

test('a repair review remains actionable after a competing operation finishes', async () => {
  const review = { workspaceId: 'saved', repositoryId: 'api', token: 'review', canConfirm: true };
  const calls = [];
  let busy = true;
  const session = createDriftRecoverySession(async command => {
    calls.push(command);
    return command === 'begin_recovery_review' ? 'id' : review;
  }, undefined, async choice => { calls.push(choice.token); }, () => !busy);
  await session.recreate('saved', 'api');
  await session.confirm();
  assert.equal(session.state.review, review);
  assert.equal(session.state.applying, false);
  assert.deepEqual(calls, ['begin_recovery_review', 'review_missing_checkout']);
  busy = false;
  await session.confirm();
  assert.deepEqual(calls, ['begin_recovery_review', 'review_missing_checkout', 'review']);
  assert.equal(session.state.target, null);
});

test('a native repository backup review matches the repository ID in its evidence', async () => {
  let response = { scope: 'repository', repositories: [{ repositoryId: 'api' }] };
  const session = createDriftRecoverySession(async command => {
    if (command === 'begin_recovery_backup_review') return 'review-request';
    assert.equal(command, 'choose_recovery_backup');
    return response;
  });
  await session.backup('repository', 'api');
  assert.equal(session.state.review, response);
  assert.equal(session.state.error, '');

  session.close();
  response = { scope: 'repository', repositories: [{ repositoryId: 'other' }] };
  await session.backup('repository', 'api');
  assert.equal(session.state.review, null);
  assert.match(session.state.error, /Could not match the selected recovery target/);
});

test('even an actionable backup response cannot apply a repair', async () => {
  const calls = [];
  let applied = false;
  const session = createDriftRecoverySession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'begin_recovery_backup_review') return 'first';
    return { scope: 'repository', repositoryId: 'api', token: 'unexpected', canConfirm: true };
  }, () => {}, () => { applied = true; });
  await session.backup('repository', 'api');
  assert.equal(session.state.review.scope, 'repository');
  await session.confirm();
  assert.equal(applied, false);
  assert.deepEqual(calls, [
    ['begin_recovery_backup_review', undefined],
    ['choose_recovery_backup', { scope: 'repository', repositoryId: 'api', requestId: 'first' }],
  ]);
});

test('closing a backup review cancels its worker and ignores its late completion', async () => {
  const started = Promise.withResolvers();
  const old = Promise.withResolvers();
  const cancelled = [];
  let generation = 0;
  const current = { scope: 'registry', savedPath: '/data/state.json' };
  const session = createDriftRecoverySession(async (command, args) => {
    if (command === 'begin_recovery_backup_review') return String(++generation);
    if (command === 'cancel_recovery_backup_review') {
      cancelled.push(args.requestId);
      return;
    }
    if (args.scope === 'storage') {
      started.resolve(args.requestId);
      return old.promise;
    }
    return current;
  });
  const first = session.backup('storage');
  assert.equal(await started.promise, '1');
  session.close();
  await session.backup('registry');
  old.resolve({ scope: 'storage' });
  await first;
  assert.deepEqual(cancelled, ['1']);
  assert.equal(session.state.review, current);
  assert.equal(session.state.error, '');
});

test('closing a backup review while reserving its request skips the old picker', async () => {
  const reserving = Promise.withResolvers();
  const oldToken = Promise.withResolvers();
  const picked = [];
  const cancelled = [];
  let generation = 0;
  const session = createDriftRecoverySession(async (command, args) => {
    if (command === 'begin_recovery_backup_review') {
      if (++generation === 1) {
        reserving.resolve();
        return oldToken.promise;
      }
      return '2';
    }
    if (command === 'cancel_recovery_backup_review') {
      cancelled.push(args.requestId);
      return;
    }
    picked.push(args);
    return { scope: args.scope };
  });
  const first = session.backup('storage');
  await reserving.promise;
  session.close();
  const second = session.backup('registry');
  oldToken.resolve('1');
  await Promise.all([first, second]);
  assert.deepEqual(cancelled, ['1']);
  assert.deepEqual(picked, [{ scope: 'registry', requestId: '2' }]);
  assert.equal(session.state.review.scope, 'registry');
});

test('a structured missing registry error is displayed on Workspaces and Storage', async () => {
  const message = 'The saved registry is missing. Preserve pending operation journals and check a verified backup.';
  const invoke = async () => { throw { code: 'registry_missing', message }; };
  const workspaces = createWorkspaceSession(invoke);
  const storage = createStorageSession(invoke);
  await Promise.all([workspaces.loadWorkspaces(), storage.load()]);
  assert.equal(workspaces.state.listError, message);
  assert.equal(workspaces.state.listErrorCode, 'registry_missing');
  assert.equal(storage.state.error, message);
  assert.equal(storage.state.readErrorCode, 'registry_missing');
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
    const names = ['dialog', 'title', 'loading', 'error', 'resume-hint', 'review-status', 'facts', 'close', 'confirm', 'pause'];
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
      registrations: [
        { path: 'D:\\Other\\frontend', branch: 'release', head: 'other-oid', locked: true, stale: true },
        { path: 'D:\\Incomplete', head: 'partial-oid', incomplete: true },
        { path: 'D:\\Detached', head: 'detached-oid', detached: true },
      ],
      blockers: ['A surviving registration needs separate recovery.'], preserves: ['Bare refs and objects.'],
      cannotRecover: ['Uncommitted files from the missing checkout.'],
    };
    render();
    assert.match(facts.text, /Saved checkout.*D:\\Old\\frontend.*D:\\Storage\\frontend.git/);
    assert.match(facts.text, /Workspace identity.*Verified.*Bare repository identity.*Unverified/);
    assert.match(facts.text, /release.*tip-oid.*D:\\Other\\frontend.*release.*other-oid.*Locked.*Stale/);
    assert.match(facts.text, /D:\\Incomplete.*Branch unverified.*partial-oid.*Incomplete/);
    assert.match(facts.text, /D:\\Detached.*Detached HEAD.*detached-oid/);
    assert.match(facts.text, /surviving registration.*Bare refs.*Uncommitted files/i);
    assert.equal(elements['drift-recovery-confirm'].hidden, true);
    assert.equal(facts.children.some(element => element.tagName === 'BUTTON'), false);
    assert.equal(elements['drift-recovery-review-status'].textContent, 'Review ready. Blockers found.');

    session.state.target = { kind: 'backup', scope: 'storage' };
    session.state.review = {
      scope: 'storage', members: [
        { repositoryId: 'api', workspacePath: '\\\\?\\D:\\Old', path: '\\\\?\\D:\\Old\\api' },
        { repositoryId: 'frontend', workspaceId: 'workspace-id', path: 'D:\\Other\\frontend' },
      ],
    };
    render();
    assert.match(facts.text, /Workspace D:\\Old/);
    assert.match(facts.text, /Workspace workspace-id/);
    assert.equal(facts.text.includes('\\\\?\\'), false);
    assert.equal(elements['drift-recovery-review-status'].textContent, 'Review ready.');

    elements['drift-recovery-close'].listeners.click();
    render();
    assert.equal(elements['drift-recovery-dialog'].open, false);
  } finally {
    if (oldDocument === undefined) delete globalThis.document;
    else globalThis.document = oldDocument;
  }
});
