import { displayFolder } from './workspace-session.mjs';

const unavailableKinds = new Set(['missing', 'replaced', 'inaccessible']);
const missingCheckoutKinds = new Set(['missing', 'stale_registration', 'registration_unverified']);
const reviewText = {
  locate: { title: 'Locate original workspace', loading: 'Choose the original workspace folder.' },
  backup: { title: 'Review recovery backup', loading: 'Choose a backup to inspect.' },
  recreate: { title: 'Recreate missing checkout review', loading: 'Checking the saved checkout and local Git state…' },
};

export function canReviewRegistryBackup(code) {
  return code === 'registry_missing' || code === 'invalid_registry' || code === 'registry_io';
}

export function canLocateOriginal(issue) {
  return issue?.asset === 'workspace' && unavailableKinds.has(issue.kind);
}

export function canReviewMissingCheckout(row) {
  return row?.issue?.asset === 'checkout' && missingCheckoutKinds.has(row.issue.kind);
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

const verification = verified => verified === true ? 'Verified' : 'Unverified';

function directoryIdentityText(matches) {
  if (matches === true) return 'Original directory verified';
  if (matches === false) return 'Different directory identity';
  return 'Unverified';
}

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
    let branch = registration.branch || 'Branch unverified';
    if (registration.detached === true) branch = 'Detached HEAD';
    const description = [branch, registration.head];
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
    ['Identity check', directoryIdentityText(review.identityMatch)],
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
  if (typeof review.workspaceIdentityVerified === 'boolean') facts.push(['Workspace identity', verification(review.workspaceIdentityVerified)]);
  if (typeof review.bareIdentityVerified === 'boolean') facts.push(['Bare repository identity', verification(review.bareIdentityVerified)]);
  appendFacts(body, facts);
  appendBranchFacts(body, review);
  appendRegistrations(body, review.registrations);
  const blockers = [...(review.blockers ?? [])];
  if (review.confirmationUnavailable) blockers.push(review.confirmationUnavailable);
  appendNotes(body, 'Review blockers', blockers);
}

function renderBackup(body, review) {
  const facts = [['Saved location', path(review.savedPath)], ['Selected backup', path(review.observedPath)]];
  if (typeof review.identityMatch === 'boolean') facts.push(['Directory identity', directoryIdentityText(review.identityMatch)]);
  appendFacts(body, facts);
  appendNotes(body, 'Review blockers', review.blockers);
  for (const repository of review.repositories ?? []) {
    const section = element('section', '', 'drift-recovery-member');
    section.append(element('h3', repository.repositoryId));
    appendFacts(section, [
      ['Saved bare repository', path(repository.savedPath)],
      ['Selected bare repository', path(repository.observedPath)],
      ['Directory identity', directoryIdentityText(repository.identityMatch)],
    ]);
    appendNotes(section, 'Review blockers', repository.blockers);
    body.append(section);
  }
  for (const member of review.members ?? []) {
    const section = element('section', '', 'drift-recovery-member');
    section.append(element('h3', member.repositoryId));
    appendFacts(section, [['Workspace', member.workspacePath ? path(member.workspacePath) : member.workspaceId], ['Checkout', path(member.path)]]);
    appendBranchFacts(section, member);
    appendRegistrations(section, member.registrations);
    appendNotes(section, 'Review blockers', member.blockers);
    body.append(section);
  }
}

function focusAvailable(node) {
  if (!node?.isConnected || node === document.body || node.disabled || !node.getClientRects().length) return false;
  node.focus();
  return document.activeElement === node;
}

export function bindDriftRecoveryView(elements, session, operation = {}) {
  const by = name => elements[`drift-recovery-${name}`];
  const dialog = by('dialog');
  by('close').addEventListener('click', () => session.close());
  by('confirm').addEventListener('click', () => void session.confirm());
  by('pause').addEventListener('click', () => {
    if (session.state.applying && operation.active?.()) void operation.pause?.();
  });
  dialog.addEventListener('cancel', event => {
    event.preventDefault();
    session.close();
  });

  let shownReview;
  let shownTarget;
  let opener;
  let wasApplying = false;
  return () => {
    const { target, loading, applying, review, error } = session.state;
    const reviewStatus = by('review-status');
    if (!target || loading || applying || error) {
      if (reviewStatus.textContent) reviewStatus.textContent = '';
    } else if (review && shownReview !== review) {
      const blocked = review.confirmationUnavailable || review.blockers?.length ||
        review.members?.some(member => member.blockers?.length) ||
        review.repositories?.some(repository => repository.blockers?.length);
      reviewStatus.textContent = blocked ? 'Review ready. Blockers found.' : 'Review ready.';
    }
    const facts = by('facts');
    if (!target) {
      if (dialog.open) {
        const targetAtClose = shownTarget;
        const originalOpener = opener;
        const succeeded = wasApplying;
        dialog.close();
        // The app can render replacement worktree rows later in this turn.
        queueMicrotask(() => {
          if (dialog.open || session.state.target) return;
          if (!succeeded && focusAvailable(originalOpener)) return;
          (operation.focusTargets?.(targetAtClose, succeeded) ?? []).some(focusAvailable);
        });
      }
      shownTarget = undefined;
      opener = undefined;
      wasApplying = false;
      if (shownReview) facts.replaceChildren();
      shownReview = undefined;
      return;
    }

    const locating = target.kind === 'locate';
    const backup = target.kind === 'backup';
    const text = Object.hasOwn(reviewText, target.kind) ? reviewText[target.kind] : reviewText.recreate;
    by('title').textContent = text.title;
    by('loading').hidden = !loading && !applying;
    by('loading').textContent = applying ? operation.progress?.() || 'Applying the reviewed repair…' : text.loading;
    by('error').hidden = !error;
    by('error').textContent = error;
    by('resume-hint').hidden = !error || !operation.pending?.(target);
    facts.hidden = !review;
    by('close').disabled = !!applying;
    by('confirm').hidden = backup || !review?.canConfirm || !review.token;
    by('confirm').disabled = !!applying || session.canApply?.() === false;
    by('confirm').textContent = locating ? 'Use original folder' : 'Recreate checkout';
    by('pause').hidden = !applying || !operation.pause || !operation.active?.();
    by('pause').disabled = by('pause').hidden || operation.canPause?.() === false || !!operation.pausing?.();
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
    shownTarget = target;
    wasApplying = applying;
    if (!dialog.open) {
      opener = document.activeElement;
      dialog.showModal();
    }
  };
}
