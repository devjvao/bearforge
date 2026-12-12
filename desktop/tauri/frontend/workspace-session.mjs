const nonemptyWarning = 'This folder contains files and could not be opened as a Bearforge workspace. Choose an empty folder for your workspace. Use Bearforge to clone your repositories into its managed storage, then add them to the workspace.';
const recentKey = 'bearforge.lastOpenedWorkspace';
const attentionStatuses = new Set(['dirty', 'missing', 'drift', 'error', 'unavailable']);

export function displayFolder(path) {
  return path.replace(/^\\\\\?\\UNC\\/i, '\\\\').replace(/^\\\\\?\\(?=[a-z]:\\)/i, '');
}

const issueTitles = {
  workspace: { missing: 'Workspace folder missing', replaced: 'Folder replaced', inaccessible: 'Folder inaccessible' },
  storage: { missing: 'Storage folder missing', replaced: 'Storage folder replaced', inaccessible: 'Storage folder inaccessible' },
  bare: { missing: 'Managed bare missing', replaced: 'Managed bare replaced', inaccessible: 'Managed bare inaccessible', invalid_git: 'Invalid managed bare repository' },
  checkout: {
    missing: 'Checkout missing', replaced: 'Managed checkout path occupied', inaccessible: 'Checkout inaccessible',
    invalid_git: 'Invalid checkout Git state', branch_changed: 'Branch changed',
    stale_registration: 'Git registration stale or invalid', checkout_occupied: 'Managed checkout path occupied',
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
    notice: '',
    choosing: false,
    creating: false,
    loading: false,
    statusError: '',
    workspaceIssue: null,
    storageIssue: null,
    rows: [],
    warnings: [],
  };
  let listRequest = 0;
  let openRequest = 0;
  let statusRequest = 0;
  let activeStatus = null;
  let statusStart = Promise.resolve();
  const newerWorkspaceIssues = new Map();

  function withIssue(workspace, issue) {
    if ((workspace.issue ?? null) === issue) return workspace;
    const { issue: previousIssue, ...saved } = workspace;
    return issue ? { ...saved, issue } : saved;
  }

  function recordWorkspaceIssue(workspaceId, issue) {
    if (state.listing) newerWorkspaceIssues.set(workspaceId, issue);
    const current = state.workspaces.find(workspace => workspace.id === workspaceId);
    if (current && (current.issue ?? null) !== issue) {
      state.workspaces = state.workspaces.map(workspace => workspace === current ? withIssue(workspace, issue) : workspace);
    }
  }

  async function loadWorkspaces() {
    const request = ++listRequest;
    newerWorkspaceIssues.clear();
    state.listing = true;
    state.listError = '';
    state.listErrorCode = '';
    onChange();
    try {
      const workspaces = await invoke('list_workspaces');
      if (request === listRequest) {
        state.workspaces = workspaces.map(workspace => newerWorkspaceIssues.has(workspace.id)
          ? withIssue(workspace, newerWorkspaceIssues.get(workspace.id)) : workspace);
      }
    } catch (error) {
      if (request === listRequest) {
        state.listError = messageFor(error, 'Could not read saved workspaces.');
        state.listErrorCode = error?.code ?? '';
      }
    } finally {
      if (request === listRequest) {
        newerWorkspaceIssues.clear();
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
  }

  async function refresh() {
    if (!state.workspace) return;
    invalidateStatus();
    const request = statusRequest;
    const workspaceId = state.workspace.id;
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
      const onRow = createRowChannel(row => {
        if (request !== statusRequest || activeStatus !== requestId) return;
        state.rows = [...state.rows.filter(previous => previous.id !== row.id), row];
        onChange();
      });
      const result = await invoke('workspace_status', { workspaceId, requestId, onRow });
      if (request !== statusRequest) return;
      state.rows = result.rows;
      state.warnings = result.warnings;
      state.workspaceIssue = null;
      state.storageIssue = result.storageIssue ?? null;
      recordWorkspaceIssue(workspaceId, null);
      state.recentAttention = result.rows.filter(needsAttention);
    } catch (error) {
      if (request !== statusRequest) return;
      state.statusError = messageFor(error, 'Refresh to try again.');
      state.workspaceIssue = error?.issue ?? null;
      state.storageIssue = null;
      if (state.workspaceIssue) recordWorkspaceIssue(workspaceId, state.workspaceIssue);
      state.recentAttention = [];
    } finally {
      if (request === statusRequest) {
        activeStatus = null;
        state.loading = false;
        onChange();
      }
    }
  }

  function open(workspace) {
    state.workspace = workspace;
    state.lastOpenedId = workspace.id;
    state.recentAttention = [];
    state.workspaceIssue = null;
    state.storageIssue = null;
    recordWorkspaceIssue(workspace.id, null);
    try { storage?.setItem(recentKey, workspace.id); }
    catch { /* Preserve the recent workspace for this session. */ }
    state.rows = [];
    state.warnings = [];
    state.notice = '';
    void refresh();
  }

  async function openRegistered(workspaceId) {
    if (state.choosing || state.creating || state.review) return;
    const request = ++openRequest;
    invalidateStatus();
    state.loading = false;
    state.openingId = workspaceId;
    state.notice = '';
    onChange();
    try {
      const workspace = await invoke('open_workspace', { workspaceId });
      if (request === openRequest) open(workspace);
    } catch (error) {
      if (request === openRequest) {
        state.notice = messageFor(error, 'Could not open this workspace.');
        if (error?.issue) recordWorkspaceIssue(workspaceId, error.issue);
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

  async function choose() {
    if (state.choosing || state.creating || state.review || state.openingId) return;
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

  function dismissNotice() {
    state.notice = '';
    onChange();
  }

  return { state, dismissNotice, loadWorkspaces, openRegistered, closeWorkspace, choose, confirmCreation, cancelCreation, refresh };
}
