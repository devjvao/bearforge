import { displayFolder, messageFor, pathIssueSummary } from './workspace-session.mjs';
import { backupGuidance, canReviewRegistryBackup } from './drift-recovery-view.mjs';

const rows = document.getElementById('catalog-rows');
const state = document.getElementById('catalog-state');
const healthStatus = document.getElementById('catalog-health-status');
const count = document.getElementById('repository-count');
const errorPanel = document.getElementById('catalog-error');
const errorMessage = document.getElementById('catalog-error-message');
const storageIssue = document.getElementById('catalog-storage-issue');
const storageBackup = document.getElementById('review-catalog-storage-backup');
const registryBackup = document.getElementById('review-catalog-registry-backup');
const recheck = document.getElementById('recheck-repositories');
let request = 0;
let catalog;
let catalogFeedback = '';
let storageStatusIssue;
let catalogRegistryUnavailable = false;
let priorIssues = new Map();
let pendingCatalogFocus;
let onRegistryAvailabilityChange;
let openWorkspace;
let openBackup;
let openRebuild;
const filter = document.getElementById('repository-filter');
const by = id => document.getElementById(id);
const invoke = (command, args) => window.__TAURI__.core.invoke(command, args);
const dialog = by('reassign-dialog');
const select = by('reassign-account');
let reassignment;

function repositoryRow(entry, connections) {
  const row = document.createElement('div');
  row.className = 'catalog-row';
  row.dataset.repositoryId = entry.id;
  row.setAttribute('role', 'listitem');
  const name = document.createElement('strong');
  name.className = 'catalog-name';
  name.textContent = entry.id;
  const usage = document.createElement('span');
  usage.className = 'catalog-usage';
  usage.textContent = entry.workspaceCount === 1 ? '1 workspace' : `${entry.workspaceCount} workspaces`;
  row.append(name, usage);
  if (connections?.get(entry.connectionId) === false) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'button';
    button.dataset.reassign = entry.id;
    button.textContent = 'Reassign connection';
    button.addEventListener('click', () => void openReassignment(entry.id));
    row.append(button);
  }
  if (entry.workspaces?.length) row.append(workspaceLinks(entry));
  if (entry.issue && entry.issue.asset !== 'storage') {
    const issue = document.createElement('p');
    issue.className = 'catalog-issue';
    issue.textContent = [entry.previousIssue ? 'Previous health check.' : '', pathIssueSummary(entry.issue), backupGuidance(entry.issue)]
      .filter(Boolean).join(' ');
    row.append(issue);
    if (backupGuidance(entry.issue)) {
      const backup = document.createElement('button');
      backup.type = 'button';
      backup.className = 'button';
      backup.dataset.reviewBackup = entry.id;
      backup.textContent = 'Review bare backup';
      backup.addEventListener('click', () => openBackup?.('repository', entry.id));
      row.append(backup);
      if (!entry.previousIssue && entry.issue.asset === 'bare' && entry.issue.kind === 'missing' && entry.workspaceCount === 0) {
        const rebuild = document.createElement('button');
        rebuild.type = 'button';
        rebuild.className = 'button';
        rebuild.dataset.rebuild = entry.id;
        rebuild.textContent = 'Review rebuild';
        rebuild.addEventListener('click', () => openRebuild?.(entry.id));
        row.append(rebuild);
      }
    }
  }
  return row;
}

function workspaceLinks(entry) {
  const list = document.createElement('ul');
  list.className = 'catalog-workspaces';
  list.setAttribute('aria-label', 'Linked workspaces');
  const names = new Map();
  for (const workspace of entry.workspaces) names.set(workspace.name, (names.get(workspace.name) ?? 0) + 1);
  for (const workspace of entry.workspaces) {
    const item = document.createElement('li');
    const link = document.createElement('a');
    link.href = '#workspace-' + encodeURIComponent(workspace.id);
    link.dataset.workspaceId = workspace.id;
    link.textContent = workspace.name;
    if (names.get(workspace.name) > 1) {
      link.textContent += ' · ' + displayFolder(workspace.folder);
    }
    link.addEventListener('click', event => {
      event.preventDefault();
      openWorkspace(workspace.id, entry.id);
    });
    item.append(link);
    list.append(item);
  }
  return list;
}

function catalogAction(element) {
  if (pendingCatalogFocus?.fallback === element) return pendingCatalogFocus.action;
  const repositoryId = element?.closest('.catalog-row')?.dataset.repositoryId;
  if (!repositoryId) return;
  const kind = ['workspaceId', 'reassign', 'reviewBackup', 'rebuild'].find(key => element.dataset[key]);
  if (kind) return {repositoryId, kind, id:element.dataset[kind]};
}

function restoreCatalogAction(action) {
  const row = [...rows.children].find(item => item.dataset.repositoryId === action.repositoryId);
  const restored = [...row?.querySelectorAll('a, button') ?? []].find(item => item.dataset[action.kind] === action.id);
  if (restored) {
    restored.focus({preventScroll:true});
    restored.scrollIntoView({block:'nearest', inline:'nearest'});
    return;
  }
  const fallback = rows.children.length ? rows : filter;
  fallback.focus({preventScroll:true});
  pendingCatalogFocus = {fallback, action};
}

function renderCatalog() {
  const {entries, connections} = catalog;
  const query = filter.value.trim().toLowerCase();
  const matches = entries.filter(entry => entry.id.toLowerCase().includes(query) ||
    entry.workspaces?.some(workspace => workspace.name.toLowerCase().includes(query)));
  const action = catalogAction(document.activeElement);
  rows.replaceChildren(...matches.map(entry => repositoryRow(entry, connections)));
  renderCatalogStorageIssue();
  count.textContent = matches.length === entries.length ? String(entries.length) : matches.length + ' of ' + entries.length;
  count.hidden = false;
  state.hidden = matches.length > 0 && !catalogFeedback;
  state.textContent = catalogFeedback || (entries.length ? 'No repositories match this filter.' : 'No bare repositories in the desktop catalog yet.');
  if (action) restoreCatalogAction(action);
}

function renderCatalogStorageIssue() {
  const issue = catalogRegistryUnavailable ? null : storageStatusIssue;
  const guidance = backupGuidance(issue);
  storageIssue.hidden = !issue;
  storageBackup.hidden = !guidance;
  storageIssue.textContent = issue ? [pathIssueSummary(issue), guidance].filter(Boolean).join(' ') : '';
  recheck.hidden = !issue && !catalog?.entries.length;
}

export function setRepositoryStorageIssue(issue) {
  if (storageStatusIssue === issue) return;
  storageStatusIssue = issue;
  renderCatalogStorageIssue();
}

export function setRepositoryWorkspaceOpener(open) {
  openWorkspace = open;
}

export function setRepositoryRegistryAvailabilityListener(listener) {
  onRegistryAvailabilityChange = listener;
}

export function setRecoveryBackupOpener(open) {
  openBackup = open;
}

export function setRepositoryRebuildOpener(open) {
  openRebuild = open;
}

storageBackup.addEventListener('click', () => openBackup?.('storage'));
registryBackup.addEventListener('click', () => openBackup?.('registry'));

filter.addEventListener('input', () => {
  catalogFeedback = '';
  pendingCatalogFocus = null;
  if (catalog) renderCatalog();
});
for (const fallback of [rows, filter]) {
  fallback.addEventListener('blur', () => { pendingCatalogFocus = null; });
}

function repositoryMetadata(entry) {
  return JSON.stringify([entry.connectionId, entry.workspaceCount,
    entry.workspaces?.map(({id, name, folder}) => [id, name, folder])]);
}

function retainPreviousIssues(entries) {
  const retained = new Map();
  const withIssues = entries.map(entry => {
    const previous = priorIssues.get(entry.id);
    if (!previous || previous.metadata !== repositoryMetadata(entry)) return entry;
    retained.set(entry.id, previous);
    return {...entry, issue:previous.issue, previousIssue:true};
  });
  priorIssues = retained;
  return withIssues;
}

function publishCatalog(entries, connections) {
  const restoredRegistry = catalogRegistryUnavailable;
  catalogRegistryUnavailable = false;
  catalog = {entries, connections};
  renderCatalog();
  if (reassignment) {
    const {id, connectionId} = reassignment;
    if (connections?.get(connectionId) === true || !entries.some(entry => entry.id === id && entry.connectionId === connectionId)) {
      invalidateReassignment();
    }
  }
  if (restoredRegistry) onRegistryAvailabilityChange?.(false);
}

function failCatalog(error) {
  const hadFocus = rows.contains(document.activeElement) || dialog.contains(document.activeElement);
  catalog = null;
  priorIssues.clear();
  pendingCatalogFocus = null;
  const registryFailure = canReviewRegistryBackup(error?.code);
  const registryBecameUnavailable = registryFailure && !catalogRegistryUnavailable;
  catalogRegistryUnavailable ||= registryFailure;
  rows.replaceChildren();
  count.textContent = '';
  count.hidden = true;
  state.hidden = true;
  renderCatalogStorageIssue();
  invalidateReassignment(false);
  errorMessage.textContent = messageFor(error, 'Could not read the repository catalog.');
  registryBackup.hidden = !registryFailure;
  errorPanel.hidden = false;
  if (hadFocus && !dialog.open) by('retry-repositories').focus({preventScroll:true});
  if (registryBecameUnavailable) onRegistryAvailabilityChange?.(true);
}

export async function loadRepositoryLibrary({checkHealth = true} = {}) {
  const current = ++request;
  catalogFeedback = '';
  errorPanel.hidden = true;
  registryBackup.hidden = true;
  recheck.disabled = true;
  healthStatus.textContent = '';
  rows.setAttribute('aria-busy', 'true');
  if (!catalog) {
    state.hidden = false;
    state.textContent = 'Reading the repository catalog…';
  }
  let entries;
  try {
    entries = await invoke('list_repository_catalog');
  } catch (error) {
    if (current !== request) return;
    failCatalog(error);
    rows.setAttribute('aria-busy', 'false');
    recheck.disabled = false;
    return;
  }
  if (current !== request) return;
  const checkEntries = checkHealth && entries.length > 0;
  if (checkEntries) healthStatus.textContent = 'Checking repository health…';
  publishCatalog(retainPreviousIssues(entries), undefined);
  rows.setAttribute('aria-busy', 'false');

  let requestedConnections = new Set();
  let connectionRequest = 0;
  let connectionsFailed = false;
  async function loadSavedConnections() {
    const ids = new Set(catalog.entries.map(entry => entry.connectionId).filter(Boolean));
    if (![...ids].some(id => !requestedConnections.has(id))) return;
    requestedConnections = ids;
    const currentConnections = ++connectionRequest;
    try {
      const accounts = await invoke('list_connections');
      if (current !== request || currentConnections !== connectionRequest || !catalog) return;
      const savedIds = new Set(accounts.map(account => account.id));
      const checked = new Map([...ids].map(id => [id, savedIds.has(id)]));
      publishCatalog(catalog.entries, checked);
      if (connectionsFailed) errorPanel.hidden = true;
      connectionsFailed = false;
    } catch (error) {
      if (current !== request || currentConnections !== connectionRequest || !catalog) return;
      publishCatalog(catalog.entries, undefined);
      invalidateReassignment();
      connectionsFailed = true;
      errorMessage.textContent = 'Could not check repository connections. ' + messageFor(error, 'Check the saved connections again.');
      errorPanel.hidden = false;
    }
  }

  async function loadHealth() {
    let failure = '';
    try {
      const checkedEntries = await invoke('list_repositories');
      if (current !== request) return;
      healthStatus.textContent = '';
      priorIssues = new Map(checkedEntries.filter(entry => entry.issue && entry.issue.asset !== 'storage')
        .map(entry => [entry.id, {metadata:repositoryMetadata(entry), issue:entry.issue}]));
      publishCatalog(checkedEntries, catalog.connections);
      void loadSavedConnections();
    } catch (error) {
      if (current !== request) return;
      if (canReviewRegistryBackup(error?.code)) failCatalog(error);
      else failure = 'Could not check repository health. ' + messageFor(error, 'Try again to check repository health.');
    } finally {
      if (current === request) {
        healthStatus.textContent = failure;
        recheck.disabled = false;
      }
    }
  }

  if (checkEntries) void loadHealth();
  else recheck.disabled = false;
  await loadSavedConnections();
}

function canReassign(id, connectionId) {
  return catalog?.connections?.get(connectionId) === false &&
    catalog.entries.some(entry => entry.id === id && entry.connectionId === connectionId);
}

function invalidateReassignment(restoreFocus = true) {
  if (!reassignment) return;
  reassignment.stale = true;
  closeReassignment(restoreFocus);
}

function renderReassignment() {
  const { options, busy, message } = reassignment;
  const account = options?.accounts.find(item => item.id === select.value);
  select.disabled = busy || !options?.accounts.length;
  by('reassign-origin').textContent = options?.origin || '';
  by('reassign-message').textContent = message || '';
  by('authorize-reassignment').hidden = !account || account.authorized;
  by('authorize-reassignment').disabled = busy;
  by('confirm-reassignment').disabled = busy || !account?.authorized;
  by('reassign-connections').hidden = !options || !!options.accounts.length;
  by('cancel-reassignment').disabled = busy;
}

async function openReassignment(id) {
  const connectionId = catalog?.entries.find(entry => entry.id === id)?.connectionId;
  if (!connectionId || !canReassign(id, connectionId) || reassignment) return;
  const review = {id, connectionId, options:null, busy:false, message:'Reading matching connections…'};
  reassignment = review;
  select.replaceChildren(new Option('Choose a connection', ''));
  by('reassign-repository').textContent = id;
  renderReassignment();
  dialog.showModal();
  try {
    const options = await invoke('repository_reassignment_options', {repositoryId:id});
    if (reassignment !== review) return;
    if (options.previousConnectionId !== review.connectionId) {
      invalidateReassignment();
      return;
    }
    review.options = options;
    for (const account of options.accounts) select.add(new Option(account.name, account.id));
    review.message = options.accounts.length ? '' : 'Add a connection for this installation to continue.';
  } catch (error) {
    if (reassignment !== review) return;
    review.message = String(error);
  }
  renderReassignment();
}

function closeReassignment(restoreFocus = true) {
  if (!reassignment || reassignment.busy) return;
  const {id} = reassignment;
  reassignment = null;
  dialog.close();
  if (restoreFocus) restoreCatalogAction({repositoryId:id, kind:'reassign', id});
}

async function applyReassignment(authorize) {
  const review = reassignment;
  if (!review?.options || review.busy || review.stale) return;
  const account = review.options.accounts.find(item => item.id === select.value);
  if (!account || account.authorized === authorize) return;
  review.busy = true;
  review.message = 'Verifying Git read access…';
  renderReassignment();
  try {
    await invoke(authorize ? 'authorize_reassignment' : 'reassign_repository', {
      repositoryId:review.id, origin:review.options.origin,
      previousConnectionId:review.options.previousConnectionId, connectionId:account.id,
    });
    if (authorize) {
      account.authorized = true;
      review.message = 'Git access authorized. Confirm reassignment to use this connection.';
    } else {
      review.busy = false;
      closeReassignment(false);
      const refresh = loadRepositoryLibrary();
      const refreshRequest = request;
      await refresh;
      if (refreshRequest !== request || !catalog) return;
      catalogFeedback = review.id + ' now uses ' + account.name + '.';
      state.hidden = false;
      state.textContent = catalogFeedback;
      rows.focus();
      return;
    }
  } catch (error) {
    review.message = String(error);
  }
  review.busy = false;
  if (review.stale) closeReassignment();
  else renderReassignment();
}

select.addEventListener('change', () => { reassignment.message = ''; renderReassignment(); });
by('authorize-reassignment').addEventListener('click', () => void applyReassignment(true));
by('confirm-reassignment').addEventListener('click', () => void applyReassignment(false));
by('cancel-reassignment').addEventListener('click', () => closeReassignment());
by('reassign-connections').addEventListener('click', () => { closeReassignment(false); by('show-connections').click(); });
dialog.addEventListener('cancel', event => { event.preventDefault(); closeReassignment(); });
