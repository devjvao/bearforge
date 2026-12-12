import { messageFor } from './workspace-session.mjs';

function textElement(tag, text, cls) {
  const node = document.createElement(tag);
  node.textContent = text;
  if (cls) node.className = cls;
  return node;
}

export function pullRequestBranchNote(observation, checkout) {
  const { observedAt, branch, checkoutObservation: verified } = observation;
  if (!checkout || observedAt === null || observedAt === undefined || !branch) return '';
  const started = checkout.checkoutObservationStarted;
  if (!Number.isSafeInteger(started) || !Number.isSafeInteger(verified) || started <= verified) return '';
  if (checkout.detached) {
    return `Observed for ${branch}. The checkout now has a detached HEAD.`;
  }
  if (checkout.branch && checkout.branch !== branch) {
    return `Observed for ${branch}. The checkout is now on ${checkout.branch}.`;
  }
  return '';
}

function renderPullRequest(row, item, open) {
  const record = document.createElement('div');
  record.className = 'pr-record';
  const branches = document.createElement('div');
  branches.className = 'pr-branches';
  const destination = document.createElement('span');
  destination.className = 'pr-destination';
  const state = item.state.toLowerCase();
  const badge = textElement('wa-badge', state);
  badge.dataset.status = state;
  destination.append(textElement('span', '→', 'subtle'), textElement('code', item.targetBranch), badge);
  branches.append(textElement('code', row.branch), destination);

  const summary = document.createElement('div');
  summary.className = 'pr-title-row';
  const button = textElement('button', 'Open', 'button');
  button.type = 'button';
  button.setAttribute('aria-label', 'Open pull request #' + item.number + ' in browser');
  const error = textElement('p', '', 'notice');
  error.setAttribute('role', 'alert');
  error.hidden = true;
  button.addEventListener('click', async () => {
    if (button.hasAttribute('aria-disabled')) return;
    button.setAttribute('aria-disabled', 'true');
    error.hidden = true;
    error.textContent = '';
    try {
      await open(row.repositoryId, item.number);
    } catch (cause) {
      error.textContent = messageFor(cause, 'Could not open the pull request in your browser.');
      error.hidden = false;
    } finally {
      button.removeAttribute('aria-disabled');
    }
  });
  summary.append(textElement('strong', '#' + item.number + ' · ' + item.title), button);
  record.append(branches, summary, error);
  return record;
}

function renderObservation(row, open) {
  const section = document.createElement('article');
  section.className = 'pr-repository';
  const heading = document.createElement('header');
  heading.append(textElement('h3',row.repositoryId));
  const { observedAt } = row;
  const date = observedAt === null || observedAt === undefined ? null : new Date(observedAt * 1000);
  if (date && Number.isFinite(date.getTime())) {
    const time = textElement('time','Observed ' + date.toLocaleString(),'subtle');
    time.dateTime = date.toISOString();
    heading.append(time);
  }
  section.append(heading);
  const branchNote = textElement('p', '', 'pr-branch-note notice');
  branchNote.hidden = true;
  section.append(branchNote);
  if (row.branch && !row.pullRequests.length) section.append(textElement('code', row.branch));
  if (row.error) section.append(textElement('p',row.error,'notice'));
  else if (!row.pullRequests.length) section.append(textElement('p','No pull requests found for this branch.','subtle'));
  for (const item of row.pullRequests) section.append(renderPullRequest(row, item, open));
  return section;
}

export function bindPullRequestsView(e, prs, connections, openConnections) {
  let active = false, workspaceId, lastResult, lastConnections;
  let checkoutRows = [], lastCheckoutRows;
  const picker = e['pr-connection'];
  function chooseTab(showPRs) {
    if (active !== showPRs) e['page-content'].scrollTop = 0;
    active = showPRs;
    if (!active && prs.state.loading) prs.cancel();
    if (active && !connections.state.loading) void connections.load();
    render(workspaceId);
  }
  e['worktrees-tab'].addEventListener('click', () => chooseTab(false));
  e['pr-tab'].addEventListener('click', () => chooseTab(true));
  e['pr-open-connections'].addEventListener('click', openConnections);
  e['pr-inspect'].addEventListener('click', prs.inspect);
  picker.addEventListener('change', () => {
    prs.reset(workspaceId, picker.value || null);
    render(workspaceId);
  });

  function render(id, statusRows) {
    if (workspaceId !== id) {
      workspaceId = id;
      active = false;
      checkoutRows = [];
      prs.reset(id || null);
    }
    if (statusRows !== undefined) checkoutRows = statusRows;
    e['worktrees-tab'].setAttribute('aria-pressed',String(!active));
    e['pr-tab'].setAttribute('aria-pressed',String(active));
    e['worktrees-panel'].hidden = active;
    e['pr-panel'].hidden = !active;
    if (!active) return;
    const state = prs.state;
    const {rows, loading, listError} = connections.state;
    if (lastConnections !== rows) {
      lastConnections = rows;
      picker.replaceChildren(new Option('Match repository origins',''), ...rows.map(row => new Option(row.name,row.id)));
      if (state.connectionId && !rows.some(row => row.id === state.connectionId)) prs.reset(id);
      picker.value = state.connectionId || '';
    } else picker.value = state.connectionId || '';
    const available = !!rows.length && !listError;
    picker.disabled = loading || !available;
    e['pr-open-connections'].hidden = loading || available;
    const inspect = e['pr-inspect'];
    inspect.disabled = loading || !available || state.loading;
    inspect.textContent = state.loading ? 'Inspecting…' : state.result ? 'Refresh pull requests' : 'Inspect pull requests';
    e['pr-status'].textContent = listError || (loading ? 'Reading connections…'
      : !available ? 'Add a provider connection for the repositories in this workspace.'
      : state.loading ? 'Checking worktree branches and looking up pull requests…'
      : !state.result ? 'Inspect the current worktree branches to see their pull requests.'
      : !state.result.rows.length ? 'This workspace has no worktrees to inspect.' : '');
    e['pr-status'].hidden = !e['pr-status'].textContent;
    e['pr-error'].textContent = state.error;
    e['pr-error'].hidden = !state.error;
    const resultChanged = lastResult !== state.result;
    if (resultChanged) {
      lastResult = state.result;
      e['pr-rows'].replaceChildren(...(state.result?.rows ?? []).map(row => renderObservation(row, prs.open)));
    }
    if (state.result && (resultChanged || lastCheckoutRows !== checkoutRows)) {
      lastCheckoutRows = checkoutRows;
      const byRepository = new Map((checkoutRows ?? []).map(row => [row.id, row]));
      for (const [index, row] of state.result.rows.entries()) {
        const note = e['pr-rows'].children[index].querySelector('.pr-branch-note');
        note.textContent = pullRequestBranchNote(row, byRepository.get(row.repositoryId));
        note.hidden = !note.textContent;
      }
    }
  }
  return render;
}
