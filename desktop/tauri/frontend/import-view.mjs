import { displayFolder } from './workspace-session.mjs';

export function bindImportView(e, imports, connections, openConnections) {
  const dialog = e['import-dialog'];
  const picker = e['import-connection'];
  const query = e['import-query'];
  const list = e['import-rows'];
  const selectMatches = e['select-import-matches'];
  const deselectMatches = e['deselect-import-matches'];
  const state = imports.state;
  let cachedDiscovery, cachedQuery, cachedConnections, cachedReview, cachedResults;

  picker.addEventListener('change', () => imports.selectConnection(picker.value));
  query.addEventListener('input', () => { state.query = query.value; render(); });
  e['discover-repositories'].addEventListener('click', imports.discover);
  function changeMatches(selected, action, alternative) {
    const hadFocus = document.activeElement === action;
    imports.selectMatches(selected);
    if (hadFocus && action.disabled && !alternative.disabled) alternative.focus();
  }
  selectMatches.addEventListener('click', () => changeMatches(true, selectMatches, deselectMatches));
  deselectMatches.addEventListener('click', () => changeMatches(false, deselectMatches, selectMatches));
  list.addEventListener('change', event => {
    if (event.target.matches('input[type=checkbox]')) imports.select([event.target.value], event.target.checked);
  });
  list.addEventListener('input', event => {
    if (event.target.matches('input[data-import-id]')) imports.setRepositoryId(event.target.dataset.importId, event.target.value);
  });
  e['cancel-import'].addEventListener('click', imports.close);
  e['review-import'].addEventListener('click', imports.review);
  e['back-import'].addEventListener('click', imports.back);
  e['confirm-import'].addEventListener('click', imports.confirm);
  e['import-open-connections'].addEventListener('click', () => { imports.close(); openConnections(); });
  dialog.addEventListener('cancel', event => { event.preventDefault(); imports.close(); });

  function resultRow(title, detail) {
    const row = document.createElement('div');
    row.className = 'import-item';
    const name = document.createElement('strong');
    name.textContent = title;
    const note = document.createElement('span');
    note.className = 'subtle';
    note.textContent = detail;
    row.append(name, note);
    return row;
  }

  function render() {
    if (cachedResults !== state.results) {
      cachedResults = state.results;
      e['import-outcomes'].replaceChildren(...(state.results ?? []).map(row =>
        resultRow(row.repositoryId, row.error ? row.status + ' · ' + row.error : row.status)));
    }
    if (!state.open) {
      if (dialog.open) { dialog.close(); e['import-repositories'].focus(); }
      cachedReview = null;
      return;
    }
    const opening = !dialog.open;
    const previousReview = cachedReview;
    const {rows,loading,listError} = connections.state;
    if (cachedConnections !== rows) {
      picker.replaceChildren(...rows.map(row => new Option(row.name, row.id)));
      cachedConnections = rows;
    }
    picker.value = state.connectionId;
    const review = state.review;
    const picking = !review;
    e['import-title'].textContent = review ? 'Review import' : 'Import repositories';
    e['import-picker'].hidden = !picking || !rows.length || !!listError;
    e['discover-repositories'].disabled = !state.connectionId || !!state.pending || loading;
    e['discover-repositories'].textContent = state.pending === 'discover' ? 'Discovering…' : state.discovery ? 'Discover again' : 'Discover repositories';
    e['import-open-connections'].hidden = !picking || loading || (!!rows.length && !listError);
    const message = listError || (loading ? 'Reading connections…' : !rows.length ? 'Add a connection to discover repositories.' : '');
    e['import-status'].textContent = message;
    e['import-status'].hidden = !message;
    e['import-selection'].hidden = !state.discovery || !picking;
    e['import-error'].textContent = state.error;
    e['import-error'].hidden = !state.error;
    query.disabled = !!state.pending;
    if (query.value !== state.query) query.value = state.query;
    const hits = imports.matches();
    if (cachedDiscovery !== state.discovery || cachedQuery !== state.query) {
      cachedDiscovery = state.discovery; cachedQuery = state.query;
      list.replaceChildren(...hits.map((row, index) => {
        const option = document.createElement('div');
        option.className = 'import-option';
        const check = document.createElement('input');
        check.type = 'checkbox';
        check.id = 'import-choice-' + index;
        check.value = row.id;
        const item = document.createElement('div');
        item.className = 'import-item';
        const name = document.createElement('label');
        name.htmlFor = check.id;
        name.textContent = row.fullName;
        item.append(name);
        if (row.disabledReason) {
          const reason = document.createElement('span');
          reason.className = 'subtle';
          reason.textContent = row.disabledReason;
          item.append(reason);
        } else {
          const destination = document.createElement('label');
          destination.className = 'import-local-id';
          destination.textContent = 'Local ID';
          const input = document.createElement('input');
          input.type = 'text';
          input.dataset.importId = row.id;
          input.setAttribute('aria-label', 'Local ID for ' + row.fullName);
          input.spellcheck = false;
          input.autocapitalize = 'off';
          input.autocomplete = 'off';
          input.maxLength = 64;
          destination.append(input);
          item.append(destination);
        }
        option.append(check, item);
        return option;
      }));
    }
    for (const [index, option] of [...list.children].entries()) {
      const row = hits[index];
      const check = option.querySelector('input[type=checkbox]');
      check.checked = state.selected.has(row.id);
      check.disabled = !!state.pending || !!row.disabledReason;
      const input = option.querySelector('input[data-import-id]');
      if (input) {
        const value = imports.repositoryId(row);
        if (input.value !== value) input.value = value;
        input.disabled = !!state.pending;
      }
    }
    e['import-empty'].hidden = hits.length > 0;
    e['import-empty'].textContent = state.query ? 'No repositories match your search.' : 'This connection returned no repositories.';
    e['import-count'].textContent = state.selected.size + ' selected';
    selectMatches.disabled = !!state.pending || !hits.some(row => !row.disabledReason && !state.selected.has(row.id));
    deselectMatches.disabled = !!state.pending || !hits.some(row => state.selected.has(row.id));
    e['review-import'].hidden = !state.discovery || !picking;
    e['review-import'].disabled = !state.selected.size || !!state.pending;
    e['import-review'].hidden = !review;
    if (review && review !== cachedReview) {
      const name = rows.find(row => row.id === state.connectionId)?.name || 'the selected connection';
      e['import-review-caption'].textContent = 'Cloning saves Git access to these repositories on ' + name + '. You can revoke access in Connections.';
      e['import-destinations'].replaceChildren(...review.rows.map(row => {
        const item = resultRow(row.fullName, displayFolder(row.destination));
        const origin = document.createElement('code');
        origin.textContent = row.cloneUrl;
        item.append(origin);
        return item;
      }));
    }
    cachedReview = review;
    e['back-import'].hidden = e['confirm-import'].hidden = !review;
    if (review) e['confirm-import'].textContent = 'Clone ' + review.rows.length + (review.rows.length === 1 ? ' repository' : ' repositories');
    if (opening) {
      dialog.showModal();
      (rows.length && !listError ? picker : e['import-open-connections']).focus();
    } else if (review && !previousReview) {
      e['back-import'].focus();
    } else if (!review && previousReview) {
      query.focus();
    }
  }
  return render;
}
