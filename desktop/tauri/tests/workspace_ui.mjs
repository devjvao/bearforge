import assert from 'node:assert/strict';
import test from 'node:test';
import { createStorageSession, createWorkspaceRootSession } from '../frontend/storage-session.mjs';
import { createWorkspaceSession as createStreamingWorkspaceSession, displayFolder, pathIssueSummary, pathIssueTitle, workspaceLibrary } from '../frontend/workspace-session.mjs';
import { pullRequestBranchNote } from '../frontend/pull-requests-view.mjs';

const existing = { id: 'existing', name: 'Existing', folder: 'D:\\Existing' };
const created = { id: 'created', name: 'New workspace', folder: 'D:\\New workspace' };
const review = { kind: 'empty', selectionId: 'new-folder', folder: created.folder };
const loaded = workspace => ({ kind: 'managed', workspace });
const emptyStatus = { rows: [], warnings: [] };

const tick = () => new Promise(resolve => setImmediate(resolve));

function createWorkspaceSession(invoke, onChange, storage) {
  let nextId = 0;
  return createStreamingWorkspaceSession(async (command, args) => {
    if (command === 'begin_workspace_status') return String(++nextId);
    if (command === 'cancel_workspace_status') return;
    if (command === 'workspace_status') return invoke(command, { workspaceId: args.workspaceId });
    return invoke(command, args);
  }, onChange, storage, onmessage => ({ onmessage }));
}

function statusFixture() {
  const scans = [];
  const canceled = [];
  let nextId = 0;
  const session = createStreamingWorkspaceSession(async (command, args) => {
    if (command === 'open_workspace') return args.workspaceId === existing.id ? existing : created;
    if (command === 'begin_workspace_status') return String(++nextId);
    if (command === 'cancel_workspace_status') {
      canceled.push(args.requestId);
      return;
    }
    assert.equal(command, 'workspace_status');
    const done = Promise.withResolvers();
    const workspace = args.workspaceId === existing.id ? existing : created;
    args.onRow.onmessage({ kind: 'workspace', workspace, workspaceObservation: nextId });
    scans.push({ workspaceId: args.workspaceId, requestId: args.requestId,
      emit: row => args.onRow.onmessage({ kind: 'row', row }), ...done });
    return done.promise;
  }, undefined, undefined, onmessage => ({ onmessage }));
  return { session, scans, canceled };
}

test('A to B to A only accepts rows and results from the last scan', async () => {
  const { session, scans, canceled } = statusFixture();
  for (const workspace of [existing, created, existing]) {
    await session.openRegistered(workspace.id);
    await tick();
  }
  assert.deepEqual(scans.map(scan => [scan.workspaceId, scan.requestId]), [
    [existing.id, '1'], [created.id, '2'], [existing.id, '3'],
  ]);
  assert.deepEqual(canceled, ['1', '2']);
  const [oldA, oldB, current] = scans;
  const first = { id: 'zeta', status: 'dirty' };
  const last = { id: 'alpha', status: 'clean' };
  oldA.emit({ id: 'stale-a' });
  oldB.emit({ id: 'stale-b' });
  current.emit(first);
  assert.deepEqual(session.state.rows, [first]);
  assert.equal(session.state.loading, true);

  oldA.resolve({ rows: [{ id: 'old-a' }], warnings: ['Old warning'] });
  oldB.reject(new Error('Old status failure'));
  await tick();
  assert.deepEqual(session.state.rows, [first]);
  assert.deepEqual(session.state.warnings, []);
  assert.equal(session.state.statusError, '');

  current.resolve({ rows: [last, first], warnings: [] });
  await tick();
  current.emit({ id: 'after-final' });
  assert.deepEqual(session.state.rows, [last, first]);
  assert.deepEqual(session.state.recentAttention, [first]);
  assert.equal(session.state.loading, false);
});

test('refresh and leaving cancel active scans and suppress their late rows', async () => {
  const { session, scans, canceled } = statusFixture();
  await session.openRegistered(existing.id);
  await tick();
  const prior = { id: 'api', status: 'dirty' };
  scans[0].emit(prior);
  const refreshing = session.refresh();
  await tick();
  assert.deepEqual(canceled, ['1']);
  scans[0].emit({ id: 'stale' });
  scans[0].reject(new Error('Old refresh failure'));
  const updated = { id: 'api', status: 'clean' };
  scans[1].emit(updated);
  assert.deepEqual(session.state.rows, [updated]);
  session.closeWorkspace();
  await tick();
  assert.deepEqual(canceled, ['1', '2']);
  scans[1].emit({ id: 'after-close' });
  scans[1].resolve({ rows: [updated], warnings: ['After close'] });
  await refreshing;
  assert.equal(session.state.workspace, null);
  assert.deepEqual(session.state.rows, []);
  assert.deepEqual(session.state.warnings, []);
  assert.equal(session.state.statusError, '');
});

test('the workspace library searches displayed names and folders and retains registry totals', () => {
  const first = { ...existing, folder: '\\\\?\\D:\\Projects\\Review', worktreeCount: 1 };
  const second = { ...created, worktreeCount: 3 };
  const workspaces = [first, second];
  for (const query of ['  exIsTing  ', 'D:\\PROJECTS\\review']) {
    const library = workspaceLibrary(workspaces, query, first.id);
    assert.deepEqual(library.results, [first]);
    assert.equal(library.workspaceCount, 2);
    assert.equal(library.worktreeCount, 4);
    assert.equal(library.recent, undefined);
  }
  assert.deepEqual(workspaceLibrary(workspaces, 'absent', first.id).results, []);
  assert.equal(workspaceLibrary(workspaces, '', second.id).recent, second);
  assert.equal(workspaceLibrary(workspaces, '', 'stale-id').recent, undefined);
});

test('the most recent verified open survives restart without automatically opening the workspace', async () => {
  const preferences = new Map();
  const storage = { getItem: key => preferences.get(key) ?? null, setItem: (key, value) => preferences.set(key, value) };
  const calls = [];
  const saved = { ...existing, worktreeCount: 0 };
  const invoke = async (command, args) => {
    calls.push(command);
    if (command === 'list_workspaces') return [saved];
    if (command === 'open_workspace') {
      if (args.workspaceId === existing.id) return existing;
      throw new Error('The registered folder changed.');
    }
    return emptyStatus;
  };
  const first = createWorkspaceSession(invoke, undefined, storage);
  await first.openRegistered(existing.id);
  await first.openRegistered(created.id);
  assert.equal(first.state.lastOpenedId, existing.id);

  calls.length = 0;
  const restarted = createWorkspaceSession(invoke, undefined, storage);
  await restarted.loadWorkspaces();
  assert.equal(restarted.state.lastOpenedId, existing.id);
  assert.equal(restarted.state.workspace, null);
  assert.equal(workspaceLibrary(restarted.state.workspaces, '', restarted.state.lastOpenedId).recent, saved);
  assert.deepEqual(calls, ['list_workspaces']);
});

test('a completed creation or verified folder pick is recent even if preference storage is unavailable', async () => {
  const storage = {
    getItem() { throw new Error('Storage blocked'); },
    setItem() { throw new Error('Storage blocked'); },
  };
  const picks = [loaded(existing), review];
  const session = createWorkspaceSession(async command => {
    if (command === 'choose_workspace_folder') return picks.shift();
    if (command === 'confirm_workspace_creation') return created;
    return emptyStatus;
  }, undefined, storage);
  assert.equal(session.state.lastOpenedId, null);
  await session.choose();
  assert.equal(session.state.lastOpenedId, existing.id);
  await session.choose();
  assert.equal(session.state.lastOpenedId, existing.id);
  await session.confirmCreation();
  assert.equal(session.state.lastOpenedId, created.id);
});

test('the latest registry load controls the displayed library', async () => {
  const first = Promise.withResolvers();
  const second = Promise.withResolvers();
  const responses = [first.promise, second.promise];
  const session = createWorkspaceSession(() => responses.shift());
  const oldLoad = session.loadWorkspaces();
  const newLoad = session.loadWorkspaces();
  second.resolve([created]);
  await newLoad;
  first.reject(new Error('Old registry error'));
  await oldLoad;
  assert.deepEqual(session.state.workspaces, [created]);
  assert.equal(session.state.listError, '');
  assert.equal(session.state.listing, false);
});

test('completed removal clears the workspace and recent selection before any follow-up reads', async () => {
  const previous = Promise.withResolvers();
  const staleStatus = Promise.withResolvers();
  const preferences = new Map();
  const storage = {
    getItem: key => preferences.get(key),
    setItem: (key, value) => preferences.set(key, value),
    removeItem: key => preferences.delete(key),
  };
  const lists = [[existing, created], previous.promise];
  const session = createWorkspaceSession(async command => {
    if (command === 'open_workspace') return existing;
    if (command === 'list_workspaces') {
      if (!lists.length) throw Error('Refresh failed');
      return lists.shift();
    }
    if (command === 'workspace_status') return staleStatus.promise;
  }, undefined, storage);
  await session.loadWorkspaces();
  await session.openRegistered(existing.id);
  await tick();
  const old = session.loadWorkspaces();
  session.forgetWorkspace(existing.id);
  previous.resolve([existing, created]);
  staleStatus.resolve({ rows: [{ id: 'api', status: 'dirty' }], warnings: [] });
  await old;
  await tick();
  assert.deepEqual(session.state.workspaces, [created]);
  assert.equal(session.state.workspace, null);
  assert.equal(session.state.lastOpenedId, null);
  assert.equal(preferences.size, 0);
  assert.deepEqual(session.state.rows, []);
  assert.deepEqual(session.state.recentAttention, []);
  await session.loadWorkspaces();
  assert.equal(session.state.listError, 'Refresh failed');
  assert.deepEqual(session.state.workspaces, []);
});

test('recent attention contains only actual non-clean worktree observations', async () => {
  const changed = { id: 'changed', status: 'dirty' };
  const behind = { id: 'behind', status: 'clean', behind: 2 };
  const responses = [
    { rows: [{ id: 'healthy', status: 'clean', behind: 0 }, { id: 'future', status: 'unknown' }, changed, behind], warnings: [] },
    new Error('Could not inspect workspace'),
  ];
  const session = createWorkspaceSession(async command => {
    if (command === 'open_workspace') return existing;
    const next = responses.shift();
    if (next instanceof Error) throw next;
    return next;
  });
  await session.openRegistered(existing.id);
  await tick();
  assert.deepEqual(session.state.recentAttention, [changed, behind]);
  session.closeWorkspace();
  assert.deepEqual(session.state.recentAttention, [changed, behind]);
  await session.openRegistered(existing.id);
  assert.deepEqual(session.state.recentAttention, []);
});

test('a failed reopen removes attention observations for an unverified recent workspace', async () => {
  const opens = [existing, new Error('The registered folder changed.')];
  const session = createWorkspaceSession(async command => {
    if (command !== 'open_workspace') return { rows: [{ id: 'checkout', status: 'dirty' }], warnings: [] };
    const next = opens.shift();
    if (next instanceof Error) throw next;
    return next;
  });
  await session.openRegistered(existing.id);
  await tick();
  assert.equal(session.state.recentAttention.length, 1);
  session.closeWorkspace();
  await session.openRegistered(existing.id);
  assert.equal(session.state.lastOpenedId, existing.id);
  assert.deepEqual(session.state.recentAttention, []);
});

test('saved workspaces load without inspecting worktrees and open by registered ID', async () => {
  const calls = [];
  const saved = { ...existing, worktreeCount: 1 };
  const session = createWorkspaceSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'list_workspaces') return [saved];
    if (command === 'open_workspace') return existing;
    return emptyStatus;
  });

  await session.loadWorkspaces();
  assert.deepEqual(session.state.workspaces, [saved]);
  assert.deepEqual(calls, [['list_workspaces', undefined]]);

  await session.openRegistered(existing.id);
  await tick();
  assert.deepEqual(session.state.workspace, existing);
  assert.deepEqual(calls.slice(1), [
    ['open_workspace', { workspaceId: existing.id }],
    ['workspace_status', { workspaceId: existing.id }],
  ]);
});

test('returning to the workspace list discards an in-flight open', async () => {
  let finishOpen;
  const calls = [];
  const session = createWorkspaceSession((command) => {
    calls.push(command);
    return new Promise(resolve => { finishOpen = resolve; });
  });

  const opening = session.openRegistered(existing.id);
  session.closeWorkspace();
  finishOpen(existing);
  await opening;
  assert.equal(session.state.workspace, null);
  assert.equal(session.state.lastOpenedId, null);
  assert.equal(session.state.openingId, null);
  assert.deepEqual(calls, ['open_workspace']);
});

test('a workspace that fails identity verification remains in the list with an error', async () => {
  const saved = { ...existing, worktreeCount: 0 };
  const session = createWorkspaceSession(async (command) => {
    if (command === 'list_workspaces') return [saved];
    assert.equal(command, 'open_workspace');
    throw new Error('The registered folder changed.');
  });

  await session.loadWorkspaces();
  await session.openRegistered(existing.id);
  assert.equal(session.state.workspace, null);
  assert.deepEqual(session.state.workspaces, [saved]);
  assert.equal(session.state.notice, 'The registered folder changed.');
});

test('a failed open keeps the saved count and Check again clears the folder issue after restoration', async () => {
  const issue = { asset: 'workspace', kind: 'missing', path: existing.folder, message: 'Restore the original folder.' };
  const saved = { ...existing, worktreeCount: 2 };
  let restored = false;
  const session = createWorkspaceSession(async command => {
    if (command === 'list_workspaces') return [saved];
    if (command === 'open_workspace') {
      if (restored) return existing;
      throw { code: 'invalid_folder', message: issue.message, issue };
    }
    return emptyStatus;
  });

  await session.loadWorkspaces();
  await session.openRegistered(existing.id);
  assert.deepEqual(session.state.workspaces, [{ ...saved, issue }]);
  assert.equal(session.state.workspace, null);

  restored = true;
  await session.openRegistered(existing.id);
  assert.equal(session.state.workspaces[0].issue, undefined);
  assert.equal(session.state.workspaces[0].worktreeCount, 2);
  assert.equal(session.state.workspace.id, existing.id);
});

test('refresh diagnoses a replaced folder and clears the warning when the original returns', async () => {
  const issue = { asset: 'workspace', kind: 'replaced', path: existing.folder, message: 'Restore the original folder.' };
  const saved = { ...existing, worktreeCount: 1 };
  let replaced = false;
  const session = createWorkspaceSession(async command => {
    if (command === 'list_workspaces') return [saved];
    if (command === 'open_workspace') return existing;
    if (replaced) throw { code: 'workspace_changed', message: issue.message, issue };
    return { rows: [{ id: 'api', status: 'clean' }], warnings: [] };
  });

  await session.loadWorkspaces();
  await session.openRegistered(existing.id);
  await tick();
  replaced = true;
  await session.refresh();
  assert.deepEqual(session.state.workspaceIssue, issue);
  assert.deepEqual(session.state.workspaces, [{ ...saved, issue }]);
  assert.equal(session.state.workspace.id, existing.id);
  assert.deepEqual(session.state.rows, []);

  replaced = false;
  await session.refresh();
  assert.equal(session.state.workspaceIssue, null);
  assert.equal(session.state.workspaces[0].issue, undefined);
  assert.equal(session.state.rows[0].status, 'clean');
});

test('a late registry list cannot erase a newer folder diagnosis', async () => {
  const pending = Promise.withResolvers();
  const issue = { asset: 'workspace', kind: 'inaccessible', path: existing.folder, message: 'Check access.' };
  const session = createWorkspaceSession(async command => {
    if (command === 'list_workspaces') return pending.promise;
    throw { code: 'invalid_folder', message: issue.message, issue };
  });
  const loading = session.loadWorkspaces();
  await session.openRegistered(existing.id);
  pending.resolve([{ ...existing, worktreeCount: 1 }]);
  await loading;
  assert.deepEqual(session.state.workspaces[0].issue, issue);
});

test('a slow status scan cannot publish rows across a newer native folder diagnosis', async () => {
  const scan = Promise.withResolvers();
  const pendingList = Promise.withResolvers();
  const missing = { asset: 'workspace', kind: 'missing', path: existing.folder, message: 'Restore the original workspace.' };
  let listing = 0;
  let emit;
  const session = createStreamingWorkspaceSession(async (command, args) => {
    if (command === 'list_workspaces') return ++listing === 1
      ? [{ ...existing, worktreeCount: 1, workspaceObservation: 1 }]
      : pendingList.promise;
    if (command === 'open_workspace') return { ...existing, workspaceObservation: 2 };
    if (command === 'begin_workspace_status') return 'request';
    if (command === 'cancel_workspace_status') return;
    assert.equal(command, 'workspace_status');
    emit = args.onRow.onmessage;
    return scan.promise;
  }, undefined, undefined, onmessage => ({ onmessage }));

  await session.loadWorkspaces();
  const loading = session.loadWorkspaces();
  await session.openRegistered(existing.id);
  await tick();
  emit({ kind: 'workspace', workspace: existing, workspaceObservation: 3 });
  const row = { id: 'api', status: 'clean' };
  emit({ kind: 'row', row });
  assert.deepEqual(session.state.rows, [row]);
  pendingList.resolve([{ ...existing, worktreeCount: 1, issue: missing, workspaceObservation: 4 }]);
  await loading;
  assert.deepEqual(session.state.workspaces[0].issue, missing);
  assert.deepEqual(session.state.rows, []);
  emit({ kind: 'row', row: { id: 'late', status: 'missing' } });
  assert.deepEqual(session.state.rows, []);

  scan.resolve({
    ...emptyStatus, workspace: existing, workspaceObservation: 3,
    rows: [{ id: 'api', status: 'clean' }],
  });
  await tick();
  assert.deepEqual(session.state.workspaces[0].issue, missing);
  assert.deepEqual(session.state.workspaceIssue, missing);
  assert.deepEqual(session.state.rows, []);
});

test('a scan failure after a streamed checkout discards partial rows', async () => {
  const { session, scans } = statusFixture();
  await session.openRegistered(existing.id);
  await tick();
  const row = { id: 'api', status: 'missing' };
  scans[0].emit(row);
  assert.deepEqual(session.state.rows, [row]);
  scans[0].reject(new Error('The status channel closed.'));
  await tick();
  assert.deepEqual(session.state.rows, []);
  assert.equal(session.state.statusError, 'The status channel closed.');
});

test('a newer folder diagnosis prevents an older managed picker or registered open from navigating', async () => {
  const missing = { asset: 'workspace', kind: 'missing', path: existing.folder, message: 'Folder missing.' };
  for (const usePicker of [true, false]) {
    const pending = Promise.withResolvers();
    const session = createWorkspaceSession(async command => {
      if (command === 'list_workspaces') return [{ ...existing, issue: missing, worktreeCount: 1, workspaceObservation: 4 }];
      if (command === 'choose_workspace_folder' || command === 'open_workspace') return pending.promise;
      return emptyStatus;
    });
    const opening = usePicker ? session.choose() : session.openRegistered(existing.id);
    await session.loadWorkspaces();
    const previous = { ...existing, workspaceObservation: 3 };
    pending.resolve(usePicker ? loaded(previous) : previous);
    await opening;
    assert.equal(session.state.workspace, null);
    assert.equal(session.state.lastOpenedId, null);
    assert.deepEqual(session.state.workspaces[0].issue, missing);
  }
});

test('an older open failure cannot clear recent attention after a healthy library check', async () => {
  const missing = { asset: 'workspace', kind: 'missing', path: existing.folder, message: 'Folder missing.' };
  const pending = Promise.withResolvers();
  let opening = 0;
  const row = { id: 'api', status: 'dirty' };
  const session = createWorkspaceSession(async command => {
    if (command === 'open_workspace') return ++opening === 1 ? { ...existing, workspaceObservation: 1 } : pending.promise;
    if (command === 'list_workspaces') return [{ ...existing, worktreeCount: 1, workspaceObservation: 4 }];
    return { ...emptyStatus, rows: [row], workspace: existing, workspaceObservation: 2 };
  });
  await session.openRegistered(existing.id);
  await tick();
  session.closeWorkspace();
  const reopen = session.openRegistered(existing.id);
  await session.loadWorkspaces();
  pending.reject({ issue: missing, message: missing.message, workspaceObservation: 3 });
  await reopen;
  assert.equal(session.state.notice, '');
  assert.equal(session.state.openingId, null);
  assert.deepEqual(session.state.recentAttention, [row]);
});

test('a streamed refresh suppresses the previous detail diagnosis and keeps the saved card finding', async () => {
  const scan = Promise.withResolvers();
  const missing = { asset: 'workspace', kind: 'missing', path: existing.folder, message: 'Restore the original workspace.' };
  let emitRow;
  let first = true;
  const session = createStreamingWorkspaceSession(async (command, args) => {
    if (command === 'list_workspaces') return [{ ...existing, worktreeCount: 1, workspaceObservation: 1 }];
    if (command === 'open_workspace') return { ...existing, workspaceObservation: 2 };
    if (command === 'begin_workspace_status') return 'request';
    assert.equal(command, 'workspace_status');
    if (first) {
      first = false;
      throw { code: 'invalid_folder', message: missing.message, issue: missing, workspaceObservation: 3 };
    }
    args.onRow.onmessage({ kind: 'workspace', workspace: existing, workspaceObservation: 4 });
    emitRow = row => args.onRow.onmessage({ kind: 'row', row });
    return scan.promise;
  }, undefined, undefined, onmessage => ({ onmessage }));

  await session.loadWorkspaces();
  await session.openRegistered(existing.id);
  await tick();
  assert.deepEqual(session.state.detailIssue, missing);
  const refreshing = session.refresh();
  await tick();
  emitRow({ id: 'api', status: 'clean' });
  assert.equal(session.state.detailIssue, null);
  assert.deepEqual(session.state.workspaces[0].issue, missing);
  assert.equal(session.state.rows[0].status, 'clean');
  scan.resolve({ ...emptyStatus, workspace: existing, workspaceObservation: 4 });
  await refreshing;
  assert.equal(session.state.workspaces[0].issue, undefined);
});

test('a published relocation refreshes the active workspace folder even while a repair remains pending', async () => {
  const moved = { ...existing, folder: 'D:/Relocated' };
  const fresh = Promise.withResolvers();
  let published = false;
  let observation = 0;
  const session = createWorkspaceSession(async command => {
    const workspace = published ? moved : existing;
    const workspaceObservation = ++observation;
    if (command === 'list_workspaces') return [{ ...workspace, worktreeCount: 1, workspaceObservation }];
    if (command === 'open_workspace') return { ...workspace, workspaceObservation };
    assert.equal(command, 'workspace_status');
    if (published) return fresh.promise;
    return { ...emptyStatus, workspace, workspaceObservation };
  });

  await session.loadWorkspaces();
  await session.openRegistered(existing.id);
  await tick();
  published = true;
  await session.loadWorkspaces();
  assert.equal(session.state.workspace.folder, moved.folder);
  assert.equal(session.state.loading, true);
  assert.equal(session.state.workspaces[0].worktreeCount, 1);
  fresh.resolve({ ...emptyStatus, workspace: moved, workspaceObservation: 5 });
  await tick();
  assert.deepEqual(session.state.workspace, moved);
  assert.equal(session.state.loading, false);
});

test('a relocated card clears pre-relocation attention even while the workspace is closed', async () => {
  const moved = { ...existing, folder: 'D:/Relocated' };
  const row = { id: 'api', status: 'dirty' };
  const session = createWorkspaceSession(async command => {
    if (command === 'open_workspace') return { ...existing, workspaceObservation: 1 };
    if (command === 'list_workspaces') return [{ ...moved, worktreeCount: 1, workspaceObservation: 3 }];
    return { ...emptyStatus, rows: [row], workspace: existing, workspaceObservation: 2 };
  });
  await session.openRegistered(existing.id);
  await tick();
  session.closeWorkspace();
  assert.deepEqual(session.state.recentAttention, [row]);
  await session.loadWorkspaces();
  assert.equal(session.state.workspace, null);
  assert.deepEqual(session.state.recentAttention, []);
  assert.equal(session.state.workspaces[0].folder, moved.folder);
});

test('a folder recheck clears the former path diagnosis and starts a fresh status check', async () => {
  const recovered = Promise.withResolvers();
  const missing = { asset: 'workspace', kind: 'missing', path: existing.folder, message: 'Folder missing.' };
  let scans = 0;
  const session = createWorkspaceSession(async command => {
    if (command === 'open_workspace') return { ...existing, workspaceObservation: 1 };
    if (command === 'list_workspaces') return [{ ...existing, worktreeCount: 1, workspaceObservation: 3 }];
    if (++scans === 1) throw { issue: missing, message: missing.message, workspaceObservation: 2 };
    return recovered.promise;
  });
  await session.openRegistered(existing.id);
  await tick();
  assert.equal(session.state.statusError, '');
  assert.deepEqual(session.state.workspaceIssue, missing);
  await session.loadWorkspaces();
  assert.equal(session.state.workspaceIssue, null);
  assert.equal(session.state.loading, true);
  recovered.resolve({ ...emptyStatus, workspace: existing, workspaceObservation: 4 });
  await tick();
  assert.equal(session.state.statusError, '');
  assert.equal(session.state.loading, false);
});

test('a status diagnosis for an unavailable relocated folder updates both saved path displays', async () => {
  const moved = { ...existing, folder: 'D:/Relocated' };
  const missing = { asset: 'workspace', kind: 'missing', path: moved.folder, message: 'New folder missing.' };
  const session = createWorkspaceSession(async command => {
    if (command === 'open_workspace') return { ...existing, workspaceObservation: 2 };
    if (command === 'list_workspaces') return [{ ...existing, worktreeCount: 1, workspaceObservation: 1 }];
    throw { issue: missing, message: missing.message, workspaceObservation: 3 };
  });
  await session.loadWorkspaces();
  await session.openRegistered(existing.id);
  await tick();
  assert.equal(session.state.workspace.folder, moved.folder);
  assert.equal(session.state.workspaces[0].folder, moved.folder);
  assert.deepEqual(session.state.detailIssue, missing);
});

test('a new generic refresh failure replaces the detail diagnosis and keeps the saved card finding', async () => {
  const issue = { asset: 'workspace', kind: 'missing', path: existing.folder, message: 'Restore the original workspace.' };
  let failure = { code: 'invalid_folder', message: issue.message, issue };
  const session = createWorkspaceSession(async command => {
    if (command === 'list_workspaces') return [{ ...existing, worktreeCount: 1 }];
    if (command === 'open_workspace') return existing;
    throw failure;
  });

  await session.loadWorkspaces();
  await session.openRegistered(existing.id);
  await tick();
  assert.deepEqual(session.state.workspaceIssue, issue);

  failure = new Error('Could not read the workspace registry.');
  await session.refresh();
  assert.equal(session.state.statusError, failure.message);
  assert.equal(session.state.workspaceIssue, null);
  assert.deepEqual(session.state.workspaces[0].issue, issue);
});

test('path diagnoses distinguish storage, bare repositories, checkouts and workspace folders', () => {
  assert.equal(pathIssueTitle({ asset: 'storage', kind: 'missing' }), 'Storage folder missing');
  assert.equal(pathIssueTitle({ asset: 'bare', kind: 'missing' }), 'Managed bare missing');
  assert.equal(pathIssueTitle({ asset: 'bare', kind: 'identity_unverified' }), 'Managed bare identity unverified');
  assert.equal(pathIssueTitle({ asset: 'workspace', kind: 'inaccessible' }), 'Folder inaccessible');
  assert.equal(pathIssueTitle({ asset: 'checkout', kind: 'invalid_git' }), 'Invalid checkout Git state');
  assert.equal(pathIssueTitle({ asset: 'checkout', kind: 'registration_unverified' }), 'Git registration unverified');
  assert.equal(pathIssueTitle({ asset: 'checkout', kind: 'status_unavailable' }), 'Checkout status unavailable');
  assert.equal(pathIssueTitle({ asset: 'checkout', kind: 'checkout_occupied' }), 'Managed checkout path occupied');
  assert.equal(pathIssueSummary({ asset: 'checkout', kind: 'missing', path: 'D:\\team\\api', message: 'Restore the original checkout.' }),
    'Checkout missing. D:\\team\\api. Restore the original checkout.');
});

test('previous pull request results identify the observed branch after a switch or detach', () => {
  const prior = { repositoryId: 'api', branch: 'main', observedAt: 1700000000, checkoutObservation: 20, pullRequests: [] };
  const newer = { id: 'api', checkoutObservationStarted: 30 };
  assert.equal(pullRequestBranchNote(prior, { ...newer, branch: 'feature', checkoutObservationStarted: 10 }), '');
  assert.equal(pullRequestBranchNote(prior, { ...newer, branch: 'feature', checkoutObservationStarted: 20 }), '');
  assert.equal(pullRequestBranchNote(prior, { branch: 'feature' }), '');
  assert.equal(pullRequestBranchNote({ ...prior, checkoutObservation: undefined }, { ...newer, branch: 'feature' }), '');
  assert.equal(pullRequestBranchNote(prior, { ...newer, status: 'drift', branch: 'feature' }),
    'Observed for main. The checkout is now on feature.');
  assert.equal(pullRequestBranchNote(prior, { ...newer, status: 'drift', branch: '(detached)', detached: true }),
    'Observed for main. The checkout now has a detached HEAD.');
  assert.equal(pullRequestBranchNote(prior, { ...newer, status: 'clean', branch: 'main' }), '');
  assert.equal(pullRequestBranchNote(prior, { ...newer, status: 'error', branch: '' }), '');
  assert.equal(pullRequestBranchNote({ ...prior, observedAt: null }, { ...newer, status: 'drift', branch: 'feature' }), '');
  assert.equal(pullRequestBranchNote({ ...prior, observedAt: 0 }, { ...newer, branch: 'feature' }),
    'Observed for main. The checkout is now on feature.');
  assert.equal(prior.observedAt, 1700000000);
});

test('a storage root failure retains dependent worktree rows and clears after a successful check', async () => {
  const issue = { asset: 'storage', kind: 'missing', path: 'D:\\Bare', message: 'Restore the storage folder.' };
  const unavailable = { id: 'api', status: 'unavailable', issue };
  const clean = { id: 'api', status: 'clean' };
  let status = { rows: [unavailable], warnings: [issue.message], storageIssue: issue };
  const session = createWorkspaceSession(async command => command === 'open_workspace' ? existing : status);

  await session.openRegistered(existing.id);
  await tick();
  assert.deepEqual(session.state.storageIssue, issue);
  assert.deepEqual(session.state.rows, [unavailable]);
  assert.equal(session.state.workspaceIssue, null);

  status = { rows: [clean], warnings: [] };
  await session.refresh();
  assert.equal(session.state.storageIssue, null);
  assert.deepEqual(session.state.rows, [clean]);
});

test('workspace paths display standard drive and UNC spelling', () => {
  assert.equal(displayFolder('\\\\?\\D:\\Projects\\Review'), 'D:\\Projects\\Review');
  assert.equal(displayFolder('\\\\?\\UNC\\share\\workspace'), '\\\\share\\workspace');
  assert.equal(displayFolder('D:\\Projects\\Review'), 'D:\\Projects\\Review');
});

test('choosing an empty folder asks for a separate creation confirmation', async () => {
  const calls = [];
  const session = createWorkspaceSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'choose_workspace_folder') return review;
    if (command === 'confirm_workspace_creation') return created;
    return emptyStatus;
  });

  await session.choose();
  assert.equal(session.state.workspace, null);
  assert.equal(session.state.review?.folder, created.folder);
  assert.deepEqual(calls.map(([command]) => command), ['choose_workspace_folder']);

  await session.confirmCreation();
  await tick();
  assert.equal(session.state.review, null);
  assert.deepEqual(session.state.workspace, created);
  assert.deepEqual(calls.slice(1), [
    ['confirm_workspace_creation', { selectionId: 'new-folder' }],
    ['workspace_status', { workspaceId: 'created' }],
  ]);
});

const namedRoot = { kind: 'verified', folder: 'D:\\Projects', binding: 'root-binding' };
const namedWorkspace = { id: 'release', name: 'Release Notes', folder: 'D:\\Projects\\Release Notes' };

test('named creation uses the displayed root binding and stays complete if follow-up reads fail', async () => {
  const calls = [];
  const create = Promise.withResolvers();
  const session = createWorkspaceSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'get_workspace_root') return namedRoot;
    if (command === 'create_named_workspace') return create.promise;
    if (command === 'list_workspaces') throw new Error('Library read failed');
    assert.equal(command, 'workspace_status');
    throw new Error('Status read failed');
  });

  await session.openNamedCreation();
  assert.equal(session.state.named.root, namedRoot);
  const pending = session.createNamedWorkspace('Release Notes');
  await session.createNamedWorkspace('Other');
  await session.choose();
  await session.openRegistered(existing.id);
  assert.equal(session.cancelNamedCreation(), false);
  assert.deepEqual(calls, [
    ['get_workspace_root', undefined],
    ['create_named_workspace', { name: 'Release Notes', expectedBinding: 'root-binding' }],
  ]);

  create.resolve(namedWorkspace);
  await pending;
  await tick();
  assert.equal(session.state.named, null);
  assert.deepEqual(session.state.workspace, namedWorkspace);
  assert.equal(session.state.lastOpenedId, namedWorkspace.id);
  assert.equal(session.state.listError, 'Library read failed');
  assert.equal(session.state.statusError, 'Status read failed');
});

test('a canceled root read cannot change the next name dialog', async () => {
  const oldRead = Promise.withResolvers();
  const reads = [oldRead.promise, namedRoot];
  const calls = [];
  const session = createWorkspaceSession(async command => {
    calls.push(command);
    assert.equal(command, 'get_workspace_root');
    return reads.shift();
  });

  const pending = session.openNamedCreation();
  assert.equal(session.cancelNamedCreation(), true);
  await session.openNamedCreation();
  oldRead.reject({ code: 'workspace_root_unavailable', message: 'Previous root unavailable' });
  await pending;

  assert.deepEqual(calls, ['get_workspace_root', 'get_workspace_root']);
  assert.equal(session.state.named.root, namedRoot);
  assert.equal(session.state.named.error, null);
  assert.equal(session.state.named.canSubmit, true);
});

test('the existing picker registers a folder with Workspace Root unset or unavailable', async () => {
  for (const root of [
    { kind: 'unconfigured' },
    { kind: 'unavailable', folder: namedRoot.folder, issue: { asset: 'workspace_root', kind: 'missing' } },
  ]) {
    const calls = [];
    const session = createWorkspaceSession(async (command, args) => {
      calls.push([command, args]);
      if (command === 'get_workspace_root') return root;
      if (command === 'choose_workspace_folder') return review;
      if (command === 'confirm_workspace_creation') return created;
      assert.equal(command, 'workspace_status');
      return emptyStatus;
    });

    await session.openNamedCreation();
    await session.createNamedWorkspace('Release Notes');
    assert.equal(session.state.named.canSubmit, false);
    assert.equal(session.cancelNamedCreation(), true);
    await session.choose();
    await session.confirmCreation();
    await tick();

    assert.deepEqual(calls, [
      ['get_workspace_root', undefined],
      ['choose_workspace_folder', undefined],
      ['confirm_workspace_creation', { selectionId: 'new-folder' }],
      ['workspace_status', { workspaceId: created.id }],
    ]);
    assert.deepEqual(session.state.workspace, created);
  }
});

test('an invalid name can be edited, and a changed Workspace Root requires a fresh check', async () => {
  const calls = [];
  const invalid = { code: 'invalid_workspace_name', message: 'Invalid workspace name' };
  const stale = { code: 'stale_workspace_root', message: 'Check the Workspace Root again.' };
  const reads = [namedRoot, { ...namedRoot, folder: 'E:\\Projects', binding: 'fresh-binding' }];
  const moved = { ...namedWorkspace, folder: 'E:\\Projects\\Release Notes' };
  const responses = [invalid, stale, moved];
  const session = createWorkspaceSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'get_workspace_root') return reads.shift();
    if (command === 'create_named_workspace') {
      const response = responses.shift();
      if (response.code) throw response;
      return response;
    }
    if (command === 'list_workspaces') return [moved];
    assert.equal(command, 'workspace_status');
    return emptyStatus;
  });

  await session.openNamedCreation();
  await session.createNamedWorkspace('Team ');
  assert.equal(session.state.named.error, invalid);
  assert.equal(session.state.named.canSubmit, true);
  await session.createNamedWorkspace('Release Notes');
  assert.equal(session.state.named.error, stale);
  assert.equal(session.state.named.canSubmit, false);
  await session.createNamedWorkspace('Release Notes');
  await session.checkNamedRoot();
  assert.equal(session.state.named.error, null);
  await session.createNamedWorkspace('Release Notes');

  assert.deepEqual(calls.filter(([command]) => command === 'create_named_workspace'), [
    ['create_named_workspace', { name: 'Team ', expectedBinding: 'root-binding' }],
    ['create_named_workspace', { name: 'Release Notes', expectedBinding: 'root-binding' }],
    ['create_named_workspace', { name: 'Release Notes', expectedBinding: 'fresh-binding' }],
  ]);
  assert.deepEqual(session.state.workspace, moved);
});

test('partial named outcomes retain their native path and block another submit', async () => {
  for (const code of ['workspace_folder_created', 'workspace_creation_unconfirmed']) {
    const issue = { code, path: namedWorkspace.folder, message: 'Check the created folder.' };
    const calls = [];
    const session = createWorkspaceSession(async command => {
      calls.push(command);
      if (command === 'get_workspace_root') return namedRoot;
      if (command === 'list_workspaces') return [namedWorkspace];
      if (command === 'choose_workspace_folder') return { kind: 'cancelled' };
      if (command === 'open_workspace') return namedWorkspace;
      if (command === 'workspace_status') return emptyStatus;
      assert.equal(command, 'create_named_workspace');
      throw issue;
    });

    await session.openNamedCreation();
    await session.createNamedWorkspace('Release Notes');
    await session.createNamedWorkspace('Other');
    assert.equal(session.state.named.partial, true);
    assert.equal(session.state.named.canSubmit, false);
    assert.equal(session.state.named.error, issue);
    assert.equal(session.state.workspace, null);
    assert.deepEqual(calls, code === 'workspace_creation_unconfirmed'
      ? ['get_workspace_root', 'create_named_workspace', 'list_workspaces']
      : ['get_workspace_root', 'create_named_workspace']);

    assert.equal(session.cancelNamedCreation(), true);
    if (code === 'workspace_folder_created') await session.choose();
    else await session.loadWorkspaces();
    assert.equal(session.state.creationRecovery, issue);
    assert.equal(session.state.creationRecovery.path, namedWorkspace.folder);
    await session.openRegistered(namedWorkspace.id);
    assert.equal(session.state.creationRecovery, null);
  }
});

test('registry loss during submission invalidates the displayed binding until rechecked', async () => {
  for (const code of ['registry_missing', 'invalid_registry', 'registry_io']) {
    const rejection = { code, message: 'The workspace registry could not be read.' };
    const calls = [];
    const session = createWorkspaceSession(async command => {
      calls.push(command);
      if (command === 'get_workspace_root') return namedRoot;
      assert.equal(command, 'create_named_workspace');
      throw rejection;
    });

    await session.openNamedCreation();
    await session.createNamedWorkspace('Release Notes');
    assert.equal(session.state.named.root, null);
    assert.equal(session.state.named.error, rejection);
    await session.createNamedWorkspace('Release Notes');
    assert.deepEqual(calls, ['get_workspace_root', 'create_named_workspace']);

    await session.checkNamedRoot();
    assert.equal(session.state.named.root, namedRoot);
    assert.equal(session.state.named.canSubmit, true);
  }
});

test('picker cancellation, refusal, and failure retain the open workspace', async () => {
  const picks = [loaded(existing), { kind: 'cancelled' }, { kind: 'unmanagedNonempty' }, new Error('Access denied')];
  const session = createWorkspaceSession(async command => {
    if (command === 'workspace_status') return emptyStatus;
    const next = picks.shift();
    if (next instanceof Error) throw next;
    return next;
  });

  await session.choose();
  await session.choose();
  assert.equal(session.state.workspace?.id, 'existing');

  await session.choose();
  assert.equal(session.state.workspace?.id, 'existing');
  assert.match(session.state.notice, /Choose an empty folder/);
  assert.equal(session.state.review, null);

  await session.choose();
  assert.equal(session.state.workspace?.id, 'existing');
  assert.match(session.state.notice, /Access denied/);
});

test('canceling creation invalidates the pending review', async () => {
  const calls = [];
  const session = createWorkspaceSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'choose_workspace_folder') return review;
  });

  await session.choose();
  await session.cancelCreation();
  await session.confirmCreation();

  assert.equal(session.state.review, null);
  assert.equal(session.state.workspace, null);
  assert.deepEqual(calls.slice(1), [['cancel_workspace_creation', { selectionId: 'new-folder' }]]);
});

test('a rejected confirmation leaves the current workspace available', async () => {
  const picks = [loaded(existing), review];
  const session = createWorkspaceSession(async command => {
    if (command === 'choose_workspace_folder') return picks.shift();
    if (command === 'confirm_workspace_creation') throw new Error('The folder is no longer empty');
    return emptyStatus;
  });

  await session.choose();
  await session.choose();
  await session.confirmCreation();

  assert.equal(session.state.workspace?.id, 'existing');
  assert.match(session.state.notice, /no longer empty/);
  assert.equal(session.state.review, null);
});

test('an earlier workspace status cannot replace the current workspace rows or warnings', async () => {
  const picks = [loaded(existing), loaded(created)];
  const oldStatus = Promise.withResolvers();
  const session = createWorkspaceSession(async (command, args) => {
    if (command === 'choose_workspace_folder') return picks.shift();
    if (args.workspaceId === 'existing') return oldStatus.promise;
    return { rows: [{ id: 'new-repository' }], warnings: [] };
  });

  await session.choose();
  await session.choose();
  oldStatus.resolve({ rows: [{ id: 'old-repository', status: 'dirty' }], warnings: ['Old warning'] });
  await new Promise(resolve => setImmediate(resolve));

  assert.equal(session.state.workspace?.id, 'created');
  assert.deepEqual(session.state.rows, [{ id: 'new-repository' }]);
  assert.deepEqual(session.state.warnings, []);
  assert.deepEqual(session.state.recentAttention, []);
  assert.equal(session.state.loading, false);
});

const storageReview = { token: 'review-token', folder: 'D:\\Bare' };
const configured = { kind: 'verified', folder: storageReview.folder };

test('the Workspace Root setting uses independent commands and reloads after a failed save', async () => {
  const calls = [];
  const rootReview = { token: 'workspace-root-review', folder: namedRoot.folder };
  const absent = { kind: 'unconfigured' };
  let saved = absent;
  const root = createWorkspaceRootSession(async (command, args) => {
    calls.push([command, args]);
    if (command === 'get_workspace_root') return saved;
    if (command === 'choose_workspace_root') return rootReview;
    if (command === 'cancel_workspace_root') return;
    assert.equal(command, 'confirm_workspace_root');
    saved = namedRoot;
    throw { code: 'registry_io', message: 'Save could not be confirmed.' };
  });

  await root.load();
  await root.choose();
  await root.cancel();
  assert.deepEqual(root.state.status, absent);
  await root.choose();
  await root.confirm();

  assert.equal(root.state.status, namedRoot);
  assert.equal(root.state.review, null);
  assert.equal(root.state.error, 'Save could not be confirmed.');
  assert.deepEqual(calls, [
    ['get_workspace_root', undefined],
    ['choose_workspace_root', undefined],
    ['cancel_workspace_root', { token: rootReview.token }],
    ['choose_workspace_root', undefined],
    ['confirm_workspace_root', { token: rootReview.token }],
    ['get_workspace_root', undefined],
  ]);
});

test('a failed Workspace Root change preserves the rejected folder alongside the saved location', async () => {
  const issue = { asset: 'workspace_root', kind: 'missing', path: 'E:\\Proposed', message: 'Proposed folder vanished.' };
  let rejectedPick = true;
  const root = createWorkspaceRootSession(async command => {
    if (command === 'get_workspace_root') return namedRoot;
    if (command === 'choose_workspace_root' && rejectedPick) throw { message: 'Unable to choose folder.', issue };
    if (command === 'choose_workspace_root') return { token: 'proposed', folder: issue.path };
    assert.equal(command, 'confirm_workspace_root');
    throw { message: 'Unable to save folder.', issue };
  });

  await root.load();
  await root.choose();
  assert.equal(root.state.errorIssue, issue);
  assert.equal(root.state.status, namedRoot);

  rejectedPick = false;
  await root.choose();
  assert.equal(root.state.errorIssue, null);
  await root.confirm();
  assert.equal(root.state.errorIssue, issue);
  assert.equal(root.state.status, namedRoot);
  await root.load();
  assert.equal(root.state.errorIssue, null);
});

test('a folder selection needs explicit confirmation before it becomes the saved storage setting', async () => {
  let saved = { kind: 'unconfigured' };
  const confirmations = [];
  const invoke = async (command, args) => {
    if (command === 'get_bare_storage') return saved;
    if (command === 'choose_bare_storage') return storageReview;
    assert.equal(command, 'confirm_bare_storage');
    confirmations.push(args);
    saved = configured;
    return saved;
  };
  const storage = createStorageSession(invoke);
  await storage.load();
  await storage.choose();
  assert.deepEqual(storage.state.review, storageReview);
  assert.deepEqual(storage.state.status, { kind: 'unconfigured' });
  assert.deepEqual(confirmations, []);

  await Promise.all([storage.confirm(), storage.confirm()]);
  assert.deepEqual(confirmations, [{ token: storageReview.token }]);
  assert.equal(storage.state.review, null);
  const restarted = createStorageSession(invoke);
  await restarted.load();
  assert.deepEqual(restarted.state.status, configured);
});

test('canceling the picker or the review keeps the saved storage folder', async () => {
  const selections = [null, storageReview];
  const canceled = [];
  const storage = createStorageSession(async (command, args) => {
    if (command === 'get_bare_storage') return configured;
    if (command === 'choose_bare_storage') return selections.shift();
    assert.equal(command, 'cancel_bare_storage');
    canceled.push(args);
  });
  await storage.load();
  await storage.choose();
  assert.equal(storage.state.review, null);
  await storage.choose();
  await storage.cancel();
  await storage.confirm();
  assert.deepEqual(canceled, [{ token: storageReview.token }]);
  assert.deepEqual(storage.state.status, configured);
  assert.equal(storage.state.review, null);
});

test('a rejected storage confirmation discards the review and shows the failure alongside the prior setting', async () => {
  const failure = 'The selected directory has changed.';
  const storage = createStorageSession(async command => {
    if (command === 'get_bare_storage') return configured;
    if (command === 'choose_bare_storage') return { token: 'other-folder', folder: 'E:\\New' };
    assert.equal(command, 'confirm_bare_storage');
    throw { code: 'replaced', message: failure };
  });
  await storage.load();
  await storage.choose();
  await storage.confirm();
  assert.equal(storage.state.review, null);
  assert.equal(storage.state.error, failure);
  assert.deepEqual(storage.state.status, configured);
});

test('a later storage check remains authoritative after an older request or a retry', async () => {
  const first = Promise.withResolvers();
  const missing = { kind: 'unavailable', folder: 'D:\\Bare', detail: 'The saved folder is missing.' };
  const reads = [() => first.promise, () => missing, () => { throw new Error('Registry is busy.'); }, () => configured];
  const storage = createStorageSession(async command => {
    assert.equal(command, 'get_bare_storage');
    return reads.shift()();
  });
  const slow = storage.load();
  await storage.load();
  first.resolve(configured);
  await slow;
  assert.deepEqual(storage.state.status, missing);
  await storage.load();
  assert.equal(storage.state.status.folder, missing.folder);
  assert.equal(storage.state.error, 'Registry is busy.');
  await storage.load();
  assert.deepEqual(storage.state.status, configured);
  assert.equal(storage.state.error, '');
});

test('a stale confirmation shows the storage folder saved by another process and the confirmation error', async () => {
  const failure = 'Storage changed after the folder review.';
  const other = { kind: 'verified', folder: 'E:\\SavedElsewhere' };
  let saved = configured;
  const storage = createStorageSession(async command => {
    if (command === 'get_bare_storage') return saved;
    if (command === 'choose_bare_storage') return storageReview;
    assert.equal(command, 'confirm_bare_storage');
    throw new Error(failure);
  });
  await storage.load();
  await storage.choose();
  saved = other;
  await storage.confirm();
  assert.equal(storage.state.review, null);
  assert.deepEqual(storage.state.status, other);
  assert.equal(storage.state.error, failure);
});

test('when verification after a rejected save fails, both errors are visible and Check again can recover', async () => {
  const recovered = { kind: 'unconfigured' };
  const reads = [() => configured, () => { throw new Error('Registry temporarily unreadable.'); }, () => recovered];
  const storage = createStorageSession(async command => {
    if (command === 'get_bare_storage') return reads.shift()();
    if (command === 'choose_bare_storage') return storageReview;
    assert.equal(command, 'confirm_bare_storage');
    throw new Error('Storage changed after the folder review.');
  });
  await storage.load();
  await storage.choose();
  await storage.confirm();
  assert.equal(storage.state.readFailed, true);
  assert.match(storage.state.error, /Storage changed after the folder review/);
  assert.match(storage.state.error, /Registry temporarily unreadable/);
  assert.deepEqual(storage.state.status, configured);
  await storage.load();
  assert.equal(storage.state.readFailed, false);
  assert.equal(storage.state.error, '');
  assert.deepEqual(storage.state.status, recovered);
});
