import { displayFolder, displayPathMessage, messageFor } from './workspace-session.mjs';

const resumeLabels = {
  repair: 'Resume repair',
  import: 'Resume import',
  add: 'Resume adding worktree',
  clone: 'Resume clone',
};

const pauseLabels = {
  repair: 'Pause repair',
  add: 'Pause worktree addition',
  import: 'Pause import',
  clone: 'Pause clone',
};

const addStatuses = {
  completed: 'Added',
  awaitingConsent: 'Awaiting Git LFS consent',
  pending: 'Pending recovery',
  failed: 'Failed',
  notStarted: 'Not started',
  declined: 'Declined',
  unverified: 'Outcome unverified',
};

function renderAddResults(list, results, previous) {
  list.hidden = !results?.length;
  if (results === previous) return;
  list.replaceChildren(...(results ?? []).map(row => {
    const item = document.createElement('li');
    item.dataset.repositoryId = row.repositoryId;
    if (row.error?.code) item.dataset.errorCode = row.error.code;
    const detail = messageFor(row.error, '');
    const status = addStatuses[row.status];
    item.textContent = [
      row.repositoryId,
      row.branch,
      status,
      row.registered && row.status !== 'completed' ? 'Workspace membership saved' : '',
      detail,
    ].filter(Boolean).join(' · ');
    return item;
  }));
}

function fieldPair(label, value) {
  const pair = document.createElement('div');
  const term = document.createElement('dt');
  term.textContent = label;
  const description = document.createElement('dd');
  description.className = 'mono';
  description.textContent = value;
  pair.append(term, description);
  return pair;
}

function recoveryDetails(kind, record, workspaceName) {
  const destination = displayFolder(record.destination ?? '');
  if (kind === 'repair') {
    if (record.kind === 'remove') {
      return { title: 'Delete workspace folder', fields: [['Workspace', workspaceName(record.workspaceId)], ['Folder to delete', destination]] };
    }
    if (record.kind === 'release') {
      return { title: 'Release checkout · ' + record.repositoryId, fields: [['Workspace', workspaceName(record.workspaceId)], ['Checkout folder', destination]] };
    }
    const title = record.kind === 'relocate' ? 'Relocate workspace'
      : ['Recreate checkout', record.repositoryId].filter(Boolean).join(' · ');
    return { title, fields: [['Workspace', workspaceName(record.workspaceId)], ['Destination', destination]] };
  }
  if (kind === 'add') {
    const title = record.repositoryId ? 'Add worktree · ' + record.repositoryId : 'Unrecognized operation';
    return {
      title,
      fields: [['Workspace', workspaceName(record.workspaceId)], ['Branch', record.branch], ['Checkout folder', destination]],
    };
  }
  let title = 'Unrecognized operation';
  if (kind === 'import') title = 'Import repositories';
  else if (record.repositoryId) title = 'Clone · ' + record.repositoryId;
  const source = record.sourceKind === 'remote' ? record.source : displayFolder(record.source ?? '');
  return { title, fields: [['Source', source], ['Bare destination', destination]] };
}

function recoveryRow(kind, record, workspaceName) {
  const row = document.createElement('article');
  row.className = 'recovery-row';
  row.setAttribute('role', 'listitem');
  const title = document.createElement('strong');
  const details = recoveryDetails(kind, record, workspaceName);
  title.textContent = details.title;
  const paths = document.createElement('dl');
  for (const [label, value] of [...details.fields, ['Operation ID', record.id]]) {
    if (!value) continue;
    paths.append(fieldPair(label, value));
  }
  const detail = document.createElement('p');
  detail.textContent = displayPathMessage(record.detail || '');
  row.append(title, paths, detail);
  if (kind === 'import') {
    detail.append(...(record.rows || []).map(item => {
      const line = document.createElement('span');
      line.className = 'import-progress';
      line.textContent = item.repositoryId + ' · ' + item.status + (item.error ? ' · ' + item.error : '');
      return line;
    }));
  }
  if (record.canResume ?? (kind === 'import' && record.rows?.some(row => row.status !== 'completed'))) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'button';
    button.dataset.resumeId = record.id;
    button.dataset.workflow = kind;
    button.textContent = kind === 'repair' && record.kind === 'remove'
      ? 'Resume folder deletion' : resumeLabels[kind] ?? resumeLabels.clone;
    row.append(button);
  }
  if (kind === 'clone' ? record.canAbandon : record.canArchive) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'button';
    button.dataset.abandonId = record.id;
    button.dataset.workflow = kind;
    button.textContent = kind === 'clone' ? 'Abandon clone…' : 'Stop and archive…';
    row.append(button);
  }
  return row;
}

export function bindRecoveryView(elements, clones, additions, imports, workspaceSession, repairs) {
  const list = elements['operation-list'];
  const inlineSessions = { clone: clones, add: additions, import: imports };
  const sessions = { ...inlineSessions, repair: repairs };
  const all = Object.values(sessions);
  let displayedRecords = [], displayedWorkspaces, displayedInlineAdds, displayedRecoveryAdds;
  const load = () => Promise.all(all.map(session => session.loadOperations()));
  const activeEntry = () => Object.entries(sessions).find(([, session]) => session.state.requestId);
  const active = () => activeEntry()?.[1];
  const mostRecent = () => active() || all.reduce((latest, session) =>
    session.state.started > latest.state.started ? session : latest);
  const busy = () => !!active() || all.some(({state}) =>
    state.operationsLoading || state.operationsError || state.operations.length);

  elements['stop-clone'].addEventListener('click', clones.pause);
  elements['stop-import'].addEventListener('click', imports.pause);
  elements['stop-add'].addEventListener('click', additions.pause);
  elements['stop-recovery'].addEventListener('click', () => void active()?.pause());
  const actions = { clone: 'clone-repository', import: 'import-repositories', add: 'add-worktree' };
  for (const [kind, session] of Object.entries(inlineSessions)) {
    elements['dismiss-' + kind].addEventListener('click', () => {
      session.dismissFeedback();
      const recovery = elements['open-' + kind + '-recovery'];
      const action = elements[actions[kind]];
      const heading = elements[kind === 'add' ? 'workspace-title' : 'repositories-title'];
      (recovery.hidden ? (action.disabled ? heading : action) : recovery).focus({preventScroll:true});
    });
  }
  elements['dismiss-recovery'].addEventListener('click', () => {
    mostRecent().dismissFeedback();
    elements['settings-operations'].focus({preventScroll:true});
  });
  elements['refresh-operations'].addEventListener('click', load);
  const abandonDialog = elements['abandon-dialog'];
  let abandonOpener, abandonKind;
  function cancelAbandon() {
    const session = sessions[abandonKind];
    if (!session || session.state.abandon?.confirming) return;
    void session.cancelAbandon();
    const opener = [...list.querySelectorAll('[data-abandon-id]')].find(button => button.dataset.abandonId === abandonOpener);
    if (opener && !opener.disabled) opener.focus();
    else elements['settings-operations'].focus();
  }
  elements['cancel-abandon'].addEventListener('click', cancelAbandon);
  elements['confirm-abandon'].addEventListener('click', () => void sessions[abandonKind]?.confirmAbandon());
  abandonDialog.addEventListener('cancel', event => {
    event.preventDefault();
    cancelAbandon();
  });
  list.addEventListener('click', event => {
    const abandon = event.target.closest('button[data-abandon-id]');
    if (abandon && !abandon.disabled && !active()) {
      abandonOpener = abandon.dataset.abandonId;
      abandonKind = abandon.dataset.workflow;
      void sessions[abandonKind].reviewAbandon(abandonOpener);
      return;
    }
    const button = event.target.closest('button[data-resume-id]');
    if (button && !button.disabled && !active()) {
      void sessions[button.dataset.workflow].resume(button.dataset.resumeId);
      elements['recovery-feedback'].focus();
    }
  });

  function render() {
    const states = all.map(session => session.state);
    const [pauseKind, activeSession] = activeEntry() ?? [];
    const running = activeSession?.state;
    const pending = states.some(state => state.operations.length);
    const issue = states.find(state => state.operationsError)?.operationsError;
    const loading = states.some(state => state.operationsLoading);
    const showRecovery = !running && (pending || !!issue);
    const pauseNote = running
      ? 'Pausing keeps unfinished work in Operations and recovery.'
      : pending ? 'Resolve the pending operation before making other changes.' : '';
    for (const id of ['clone-pause-note', 'recovery-pause-note']) {
      elements[id].textContent = pauseNote;
      elements[id].hidden = !pauseNote;
    }

    const showImport = imports.state.operations.length > 0 ||
      (!clones.state.operations.length && imports.state.started > clones.state.started);
    for (const [kind, {state}] of Object.entries(inlineSessions)) {
      const sameWorkspace = kind !== 'add' || state.affectedWorkspaceId === workspaceSession.state.workspace?.id;
      const addResults = kind === 'add' && sameWorkspace ? state.results : null;
      const addOutcome = kind === 'add' && sameWorkspace && (state.failed || addResults) ? state.feedback : '';
      const inlineIssue = kind === 'add' ? '' : issue;
      const feedback = addOutcome || inlineIssue || (sameWorkspace && (state.failed || state.requestId) ? state.feedback : '')
        || (pending ? 'An unfinished operation needs attention.' : sameWorkspace ? state.feedback : '');
      // Repositories shares one recovery link for clone and import.
      const visible = kind === 'add' || kind === (showImport ? 'import' : 'clone');
      elements[kind + '-result'].hidden = !visible || (!feedback && !showRecovery);
      elements[kind + '-feedback'].textContent = feedback;
      elements[kind + '-feedback'].toggleAttribute('data-error', (sameWorkspace && state.failed && !!state.feedback) || !!inlineIssue);
      elements['dismiss-' + kind].hidden = !sameWorkspace || !!state.requestId || !state.feedback || feedback !== state.feedback;
      elements['open-' + kind + '-recovery'].hidden = !showRecovery;
      elements['stop-' + kind].hidden = !state.requestId || !sameWorkspace;
      elements['stop-' + kind].disabled = state.pausing;
      if (kind === 'add') {
        elements['add-feedback'].hidden = !feedback;
        elements['add-recovery-error'].textContent = issue ?? '';
        elements['add-recovery-error'].hidden = !issue;
        renderAddResults(elements['add-result-rows'], addResults, displayedInlineAdds);
        displayedInlineAdds = addResults;
      }
    }

    const recent = mostRecent().state;
    elements['dismiss-recovery'].hidden = !recent.feedback || !!running;
    elements['recovery-feedback'].textContent = recent.feedback;
    elements['recovery-feedback'].hidden = !recent.feedback;
    elements['recovery-feedback'].toggleAttribute('data-error', recent.failed);
    const recoveryAdds = recent === additions.state ? recent.results : null;
    const workspaces = workspaceSession.state.workspaces;
    const workspaceName = id => workspaces.find(w => w.id === id)?.name || id;
    const addWorkspace = elements['recovery-add-workspace'];
    addWorkspace.hidden = !recoveryAdds?.length;
    addWorkspace.textContent = recoveryAdds?.length ? 'Workspace ' + workspaceName(recent.affectedWorkspaceId) : '';
    renderAddResults(elements['recovery-add-result-rows'], recoveryAdds, displayedRecoveryAdds);
    displayedRecoveryAdds = recoveryAdds;
    elements['stop-recovery'].hidden = !running;
    elements['stop-recovery'].disabled = !running?.pauseReady || !!running.pausing;
    elements['stop-recovery'].textContent = running?.removing ? 'Pause removal' : pauseLabels[pauseKind ?? 'clone'];
    const status = elements['operations-status'];
    status.textContent = issue || (loading ? 'Checking for unfinished operations…'
      : pending ? '' : 'No unfinished operations.');
    status.hidden = !status.textContent;
    status.toggleAttribute('data-error', !!issue);
    list.setAttribute('aria-busy', String(loading));
    elements['refresh-operations'].disabled = loading;
    if (states.some((state, index) => displayedRecords[index] !== state.operations) || displayedWorkspaces !== workspaces) {
      list.replaceChildren(...Object.entries(sessions).flatMap(([kind, session]) =>
        session.state.operations.map(record => recoveryRow(kind, record, workspaceName))));
      displayedRecords = states.map(state => state.operations);
      displayedWorkspaces = workspaces;
    }
    const abandon = sessions[abandonKind]?.state.abandon;
    for (const button of list.querySelectorAll('button')) button.disabled = !!running || loading || !!issue || !!abandon;
    if (abandon) {
      const review = abandon.review;
      const paths = elements['abandon-paths'];
      const archive = abandonKind !== 'clone';
      const titles = { clone:'Abandon this clone?', add:'Stop adding this worktree?', import:'Stop this import?' };
      elements['abandon-title'].textContent = titles[abandonKind];
      elements['abandon-description'].textContent = archive
        ? 'You cannot resume after archiving. All files, catalog entries and Git changes stay in place. A linked worktree can still reserve its branch.'
        : 'Bearforge will retire the operation record. All files and catalog entries will be preserved.';
      elements['confirm-abandon'].textContent = archive ? 'Stop and archive' : 'Abandon clone';
      elements['abandon-status'].textContent = review ? 'Review ready.' : 'Checking the paused operation…';
      if (review && archive) {
        paths.replaceChildren(fieldPair('Operation ID', review.id), fieldPair('Archive', displayFolder(review.archive)),
          ...review.entries.flatMap(entry => {
            const label = [entry.repositoryId, entry.branch, entry.registered ? 'Registered' : 'Unregistered',
              entry.present ? 'Folder present' : 'Folder absent'].filter(Boolean).join(' · ');
            const fields = [fieldPair(label, displayFolder(entry.destination))];
            if (entry.staging) fields.push(fieldPair(entry.stagingPresent ? 'Staging (present)' : 'Staging (absent)', displayFolder(entry.staging)));
            return fields;
          }));
      } else if (review) {
        paths.replaceChildren(fieldPair('Operation ID', review.id), fieldPair('Repository', review.repositoryId),
          fieldPair('Source', review.sourceKind === 'remote' ? review.source : displayFolder(review.source)),
          fieldPair('Bare destination' + (review.destinationPresent ? ' (present)' : ' (absent)'), displayFolder(review.destination)),
          review.staging ? fieldPair('Staging folder' + (review.stagingPresent ? ' (present)' : ' (absent)'), displayFolder(review.staging))
            : fieldPair('Staging folder', 'None recorded'),
          fieldPair('Catalog entry', review.registered ? 'Registered' : 'None'));
      } else paths.replaceChildren();
      elements['confirm-abandon'].disabled = !review || abandon.confirming;
      elements['cancel-abandon'].disabled = abandon.confirming;
      if (!abandonDialog.open) abandonDialog.showModal();
    } else if (abandonDialog.open) {
      abandonDialog.close();
      const feedback = elements['recovery-feedback'];
      (feedback.hidden ? elements['settings-operations'] : feedback).focus({ preventScroll: true });
    }
  }
  return { load, busy, active, render };
}
