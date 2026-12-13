import { displayFolder, messageFor, pathIssueSummary } from './workspace-session.mjs';
import { backupGuidance, canReviewRegistryBackup } from './drift-recovery-view.mjs';

const rows = document.getElementById('catalog-rows');
const state = document.getElementById('catalog-state');
const count = document.getElementById('repository-count');
const errorPanel = document.getElementById('catalog-error');
const errorMessage = document.getElementById('catalog-error-message');
const storageIssue = document.getElementById('catalog-storage-issue');
const storageBackup = document.getElementById('review-catalog-storage-backup');
const registryBackup = document.getElementById('review-catalog-registry-backup');
const recheck = document.getElementById('recheck-repositories');
let request = 0;
let catalog;
let storageStatusIssue;
let catalogRegistryUnavailable = false;
let openWorkspace;
let openBackup;
const filter = document.getElementById('repository-filter');
const by = id => document.getElementById(id);
const invoke = (command, args) => window.__TAURI__.core.invoke(command, args);
const dialog = by('reassign-dialog');
const select = by('reassign-account');
let reassignment;

function repositoryRow(entry, savedIds) {
  const row = document.createElement('div');
  row.className = 'catalog-row';
  row.setAttribute('role', 'listitem');
  const name = document.createElement('strong');
  name.className = 'catalog-name';
  name.textContent = entry.id;
  const usage = document.createElement('span');
  usage.className = 'catalog-usage';
  usage.textContent = entry.workspaceCount === 1 ? '1 workspace' : `${entry.workspaceCount} workspaces`;
  row.append(name, usage);
  if (entry.connectionId && savedIds && !savedIds.has(entry.connectionId)) {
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
    issue.textContent = [pathIssueSummary(entry.issue), backupGuidance(entry.issue)].filter(Boolean).join(' ');
    row.append(issue);
    if (backupGuidance(entry.issue)) {
      const backup = document.createElement('button');
      backup.type = 'button';
      backup.className = 'button';
      backup.dataset.reviewBackup = entry.id;
      backup.textContent = 'Review bare backup';
      backup.addEventListener('click', () => openBackup?.('repository', entry.id));
      row.append(backup);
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

function renderCatalog() {
  const {entries, savedIds} = catalog;
  const query = filter.value.trim().toLowerCase();
  const matches = entries.filter(entry => entry.id.toLowerCase().includes(query) ||
    entry.workspaces?.some(workspace => workspace.name.toLowerCase().includes(query)));
  rows.replaceChildren(...matches.map(entry => repositoryRow(entry, savedIds)));
  renderCatalogStorageIssue();
  count.textContent = matches.length === entries.length ? String(entries.length) : matches.length + ' of ' + entries.length;
  count.hidden = false;
  state.hidden = matches.length > 0;
  state.textContent = entries.length ? 'No repositories match this filter.' : 'No bare repositories in the desktop catalog yet.';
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

export function setRecoveryBackupOpener(open) {
  openBackup = open;
}

storageBackup.addEventListener('click', () => openBackup?.('storage'));
registryBackup.addEventListener('click', () => openBackup?.('registry'));

filter.addEventListener('input', () => { if (catalog) renderCatalog(); });

export async function loadRepositoryLibrary() {
  const current = ++request;
  errorPanel.hidden = true;
  registryBackup.hidden = true;
  recheck.disabled = true;
  rows.setAttribute('aria-busy', 'true');
  if (!catalog) {
    state.hidden = false;
    state.textContent = 'Reading the repository catalog…';
  }
  try {
    const entries = await window.__TAURI__.core.invoke('list_repositories');
    if (current !== request) return;
    let savedIds;
    if (entries.some(entry => entry.connectionId)) {
      try {
        savedIds = new Set((await invoke('list_connections')).map(account => account.id));
      } catch (error) {
        if (current !== request) return;
        errorMessage.textContent = 'Could not check repository connections. ' + String(error);
        errorPanel.hidden = false;
      }
    }
    if (current !== request) return;
    catalogRegistryUnavailable = false;
    catalog = {entries, savedIds};
    if (reassignment && !canReassign(reassignment.id, reassignment.connectionId)) invalidateReassignment();
    renderCatalog();
  } catch (error) {
    if (current !== request) return;
    catalog = null;
    catalogRegistryUnavailable = canReviewRegistryBackup(error?.code);
    rows.replaceChildren();
    count.textContent = '';
    count.hidden = true;
    state.hidden = true;
    renderCatalogStorageIssue();
    invalidateReassignment();
    errorMessage.textContent = messageFor(error, 'Could not read the repository catalog.');
    registryBackup.hidden = !catalogRegistryUnavailable;
    errorPanel.hidden = false;
  } finally {
    if (current === request) {
      recheck.disabled = false;
      rows.setAttribute('aria-busy', 'false');
    }
  }
}

function canReassign(id, connectionId) {
  return !!catalog?.savedIds && !catalog.savedIds.has(connectionId) &&
    catalog.entries.some(entry => entry.id === id && entry.connectionId === connectionId);
}

function invalidateReassignment() {
  if (!reassignment) return;
  reassignment.stale = true;
  closeReassignment();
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

function closeReassignment() {
  if (reassignment?.busy) return;
  reassignment = null;
  dialog.close();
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
      closeReassignment();
      await loadRepositoryLibrary();
      state.hidden = false;
      state.textContent = review.id + ' now uses ' + account.name + '.';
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
by('cancel-reassignment').addEventListener('click', closeReassignment);
by('reassign-connections').addEventListener('click', () => { closeReassignment(); by('show-connections').click(); });
dialog.addEventListener('cancel', event => { event.preventDefault(); closeReassignment(); });
