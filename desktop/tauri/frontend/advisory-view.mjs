import { displayFolder } from './workspace-session.mjs';

const titles = {
  unmanaged_clone: 'Unmanaged Git clone',
  unmanaged_linked_worktree: 'Unmanaged linked worktree',
  unregistered_bare: 'Unregistered bare repository',
  origin_changed: 'Origin changed',
};

const guidance = {
  unmanaged_clone: 'Choose a different workspace for the managed checkout or move this clone before adding a worktree at this path.',
  unmanaged_linked_worktree: 'Choose a different workspace if this checkout occupies the managed destination. If the branch is registered at another path, choose a different branch.',
  unregistered_bare: 'Choose a different repository ID, or use Local folder in Clone repository to copy it to a new managed destination.',
  origin_changed: 'Verify the saved origin separately before using this repository.',
};

function textElement(tag, text, className) {
  const element = document.createElement(tag);
  element.textContent = text;
  if (className) element.className = className;
  return element;
}

function advisoryRow(item) {
  const row = document.createElement('li');
  row.append(
    textElement('strong', titles[item.kind] ?? 'Git directory needs attention'),
    textElement('code', displayFolder(item.path)),
  );
  const details = document.createElement('div');
  details.className = 'advisory-details subtle';
  if (item.branch) details.append(textElement('span', `Branch ${item.branch}`));
  else if (item.kind === 'unmanaged_linked_worktree') details.append(textElement('span', 'Detached HEAD'));
  if (item.repositoryId) details.append(textElement('span', `Managed repository ${item.repositoryId}`));
  if (details.children.length) row.append(details);
  if (guidance[item.kind]) row.append(textElement('p', guidance[item.kind], 'subtle'));
  return row;
}

export function bindAdvisoryView(elements, scope, session) {
  const panel = elements[`${scope}-advisories`];
  const check = elements[`${scope}-advisory-check`];
  const cancel = elements[`${scope}-advisory-cancel`];
  const status = elements[`${scope}-advisory-status`];
  const error = elements[`${scope}-advisory-error`];
  const rows = elements[`${scope}-advisory-rows`];
  let shownResult;
  let suspended = false;

  check.addEventListener('click', () => {
    if (!check.disabled && !suspended && !session.state.checking) void session.check();
  });
  cancel.addEventListener('click', () => {
    if (!cancel.hidden) session.cancel();
  });

  return (available, loading = false) => {
    suspended = loading;
    const { checking, canceled, result, error: message } = session.state;
    panel.hidden = !available;
    check.disabled = !available;
    if (available && (checking || suspended)) check.setAttribute('aria-disabled', 'true');
    else check.removeAttribute('aria-disabled');
    if (available && !checking && document.activeElement === cancel) {
      check.focus();
    }
    cancel.hidden = !available || !checking;
    const shown = available ? result : null;
    if (shownResult !== shown) {
      shownResult = shown;
      rows.replaceChildren(...(shown?.advisories ?? []).map(advisoryRow));
    }
    rows.hidden = !shown?.advisories.length;
    const notices = [];
    if (available && checking) notices.push('Checking local folders…');
    if (available && canceled) notices.push('Check canceled.');
    if (shown?.capped) notices.push('The check reached its scan limit. Results are incomplete.');
    if (shown?.inaccessible) notices.push('Some folders could not be checked.');
    if (shown && notices.length === 0) {
      const count = shown.advisories.length;
      if (count) notices.push(count === 1 ? '1 advisory found.' : `${count} advisories found.`);
      else notices.push(scope === 'workspace' ? 'No unmanaged Git directories found.' : 'No bare repository advisories found.');
    }
    const notice = notices.join(' ');
    status.hidden = !available;
    if (status.textContent !== notice) status.textContent = notice;
    error.textContent = available ? message || '' : '';
    error.hidden = !error.textContent;
  };
}
