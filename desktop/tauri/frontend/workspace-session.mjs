const nonemptyWarning = 'This folder contains files and could not be opened as a Bearforge workspace. Choose an empty folder for your workspace. Use Bearforge to clone your repositories into its managed storage, then add them to the workspace.';
const recentKey = 'bearforge.lastOpenedWorkspace';
const attentionStatuses = new Set(['dirty', 'missing', 'drift', 'error', 'unavailable']);

export function displayFolder(path) {
  return path.replace(/^\\\\\?\\UNC\\/i, '\\\\').replace(/^\\\\\?\\(?=[a-z]:\\)/i, '');
}

// Native diagnostics can name several verbatim Windows paths in one sentence.
export function displayPathMessage(message) {
  return message.replace(/\\\\\?\\(?:UNC\\|[a-z]:\\)/gi, displayFolder);
}

const issueTitles = {
  workspace: { missing: 'Workspace folder missing', replaced: 'Folder replaced', inaccessible: 'Folder inaccessible' },
  workspace_root: { missing: 'Workspace Root missing', replaced: 'Workspace Root replaced', inaccessible: 'Workspace Root inaccessible' },
  storage: { missing: 'Storage folder missing', replaced: 'Storage folder replaced', inaccessible: 'Storage folder inaccessible' },
  bare: {
    missing: 'Managed bare missing', replaced: 'Managed bare replaced', inaccessible: 'Managed bare inaccessible',
    invalid_git: 'Invalid managed bare repository', identity_unverified: 'Managed bare identity unverified',
  },
  checkout: {
    missing: 'Checkout missing', replaced: 'Managed checkout path occupied', inaccessible: 'Checkout inaccessible',
    invalid_git: 'Invalid checkout Git state', branch_changed: 'Branch changed',
    stale_registration: 'Git registration stale or invalid', registration_unverified: 'Git registration unverified',
    status_unavailable: 'Checkout status unavailable', checkout_occupied: 'Managed checkout path occupied',
  },
};

export function pathIssueTitle(issue) {
  return issueTitles[issue.asset]?.[issue.kind] ?? 'Path needs attention';
}

export function pathIssueSummary(issue, includePath = true) {
  const location = includePath && issue.path ? ` ${displayFolder(issue.path)}.` : '';
  return `${pathIssueTitle(issue)}.${location} ${issue.message}`;
}

export function workspaceLibrary(workspaces, query, lastOpenedId) {
  const term = query.trim().toLowerCase();
  return {
    results: term ? workspaces.filter(({ name, folder }) =>
      name.toLowerCase().includes(term) || displayFolder(folder).toLowerCase().includes(term)) : workspaces,
    workspaceCount: workspaces.length,
    worktreeCount: workspaces.reduce((total, workspace) => total + workspace.worktreeCount, 0),
    recent: term ? undefined : workspaces.find(({ id }) => id === lastOpenedId),
  };
}

export function needsAttention(row) {
  return attentionStatuses.has(row.status) || row.behind > 0;
}

function readRecent(storage) {
  try { return storage?.getItem(recentKey) || null; }
  catch { return null; }
}

export function messageFor(error, fallback) {
  if (typeof error === 'string' && error) return error;
  if (typeof error?.message === 'string' && error.message) return error.message;
  return fallback;
}

export function createWorkspaceSession(invoke, onChange = () => {}, storage, createRowChannel) {
  const state = {
    workspaces: [],
    lastOpenedId: readRecent(storage),
    recentAttention: [],
    listing: false,
    listError: '',
    listErrorCode: '',
    openingId: null,
    workspace: null,
    review: null,
    named: null,
    creationRecovery: null,
    notice: '',
    choosing: false,
    creating: false,
    get workspaceActionPending() {
      return this.choosing || this.creating || this.review !== null || this.named !== null;
    },
    loading: false,
    statusError: '',
    workspaceIssue: null,
    storageIssue: null,
    get detailIssue() {
      return this.loading ? null : (this.workspaceIssue || this.storageIssue);
    },
    rows: [],
    warnings: [],
  };
  let listRequest = 0;
  let openRequest = 0;
  let statusRequest = 0;
  let activeStatus = null;
  let statusFolder;
  let statusStart = Promise.resolve();
  let observationRequest = 0;
  const latestFolders = new Map();

  function withIssue(workspace, issue) {
    if ((workspace.issue ?? null) === issue) return workspace;
    const { issue: previousIssue, ...saved } = workspace;
    return issue ? { ...saved, issue } : saved;
  }

  function workspaceSummary({ id, name, folder }) {
    return { id, name, folder };
  }

  function rememberWorkspace(workspaceId, issue, workspace, verifiedOrder, requestOrder) {
    const previous = latestFolders.get(workspaceId);
    if (previous) {
      const older = Number.isSafeInteger(verifiedOrder) && Number.isSafeInteger(previous.verifiedOrder)
        ? verifiedOrder < previous.verifiedOrder
        : requestOrder < previous.requestOrder;
      if (older) return false;
    }
    latestFolders.set(workspaceId, {
      issue, workspace: workspace ?? previous?.workspace, verifiedOrder, requestOrder,
    });
    return true;
  }

  function workspaceCard(card, { workspace, issue }) {
    const changed = workspace && (workspace.folder !== card.folder || workspace.name !== card.name);
    return withIssue(changed ? { ...card, ...workspace } : card, issue);
  }

  function recordWorkspaceIssue(workspaceId, issue, workspace, verifiedOrder, requestOrder) {
    const previous = latestFolders.get(workspaceId)?.workspace;
    if (!workspace && issue?.asset === 'workspace' && issue.path && previous) {
      workspace = { ...previous, folder: issue.path };
    }
    if (!rememberWorkspace(workspaceId, issue, workspace, verifiedOrder, requestOrder)) return false;
    const saved = latestFolders.get(workspaceId);
    state.workspaces = state.workspaces.map(card => card.id === workspaceId ? workspaceCard(card, saved) : card);
    if (state.workspace?.id === workspaceId) {
      if (workspace) state.workspace = workspace;
      state.workspaceIssue = issue;
    }
    return true;
  }

  function observeListedWorkspace(card, requestOrder) {
    const prior = latestFolders.get(card.id);
    const accepted = rememberWorkspace(card.id, card.issue ?? null, workspaceSummary(card), card.workspaceObservation, requestOrder);
    const saved = latestFolders.get(card.id);
    const updated = workspaceCard(listedCard(card), saved);
    if (accepted && state.lastOpenedId === card.id && (saved.issue ||
      (prior?.workspace && prior.workspace.folder !== saved.workspace.folder))) {
      state.recentAttention = [];
    }
    if (accepted && state.workspace?.id === card.id) {
      const folderChanged = saved.workspace.folder !== state.workspace.folder;
      const previousIssue = state.workspaceIssue;
      const newerStatus = statusStillNewer(saved);
      if (!newerStatus || !folderChanged) state.workspace = saved.workspace;
      if (!newerStatus) state.workspaceIssue = saved.issue;
      if (!newerStatus && (folderChanged || saved.issue)) {
        invalidateStatus();
        state.loading = false;
        if (folderChanged) state.statusError = '';
        state.storageIssue = null;
        state.rows = [];
        state.warnings = [];
      }
      return { card: updated, refresh: !newerStatus && !saved.issue &&
        (folderChanged || (!!previousIssue && !state.loading && !state.statusError)) };
    }
    return { card: updated, refresh: false };
  }

  function listedCard(card) {
    if (!Object.hasOwn(card, 'workspaceObservation')) return card;
    const { workspaceObservation, ...workspace } = card;
    return workspace;
  }

  function statusStillNewer(latest) {
    if (!statusFolder) return false;
    const { verifiedOrder, requestOrder } = statusFolder;
    if (Number.isSafeInteger(verifiedOrder) && Number.isSafeInteger(latest.verifiedOrder)) {
      return verifiedOrder > latest.verifiedOrder;
    }
    return requestOrder > latest.requestOrder;
  }

  async function loadWorkspaces() {
    const request = ++listRequest;
    const requestOrder = ++observationRequest;
    state.listing = true;
    state.listError = '';
    state.listErrorCode = '';
    onChange();
    try {
      const workspaces = await invoke('list_workspaces');
      if (request === listRequest) {
        const observations = workspaces.map(workspace => observeListedWorkspace(workspace, requestOrder));
        state.workspaces = observations.map(({ card }) => card);
        if (observations.some(result => result.refresh)) void refresh();
      }
    } catch (error) {
      if (request === listRequest) {
        state.workspaces = [];
        state.listError = messageFor(error, 'Could not read saved workspaces.');
        state.listErrorCode = error?.code ?? '';
      }
    } finally {
      if (request === listRequest) {
        state.listing = false;
        onChange();
      }
    }
  }

  function cancelStatus(requestId) {
    void invoke('cancel_workspace_status', { requestId }).catch(() => {});
  }

  function invalidateStatus() {
    ++statusRequest;
    if (activeStatus !== null) cancelStatus(activeStatus);
    activeStatus = null;
    statusFolder = undefined;
  }

  async function refresh() {
    if (!state.workspace) return;
    invalidateStatus();
    const request = statusRequest;
    const requestOrder = ++observationRequest;
    const workspaceId = state.workspace.id;
    const previousFolder = latestFolders.get(workspaceId);
    state.loading = true;
    state.statusError = '';
    state.rows = [];
    state.warnings = [];
    onChange();
    try {
      // Serialize token allocation so a delayed start cannot supersede a newer scan.
      const start = statusStart.then(() =>
        request === statusRequest ? invoke('begin_workspace_status') : null);
      statusStart = start.catch(() => {});
      const requestId = await start;
      if (request !== statusRequest) {
        if (requestId !== null) cancelStatus(requestId);
        return;
      }
      activeStatus = requestId;
      const onRow = createRowChannel(event => {
        if (request !== statusRequest || activeStatus !== requestId) return;
        if (event.kind === 'workspace') {
          statusFolder = { workspace: workspaceSummary(event.workspace), verifiedOrder: event.workspaceObservation, requestOrder };
          return;
        }
        if (event.kind !== 'row' || !statusFolder) return;
        const latest = latestFolders.get(workspaceId);
        if (latest?.issue && !statusStillNewer(latest)) return;
        if (statusFolder.workspace.folder !== state.workspace.folder) return;
        const { row } = event;
        state.rows = [...state.rows.filter(previous => previous.id !== row.id), row];
        onChange();
      });
      const result = await invoke('workspace_status', { workspaceId, requestId, onRow });
      if (request !== statusRequest) return;
      const workspace = result.workspace && workspaceSummary(result.workspace);
      const accepted = recordWorkspaceIssue(workspaceId, null, workspace, result.workspaceObservation, requestOrder);
      if (!accepted && (state.workspaceIssue || (workspace && workspace.folder !== state.workspace.folder))) {
        state.rows = [];
        state.storageIssue = null;
        state.recentAttention = [];
        return;
      }
      statusFolder = { workspace: workspace ?? state.workspace, verifiedOrder: result.workspaceObservation, requestOrder };
      state.rows = result.rows;
      state.warnings = result.warnings;
      state.storageIssue = result.storageIssue ?? null;
      state.recentAttention = result.rows.filter(needsAttention);
    } catch (error) {
      if (request !== statusRequest) return;
      state.rows = [];
      state.warnings = [];
      state.storageIssue = null;
      state.recentAttention = [];
      if (error?.issue) {
        recordWorkspaceIssue(workspaceId, error.issue, null, error.workspaceObservation, requestOrder);
      } else {
        if (latestFolders.get(workspaceId) === previousFolder) state.workspaceIssue = null;
        state.statusError = messageFor(error, 'Refresh to try again.');
      }
    } finally {
      if (request === statusRequest) {
        activeStatus = null;
        state.loading = false;
        onChange();
      }
    }
  }

  function open(workspace, requestOrder = ++observationRequest) {
    const summary = workspaceSummary(workspace);
    recordWorkspaceIssue(workspace.id, null, summary, workspace.workspaceObservation, requestOrder);
    const latest = latestFolders.get(workspace.id);
    if (latest.issue) return;
    state.workspace = latest.workspace ?? summary;
    const recoveryPath = state.creationRecovery?.path ?? state.creationRecovery?.issue?.path;
    if (recoveryPath && displayFolder(recoveryPath) === displayFolder(state.workspace.folder)) {
      state.creationRecovery = null;
    }
    state.lastOpenedId = workspace.id;
    state.recentAttention = [];
    state.workspaceIssue = latest.issue;
    state.storageIssue = null;
    try { storage?.setItem(recentKey, workspace.id); }
    catch { /* Preserve the recent workspace for this session. */ }
    state.rows = [];
    state.warnings = [];
    state.notice = '';
    void refresh();
  }

  async function openRegistered(workspaceId) {
    if (state.workspaceActionPending) return;
    const request = ++openRequest;
    const requestOrder = ++observationRequest;
    invalidateStatus();
    state.loading = false;
    state.openingId = workspaceId;
    state.notice = '';
    onChange();
    try {
      const workspace = await invoke('open_workspace', { workspaceId });
      if (request === openRequest) open(workspace, requestOrder);
    } catch (error) {
      if (request === openRequest) {
        if (error?.issue && !recordWorkspaceIssue(workspaceId, error.issue, null, error.workspaceObservation, requestOrder)) return;
        state.notice = messageFor(error, 'Could not open this workspace.');
        if (workspaceId === state.lastOpenedId) state.recentAttention = [];
      }
    } finally {
      if (request === openRequest) {
        state.openingId = null;
        onChange();
      }
    }
  }

  function closeWorkspace() {
    ++openRequest;
    invalidateStatus();
    state.openingId = null;
    state.workspace = null;
    state.loading = false;
    state.statusError = '';
    state.workspaceIssue = null;
    state.storageIssue = null;
    state.rows = [];
    state.warnings = [];
    state.notice = '';
    onChange();
  }

  function forgetWorkspace(workspaceId) {
    // Older library reads and streamed rows must not bring back a removed
    // workspace, even if the post-operation refresh fails.
    ++listRequest;
    state.listing = false;
    state.workspaces = state.workspaces.filter(item => item.id !== workspaceId);
    latestFolders.delete(workspaceId);
    if (state.lastOpenedId === workspaceId) {
      state.lastOpenedId = null;
      state.recentAttention = [];
      try { storage?.removeItem(recentKey); }
      catch { /* The removed workspace stays cleared in this session. */ }
    }
    if (state.workspace?.id === workspaceId || state.openingId === workspaceId) closeWorkspace();
    else onChange();
  }

  async function choose() {
    if (state.workspaceActionPending || state.openingId) return;
    state.choosing = true;
    onChange();
    try {
      const selection = await invoke('choose_workspace_folder');
      switch (selection.kind) {
        case 'cancelled':
          break;
        case 'managed':
          open(selection.workspace);
          break;
        case 'empty':
          state.notice = '';
          state.review = selection;
          break;
        case 'unmanagedNonempty':
          state.notice = nonemptyWarning;
          break;
        default:
          state.notice = 'Could not inspect this folder. Choose it again.';
      }
    } catch (error) {
      state.notice = messageFor(error, 'Could not inspect this folder. Choose it again.');
    } finally {
      state.choosing = false;
      onChange();
    }
  }

  async function confirmCreation() {
    if (!state.review || state.creating) return;
    const { selectionId } = state.review;
    state.creating = true;
    onChange();
    try {
      const workspace = await invoke('confirm_workspace_creation', { selectionId });
      open(workspace);
    } catch (error) {
      state.notice = messageFor(error, 'Could not create a workspace. Choose the folder again.');
    } finally {
      state.creating = false;
      state.review = null;
      onChange();
    }
  }

  async function cancelCreation() {
    if (!state.review || state.creating) return;
    const { selectionId } = state.review;
    state.review = null;
    state.choosing = true;
    onChange();
    try {
      await invoke('cancel_workspace_creation', { selectionId });
    } catch (error) {
      state.notice = messageFor(error, 'Choose a folder to start a new review.');
    } finally {
      state.choosing = false;
      onChange();
    }
  }

  async function checkNamedRoot() {
    const named = state.named;
    if (!named || named.checking || named.saving || named.partial) return;
    named.root = null;
    named.error = null;
    named.checking = true;
    onChange();
    try {
      named.root = await invoke('get_workspace_root');
    } catch (error) {
      named.error = error;
    } finally {
      named.checking = false;
      if (state.named === named) onChange();
    }
  }

  function openNamedCreation() {
    if (state.workspaceActionPending || state.openingId) return;
    state.notice = '';
    state.named = {
      root: null,
      error: null,
      checking: false,
      saving: false,
      get partial() {
        return this.error?.code === 'workspace_folder_created' || this.error?.code === 'workspace_creation_unconfirmed';
      },
      get canSubmit() {
        return !this.checking && !this.saving && !this.partial &&
          this.root?.kind === 'verified' && typeof this.root.binding === 'string' && this.root.binding !== '';
      },
    };
    return checkNamedRoot();
  }

  function cancelNamedCreation() {
    if (!state.named || state.named.saving) return false;
    state.named = null;
    onChange();
    return true;
  }

  async function createNamedWorkspace(name) {
    const named = state.named;
    if (!named?.canSubmit) return;
    const expectedBinding = named.root.binding;
    named.error = null;
    named.saving = true;
    onChange();
    let workspace;
    try {
      workspace = await invoke('create_named_workspace', { name, expectedBinding });
    } catch (error) {
      named.error = error;
      if (['stale_workspace_root', 'workspace_root_unconfigured', 'workspace_root_conflict',
        'registry_missing', 'invalid_registry', 'registry_io'].includes(error?.code) ||
          error?.issue?.asset === 'workspace_root') {
        named.root = null;
      }
      if (named.partial) state.creationRecovery = error;
    } finally {
      named.saving = false;
    }
    if (workspace) {
      state.named = null;
      open(workspace);
      void loadWorkspaces();
    } else if (named.error?.code === 'workspace_creation_unconfirmed') {
      void loadWorkspaces();
    }
    onChange();
  }

  function dismissNotice() {
    state.notice = '';
    onChange();
  }

  function dismissCreationRecovery() {
    state.creationRecovery = null;
    onChange();
  }

  return {
    state, dismissNotice, dismissCreationRecovery, loadWorkspaces, openRegistered, closeWorkspace, forgetWorkspace, choose, confirmCreation, cancelCreation,
    openNamedCreation, cancelNamedCreation, checkNamedRoot, createNamedWorkspace, refresh,
  };
}
