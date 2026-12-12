import { displayFolder } from './workspace-session.mjs';

const unavailableKinds = new Set(['missing', 'replaced', 'inaccessible']);

export function canReviewRegistryBackup(code) {
  return code === 'registry_missing' || code === 'invalid_registry';
}

export function canLocateOriginal(issue) {
  return issue?.asset === 'workspace' && unavailableKinds.has(issue.kind);
}

export function canReviewMissingCheckout(row) {
  return row?.issue?.asset === 'checkout' &&
    (row.issue.kind === 'missing' || row.issue.kind === 'stale_registration');
}

export function backupGuidance(issue) {
  if ((issue?.asset === 'bare' || issue?.asset === 'storage') && unavailableKinds.has(issue.kind)) {
    return 'If the original is lost, keep any verified backup separate and preserve pending operation journals for a restore review.';
  }
  return '';
}

function element(tag, text = '', className = '') {
  const node = document.createElement(tag);
  node.textContent = text;
  if (className) node.className = className;
  return node;
}

function appendFacts(body, rows) {
  const list = element('dl', '', 'drift-recovery-fact-list');
  for (const [label, value] of rows) {
    const row = element('div');
    row.append(element('dt', label), element('dd', value));
    list.append(row);
  }
  body.append(list);
}

function appendNotes(body, title, notes) {
  if (!notes?.length) return;
  const list = element('ul', '', 'drift-recovery-notes');
  list.append(...notes.map(note => element('li', note)));
  body.append(element('h3', title), list);
}

const path = value => value ? displayFolder(value) : 'Unavailable';
const observedBranch = ({ observedBranch, observedHead, observedDetached }) =>
  observedBranch || (observedDetached ?? !!observedHead ? 'Detached HEAD' : 'Unavailable');

const verification = verified => verified ? 'Verified' : 'Unverified';

function appendBranchFacts(body, review) {
  appendFacts(body, [
    ['Expected branch', review.expectedBranch],
    ['Expected commit', review.expectedHead ?? 'Unavailable'],
    ['Observed branch', observedBranch(review)],
    ['Observed commit', review.observedHead ?? 'Unavailable'],
  ]);
}

function appendRegistrations(body, registrations) {
  if (!registrations?.length) return;
  const list = element('ul', '', 'drift-recovery-registrations');
  for (const registration of registrations) {
    const item = element('li');
    const description = [registration.branch || (registration.head ? 'Detached HEAD' : undefined), registration.head];
    if (registration.locked) description.push('Locked');
    if (registration.stale) description.push('Stale');
    if (registration.incomplete) description.push('Incomplete');
    if (registration.atSavedPath) description.push('At saved path');
    item.append(element('code', path(registration.path)));
    const detail = description.filter(Boolean).join(' · ');
    if (detail) item.append(element('p', detail, 'subtle'));
    list.append(item);
  }
  body.append(element('h3', 'Git registrations'), list);
}

function renderLocate(body, review) {
  appendFacts(body, [
    ['Saved workspace folder', path(review.savedPath)],
    ['Selected folder', path(review.observedPath)],
    ['Saved directory identity', review.savedIdentity],
    ['Selected directory identity', review.observedIdentity],
    ['Identity check', review.identityMatch ? 'Original directory verified' : 'Different directory identity'],
  ]);
  appendNotes(body, 'Review blockers', review.blockers);
  for (const member of review.members ?? []) {
    const section = element('section', '', 'drift-recovery-member');
    section.append(element('h3', member.repositoryId));
    appendFacts(section, [
      ['Saved checkout', path(member.savedPath)],
      ['Checkout path under selected folder', path(member.observedPath)],
    ]);
    appendBranchFacts(section, member);
    appendRegistrations(section, member.registrations);
    appendNotes(section, 'Review blockers', member.blockers);
    body.append(section);
  }
}

function renderCheckout(body, review) {
  const facts = [
    ['Repository', review.repositoryId],
    ['Saved checkout', path(review.savedPath)],
    ['Observed checkout', path(review.observedPath)],
    ['Managed bare repository', path(review.barePath)],
  ];
  if (review.workspaceIdentityVerified != null) facts.push(['Workspace identity', verification(review.workspaceIdentityVerified)]);
  if (review.bareIdentityVerified != null) facts.push(['Bare repository identity', verification(review.bareIdentityVerified)]);
  appendFacts(body, facts);
  appendBranchFacts(body, review);
  appendRegistrations(body, review.registrations);
  appendNotes(body, 'Review blockers', review.blockers);
}

function renderBackup(body, review) {
  const facts = [['Saved location', path(review.savedPath)], ['Selected backup', path(review.observedPath)]];
  if (review.identityMatch != null) facts.push(['Directory identity', review.identityMatch ? 'Original directory verified' : 'Different directory identity']);
  appendFacts(body, facts);
  appendNotes(body, 'Review blockers', review.blockers);
  for (const repository of review.repositories ?? []) {
    const section = element('section', '', 'drift-recovery-member');
    section.append(element('h3', repository.repositoryId));
    appendFacts(section, [
      ['Saved bare repository', path(repository.savedPath)],
      ['Selected bare repository', path(repository.observedPath)],
      ['Directory identity', repository.identityMatch == null ? 'Unverified' : repository.identityMatch ? 'Original directory verified' : 'Different directory identity'],
    ]);
    appendNotes(section, 'Review blockers', repository.blockers);
    body.append(section);
  }
  for (const member of review.members ?? []) {
    const section = element('section', '', 'drift-recovery-member');
    section.append(element('h3', member.repositoryId));
    appendFacts(section, [['Workspace', member.workspacePath || member.workspaceId], ['Checkout', path(member.path)]]);
    appendBranchFacts(section, member);
    appendRegistrations(section, member.registrations);
    appendNotes(section, 'Review blockers', member.blockers);
    body.append(section);
  }
}

export function bindDriftRecoveryView(elements, session, operation = {}) {
  const by = name => elements[`drift-recovery-${name}`];
  const dialog = by('dialog');
  by('close').addEventListener('click', () => session.close());
  by('confirm').addEventListener('click', () => void session.confirm());
  by('pause').addEventListener('click', () => void operation.pause?.());
  dialog.addEventListener('cancel', event => {
    event.preventDefault();
    session.close();
  });

  let shownReview;
  return () => {
    const { target, loading, applying, review, error } = session.state;
    const facts = by('facts');
    if (!target) {
      if (dialog.open) dialog.close();
      if (shownReview) facts.replaceChildren();
      shownReview = undefined;
      return;
    }

    const locating = target.kind === 'locate';
    const backup = target.kind === 'backup';
    by('title').textContent = locating ? 'Locate original workspace' : backup ? 'Review recovery backup' : 'Recreate missing checkout review';
    by('loading').hidden = !loading && !applying;
    by('loading').textContent = applying ? operation.progress?.() || 'Applying the reviewed repair…'
      : locating ? 'Choose the original workspace folder.' : backup ? 'Choose a backup to inspect.' : 'Checking the saved checkout and local Git state…';
    by('error').hidden = !error;
    by('error').textContent = error;
    facts.hidden = !review;
    by('close').disabled = !!applying;
    by('confirm').hidden = backup || !review?.canConfirm || !review.token;
    by('confirm').disabled = !!applying;
    by('confirm').textContent = locating ? 'Use original folder' : 'Recreate checkout';
    by('pause').hidden = !applying || !operation.pause;
    by('pause').disabled = !!operation.pausing?.();
    if (shownReview !== review) {
      facts.replaceChildren();
      if (review) {
        if (backup) renderBackup(facts, review);
        else if (locating) renderLocate(facts, review);
        else renderCheckout(facts, review);
        appendNotes(facts, 'What survives', review.preserves);
        appendNotes(facts, 'What a replacement cannot recover', review.cannotRecover);
        appendNotes(facts, 'Restore guidance', review.guidance);
      }
      shownReview = review;
    }
    if (!dialog.open) dialog.showModal();
  };
}
