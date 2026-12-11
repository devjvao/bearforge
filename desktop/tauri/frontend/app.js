import './vendor/web-awesome.js';
import { createConnectionsSession } from './connections-session.mjs';
import { bindConnectionsView } from './connections-view.mjs';
import { createPullRequestSession } from './pull-requests-session.mjs';
import { bindPullRequestsView } from './pull-requests-view.mjs';
import { createImportSession } from './import-session.mjs';
import { bindImportView } from './import-view.mjs';
import { createCloneSession } from './clone-session.mjs';
import { bindCloneView } from './clone-view.mjs';
import { bindRecoveryView } from './recovery-view.mjs';
import { createWorktreeAddSession } from './worktree-add-session.mjs';
import { bindWorktreeAddView } from './worktree-add-view.mjs';
import { createStorageSession } from './storage-session.mjs';
import { loadRepositoryLibrary, setRepositoryWorkspaceOpener } from './repository-library.mjs';
import { createWorkspaceSession, displayFolder, messageFor, needsAttention, workspaceLibrary } from './workspace-session.mjs';

const elements = Object.fromEntries([...document.querySelectorAll('[id]')].map(element => [element.id, element]));
const dialog = elements['workspace-confirmation'];
const storageDialog = elements['storage-confirmation'];
const search = elements['workspace-search'];
const preferences = {
  getItem: key => window.localStorage.getItem(key),
  setItem: (key, value) => window.localStorage.setItem(key, value),
};
const invoke = (command, args) => window.__TAURI__.core.invoke(command, args);
const session = createWorkspaceSession(invoke, render, preferences,
  onRow => new window.__TAURI__.core.Channel(onRow));
const storage = createStorageSession(invoke, render);
const connections = createConnectionsSession(invoke, render);
const credentialStorageLimitation = async () => {
  try { return await invoke('credential_storage_limitation'); }
  catch (error) { return messageFor(error, 'Could not check whether saved connections are supported.'); }
};
const { renderConnections, openAdd } = bindConnectionsView(elements, connections, credentialStorageLimitation);
const clones = createCloneSession(invoke, render, () => Promise.all([loadRepositoryLibrary(), connections.load()]));
const prs = createPullRequestSession(invoke, render);
const renderPullRequests = bindPullRequestsView(elements, prs, connections, () => navigate('connections'));
const imports = createImportSession(invoke, render, () =>
  Promise.all([loadRepositoryLibrary(), connections.load()])
);
const renderImport = bindImportView(elements, imports, connections, () => navigate('connections'));
const additions = createWorktreeAddSession(invoke, render, async (workspaceId, repositoryId, succeeded) => {
  await Promise.all([
    session.loadWorkspaces(),
    loadRepositoryLibrary(),
    session.state.workspace?.id === workspaceId ? session.refresh() : undefined,
  ]);
  if (succeeded && session.state.workspace?.id === workspaceId && session.state.rows.some(row => row.id === repositoryId)) {
    attentionOnly = false;
    selectedRepositoryId = repositoryId;
    render();
  }
});
const recovery = bindRecoveryView(elements, clones, additions, imports, session);
const renderAdd = bindWorktreeAddView(elements, additions, () => navigate('repositories'));
const renderClone = bindCloneView(elements, clones, storage, openAdd);
const statuses = {
  clean: ['Clean', 'success'],
  dirty: ['Modified', 'warning'],
  behind: ['Behind', 'warning'],
  missing: ['Checkout missing', 'danger'],
  drift: ['Branch changed', 'brand'],
  error: ['Unreadable', 'danger'],
  unavailable: ['Unavailable', 'neutral'],
};
const views = [
  ['workspaces', 'workspaces-title'],
  ['detail', 'workspace-title'],
  ['repositories', 'repositories-title'],
  ['connections', 'connections-title'],
  ['settings', 'settings-title'],
];

let page = 'workspaces';
const settingsSections = ['storage', 'operations'];
let settingsSection = 'storage';
let layout = 'grid';
let visibleView;
let shownWorkspaces;
let shownSearch;
let shownAttentionRows;
let shownWorkspaceId;
let shownRows;
let shownAttention;
let attentionOnly = false;
let selectedRepositoryId;
let preferredWorktree;

function appendCell(row, value, header = false) {
  const element = document.createElement(header ? 'th' : 'td');
  element.setAttribute('role', header ? 'rowheader' : 'cell');
  if (header) element.scope = 'row';
  if (typeof value === 'string') element.textContent = value;
  else element.append(value);
  row.append(element);
  return element;
}

function textButton(text, action) {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'row-button';
  button.textContent = text;
  button.addEventListener('click', action);
  return button;
}

function code(text) {
  const label = document.createElement('code');
  label.textContent = text;
  return label;
}

function label(text, className) {
  const element = document.createElement('span');
  element.className = className;
  element.textContent = text;
  return element;
}

function icon(name) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  const image = document.createElementNS(svg.namespaceURI, 'use');
  svg.setAttribute('class', 'i');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('width', '16');
  svg.setAttribute('height', '16');
  image.setAttribute('href', '#icon-' + name);
  svg.append(image);
  return svg;
}

function plural(count, singular) {
  return count + ' ' + singular + (count === 1 ? '' : 's');
}

function worktreeLabel(count) {
  return plural(count, 'worktree');
}

function renderWorkspaceCard(workspace) {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'workcard';
  button.dataset.workspace = workspace.id;
  button.addEventListener('click', () => openWorkspace(workspace.id));

  const title = label('', 'card-title');
  const folder = label('', 'folder-icon');
  folder.append(icon('folder'));
  title.append(folder, label(workspace.name, 'card-name'), icon('out'));
  const count = label('', 'card-meta');
  count.append(icon('branch'), worktreeLabel(workspace.worktreeCount));
  button.append(title, label(displayFolder(workspace.folder), 'card-path mono'), count);
  return button;
}

function statusKey(row) {
  if (row.status === 'clean' && row.behind > 0) return 'behind';
  return Object.hasOwn(statuses, row.status) ? row.status : 'unavailable';
}

function attentionSummary(row) {
  if (row.status === 'clean' && row.behind > 0) {
    return plural(row.behind, 'commit') + ' behind tracking branch';
  }
  if (row.status === 'dirty' && row.detail) return row.detail;
  return statuses[statusKey(row)][0];
}

function renderWorkspaceLabel(element, value) {
  element.textContent = value;
  element.title = value;
}

function renderRecentWorkspace(state, recent) {
  elements['workspace-feature'].hidden = !recent;
  elements['last-opened'].hidden = !recent;
  elements['workspace-attention'].hidden = !recent || !state.recentAttention.length;
  if (!recent) return;
  renderWorkspaceLabel(elements['last-opened-name'], recent.name);
  renderWorkspaceLabel(elements['last-opened-path'], displayFolder(recent.folder));
  elements['last-opened-count'].textContent = worktreeLabel(recent.worktreeCount);
  elements['open-last-workspace'].disabled = !!state.openingId;

  if (shownAttentionRows !== state.recentAttention) {
    shownAttentionRows = state.recentAttention;
    elements['workspace-attention-list'].replaceChildren(...state.recentAttention.slice(0, 3).map(row => {
      const button = document.createElement('button');
      button.type = 'button';
      button.className = 'attention-row';
      button.dataset.status = statusKey(row);
      button.addEventListener('click', () => openWorkspace(recent.id, row.id));
      const signal = label('', 'signal');
      signal.append(icon('branch'));
      const text = document.createElement('span');
      text.append(label(row.id, 'row-main'), label(attentionSummary(row), 'row-info'));
      button.append(signal, text, icon('chevron'));
      return button;
    }));
  }
  for (const button of elements['workspace-attention-list'].children) button.disabled = !!state.openingId;
}

function renderWorkspaceList(state) {
  const query = search.value.trim();
  const { results, workspaceCount, worktreeCount, recent } = workspaceLibrary(state.workspaces, query, state.lastOpenedId);
  const list = elements['workspace-list'];
  if (shownWorkspaces !== state.workspaces || shownSearch !== query) {
    shownWorkspaces = state.workspaces;
    shownSearch = query;
    list.replaceChildren(...results.map(renderWorkspaceCard));
  }
  for (const button of list.children) button.disabled = button.dataset.workspace === state.openingId;
  list.hidden = results.length === 0;
  list.classList.toggle('list', layout === 'list');
  list.setAttribute('aria-busy', String(state.listing));
  elements['layout-grid'].setAttribute('aria-pressed', String(layout === 'grid'));
  elements['layout-list'].setAttribute('aria-pressed', String(layout === 'list'));
  elements['workspace-summary'].textContent = !workspaceCount && (state.listing || state.listError) ? ''
    : plural(workspaceCount, 'saved workspace') + ' · ' + worktreeLabel(worktreeCount);
  elements['workspace-library-title'].textContent = query ? 'Search results' : 'Workspace library';
  elements['workspace-library-count'].textContent = !workspaceCount && (state.listing || state.listError) ? '' : results.length;
  elements['workspace-list-state'].hidden = results.length > 0 || !!state.listError;
  elements['workspace-list-state'].textContent = state.listing ? 'Reading saved workspaces…'
    : query ? 'No saved workspace matches your search.' : 'Add a workspace to get started.';
  elements['workspace-list-error'].hidden = !state.listError;
  elements['workspace-list-error-message'].textContent = state.listError;
  renderRecentWorkspace(state, recent);
}

function setBadge(badge, row) {
  const status = statusKey(row);
  const [text, variant] = statuses[status];
  badge.dataset.status = status;
  badge.setAttribute('variant', variant);
  badge.textContent = text;
}

function renderRepositoryDetails(rows) {
  const item = rows.find(row => row.id === selectedRepositoryId);
  elements['repository-details'].hidden = !item;
  if (!item) return;

  elements['detail-title'].textContent = item.id;
  elements['detail-description'].textContent = item.detail ?? '';
  elements['detail-description'].hidden = !item.detail;
  elements['detail-branch'].textContent = item.branch || '—';
  elements['detail-head'].textContent = item.head || '—';
  elements['detail-folder'].textContent = item.folder ? displayFolder(item.folder) : '—';
  setBadge(elements['detail-status'], item);
  for (const row of elements['repository-rows'].rows) {
    const selected = row.dataset.repository === selectedRepositoryId;
    row.classList.toggle('selected', selected);
    row.querySelector('button').setAttribute('aria-pressed', String(selected));
  }
}

function renderRepositories(state) {
  const filtered = attentionOnly ? state.rows.filter(needsAttention) : state.rows;
  if (shownRows !== state.rows || shownAttention !== attentionOnly) {
    const previous = new Map((shownRows ?? []).map(item => [item.id, item]));
    const body = elements['repository-rows'];
    const existing = new Map([...body.rows].map(row => [row.dataset.repository, row]));
    const focused = body.contains(document.activeElement) ? document.activeElement : null;
    shownRows = state.rows;
    shownAttention = attentionOnly;
    for (const [index, item] of filtered.entries()) {
      let row = existing.get(item.id);
      if (row) {
        existing.delete(item.id);
        if (previous.get(item.id) !== item) {
          row.cells[1].firstElementChild.textContent = item.branch || '—';
          setBadge(row.cells[2].firstElementChild, item);
        }
      } else {
        row = document.createElement('tr');
        row.setAttribute('role', 'row');
        row.dataset.repository = item.id;
        const button = textButton(item.id, () => {
          selectedRepositoryId = item.id;
          render();
        });
        appendCell(row, button, true);
        appendCell(row, code(item.branch || '—'));
        const status = document.createElement('wa-badge');
        setBadge(status, item);
        appendCell(row, status);
      }
      const current = body.rows[index];
      if (current !== row) body.insertBefore(row, current ?? null);
    }
    for (const row of existing.values()) row.remove();
    if (focused?.isConnected && document.activeElement !== focused) focused.focus({preventScroll:true});
  }
  if (preferredWorktree?.workspaceId === state.workspace.id && !state.openingId) {
    if (filtered.some(item => item.id === preferredWorktree.repositoryId)) {
      selectedRepositoryId = preferredWorktree.repositoryId;
      preferredWorktree = undefined;
    } else if (!state.loading) {
      preferredWorktree = undefined;
    }
  }
  if (!selectedRepositoryId || (!state.loading && !filtered.some(item => item.id === selectedRepositoryId))) {
    selectedRepositoryId = filtered[0]?.id;
  }
  renderRepositoryDetails(filtered);
  elements['worktree-list'].hidden = filtered.length === 0;
  elements['worktree-list'].setAttribute('aria-busy', String(state.loading));
  elements['worktree-count'].textContent = state.rows.length ? String(state.rows.length) : '';
  elements.filters.hidden = state.rows.length === 0;
  elements['show-all'].setAttribute('aria-pressed', String(!attentionOnly));
  elements['show-attention'].setAttribute('aria-pressed', String(attentionOnly));

  elements['empty-title'].hidden = filtered.length > 0 || !!state.statusError;
  elements['empty-title'].textContent = state.loading ? 'Reading workspace status…'
    : attentionOnly ? 'No worktrees need attention.' : 'This workspace has no worktrees.';
}

function renderStorage() {
  const { status, loading, phase, readFailed, error, review } = storage.state;
  const busy = phase !== 'idle' || !!review;
  for (const section of settingsSections) {
    const selected = settingsSection === section;
    const tab = elements['settings-' + section];
    tab.setAttribute('aria-pressed', String(selected));
    tab.disabled = busy;
    elements[section + '-panel'].hidden = !selected;
  }
  elements['storage-description'].textContent = loading ? 'Checking the storage location…'
    : readFailed ? 'Could not verify the saved location.'
    : status?.kind === 'verified' ? 'Verified location'
    : status?.kind === 'unavailable' ? 'Storage unavailable'
    : 'Choose an empty local folder for managed bare repositories.';
  elements['storage-folder'].hidden = !status?.folder;
  elements['storage-folder'].textContent = status?.folder ? displayFolder(status.folder) : '';
  elements['storage-detail'].hidden = !status?.detail || readFailed;
  elements['storage-detail'].textContent = status?.detail || '';
  elements['storage-error'].hidden = !error;
  elements['storage-error'].textContent = error;
  const choose = elements['choose-storage'];
  choose.textContent = phase === 'choosing' ? 'Choosing…' : status?.folder ? 'Change location' : 'Choose location';
  choose.disabled = busy || loading || readFailed || !status;
  elements['recheck-storage'].hidden = !status?.folder && !readFailed && !error;
  elements['recheck-storage'].disabled = busy || loading;

  if (review) {
    elements['storage-review-path'].textContent = displayFolder(review.folder);
    elements['confirm-storage'].textContent = phase === 'saving' ? 'Saving…' : 'Save location';
    elements['confirm-storage'].disabled = phase !== 'idle';
    elements['cancel-storage'].disabled = phase !== 'idle';
    if (!storageDialog.open) storageDialog.showModal();
  } else if (storageDialog.open) {
    storageDialog.close();
    if (choose.disabled) elements['recheck-storage'].focus();
    else choose.focus();
  }
}

function renderRepositoryStorage() {
  const { status, loading, readFailed } = storage.state;
  const needsSetup = readFailed || status?.kind === 'unconfigured' || status?.kind === 'unavailable';
  const checking = loading || (!status && !readFailed);
  elements['clone-repository'].disabled = checking || (!needsSetup && recovery.busy());
  elements['import-repositories'].disabled = checking || (!needsSetup && (connections.state.loading || recovery.busy()));
  elements['repository-availability'].textContent = checking ? 'Checking the storage location…'
    : readFailed || status?.kind === 'unavailable' ? 'Open storage settings to check the saved location before cloning or importing.'
    : needsSetup ? 'Choose a storage location in Settings before cloning or importing.'
    : !connections.state.rows.length ? 'Add a connection to discover and import repositories.' : '';
  elements['repository-availability'].hidden = !elements['repository-availability'].textContent;
}

function render() {
  const state = session.state;
  const workspace = state.workspace;
  const view = workspace && page === 'workspaces' ? 'detail' : page;
  const busy = state.choosing || state.creating || !!state.review || storage.state.phase !== 'idle' || !!storage.state.review;
  const viewChanged = visibleView !== undefined && visibleView !== view;
  visibleView = view;
  if (viewChanged && view === 'detail') search.value = '';

  for (const [name] of views) elements[name + '-view'].hidden = name !== view;
  const content = elements['page-content'];
  content.classList.toggle('catalog-page', view === 'repositories');
  content.tabIndex = view === 'repositories' ? -1 : 0;
  if (viewChanged) content.scrollTop = 0;
  for (const name of ['workspaces', 'repositories', 'connections']) {
    const button = elements['show-' + name];
    if (page === name) button.setAttribute('aria-current', 'page');
    else button.removeAttribute('aria-current');
    button.disabled = busy;
  }
  elements['show-settings'].toggleAttribute('data-active', view === 'settings');
  elements['show-settings'].disabled = busy;
  elements.brand.disabled = busy;
  search.disabled = busy;
  elements['choose-folder'].disabled = busy || !!state.openingId;
  elements['dismiss-notice'].hidden = elements.notice.hidden = !state.notice;
  elements.notice.textContent = state.notice;
  if (view === 'workspaces') renderWorkspaceList(state);
  if (view === 'settings') renderStorage();
  if (view === 'repositories') renderRepositoryStorage();
  recovery.render();
  renderConnections();
  renderClone();
  renderImport();
  renderPullRequests(workspace?.id);
  renderAdd();

  if (shownWorkspaceId !== workspace?.id) {
    shownWorkspaceId = workspace?.id;
    if (workspace) void recovery.load();
    selectedRepositoryId = undefined;
    attentionOnly = false;
  }
  if (view === 'detail') {
    renderWorkspaceLabel(elements['workspace-title'], workspace.name);
    renderWorkspaceLabel(elements['workspace-path'], displayFolder(workspace.folder));
    elements['workspace-detail-count'].textContent = state.loading || state.statusError ? ''
      : worktreeLabel(state.rows.length);
    elements['add-worktree'].disabled = state.loading || !!state.statusError || recovery.busy();
    elements['status-warning'].hidden = !state.statusError;
    elements['status-warning'].textContent = state.statusError;
    elements.warnings.hidden = state.warnings.length === 0;
    elements.warnings.replaceChildren(...state.warnings.map(message => {
      const warning = document.createElement('li');
      warning.textContent = message;
      return warning;
    }));
    renderRepositories(state);
  }

  if (state.review) {
    elements['create-path'].textContent = displayFolder(state.review.folder);
    elements['create-workspace'].disabled = state.creating;
    elements['cancel-create'].disabled = state.creating;
    elements['create-workspace'].textContent = state.creating ? 'Creating…' : 'Create workspace';
    if (!dialog.open) dialog.showModal();
  } else {
    const wasOpen = dialog.open;
    if (wasOpen) dialog.close();
    if ((viewChanged || (wasOpen && view === 'detail')) && document.activeElement !== search) {
      elements[views.find(([name]) => name === view)[1]].focus({preventScroll:true});
    }
    else if (wasOpen && !elements['choose-folder'].disabled) elements['choose-folder'].focus();
  }
}

function navigate(nextPage, keepSearch = false) {
  if (additions.state.form !== 'closed') void additions.close();
  page = nextPage;
  if (!keepSearch) search.value = '';
  preferredWorktree = undefined;
  session.closeWorkspace();
  if (nextPage === 'workspaces') void session.loadWorkspaces();
  if (nextPage === 'connections' || nextPage === 'repositories') void connections.load();
  if (nextPage === 'repositories') void loadRepositoryLibrary();
  if (nextPage === 'repositories' || (nextPage === 'settings' && settingsSection === 'operations')) void recovery.load();
  if (nextPage === 'settings' || nextPage === 'repositories') void storage.load();
}

async function openWorkspace(workspaceId, repositoryId) {
  const selection = repositoryId ? { workspaceId, repositoryId } : undefined;
  preferredWorktree = selection;
  await session.openRegistered(workspaceId);
  if (preferredWorktree === selection && session.state.workspace?.id !== workspaceId) preferredWorktree = undefined;
}

for (const id of ['brand', 'show-workspaces', 'workspace-back']) {
  elements[id].addEventListener('click', () => navigate('workspaces'));
}
setRepositoryWorkspaceOpener((workspaceId, repositoryId) => {
  navigate('workspaces');
  void openWorkspace(workspaceId, repositoryId);
});

for (const name of ['repositories', 'connections', 'settings']) {
  elements['show-' + name].addEventListener('click', () => navigate(name));
}
for (const section of settingsSections) {
  elements['settings-' + section].addEventListener('click', () => {
    settingsSection = section;
    elements['page-content'].scrollTop = 0;
    if (section === 'storage') void storage.load();
    else void recovery.load();
  });
}
function openSettings(section) {
  settingsSection = section;
  navigate('settings');
}

elements['dismiss-notice'].addEventListener('click', () => {
  session.dismissNotice();
  elements[views.find(([name]) => name === visibleView)[1]].focus({preventScroll:true});
});
elements['add-worktree'].addEventListener('click', () => {
  if (session.state.workspace && !recovery.busy()) {
    void additions.open(session.state.workspace.id, session.state.rows.map(row => row.id));
  }
});
elements['open-add-recovery'].addEventListener('click', () => openSettings('operations'));
elements['open-clone-recovery'].addEventListener('click', () => openSettings('operations'));
elements['open-import-recovery'].addEventListener('click', () => openSettings('operations'));
elements['import-repositories'].addEventListener('click', () => {
  if (storage.state.status?.kind === 'verified' && !storage.state.readFailed) imports.open(connections.state.rows[0]?.id || '');
  else openSettings('storage');
});
elements['clone-repository'].addEventListener('click', () => {
  if (storage.state.status?.kind === 'verified' && !storage.state.readFailed) clones.open();
  else openSettings('storage');
});
elements['choose-storage'].addEventListener('click', storage.choose);
elements['recheck-storage'].addEventListener('click', storage.load);
elements['confirm-storage'].addEventListener('click', storage.confirm);
elements['cancel-storage'].addEventListener('click', storage.cancel);
storageDialog.addEventListener('cancel', event => {
  event.preventDefault();
  void storage.cancel();
});
for (const mode of ['grid', 'list']) {
  elements['layout-' + mode].addEventListener('click', () => {
    layout = mode;
    renderWorkspaceList(session.state);
  });
}
elements['open-last-workspace'].addEventListener('click', () => {
  if (session.state.lastOpenedId) openWorkspace(session.state.lastOpenedId);
});
search.addEventListener('input', () => {
  elements['page-content'].scrollTop = 0;
  if (page !== 'workspaces' || session.state.workspace || session.state.openingId) navigate('workspaces', true);
  else renderWorkspaceList(session.state);
});
document.addEventListener('keydown', event => {
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k' && !search.disabled && !document.querySelector('dialog[open]')) {
    event.preventDefault();
    search.focus();
    search.select();
  }
});
elements['choose-folder'].addEventListener('click', session.choose);
elements['retry-workspaces'].addEventListener('click', session.loadWorkspaces);
elements['create-workspace'].addEventListener('click', session.confirmCreation);
elements.refresh.addEventListener('click', session.refresh);
elements['show-all'].addEventListener('click', () => {
  attentionOnly = false;
  renderRepositories(session.state);
});
elements['show-attention'].addEventListener('click', () => {
  attentionOnly = true;
  renderRepositories(session.state);
});
async function cancelReview() {
  await session.cancelCreation();
  if (!dialog.open && !elements['choose-folder'].disabled) elements['choose-folder'].focus();
}

elements['cancel-create'].addEventListener('click', cancelReview);
dialog.addEventListener('cancel', event => {
  event.preventDefault();
  void cancelReview();
});
void session.loadWorkspaces();
