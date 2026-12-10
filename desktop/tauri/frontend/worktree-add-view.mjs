import { displayFolder } from './workspace-session.mjs';

export function bindWorktreeAddView(elements, session, openRepositories) {
  const dialog = elements['add-dialog'];
  const form = elements['add-form'];
  const repository = elements['add-repository'];
  const branch = elements['add-branch'];
  let shownRepositories;


  form.addEventListener('submit', event => {
    event.preventDefault();
    void session.review(repository.value, branch.value);
  });
  elements['confirm-add'].addEventListener('click', session.confirm);
  elements['retry-add-catalog'].addEventListener('click', session.loadRepositories);
  elements['cancel-add'].addEventListener('click', session.close);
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
      if (dialog.open) {
        dialog.close();
        if (state.requestId) elements['add-feedback'].focus();
        else elements['add-worktree'].focus();
      }
      return;
    }
    const isNew = !dialog.open;
    const reviewed = state.review;
    const enterReview = reviewed && elements['add-summary'].hidden;
    const hasOptions = state.repositories.length > 0;
    const loading = state.form === 'loading';
    const editing = state.form === 'edit';
    if (isNew) {
      branch.value = '';
      dialog.showModal();
    }
    elements['add-inputs'].hidden = !!reviewed || !hasOptions;
    repository.disabled = branch.disabled = !editing || !hasOptions;
    if (shownRepositories !== state.repositories) {
      shownRepositories = state.repositories;
      const options = state.repositories.map(record => new Option(record.id, record.id));
      if (options.length > 1) options.unshift(new Option('Choose a repository', ''));
      repository.replaceChildren(...options);
      if (hasOptions && !reviewed && editing) {
        if (options.length === 1) branch.focus();
        else repository.focus();
      }
    }
    elements['add-title'].textContent = reviewed ? 'Review worktree' : 'Add worktree';
    const status = loading ? 'Reading managed repositories…'
      : !hasOptions && !state.catalogFailed ? state.catalogEmpty
        ? 'Clone a repository in Repositories to add it here.'
        : 'This workspace already contains every managed repository.' : '';
    elements['add-catalog-status'].textContent = status;
    elements['add-catalog-status'].hidden = !status;
    elements['add-form-error'].textContent = state.formError;
    elements['add-form-error'].hidden = !state.formError;
    elements['retry-add-catalog'].hidden = !state.catalogFailed;
    elements['add-open-repositories'].hidden = loading || hasOptions || state.catalogFailed;
    elements['review-add'].hidden = !!reviewed || !hasOptions;
    elements['review-add'].disabled = !editing;
    elements['review-add'].textContent = state.form === 'reviewing' ? 'Checking branch…' : 'Review worktree';
    elements['add-summary'].hidden = elements['confirm-add'].hidden = !reviewed;
    if (reviewed) {
      elements['add-review-workspace'].textContent = displayFolder(reviewed.workspaceFolder);
      elements['add-review-repository'].textContent = reviewed.repositoryId;
      elements['add-review-branch'].textContent = reviewed.branch;
      elements['add-review-source'].textContent = {
        local: 'Local · use the existing branch',
        origin: 'Origin · create a local branch at the reviewed commit',
        newLocal: 'Local HEAD · create a new local branch at the reviewed commit',
      }[reviewed.branchSource];
      elements['add-review-commit'].textContent = reviewed.commit;
      elements['add-review-destination'].textContent = displayFolder(reviewed.destination);
      if (enterReview) elements['cancel-add'].focus();
    }
  };
}
