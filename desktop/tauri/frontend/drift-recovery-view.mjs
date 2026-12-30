import { displayFolder, displayPathMessage } from './workspace-session.mjs';

const unavailableKinds = new Set(['missing', 'replaced', 'inaccessible']);
const missingCheckoutKinds = new Set(['missing', 'stale_registration', 'registration_unverified', 'invalid_git']);
const reviewText = {
  locate: { title: 'Locate original workspace', loading: 'Choose the original workspace folder.', confirm: 'Use original folder' },
  backup: { title: 'Review recovery backup', loading: 'Choose a backup to inspect.' },
  recreate: { title: 'Recreate missing checkout review', loading: 'Checking the saved checkout and local Git state…', confirm: 'Recreate checkout' },
  release: { title: 'Release this checkout?', loading: 'Checking the registration, index and private Git history…', confirm: 'Release checkout' },
  remove: { title: 'Remove workspace from Bearforge?', loading: 'Checking the workspace folder and registered repositories…', confirm: 'Remove workspace' },
  deleteFolder: { title: 'Delete the workspace folder?', loading: 'Checking files, worktrees and local history…', confirm: 'Delete folder and contents' },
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

function renderRelease(body, review, acknowledge) {
  body.append(element('p', 'If you moved the checkout, cancel and restore it to the saved path. Releasing it will invalidate its old Git link.', 'notice'));
  appendFacts(body, [
    ['Repository', review.repositoryId], ['Saved checkout', path(review.savedPath)],
    ['Branch kept', review.expectedBranch], ['Commit', review.expectedHead],
    ['Registration retained at', path(review.retainedPath)],
  ]);
  body.append(element('p', 'Bearforge will remove this workspace member and free its branch for Add worktree. ' +
    (review.residualFiles ? 'Existing files stay in place. Move them to a safe location before reusing the folder.' : 'The missing checkout will stay absent.')));
  const label = element('label');
  const check = element('input');
  check.type = 'checkbox';
  check.id = 'checked-missing-checkout';
  check.addEventListener('change', () => acknowledge(check.checked));
  label.append(check, ' I checked for a moved checkout and will no longer use its old Git link.');
  body.append(label);
}

function renderRemoval(body, review, changeMode) {
  const deleting = review.deleteFolder;
  body.append(element('p', deleting
    ? 'This permanently deletes the folder and its contents, removes the Git worktree registrations and removes the workspace from Bearforge. Shared bare repositories and branch history stay intact.'
    : 'Bearforge will stop listing this workspace. The folder, checkout files and Git worktree registrations will stay in place.',
    deleting ? 'notice' : ''));
  appendFacts(body, [
    ['Workspace folder', path(review.folder)],
    ['Registered repositories', review.members.length],
  ]);
  if (deleting && !review.canConfirm) {
    body.append(element('p', 'Deletion blocked. Resolve the issues below and review again, or keep the folder.'));
  }
  appendNotes(body, 'Needs attention', review.blockers.map(displayPathMessage));
  const mode = element('button', deleting ? 'Keep folder instead…' : 'Advanced · Review folder deletion…', 'button');
  mode.id = 'change-removal-mode';
  mode.type = 'button';
  mode.addEventListener('click', changeMode);
  body.append(mode);
  // Show affected repositories first, keeping the saved order within each group.
  const members = [...review.members].sort((a, b) => Number(b.blockers.length > 0) - Number(a.blockers.length > 0));
  for (const member of members) {
    const section = element('section', '', 'drift-recovery-member');
    section.append(element('h3', member.repositoryId));
    const facts = [['Checkout', path(member.path)], ['Saved branch', member.branch]];
    if (deleting) facts.push(['Commit', member.head ?? 'Unverified']);
    appendFacts(section, facts);
    appendNotes(section, 'Needs attention', member.blockers.map(displayPathMessage));
    body.append(section);
  }
  return mode;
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
  let changeMode;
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
      changeMode = undefined;
      return;
    }

    const locating = target.kind === 'locate';
    const backup = target.kind === 'backup';
    const removing = target.kind === 'remove';
    const deleting = removing && target.deleteFolder === true;
    const text = reviewText[deleting ? 'deleteFolder' : target.kind];
    by('title').textContent = text.title;
    by('loading').hidden = !loading && !applying;
    by('loading').textContent = applying ? operation.progress?.() || (removing ? 'Removing the workspace…' : 'Applying the reviewed repair…') : text.loading;
    by('error').hidden = !error;
    by('error').textContent = error;
    if (removing) by('error').dataset.errorCode = session.state.errorCode;
    by('resume-hint').hidden = !error || !operation.pending?.(target);
    by('resume-hint').textContent = removing
      ? 'Resume the pending deletion under Operations and recovery.'
      : 'Resume the pending repair under Operations and recovery.';
    facts.hidden = !review;
    by('close').disabled = !!applying;
    by('confirm').hidden = backup || review?.canConfirm !== true || !review.token;
    by('confirm').disabled = !!applying || session.canApply?.() === false || (target.kind === 'release' && !session.state.checkedMissing);
    by('confirm').textContent = text.confirm ?? '';
    by('confirm').className = deleting ? 'button button-delete' : 'button button-primary';
    by('pause').textContent = removing ? 'Pause removal' : 'Pause repair';
    by('pause').hidden = !applying || !operation.pause || !operation.active?.();
    by('pause').disabled = by('pause').hidden || operation.canPause?.() === false || !!operation.pausing?.();
    if (shownReview !== review) {
      facts.replaceChildren();
      facts.scrollTop = 0;
      changeMode = undefined;
      if (review) {
        if (backup) renderBackup(facts, review);
        else if (locating) renderLocate(facts, review);
        else if (target.kind === 'release') renderRelease(facts, review, session.acknowledgeMissing);
        else if (removing) changeMode = renderRemoval(facts, review, () => {
          by('close').focus();
          void session.changeRemovalMode();
        });
        else renderCheckout(facts, review);
        appendNotes(facts, 'What survives', review.preserves);
        appendNotes(facts, 'What a replacement cannot recover', review.cannotRecover);
        appendNotes(facts, 'Restore guidance', review.guidance);
        if (target.kind === 'recreate' && review.canReviewRelease) {
          changeMode = element('button', 'Review releasing this checkout…', 'button');
          changeMode.id = 'review-checkout-release';
          changeMode.type = 'button';
          changeMode.addEventListener('click', () => {
            by('close').focus();
            void session.reviewRelease();
          });
          facts.append(changeMode);
        }
      }
      shownReview = review;
    }
    if (changeMode) changeMode.hidden = applying || !!error;
    if (removing && wasApplying && error) by('error').focus();
    shownTarget = target;
    wasApplying = applying;
    if (!dialog.open) {
      opener = document.activeElement;
      dialog.showModal();
    }
  };
}
