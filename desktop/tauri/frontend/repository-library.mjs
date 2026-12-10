const rows = document.getElementById('catalog-rows');
const state = document.getElementById('catalog-state');
const count = document.getElementById('repository-count');
const errorPanel = document.getElementById('catalog-error');
const errorMessage = document.getElementById('catalog-error-message');
let request = 0;

function repositoryRow(entry) {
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
  return row;
}

export async function loadRepositoryLibrary() {
  const current = ++request;
  errorPanel.hidden = true;
  count.hidden = true;
  rows.replaceChildren();
  rows.setAttribute('aria-busy', 'true');
  state.hidden = false;
  state.textContent = 'Reading the repository catalog…';
  try {
    const entries = await window.__TAURI__.core.invoke('list_repositories');
    if (current !== request) return;
    rows.replaceChildren(...entries.map(repositoryRow));
    count.textContent = String(entries.length);
    count.hidden = false;
    state.hidden = entries.length > 0;
    state.textContent = entries.length ? '' : 'No bare repositories in the desktop catalog yet.';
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
