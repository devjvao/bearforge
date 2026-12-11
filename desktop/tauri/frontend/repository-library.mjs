import { displayFolder } from './workspace-session.mjs';

const rows = document.getElementById('catalog-rows');
const state = document.getElementById('catalog-state');
const count = document.getElementById('repository-count');
const errorPanel = document.getElementById('catalog-error');
const errorMessage = document.getElementById('catalog-error-message');
let request = 0;
let catalog;
let openWorkspace;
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
  count.textContent = matches.length === entries.length ? String(entries.length) : matches.length + ' of ' + entries.length;
  count.hidden = false;
  state.hidden = matches.length > 0;
  state.textContent = entries.length ? 'No repositories match this filter.' : 'No bare repositories in the desktop catalog yet.';
}

export function setRepositoryWorkspaceOpener(open) {
  openWorkspace = open;
}

filter.addEventListener('input', () => { if (catalog) renderCatalog(); });

export async function loadRepositoryLibrary() {
  const current = ++request;
  catalog = undefined;
  errorPanel.hidden = true;
  count.hidden = true;
  rows.replaceChildren();
  rows.setAttribute('aria-busy', 'true');
  state.hidden = false;
  state.textContent = 'Reading the repository catalog…';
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
    catalog = {entries, savedIds};
    renderCatalog();
  } catch (error) {
    if (current !== request) return;
    state.hidden = true;
    errorMessage.textContent = String(error);
    errorPanel.hidden = false;
  } finally {
    if (current === request) rows.setAttribute('aria-busy', 'false');
  }
}

document.getElementById('retry-repositories').addEventListener('click', loadRepositoryLibrary);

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
  const review = {id, options:null, busy:false, message:'Reading matching connections…'};
  reassignment = review;
  select.replaceChildren(new Option('Choose a connection', ''));
  by('reassign-repository').textContent = id;
  renderReassignment();
  dialog.showModal();
  try {
    const options = await invoke('repository_reassignment_options', {repositoryId:id});
    if (reassignment !== review) return;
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
  if (!review?.options || review.busy) return;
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
  renderReassignment();
}

select.addEventListener('change', () => { reassignment.message = ''; renderReassignment(); });
by('authorize-reassignment').addEventListener('click', () => void applyReassignment(true));
by('confirm-reassignment').addEventListener('click', () => void applyReassignment(false));
by('cancel-reassignment').addEventListener('click', closeReassignment);
by('reassign-connections').addEventListener('click', () => { closeReassignment(); by('show-connections').click(); });
dialog.addEventListener('cancel', event => { event.preventDefault(); closeReassignment(); });
