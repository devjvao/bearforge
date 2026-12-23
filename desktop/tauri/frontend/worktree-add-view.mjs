import { displayFolder } from './workspace-session.mjs';

const branchSources = {
  local: 'Local · use the existing branch',
  origin: 'Origin · create a local branch at the reviewed commit',
  newLocal: 'Local HEAD · create a new local branch at the reviewed commit',
};

function pointerWarning(pointers) {
  if (pointers?.kind === 'pointers') {
    return `${pointers.count} Git LFS ${pointers.count === 1 ? 'file will' : 'files will'} contain a small text pointer with the asset's object ID and size. This checkout leaves asset contents in LFS storage, including cached assets.\n${pointers.paths.join('\n')}${pointers.count > pointers.paths.length ? '\nAdditional paths omitted.' : ''}`;
  }
  if (pointers?.kind === 'deferred') {
    return 'The reviewed commit is only on origin. After fetching it, Bearforge will check for Git LFS pointers and ask before writing any pointer files.';
  }
  return '';
}

function reviewRow(entry) {
  const row = document.createElement('article');
  row.dataset.repositoryId = entry.repositoryId;
  const name = document.createElement('h3');
  name.textContent = entry.repositoryId;
  const facts = document.createElement('dl');
  facts.className = 'operation-summary';
  const fields = [
    ['Branch', entry.branch, 'mono'],
    ['Branch source', branchSources[entry.branchSource]],
    ['Reviewed commit', entry.commit, 'mono'],
    ['Checkout folder', displayFolder(entry.destination), 'mono'],
  ];
  for (const [label, value, className] of fields) {
    const pair = document.createElement('div');
    const key = document.createElement('dt');
    key.textContent = label;
    const detail = document.createElement('dd');
    detail.textContent = value;
    if (className) detail.className = className;
    pair.append(key, detail);
    facts.append(pair);
  }
  row.append(name, facts);
  const notice = pointerWarning(entry.pointerCheckout);
  if (notice) {
    const warning = document.createElement('pre');
    warning.className = 'notice';
    warning.textContent = notice;
    row.append(warning);
  }
  return row;
}

export function bindWorktreeAddView(elements, session, openRepositories) {
  const dialog = elements['add-dialog'];
  const form = elements['add-form'];
  const body = elements['add-body'];
  const filter = elements['add-repository-filter'];
  const options = elements['add-repository-options'];
  const branches = elements['add-branches'];
  const selected = new Set();
  const branchDrafts = new Map();
  let shownRepositories;
  let shownReview;

  function showOptions() {
    const query = filter.value.trim().toLowerCase();
    const visible = shownRepositories.filter(repo => repo.id.toLowerCase().includes(query));
    options.replaceChildren(...visible.map(repo => {
      const row = document.createElement('label');
      const checkbox = document.createElement('input');
      checkbox.type = 'checkbox';
      checkbox.dataset.repositoryId = repo.id;
      checkbox.checked = selected.has(repo.id);
      const name = document.createElement('span');
      name.textContent = repo.id;
      row.append(checkbox, name);
      return row;
    }));
    elements['add-repository-list'].hidden = visible.length === 0;
    showSelectionStatus(visible.length > 0);
  }

  function showSelectionStatus(hasMatches) {
    const count = selected.size;
    elements['add-selection-status'].textContent = `${count} selected.${hasMatches ? '' : ' No matching repositories.'}`;
    elements['review-add'].textContent = count > 1 ? `Review ${count} worktrees` : 'Review worktree';
    elements['review-add'].disabled = count === 0 || session.state.form !== 'edit';
  }

  function showBranches() {
    const entries = shownRepositories.filter(repo => selected.has(repo.id));
    branches.replaceChildren(...entries.map(repo => {
      const label = document.createElement('label');
      const name = document.createElement('span');
      name.textContent = `Branch for ${repo.id}`;
      const input = document.createElement('input');
      input.type = 'text';
      input.dataset.repositoryId = repo.id;
      input.value = branchDrafts.get(repo.id) ?? '';
      input.required = true;
      input.placeholder = 'feature/my-change';
      input.spellcheck = false;
      input.autocapitalize = 'off';
      input.autocomplete = 'off';
      input.setAttribute('aria-describedby', 'add-branch-hint');
      label.append(name, input);
      return label;
    }));
    elements['add-branch-hint'].hidden = entries.length === 0;
  }

  filter.addEventListener('input', showOptions);
  options.addEventListener('change', ({target}) => {
    const id = target.dataset.repositoryId;
    if (!id) return;
    if (target.checked) selected.add(id);
    else selected.delete(id);
    showBranches();
    showSelectionStatus(true);
  });
  branches.addEventListener('input', ({target}) => {
    branchDrafts.set(target.dataset.repositoryId, target.value);
  });
  form.addEventListener('submit', event => {
    event.preventDefault();
    const entries = [...branches.querySelectorAll('input')].map(input => ({
      repositoryId: input.dataset.repositoryId, branch: input.value,
    }));
    void session.reviewEntries(entries);
  });
  elements['confirm-add'].addEventListener('click', () => session.hasPointers() ? session.acceptPointers() : session.confirm());
  elements['retry-add-catalog'].addEventListener('click', session.loadRepositories);
  elements['cancel-add'].addEventListener('click', () => session.state.decision ? session.declinePointers() : session.close());
  elements['edit-add-review'].addEventListener('click', session.editReview);
  elements['add-open-repositories'].addEventListener('click', () => {
    void session.close();
    openRepositories();
  });
  dialog.addEventListener('cancel', event => {
    event.preventDefault();
    void session.close();
  });

  return function renderAdd() {
    const state = session.state;
    if (state.form === 'closed') {
      shownReview = null;
      if (dialog.open) {
        dialog.close();
        if (elements['operations-panel'].getClientRects().length) elements['operations-title'].focus();
        else if (state.requestId) elements['add-feedback'].focus();
        else if (elements['add-worktree'].disabled) elements['workspace-title'].focus();
        else elements['add-worktree'].focus();
      }
      return;
    }
    const isNew = !dialog.open;
    const reviewed = state.review;
    const newReview = reviewed !== shownReview;
    const returnedToEdit = newReview && !reviewed && shownReview;
    const entries = reviewed?.entries;
    const count = entries?.length ?? (reviewed ? 1 : selected.size);
    const hasOptions = state.repositories.length > 0;
    const loading = state.form === 'loading';
    const editing = state.form === 'edit';
    if (isNew) {
      selected.clear();
      branchDrafts.clear();
      filter.value = '';
      shownRepositories = null;
      dialog.showModal();
    }
    elements['add-inputs'].hidden = !!reviewed || !hasOptions;
    const repositoriesChanged = shownRepositories !== state.repositories;
    if (repositoriesChanged) {
      shownRepositories = state.repositories;
      if (hasOptions) {
        if (shownRepositories.length === 1 && selected.size === 0) selected.add(shownRepositories[0].id);
        showOptions();
        showBranches();
      }
    }
    filter.disabled = elements['add-repository-list'].disabled = !editing;
    if (hasOptions) for (const input of branches.querySelectorAll('input')) input.disabled = !editing;
    if (hasOptions && !reviewed && editing && (repositoriesChanged || returnedToEdit)) {
      if (shownRepositories.length === 1 && selected.size === 1) branches.querySelector('input').focus();
      else filter.focus();
    }
    elements['add-title'].textContent = reviewed
      ? (entries ? `Review ${count} worktrees` : 'Review worktree')
      : 'Add worktrees';
    const status = reviewed ? '' : loading ? 'Reading managed repositories…'
      : !hasOptions && !state.catalogFailed ? state.catalogEmpty
        ? 'Clone a repository in Repositories to add it here.'
        : 'This workspace already contains every managed repository.' : '';
    elements['add-catalog-status'].textContent = status;
    elements['add-catalog-status'].hidden = !status;
    elements['add-form-error'].textContent = state.formError;
    elements['add-form-error'].hidden = !state.formError;
    elements['retry-add-catalog'].hidden = !state.catalogFailed;
    elements['add-open-repositories'].hidden = !!reviewed || loading || hasOptions || state.catalogFailed;
    elements['review-add'].hidden = !!reviewed || !hasOptions;
    elements['review-add'].disabled = !editing || selected.size === 0;
    elements['review-add'].textContent = state.form === 'reviewing' ? 'Checking branches…'
      : selected.size > 1 ? `Review ${selected.size} worktrees` : 'Review worktree';
    elements['add-summary'].hidden = !reviewed || !!entries;
    elements['add-batch-summary'].hidden = !entries;
    elements['confirm-add'].hidden = !reviewed;
    elements['edit-add-review'].hidden = !reviewed || !!state.decision;
    const pointers = reviewed?.pointerCheckout;
    const warning = elements['add-pointer-warning'];
    warning.textContent = pointerWarning(pointers);
    warning.hidden = !warning.textContent;
    const acceptsPointers = (entries ?? [reviewed]).some(entry => entry?.pointerCheckout?.kind === 'pointers');
    const subject = entries ? `${count} worktrees` : 'worktree';
    elements['confirm-add'].textContent = acceptsPointers
      ? `Accept pointer files and add ${subject}` : `Add ${subject}`;
    elements['cancel-add'].textContent = state.decision ? 'Decline and stop Add' : 'Cancel';
    if (entries && newReview) {
      elements['add-batch-workspace'].textContent = displayFolder(entries[0].workspaceFolder);
      elements['add-review-rows'].replaceChildren(...entries.map(reviewRow));
    }
    if (reviewed && !entries) {
      elements['add-review-workspace'].textContent = displayFolder(reviewed.workspaceFolder);
      elements['add-review-repository'].textContent = reviewed.repositoryId;
      elements['add-review-branch'].textContent = reviewed.branch;
      elements['add-review-source'].textContent = branchSources[reviewed.branchSource];
      elements['add-review-commit'].textContent = reviewed.commit;
      elements['add-review-destination'].textContent = displayFolder(reviewed.destination);
    }
    if (newReview) {
      elements['add-review-status'].textContent = reviewed
        ? (state.decision ? 'Review the Git LFS pointer files to continue.'
          : `Review ready for ${count} ${count === 1 ? 'worktree' : 'worktrees'}.`)
        : '';
      if (reviewed) {
        body.scrollTop = 0;
        body.focus();
      }
    }
    shownReview = reviewed;
  };
}
