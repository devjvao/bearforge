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
import { createOperationSession } from './operation-session.mjs';
import { createWorktreeAddSession } from './worktree-add-session.mjs';
import { bindWorktreeAddView } from './worktree-add-view.mjs';
import { createStorageSession, createWorkspaceRootSession } from './storage-session.mjs';
import { createAdvisorySession } from './advisory-session.mjs';
import { bindAdvisoryView } from './advisory-view.mjs';
import { createDriftRecoverySession } from './drift-recovery-session.mjs';
import { backupGuidance, bindDriftRecoveryView, canLocateOriginal, canReviewMissingCheckout, canReviewRegistryBackup } from './drift-recovery-view.mjs';
import { loadRepositoryLibrary, setRecoveryBackupOpener, setRepositoryRebuildOpener, setRepositoryRegistryAvailabilityListener, setRepositoryStorageIssue, setRepositoryWorkspaceOpener } from './repository-library.mjs';
import { createWorkspaceSession, displayFolder, messageFor, needsAttention, pathIssueSummary, pathIssueTitle, workspaceLibrary } from './workspace-session.mjs';

const elements = Object.fromEntries([...document.querySelectorAll('[id]')].map(element => [element.id, element]));
const dialog = elements['workspace-confirmation'];
const namedDialog = elements['named-workspace-dialog'];
const search = elements['workspace-search'];
const preferences = {
  getItem: key => window.localStorage.getItem(key),
  setItem: (key, value) => window.localStorage.setItem(key, value),
  removeItem: key => window.localStorage.removeItem(key),
};
const invoke = (command, args) => window.__TAURI__.core.invoke(command, args);
const session = createWorkspaceSession(invoke, render, preferences,
  onRow => new window.__TAURI__.core.Channel(onRow));
const storage = createStorageSession(invoke, render);
const workspaceRoot = createWorkspaceRootSession(invoke, render);
const storageControls = {
  setting: storage, choose: 'choose-storage', recheck: 'recheck-storage', dialog: 'storage-confirmation',
  reviewPath: 'storage-review-path', confirm: 'confirm-storage', cancel: 'cancel-storage',
  chooseLabel: 'Choose location', changeLabel: 'Change location',
};
const workspaceRootControls = {
  setting: workspaceRoot, choose: 'choose-workspace-root', recheck: 'recheck-workspace-root',
  dialog: 'workspace-root-confirmation', reviewPath: 'workspace-root-review-path',
  confirm: 'confirm-workspace-root', cancel: 'cancel-workspace-root',
  chooseLabel: 'Choose Workspace Root', changeLabel: 'Change Workspace Root',
};
const driftReview = createDriftRecoverySession(invoke, render, async (review, kind) => {
  const result = await repairs.run('confirm_recovery_repair', { token: review.token }, { ...review, kind });
  if (result === undefined) throw repairs.state.repairError ?? new Error(repairs.state.feedback || 'Could not start the reviewed repair.');
}, () => !recovery.active());
const renderDriftReview = bindDriftRecoveryView(elements, driftReview, {
  active: () => repairs.state.requestId !== null,
  pending: target => {
    const { operations, operationsLoading, operationsError } = repairs.state;
    if (!target || operationsLoading || operationsError) return false;
    const kind = target.kind === 'locate' ? 'relocate' : target.kind;
    return operations.some(record => record.canResume && record.kind === kind &&
      record.workspaceId === target.workspaceId &&
      (record.repositoryId ?? null) === (target.repositoryId ?? null));
  },
  progress: () => repairs.state.feedback,
  pause: () => repairs.pause(),
  canPause: () => repairs.state.pauseReady,
  pausing: () => repairs.state.pausing,
  focusTargets: recoveryFocusTargets,
});
const advisoryScan = createAdvisorySession(invoke, renderAdvisories);
const renderWorkspaceAdvisories = bindAdvisoryView(elements, 'workspace', advisoryScan);
const renderStorageAdvisories = bindAdvisoryView(elements, 'storage', advisoryScan);
const connections = createConnectionsSession(invoke, render);
const credentialStorageLimitation = async () => {
  try { return await invoke('credential_storage_limitation'); }
  catch (error) { return messageFor(error, 'Could not check whether saved connections are supported.'); }
};
const { renderConnections, openAdd } = bindConnectionsView(elements, connections, credentialStorageLimitation);
const clones = createCloneSession(invoke, render, reloadCatalogAfterMutation);
const prs = createPullRequestSession(invoke, render);
const renderPullRequests = bindPullRequestsView(elements, prs, connections, () => navigate('connections'));
const imports = createImportSession(invoke, render, reloadCatalogAfterMutation);
const renderImport = bindImportView(elements, imports, connections, () => navigate('connections'));
const additions = createWorktreeAddSession(invoke, render, async (workspaceId, repositoryId, succeeded, generation) => {
  if (succeeded) advisoryScan.invalidateScope('workspace', workspaceId);
  let checkingWorkspace;
  if (session.state.workspace?.id === workspaceId) {
    if (succeeded && repositoryId && generation === selectionGeneration) {
      preferredWorktree = {workspaceId, repositoryId, generation};
    }
    checkingWorkspace = session.refresh();
  }
  await Promise.all([checkingWorkspace, session.loadWorkspaces(), refreshRepositoryCatalog()]);
}, () => selectionGeneration);
const repairs = createOperationSession('repair', invoke, render, async (workspaceId, repositoryId, succeeded, generation, kind) => {
  let checkingWorkspace;
  if (kind === 'remove' && succeeded) {
    if (preferredWorktree?.workspaceId === workspaceId) preferredWorktree = undefined;
    session.forgetWorkspace(workspaceId);
  } else if (session.state.workspace?.id === workspaceId) {
    if (kind === 'release' && succeeded) {
      advisoryScan.invalidateScope('workspace', workspaceId);
      preferredWorktree = undefined;
    } else if (succeeded && repositoryId && generation === selectionGeneration) {
      preferredWorktree = { workspaceId, repositoryId, generation };
    }
    checkingWorkspace = session.refresh();
  }
  await Promise.all([checkingWorkspace, session.loadWorkspaces(), refreshRepositoryCatalog(), storage.load(), workspaceRoot.load()]);
}, () => selectionGeneration);
const recovery = bindRecoveryView(elements, clones, additions, imports, session, repairs);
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
let selectionGeneration = 0;
let namedWorkspaceWasSaving = false;
let catalogRegistryUnavailable = false;

function reloadCatalogAfterMutation(_workspaceId, _repositoryId, succeeded) {
  if (succeeded) advisoryScan.invalidateScope('storage');
  return Promise.all([refreshRepositoryCatalog(), connections.load(), storage.load()]);
}

function refreshRepositoryCatalog() {
  return loadRepositoryLibrary({checkHealth:page === 'repositories'});
}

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
  if (workspace.issue) {
    button.append(label(pathIssueSummary(workspace.issue, false), 'card-issue'), label('Check again', 'card-recheck'));
  }
  if (!canLocateOriginal(workspace.issue)) return button;
  const card = document.createElement('div');
  card.className = 'workspace-recovery-card';
  const locate = document.createElement('button');
  locate.type = 'button';
  locate.className = 'button';
  locate.textContent = 'Locate original';
  locate.setAttribute('aria-label', `Locate original workspace ${workspace.name}`);
  locate.dataset.locateWorkspace = workspace.id;
  locate.addEventListener('click', () => void driftReview.locate(workspace.id));
  card.append(button, locate);
  return card;
}

function recoveryFocusTargets(target, succeeded) {
  const heading = elements[views.find(([view]) => view === visibleView)?.[1]];
  // A successful repair can close the review before its follow-up reads
  // replace the card or row. The current view's heading survives that refresh.
  if (succeeded) return [heading];
  if (target?.kind === 'locate' && visibleView === 'workspaces' && !session.state.listing) {
    const card = [...elements['workspace-list'].querySelectorAll('[data-workspace]')]
      .find(button => button.dataset.workspace === target.workspaceId);
    return [card, heading];
  }
  if (['recreate', 'release'].includes(target?.kind) && visibleView === 'detail' &&
      session.state.workspace?.id === target.workspaceId && !session.state.loading) {
    const row = [...elements['repository-rows'].rows]
      .find(item => item.dataset.repository === target.repositoryId);
    return [row?.querySelector('button'), heading];
  }
  return [heading];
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
  if (row.issue) return pathIssueTitle(row.issue);
  return statuses[statusKey(row)][0];
}

function renderWorkspaceLabel(element, value) {
  element.textContent = value;
  element.title = value;
}

function renderRecentWorkspace(state, recent) {
  elements['workspace-feature'].hidden = !recent;
  elements['last-opened'].hidden = !recent;
  elements['workspace-attention'].hidden = !recent || !!recent.issue || !state.recentAttention.length;
  if (!recent) return;
  renderWorkspaceLabel(elements['last-opened-name'], recent.name);
  renderWorkspaceLabel(elements['last-opened-path'], displayFolder(recent.folder));
  elements['last-opened-count'].textContent = worktreeLabel(recent.worktreeCount);
  elements['last-opened-issue'].hidden = !recent.issue;
  elements['last-opened-issue'].textContent = recent.issue ? pathIssueSummary(recent.issue, false) : '';
  elements['open-last-workspace-label'].textContent = recent.issue ? 'Check again' : 'Open workspace';
  elements['open-last-workspace'].disabled = !!state.openingId;
  elements['locate-last-workspace'].hidden = !canLocateOriginal(recent.issue);
  elements['locate-last-workspace'].disabled = !!state.openingId;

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
  for (const button of list.querySelectorAll('[data-workspace]')) button.disabled = button.dataset.workspace === state.openingId;
  for (const button of list.querySelectorAll('[data-locate-workspace]')) button.disabled = !!state.openingId || state.listing;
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
  elements['review-workspace-registry-backup'].hidden = !canReviewRegistryBackup(state.listErrorCode);
  renderRecentWorkspace(state, recent);
}

function setBadge(badge, row) {
  const status = statusKey(row);
  const [text, variant] = statuses[status];
  badge.dataset.status = status;
  badge.setAttribute('variant', variant);
  badge.textContent = row.issue ? pathIssueTitle(row.issue) : text;
}

function renderRepositoryDetails(rows) {
  const item = rows.find(row => row.id === selectedRepositoryId);
  elements['repository-details'].hidden = !item;
  if (!item) return;

  elements['detail-title'].textContent = item.id;
  const description = item.issue?.message || item.detail;
  elements['detail-description'].textContent = description ?? '';
  elements['detail-description'].hidden = !description;
  elements['detail-branch'].textContent = item.detached ? 'Detached HEAD' : item.branch || '—';
  if (item.expectedBranch && (item.detached || item.branch !== item.expectedBranch)) {
    elements['detail-branch'].append(` (expected ${item.expectedBranch})`);
  }
  elements['detail-head'].textContent = item.head || '—';
  elements['detail-folder'].textContent = item.folder ? displayFolder(item.folder) : '—';
  const affectedPath = item.issue?.path ? displayFolder(item.issue.path) : '';
  elements['detail-issue-location'].hidden = !affectedPath || affectedPath === elements['detail-folder'].textContent;
  elements['detail-issue-path'].textContent = affectedPath;
  setBadge(elements['detail-status'], item);
  elements['review-missing-checkout'].hidden = !canReviewMissingCheckout(item);
  elements['review-missing-checkout'].disabled = !canStartCheckoutReview();
  for (const row of elements['repository-rows'].rows) {
    const selected = row.dataset.repository === selectedRepositoryId;
    row.classList.toggle('selected', selected);
    row.querySelector('button').setAttribute('aria-pressed', String(selected));
  }
}

function renderRepositories(state) {
  if (preferredWorktree?.workspaceId === state.workspace.id && !state.openingId) {
    const { repositoryId, generation } = preferredWorktree;
    if (generation !== undefined && generation !== selectionGeneration) {
      preferredWorktree = undefined;
    } else {
      if ((generation === undefined || !state.loading) && !state.statusError && !state.workspaceIssue &&
          state.rows.some(item => item.id === repositoryId)) {
        selectedRepositoryId = repositoryId;
        if (generation !== undefined) attentionOnly = false;
        preferredWorktree = undefined;
      }
      if (!state.loading) preferredWorktree = undefined;
    }
  }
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
          ++selectionGeneration;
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

  elements['empty-title'].hidden = filtered.length > 0 || !!state.statusError || !!state.detailIssue;
  elements['empty-title'].textContent = state.loading ? 'Reading workspace status…'
    : attentionOnly ? 'No worktrees need attention.' : 'This workspace has no worktrees.';
}

function storageSettingsBusy() {
  return [storage, workspaceRoot].some(({ state }) => state.phase !== 'idle' || state.review !== null);
}

function folderReviewBusy() {
  return storageSettingsBusy() || driftReview.state.target?.kind === 'backup';
}

async function restoreActionFocus(button) {
  const focused = document.activeElement;
  await button.updateComplete;
  if (document.activeElement === focused && !button.disabled && button.getClientRects().length &&
      !document.querySelector('dialog[open]')) button.focus();
}

function renderFolderSettingControls(controls, busy) {
  const { status, loading, phase, readFailed, error, review } = controls.setting.state;
  const choose = elements[controls.choose];
  const recheck = elements[controls.recheck];
  const reviewDialog = elements[controls.dialog];
  if (phase === 'choosing') choose.textContent = 'Choosing…';
  else if (status?.folder) choose.textContent = controls.changeLabel;
  else choose.textContent = controls.chooseLabel;
  choose.disabled = busy || loading || readFailed || !status;
  recheck.hidden = !status?.folder && !readFailed && !error;
  recheck.disabled = busy || loading;

  if (review) {
    elements[controls.reviewPath].textContent = displayFolder(review.folder);
    elements[controls.confirm].textContent = phase === 'saving' ? 'Saving…' : 'Save location';
    elements[controls.confirm].disabled = phase !== 'idle';
    elements[controls.cancel].disabled = phase !== 'idle';
    if (!reviewDialog.open) reviewDialog.showModal();
  } else if (reviewDialog.open) {
    reviewDialog.close();
    void restoreActionFocus(choose.disabled ? recheck : choose);
  }
}

function renderStorage() {
  const { status, loading, readFailed, error, readErrorCode } = storage.state;
  const busy = folderReviewBusy();
  for (const section of settingsSections) {
    const selected = settingsSection === section;
    const tab = elements['settings-' + section];
    tab.setAttribute('aria-pressed', String(selected));
    tab.disabled = busy;
    elements[section + '-panel'].hidden = !selected;
  }
  let description = 'Choose an empty local folder for managed bare repositories.';
  if (loading) {
    description = 'Checking the storage location…';
  } else if (readFailed) {
    description = 'Could not verify the saved location.';
  } else if (status?.kind === 'verified') {
    description = 'Verified location';
  } else if (status?.kind === 'unavailable') {
    description = status.issue ? pathIssueTitle(status.issue) : 'Storage unavailable';
  }
  elements['storage-description'].textContent = description;
  elements['storage-folder'].hidden = !status?.folder;
  elements['storage-folder'].textContent = status?.folder ? displayFolder(status.folder) : '';
  const detail = status?.issue?.message || status?.detail;
  elements['storage-detail'].hidden = !detail || readFailed;
  elements['storage-detail'].textContent = [detail, backupGuidance(status?.issue)].filter(Boolean).join(' ');
  elements['storage-error'].hidden = !error;
  elements['storage-error'].textContent = error;
  elements['review-storage-backup'].hidden = readFailed || !backupGuidance(status?.issue);
  elements['review-storage-backup'].disabled = busy || loading;
  elements['review-storage-registry-backup'].hidden = !canReviewRegistryBackup(readErrorCode);
  elements['review-storage-registry-backup'].disabled = busy || loading;
  renderFolderSettingControls(storageControls, busy);
}

function renderWorkspaceRoot() {
  const { status, loading, readFailed, error, errorIssue } = workspaceRoot.state;
  const folder = status?.folder;
  let description = 'Choose a local folder for new workspaces.';
  if (loading) description = 'Checking Workspace Root…';
  else if (readFailed) description = 'Could not verify the saved Workspace Root.';
  else if (status?.kind === 'verified') description = 'Verified location';
  else if (status?.kind === 'unavailable') {
    description = status.issue ? pathIssueTitle(status.issue) : 'Workspace Root unavailable';
  }
  elements['workspace-root-description'].textContent = description;
  elements['workspace-root-folder'].hidden = !folder;
  elements['workspace-root-folder'].textContent = folder ? displayFolder(folder) : '';
  const detail = readFailed ? '' : (status?.issue?.message ?? status?.detail ?? '');
  elements['workspace-root-detail'].hidden = !detail;
  elements['workspace-root-detail'].textContent = detail;
  elements['workspace-root-error'].hidden = !error;
  elements['workspace-root-error-message'].textContent = error;
  elements['workspace-root-error-path'].hidden = !errorIssue?.path;
  elements['workspace-root-error-path'].textContent = errorIssue?.path ? displayFolder(errorIssue.path) : '';
  renderFolderSettingControls(workspaceRootControls, folderReviewBusy());
}

function renderNamedWorkspace(named, view) {
  if (!named) {
    namedWorkspaceWasSaving = false;
    if (namedDialog.open) {
      namedDialog.close();
      if (view === 'detail') elements['workspace-title'].focus({ preventScroll: true });
      else if (view === 'workspaces') void restoreActionFocus(elements['add-workspace']);
    }
    return;
  }

  const { root, checking, saving, error, partial, canSubmit } = named;
  const settledWithError = namedWorkspaceWasSaving && !saving && error;
  namedWorkspaceWasSaving = saving;
  let description = '';
  if (checking) description = 'Checking Workspace Root…';
  else if (root?.kind === 'unconfigured') description = 'Choose a Workspace Root in Storage settings.';
  else if (root?.kind === 'verified') description = 'Workspace Root';
  else if (root?.kind === 'unavailable') {
    description = root.issue ? pathIssueSummary(root.issue, false) : (root.detail ?? 'Workspace Root unavailable.');
  }
  elements['named-workspace-root-description'].textContent = description;
  elements['named-workspace-root'].hidden = !root?.folder;
  elements['named-workspace-root'].textContent = root?.folder ? displayFolder(root.folder) : '';
  elements['named-workspace-error'].hidden = !error;
  const path = error?.path ?? error?.issue?.path;
  elements['named-workspace-error'].textContent = error
    ? [messageFor(error, 'Could not complete the workspace action.'), path ? displayFolder(path) : ''].filter(Boolean).join(' ')
    : '';

  const input = elements['workspace-name'];
  input.disabled = saving || partial;
  const submit = elements['create-named-workspace'];
  submit.disabled = !canSubmit;
  submit.hidden = partial;
  submit.textContent = saving ? 'Creating…' : 'Create workspace';
  elements['cancel-named-workspace'].disabled = saving;
  elements['open-workspace-root-settings'].hidden = checking || saving || partial || root?.kind === 'verified';
  elements['recheck-named-workspace-root'].hidden = checking || saving || partial || root?.kind === 'verified' || root?.kind === 'unconfigured';
  const recoveryAction = elements['register-created-workspace'];
  const refreshLibrary = elements['refresh-workspace-library'];
  recoveryAction.hidden = error?.code !== 'workspace_folder_created';
  refreshLibrary.hidden = error?.code !== 'workspace_creation_unconfirmed';

  if (!namedDialog.open) {
    input.value = '';
    namedDialog.showModal();
  } else if (settledWithError) {
    if (partial) (recoveryAction.hidden ? refreshLibrary : recoveryAction).focus();
    else if (canSubmit) input.focus();
    else elements['recheck-named-workspace-root'].focus();
  }
}

function renderCreationRecovery(state) {
  const outcome = state.creationRecovery;
  elements['workspace-creation-recovery'].hidden = !outcome || !!state.named;
  elements['workspace-creation-recovery-message'].textContent = outcome ? messageFor(outcome, '') : '';
  const path = outcome?.path ?? outcome?.issue?.path;
  elements['workspace-creation-recovery-path'].textContent = path ? displayFolder(path) : '';
}

function renderRepositoryStorage() {
  const { status, loading, readFailed } = storage.state;
  setRepositoryStorageIssue(readFailed ? null : status?.issue ?? null);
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

function renderAdvisories() {
  const workspace = visibleView === 'detail' && !elements['worktrees-panel'].hidden &&
    !session.state.openingId && !session.state.workspaceIssue && !session.state.statusError ? session.state.workspace : null;
  const status = storage.state.status;
  const folder = visibleView === 'repositories' && !catalogRegistryUnavailable && !storage.state.loading && !storage.state.readFailed &&
    status?.kind === 'verified' ? status.folder : null;
  if (workspace && !session.state.loading) advisoryScan.setTarget('workspace', workspace.folder, workspace.id);
  else if (folder) advisoryScan.setTarget('storage', folder);
  else advisoryScan.setTarget(null);
  renderWorkspaceAdvisories(!!workspace, session.state.loading);
  renderStorageAdvisories(!!folder);
}

setRepositoryRegistryAvailabilityListener(unavailable => {
  const restoreFocus = unavailable && elements['storage-advisories'].contains(document.activeElement);
  catalogRegistryUnavailable = unavailable;
  renderAdvisories();
  if (restoreFocus) elements['retry-repositories'].focus({preventScroll:true});
});

function render() {
  const state = session.state;
  const workspace = state.workspace;
  const view = workspace && page === 'workspaces' ? 'detail' : page;
  const busy = state.workspaceActionPending || storageSettingsBusy();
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
  elements['add-workspace'].disabled = busy || !!state.openingId;
  elements['choose-folder'].disabled = busy || !!state.openingId;
  elements['dismiss-notice'].hidden = elements.notice.hidden = !state.notice;
  elements.notice.textContent = state.notice;
  if (view === 'workspaces') {
    const outcome = repairs.state.removing && !repairs.state.requestId && !repairs.state.failed ? repairs.state.feedback : '';
    elements['removal-result'].hidden = !outcome;
    elements['removal-feedback'].textContent = outcome;
    renderCreationRecovery(state);
    renderWorkspaceList(state);
  }
  if (view === 'settings') {
    renderStorage();
    renderWorkspaceRoot();
  }
  if (view === 'repositories') renderRepositoryStorage();
  recovery.render();
  renderConnections();
  renderClone();
  renderImport();
  renderPullRequests(workspace?.id, state.loading || state.statusError || state.workspaceIssue ? null : state.rows);
  renderAdvisories();
  renderAdd();
  renderDriftReview();

  if (shownWorkspaceId !== workspace?.id) {
    shownWorkspaceId = workspace?.id;
    if (workspace) void recovery.load();
    selectedRepositoryId = undefined;
    attentionOnly = false;
  }
  if (view === 'detail') {
    renderWorkspaceLabel(elements['workspace-title'], workspace.name);
    renderWorkspaceLabel(elements['workspace-path'], displayFolder(workspace.folder));
    const savedCount = state.workspaces.find(item => item.id === workspace.id)?.worktreeCount;
    const count = state.loading || state.statusError || state.workspaceIssue ? savedCount : state.rows.length;
    const issue = state.detailIssue;
    elements['workspace-detail-count'].textContent = count === null || count === undefined ? '' : worktreeLabel(count);
    elements['workspace-path-issue'].hidden = !issue;
    elements['workspace-path-issue'].textContent = issue ? pathIssueSummary(issue, issue.asset !== 'workspace') : '';
    elements.refresh.textContent = issue || state.statusError ? 'Check again' : 'Refresh status';
    elements['locate-open-workspace'].hidden = !canLocateOriginal(issue);
    elements['locate-open-workspace'].disabled = state.loading || !!state.openingId;
    elements['remove-workspace'].hidden = !!state.workspaceIssue;
    elements['remove-workspace'].disabled = state.loading || !!state.openingId || recovery.busy();
    elements['add-worktree'].disabled = state.loading || !!state.statusError || !!state.workspaceIssue || !!state.storageIssue || recovery.busy();
    elements['status-warning'].hidden = !state.statusError || !!state.workspaceIssue;
    elements['status-warning'].textContent = state.statusError;
    const warnings = state.warnings.filter(message => message !== state.storageIssue?.message);
    elements.warnings.hidden = warnings.length === 0;
    elements.warnings.replaceChildren(...warnings.map(message => {
      const warning = document.createElement('li');
      warning.textContent = message;
      return warning;
    }));
    renderRepositories(state);
  }

  renderNamedWorkspace(state.named, view);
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
    else if (wasOpen && !elements['choose-folder'].disabled) void restoreActionFocus(elements['choose-folder']);
  }
}

function navigate(nextPage, keepSearch = false) {
  ++selectionGeneration;
  driftReview.close();
  void additions.close();
  page = nextPage;
  if (!keepSearch) search.value = '';
  preferredWorktree = undefined;
  session.closeWorkspace();
  if (nextPage === 'workspaces') void session.loadWorkspaces();
  if (nextPage === 'connections' || nextPage === 'repositories') void connections.load();
  if (nextPage === 'repositories') void loadRepositoryLibrary();
  if (nextPage === 'repositories' || (nextPage === 'settings' && settingsSection === 'operations')) void recovery.load();
  if (nextPage === 'settings' && settingsSection === 'storage') reloadStorageSettings();
  else if (nextPage === 'settings' || nextPage === 'repositories') void storage.load();
}

async function openWorkspace(workspaceId, repositoryId) {
  ++selectionGeneration;
  driftReview.close();
  void additions.close();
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
setRecoveryBackupOpener(openBackupReview);
setRepositoryRebuildOpener(id => {
  if (!recovery.active()) void clones.rebuild(id);
});

for (const name of ['repositories', 'connections', 'settings']) {
  elements['show-' + name].addEventListener('click', () => navigate(name));
}
for (const section of settingsSections) {
  elements['settings-' + section].addEventListener('click', () => {
    if (section !== settingsSection) void additions.close();
    settingsSection = section;
    elements['page-content'].scrollTop = 0;
    if (section === 'storage') reloadStorageSettings();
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
    void additions.open(session.state.workspace.id);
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
function reloadStorageSettings() {
  void Promise.all([storage.load(), workspaceRoot.load()]);
}

function openBackupReview(scope, repositoryId) {
  if (!folderReviewBusy()) void driftReview.backup(scope, repositoryId);
}

for (const controls of [storageControls, workspaceRootControls]) {
  const { setting } = controls;
  const choose = elements[controls.choose];
  choose.addEventListener('click', async () => {
    if (choose.disabled || folderReviewBusy()) return;
    await setting.choose();
    if (!setting.state.review) void restoreActionFocus(choose);
  });
  elements[controls.recheck].addEventListener('click', () => {
    if (folderReviewBusy()) return;
    if ([storage, workspaceRoot].some(({ state }) => canReviewRegistryBackup(state.readErrorCode))) {
      reloadStorageSettings();
    } else {
      void setting.load();
    }
  });
  elements[controls.confirm].addEventListener('click', setting.confirm);
  elements[controls.cancel].addEventListener('click', setting.cancel);
  elements[controls.dialog].addEventListener('cancel', event => {
    event.preventDefault();
    void setting.cancel();
  });
}

elements['review-storage-backup'].addEventListener('click', () => openBackupReview('storage'));
for (const id of ['review-workspace-registry-backup', 'review-storage-registry-backup']) {
  elements[id].addEventListener('click', () => openBackupReview('registry'));
}
function recheckRepositories() {
  void Promise.all([loadRepositoryLibrary(), storage.load()]);
}
elements['recheck-repositories'].addEventListener('click', recheckRepositories);
elements['retry-repositories'].addEventListener('click', recheckRepositories);
for (const mode of ['grid', 'list']) {
  elements['layout-' + mode].addEventListener('click', () => {
    layout = mode;
    renderWorkspaceList(session.state);
  });
}
elements['open-last-workspace'].addEventListener('click', () => {
  if (session.state.lastOpenedId) openWorkspace(session.state.lastOpenedId);
});
elements['locate-last-workspace'].addEventListener('click', () => {
  const id = session.state.lastOpenedId;
  if (canLocateOriginal(session.state.workspaces.find(workspace => workspace.id === id)?.issue)) {
    void driftReview.locate(id);
  }
});
elements['locate-open-workspace'].addEventListener('click', () => {
  const { workspace, workspaceIssue } = session.state;
  if (workspace && canLocateOriginal(workspaceIssue)) void driftReview.locate(workspace.id);
});
elements['remove-workspace'].addEventListener('click', () => {
  const { workspace, workspaceIssue, loading, openingId } = session.state;
  if (workspace && !workspaceIssue && !loading && !openingId && !recovery.busy()) void driftReview.remove(workspace);
});
elements['dismiss-removal'].addEventListener('click', () => {
  repairs.dismissFeedback();
  elements['workspaces-title'].focus();
});
function canStartCheckoutReview() {
  const { workspace, loading, openingId, statusError, workspaceIssue } = session.state;
  return !!workspace && !loading && !openingId && !statusError && !workspaceIssue;
}

elements['review-missing-checkout'].addEventListener('click', () => {
  const { workspace, rows } = session.state;
  if (canStartCheckoutReview() && canReviewMissingCheckout(rows.find(row => row.id === selectedRepositoryId))) {
    void driftReview.recreate(workspace.id, selectedRepositoryId);
  }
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
elements['add-workspace'].addEventListener('click', session.openNamedCreation);
elements['named-workspace-form'].addEventListener('submit', event => {
  event.preventDefault();
  void session.createNamedWorkspace(elements['workspace-name'].value);
});
elements['cancel-named-workspace'].addEventListener('click', session.cancelNamedCreation);
namedDialog.addEventListener('cancel', event => {
  event.preventDefault();
  session.cancelNamedCreation();
});
elements['recheck-named-workspace-root'].addEventListener('click', () => {
  void session.checkNamedRoot();
  elements['workspace-name'].focus();
});
elements['open-workspace-root-settings'].addEventListener('click', () => {
  if (session.cancelNamedCreation()) {
    openSettings('storage');
    elements['workspace-root-title'].focus();
  }
});
elements['register-created-workspace'].addEventListener('click', async () => {
  if (!session.cancelNamedCreation()) return;
  await session.choose();
  if (visibleView === 'workspaces' && !session.state.review && session.state.creationRecovery) {
    elements['workspace-creation-recovery-detail'].focus();
  }
});
elements['refresh-workspace-library'].addEventListener('click', () => {
  if (!session.cancelNamedCreation()) return;
  search.value = '';
  void session.loadWorkspaces();
  elements['workspace-creation-recovery-detail'].focus();
});
elements['dismiss-creation-recovery'].addEventListener('click', () => {
  session.dismissCreationRecovery();
  elements['workspaces-title'].focus();
});
elements['retry-workspaces'].addEventListener('click', session.loadWorkspaces);
for (const tab of ['worktrees-tab', 'pr-tab']) {
  elements[tab].addEventListener('click', () => {
    ++selectionGeneration;
    if (tab === 'pr-tab') void additions.close();
    renderAdvisories();
  });
}
elements['create-workspace'].addEventListener('click', session.confirmCreation);
elements.refresh.addEventListener('click', session.refresh);
elements['show-all'].addEventListener('click', () => {
  ++selectionGeneration;
  attentionOnly = false;
  renderRepositories(session.state);
});
elements['show-attention'].addEventListener('click', () => {
  ++selectionGeneration;
  attentionOnly = true;
  renderRepositories(session.state);
});
async function cancelReview() {
  await session.cancelCreation();
  if (!dialog.open) void restoreActionFocus(elements['choose-folder']);
}

elements['cancel-create'].addEventListener('click', cancelReview);
dialog.addEventListener('cancel', event => {
  event.preventDefault();
  void cancelReview();
});
void session.loadWorkspaces();
