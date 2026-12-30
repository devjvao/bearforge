import { isHttpsSource } from './clone-session.mjs';
import { displayFolder } from './workspace-session.mjs';

export function suggestedRepositoryId(source, kind) {
  let path = source.trim();
  if (kind === 'remote') {
    if (/^(https|ssh):\/\//i.test(path)) {
      try {
        path = new URL(path).pathname;
      } catch {
        return '';
      }
    } else {
      const scp = path.match(/^(?:[^@\s/:]+@)?(?:\[[^\]]+\]|[^\s/:]+):(.+)$/);
      if (!scp) return '';
      path = scp[1];
    }
  }
  const name = path.split(/[/\\]/).filter(Boolean).at(-1) || '';
  return name.replace(/\.git$/i, '').toLowerCase()
    .replace(/[^a-z0-9._-]+/g, '-').replace(/^[^a-z0-9]+/, '').slice(0, 64).replace(/\.+$/, '');
}

function sourceText(source, kind) {
  return kind === 'remote' ? source : displayFolder(source);
}

export function bindCloneView(elements, session, storage, openAdd) {
  const dialog = elements['clone-dialog'];
  const form = elements['clone-form'];
  const source = elements['clone-source'];
  const repository = elements['clone-id'];
  const choose = elements['browse-clone-source'];
  const submit = elements['review-clone'];
  const access = elements['clone-connection'];
  const add = elements['clone-add-connection'];
  let shownKind, shownAccounts, shownForm;
  let storageNotice;
  let opener;
  let suggestId = true;

  function updateEditor() {
    const {state} = session;
    const https = isHttpsSource(state.sourceKind, source.value);
    elements['clone-source-hint'].textContent = state.sourceKind === 'local'
      ? 'The new bare clone will use this folder as its origin.'
      : https ? 'Public clones use anonymous access. Private clones use a matching connection and save Git access for this URL.'
        : 'Use an HTTPS or SSH clone URL.';
    const id = repository.value;
    const folder = storage.state.status?.folder;
    const preview = https && folder && /^[a-z0-9][a-z0-9._-]{0,63}$/.test(id);
    const destination = elements['clone-planned-destination'];
    if (preview) {
      const path = displayFolder(folder);
      const separator = path.includes('\\') ? '\\' : '/';
      destination.textContent = state.review ? displayFolder(state.review.destination) : path.replace(/[\\/]$/, '') + separator + id + '.git';
    }
    elements['clone-destination-preview'].hidden = !preview;
    submit.textContent = state.form === 'reviewing' ? 'Checking\u2026' : https ? 'Clone' : 'Review clone';
  }

  function updateSuggestion() {
    if (suggestId) repository.value = suggestedRepositoryId(source.value, session.state.sourceKind);
    updateEditor();
  }

  source.addEventListener('input', updateSuggestion);
  repository.addEventListener('input', () => { suggestId = !repository.value; updateEditor(); });
  for (const kind of ['remote', 'local']) {
    elements['clone-kind-' + kind].addEventListener('click', () => session.setSourceKind(kind));
  }
  access.addEventListener('change', () => { submit.disabled = !access.value; });
  elements['clone-edit-source'].addEventListener('click', session.edit);
  add.addEventListener('click', () => {
    const review = session.state.review;
    const isCurrent = () => !!review && session.state.form === 'account' && session.state.review === review;
    void openAdd(add, id => {
      if (isCurrent()) void session.continueWith(id);
    }, message => {
      storageNotice = {review, message};
      renderClone();
    }, isCurrent);
  });
  form.addEventListener('submit', event => {
    event.preventDefault();
    if (session.state.form === 'account') void session.continueWith(access.value);
    else void session.review(source.value.trim(), repository.value);
  });
  choose.addEventListener('click', async () => {
    const selected = await session.chooseSource();
    if (!selected) return;
    source.value = displayFolder(selected);
    updateSuggestion();
    repository.focus();
  });
  elements['cancel-clone'].addEventListener('click', session.close);
  dialog.addEventListener('cancel', event => {
    event.preventDefault();
    void session.close();
  });
  elements['confirm-clone'].addEventListener('click', session.confirm);
  elements['rebuild-checked'].addEventListener('change', event => session.acknowledgeRebuild(event.target.checked));

  function renderClone() {
    const state = session.state;
    if (state.form === 'closed') {
      if (dialog.open) {
        dialog.close();
        const fallback = state.rebuilding ? elements['repositories-title'] : elements['clone-repository'];
        const original = opener?.isConnected && !opener.disabled && opener.getClientRects().length ? opener : null;
        (state.rebuilding && !state.requestId ? original ?? fallback : fallback).focus();
      }
      shownForm = 'closed';
      return;
    }

    const opened = !dialog.open;
    if (opened) opener = document.activeElement;
    const reset = opened || shownKind !== state.sourceKind;
    if (reset) {
      form.reset();
      suggestId = true;
      shownKind = state.sourceKind;
    }
    const local = state.sourceKind === 'local';
    const reviewed = state.form === 'review';
    const needsAccount = state.form === 'account';
    const running = state.form === 'cloning';
    for (const kind of ['remote', 'local']) {
      const button = elements['clone-kind-' + kind];
      button.setAttribute('aria-pressed', String(kind === state.sourceKind));
      button.disabled = state.form !== 'edit';
    }
    elements['clone-source-label'].textContent = local ? 'Local Git repository' : 'Repository URL';
    source.placeholder = local ? 'Absolute folder path' : 'https://github.com/owner/repo.git';
    choose.hidden = !local;
    source.disabled = repository.disabled = choose.disabled = state.form !== 'edit';
    elements['clone-title'].textContent = state.rebuilding ? 'Rebuild missing repository?' : reviewed ? 'Review bare clone' : 'Clone repository';
    elements['clone-inputs'].hidden = reviewed || state.rebuilding;
    elements['clone-summary'].hidden = !reviewed;
    elements['confirm-clone'].hidden = !reviewed;
    elements['rebuild-confirmation'].hidden = !reviewed || !state.rebuilding;
    elements['rebuild-checked'].checked = state.rebuildChecked === true;
    elements['confirm-clone'].disabled = state.rebuilding && !state.rebuildChecked;
    elements['confirm-clone'].textContent = state.rebuilding ? 'Rebuild repository' : 'Clone repository';
    elements['clone-review-status'].hidden = !state.rebuilding || state.form === 'blocked';
    elements['clone-review-status'].textContent = reviewed ? 'Review ready.' : 'Checking the saved repository…';
    if (reviewed) {
      elements['clone-review-id'].textContent = state.review.repositoryId;
      elements['clone-review-source'].textContent = sourceText(state.review.source, state.review.sourceKind ?? state.sourceKind);
      elements['clone-review-destination'].textContent = displayFolder(state.review.destination);
    }
    updateEditor();
    elements['clone-account-fields'].hidden = !needsAccount;
    if (storageNotice?.review !== state.review) storageNotice = undefined;
    elements['clone-account-message'].textContent = needsAccount ? storageNotice?.message || state.formError : '';
    const hasAccounts = state.accounts.length > 0;
    access.hidden = elements['clone-connection-label'].hidden = !needsAccount || !hasAccounts;
    if (needsAccount && shownAccounts !== state.accounts) {
      const options = state.accounts.map(row => new Option(row.name, row.id));
      access.replaceChildren(new Option('Choose a connection', ''), ...options);
      shownAccounts = state.accounts;
    }
    access.disabled = !needsAccount || !hasAccounts;
    submit.hidden = state.rebuilding || reviewed || running || (needsAccount && !hasAccounts);
    submit.disabled = needsAccount ? !access.value : state.form !== 'edit';
    elements['cancel-clone'].textContent = running ? 'Pause clone' : 'Cancel';
    elements['clone-progress'].hidden = !running;
    elements['clone-progress'].textContent = running ? state.feedback : '';
    elements['clone-form-error'].hidden = needsAccount || !state.formError;
    elements['clone-form-error'].textContent = state.formError;
    if (opened) dialog.showModal();
    if (state.rebuilding && (reset || shownForm !== state.form)) elements['cancel-clone'].focus();
    else if (reset) source.focus();
    else if (shownForm !== state.form) {
      if (needsAccount) (hasAccounts ? access : add).focus();
      else if (reviewed || running) elements['cancel-clone'].focus();
      else if (state.form === 'edit') source.focus();
    }
    shownForm = state.form;
  }
  return renderClone;
}
