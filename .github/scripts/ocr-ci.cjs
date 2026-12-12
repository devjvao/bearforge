const requiredJobs = [
  "scale",
  "Desktop frontend",
  "test (ubuntu-latest)",
  "test (macos-latest)",
  "test (windows-latest)",
  "Desktop native (ubuntu-24.04)",
  "Desktop native (macos-latest)",
  "Desktop native (windows-latest)"
];
// Each github-script step has its own process. Cache only completed jobs,
// proven checkouts and verified commits; CI runs and PRs remain live.
const completedJobs = new Map();
const provenCheckouts = new Map();
const verifiedMerges = new Set();

module.exports = async function checkCI({ github, context, core, mode }) {
  const upstream = context.payload.workflow_run;
  const readyForReview = context.eventName === 'pull_request_target'
    && context.payload.action === 'ready_for_review';
  const automatic = Boolean(upstream) || readyForReview;
  const preWrite = mode === 'pre-write';
  const expectedPR = process.env.OCR_EXPECTED_PR_NUMBER;
  const expectedRunID = Number(process.env.OCR_EXPECTED_CI_RUN_ID);
  const expectedAttempt = Number(process.env.OCR_EXPECTED_CI_RUN_ATTEMPT);
  const titlePattern = /^CI PR #([1-9][0-9]*) base-sha=([0-9a-f]{40}) head-sha=([0-9a-f]{40}) head-repo=([1-9][0-9]*) merge-sha=([0-9a-f]{40})(?: run=([1-9][0-9]*))?$/;
  const owner = context.repo.owner.toLowerCase();
  const repositoryID = context.payload.repository.id;
  if (context.payload.repository.default_branch !== 'main') {
    core.info('OCR requires main to be the repository default branch.');
    return;
  }
  if (preWrite && (!expectedPR || !expectedRunID || !expectedAttempt)) return;
  if (upstream && metadataEditTitle(upstream)) return;

  function parseSnapshot(run) {
    const match = titlePattern.exec(run.display_title || '');
    if (!match || (match[6] && Number(match[6]) !== run.id)) return null;
    return {
      prNumber: Number(match[1]),
      baseSha: match[2],
      headSha: match[3],
      headRepoId: Number(match[4]),
      mergeSha: match[5],
      runID: Number(match[6])
    };
  }

  function snapshotIDsMatch(snapshot, pr) {
    return snapshot?.prNumber === pr.number
      && snapshot.baseSha === pr.base.sha
      && snapshot.headSha === pr.head.sha
      && snapshot.headRepoId === pr.head.repo?.id
      && snapshot.mergeSha === pr.merge_commit_sha;
  }

  function eligiblePR(pr) {
    return pr.state === 'open'
      && pr.base.ref === 'main'
      && pr.base.repo?.id === repositoryID
      && pr.head.repo?.id === repositoryID
      && pr.user.login.toLowerCase() === owner
      && (!automatic || !pr.draft);
  }

  function cancelledFirstAttempt(run) {
    return run.run_attempt === 1 && run.status === 'completed'
      && run.conclusion === 'cancelled';
  }

  function associationMatches(association, pr) {
    return Number(association.number) === pr.number
      && association.head?.ref === pr.head.ref
      && association.head?.sha === pr.head.sha
      && Number(association.head?.repo?.id) === pr.head.repo?.id
      && association.base?.ref === pr.base.ref
      && association.base?.sha === pr.base.sha
      && Number(association.base?.repo?.id) === pr.base.repo?.id;
  }

  async function associatedPRNumber(run) {
    const associated = (run.pull_requests || []).map(pr => Number(pr.number));
    if (associated.length === 1) return associated[0];
    if (!associated.length) return 0;
    const jobs = await effectiveJobs(run);
    const checkout = await checkedOutMerge(jobs);
    if (checkout) return associated.includes(checkout.prNumber) ? checkout.prNumber : 0;
    if (cancelledFirstAttempt(run)) {
      return titleAssociation(run)?.prNumber || 0;
    }
    return 0;
  }

  let pullNumber = context.issue.number;
  if (expectedPR) pullNumber = Number(expectedPR);
  else if (upstream) pullNumber = await associatedPRNumber(upstream);
  else if (readyForReview) pullNumber = context.payload.pull_request?.number;
  if (!Number.isSafeInteger(pullNumber) || pullNumber < 1) {
    core.info('The CI run did not identify one pull request.');
    return;
  }

  const { data: pr } = await github.rest.pulls.get({
    ...context.repo,
    pull_number: pullNumber
  });
  if (!eligiblePR(pr)) {
    core.info('This review requires an eligible owner pull request targeting main in this repository.');
    return;
  }
  if (!pr.merge_commit_sha) {
    core.info('GitHub has not produced a merge commit for this pull request.');
    return;
  }

  if (expectedPR && (pr.number !== Number(expectedPR)
      || pr.base.ref !== process.env.OCR_EXPECTED_BASE_REF
      || pr.base.sha !== process.env.OCR_EXPECTED_BASE_SHA
      || pr.head.ref !== process.env.OCR_EXPECTED_HEAD_REF
      || pr.head.sha !== process.env.OCR_EXPECTED_HEAD_SHA
      || pr.head.repo.id !== Number(process.env.OCR_EXPECTED_HEAD_REPO_ID)
      || pr.merge_commit_sha !== process.env.OCR_EXPECTED_MERGE_SHA)) {
    core.info('The pull request snapshot changed before review.');
    return;
  }

  function matchesPullRequestRun(run) {
    // listWorkflowRuns is already scoped to ci.yml. GitHub can
    // append a ref to the path returned in the run object.
    if (run.event !== 'pull_request'
        || run.head_branch !== pr.head.ref
        || run.head_sha !== pr.head.sha
        || run.head_repository?.id !== repositoryID
        || (automatic && (run.actor?.login?.toLowerCase() !== owner
            || run.triggering_actor?.login?.toLowerCase() !== owner))) {
      return false;
    }

    const associations = Array.isArray(run.pull_requests) ? run.pull_requests : [];
    return associations.some(association => associationMatches(association, pr));
  }

  async function* listCandidates() {
    const pages = github.paginate.iterator(github.rest.actions.listWorkflowRuns, {
      ...context.repo,
      workflow_id: 'ci.yml',
      event: 'pull_request',
      branch: pr.head.ref,
      head_sha: pr.head.sha,
      per_page: 100
    });
    for await (const { data } of pages) {
      const runs = data.filter(matchesPullRequestRun)
        .sort((a, b) => b.run_number - a.run_number || b.run_attempt - a.run_attempt);
      yield* runs;
    }
  }

  async function effectiveJobs(run) {
    const cacheKey = `${repositoryID}:${run.id}:${run.run_attempt}`;
    if (run.status === 'completed' && completedJobs.has(cacheKey)) {
      return completedJobs.get(cacheKey);
    }
    const params = { ...context.repo, run_id: run.id, per_page: 100 };
    const jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRun, {
      ...params, filter: 'all'
    });
    const latestJobs = new Map();
    // A partial rerun can reuse successful jobs from earlier attempts.
    if (jobs.some(job => !Number.isSafeInteger(job.run_attempt))) {
      for (let attempt = run.run_attempt; attempt >= 1; attempt--) {
        const attemptJobs = await github.paginate(github.rest.actions.listJobsForWorkflowRunAttempt, {
          ...params, attempt_number: attempt
        });
        for (const job of attemptJobs) {
          if (!latestJobs.has(job.name)) latestJobs.set(job.name, job);
        }
        if (skippedMetadataEdit(latestJobs) || requiredJobs.every(name => latestJobs.has(name))) break;
      }
    } else {
      for (const job of jobs) {
        const previous = latestJobs.get(job.name);
        if (job.run_attempt <= run.run_attempt && (!previous || job.run_attempt > previous.run_attempt)) {
          latestJobs.set(job.name, job);
        }
      }
    }
    if (run.status === 'completed' && latestJobs.size
        && [...latestJobs.values()].every(job => job.status === 'completed')) {
      completedJobs.set(cacheKey, latestJobs);
    }
    return latestJobs;
  }

  async function checkedOutMerge(jobs) {
    // The run head SHA is the branch tip, and GitHub's PR
    // association tracks the live PR. Verify the actual checkout.
    const scale = jobs.get('scale');
    const cacheKey = `${repositoryID}:${scale?.id}`;
    if (scale?.status === 'completed' && provenCheckouts.has(cacheKey)) {
      return provenCheckouts.get(cacheKey);
    }
    const recorded = scale?.steps?.find(step => step.name.startsWith('OCR CI checkout '));
    const marker = recorded && /^OCR CI checkout refs\/pull\/([1-9][0-9]*)\/merge ([0-9a-f]{40})$/.exec(recorded.name);
    if (recorded && (recorded.conclusion !== 'success' || !marker)) return null;

    const checkout = scale?.steps?.find(step =>
      (recorded ? step.number < recorded.number : step.number === 2) && step.conclusion === 'success'
      && /^Run actions\/checkout@[0-9a-f]{40}$/.test(step.name));
    if (!checkout) return null;

    let jobLog;
    try {
      const { data } = await github.rest.actions.downloadJobLogsForWorkflowRun({
        ...context.repo,
        job_id: scale.id
      });
      jobLog = typeof data === 'string' ? data : new TextDecoder().decode(data);
    } catch (error) {
      if (error.status === 404 || error.status === 410) return null;
      throw new Error(`Could not read CI checkout evidence (HTTP ${error.status ?? 'unknown'}).`);
    }

    // Read only the checkout and verification steps, before PR code executes.
    const lines = jobLog.replace(/^\uFEFF/, '').split(/\r?\n/);
    const runGroup = /^[0-9T:.Z-]+ ##\[group\]Run /;
    const start = lines.findIndex(line => runGroup.test(line));
    if (start < 0 || !lines[start].endsWith(` ##[group]${checkout.name}`)) return null;
    const end = lines.findIndex((line, index) => index > start && runGroup.test(line));
    if (end < 0) return null;
    let result;
    if (marker) {
      if (!lines[end].endsWith(' ##[group]Run test "$(git rev-parse HEAD)" = "$GITHUB_SHA"')) return null;
      const next = lines.findIndex((line, index) => index > end && runGroup.test(line));
      const stepLog = lines.slice(end + 1, next < 0 ? lines.length : next);
      const outputStart = stepLog.findIndex(line => /^[0-9T:.Z-]+ ##\[endgroup\]$/.test(line));
      if (outputStart < 0) return null;
      const refLine = /^[0-9T:.Z-]+ OCR CI snapshot base-ref=([^ ]+) head-ref=([^ ]+)$/;
      const refs = stepLog.slice(outputStart + 1).map(line => refLine.exec(line)).filter(Boolean);
      if (refs.length !== 1) return null;
      result = {
        prNumber: Number(marker[1]), mergeSha: marker[2], modern: true,
        baseRef: refs[0][1], headRef: refs[0][2]
      };
    } else {
      // Legacy CI recorded only the pinned checkout command and SHA.
      const checkoutLog = lines.slice(start + 1, end).join('\n');
      const checkedPR = /\[command\]\/usr\/bin\/git checkout --progress --force refs\/remotes\/pull\/([1-9][0-9]*)\/merge$/m.exec(checkoutLog);
      const checkedSHA = /\[command\]\/usr\/bin\/git log -1 --format=%H\n[0-9T:.Z-]+ ([0-9a-f]{40})$/m.exec(checkoutLog);
      if (!checkedPR || !checkedSHA) return null;
      result = { prNumber: Number(checkedPR[1]), mergeSha: checkedSHA[1], modern: false };
    }
    if (scale.status === 'completed') provenCheckouts.set(cacheKey, result);
    return result;
  }

  function skippedMetadataEdit(jobs) {
    return !jobs.has('scale') && jobs.get('Metadata edit (scale checks)')?.conclusion === 'skipped';
  }

  function metadataEditTitle(run) {
    const match = /^CI skipped metadata edit for PR #[1-9][0-9]* run=([1-9][0-9]*)$/.exec(run.display_title || '');
    return Number(match?.[1]) === run.id;
  }

  function sameAttempt(run, other) {
    return run?.id === other.id && run.run_attempt === other.run_attempt;
  }

  function isSuccessful(run) {
    return run?.status === 'completed' && run.conclusion === 'success';
  }

  function checkoutMatches(run, checkout) {
    return checkout.prNumber === pr.number && checkout.mergeSha === pr.merge_commit_sha
      && (!checkout.modern || (snapshotIDsMatch(parseSnapshot(run), pr)
          && checkout.baseRef === pr.base.ref && checkout.headRef === pr.head.ref));
  }

  function titleAssociation(run) {
    const title = parseSnapshot(run);
    // Only the new CI run title embeds its own run ID. The older
    // workflow used the editable PR title, so require checkout for it.
    if (!title || title.runID !== run.id || title.headSha !== run.head_sha
        || title.headRepoId !== repositoryID) return null;
    return run.pull_requests.some(association =>
      Number(association.number) === title.prNumber
      && association.base?.sha === title.baseSha
      && association.head?.ref === run.head_branch && association.head.sha === title.headSha
      && Number(association.head.repo?.id) === title.headRepoId
      && Number(association.base.repo?.id) === repositoryID) ? title : null;
  }

  async function selectCandidate({ pinned, authorizeWake = false } = {}) {
    let wake;
    for await (const run of listCandidates()) {
      if (metadataEditTitle(run)) continue;
      const source = authorizeWake && upstream && sameAttempt(run, upstream);
      // A cancelled first attempt may have stopped before checkout.
      if (cancelledFirstAttempt(run)) {
        if (source && cancelledFirstAttempt(upstream)) {
          const checkout = await checkedOutMerge(await effectiveJobs(run));
          const exact = checkout ? checkoutMatches(run, checkout)
            : snapshotIDsMatch(titleAssociation(run), pr);
          if (exact) wake = run;
        }
        continue;
      }
      const title = run.pull_requests.length > 1 && titleAssociation(run);
      const titleForAnotherPR = title && title.prNumber !== pr.number;
      if (titleForAnotherPR && run.status !== 'completed') continue;
      if (pinned && sameAttempt(run, pinned)) return { run };
      const jobs = await effectiveJobs(run);
      if (skippedMetadataEdit(jobs)) continue;
      const checkout = await checkedOutMerge(jobs);
      if (checkout ? !checkoutMatches(run, checkout) : titleForAnotherPR) continue;
      return { run, jobs, checkout, wake };
    }
    return null;
  }

  async function currentAttempt(id, attempt) {
    let current;
    try {
      ({ data: current } = await github.rest.actions.getWorkflowRun({ ...context.repo, run_id: id }));
    } catch (error) {
      if (error.status !== 404) throw error;
      return null;
    }
    return sameAttempt(current, { id, run_attempt: attempt })
      && isSuccessful(current) && matchesPullRequestRun(current) ? current : null;
  }

  if (preWrite) {
    const current = await currentAttempt(expectedRunID, expectedAttempt);
    const selected = current && await selectCandidate({ pinned: current });
    if (selected && sameAttempt(selected.run, current) && isSuccessful(selected.run)
        && await liveSnapshotMatches()) {
      core.setOutput('matches', 'true');
    } else {
      core.info('Could not confirm the verified CI attempt is still current before publishing.');
    }
    return;
  }

  const selected = await selectCandidate({ authorizeWake: true });
  const latest = selected?.run;
  if (!latest) {
    core.info('Wait for CI on the current PR merge commit before requesting review. If the target branch advanced, update the PR branch first.');
    return;
  }
  if (!isSuccessful(latest)) {
    core.info(`OCR requires the highest-numbered CI run for this snapshot, #${latest.run_number} (attempt ${latest.run_attempt}). Wait for it to pass or rerun that CI run if it failed.`);
    return;
  }

  // A cancelled first attempt can wake an earlier success.
  if (upstream && (selected.wake
      ? latest.run_number >= selected.wake.run_number
      : !sameAttempt(latest, upstream))) {
    core.info('A newer exact CI run or attempt superseded this completion.');
    return;
  }

  if (expectedPR && !sameAttempt(latest, { id: expectedRunID, run_attempt: expectedAttempt })) {
    core.info('The verified CI run or attempt changed before review.');
    return;
  }

  if (!requiredJobs.every(name => selected.jobs.get(name)?.conclusion === 'success')) {
    core.info('CI did not pass every required job and matrix leg for this pull request.');
    return;
  }

  if (!selected.checkout) {
    core.info('CI checkout evidence for this merge commit is unavailable. Update the PR branch and wait for fresh CI.');
    return;
  }

  const mergeKey = JSON.stringify([repositoryID, pr.base.sha, pr.head.sha, pr.merge_commit_sha]);
  if (!verifiedMerges.has(mergeKey)) {
    let baseCI, mergeCI, testedMerge;
    try {
      [baseCI, mergeCI, testedMerge] = await Promise.all([
        github.rest.repos.getContent({ ...context.repo, path: '.github/workflows/ci.yml', ref: pr.base.sha }),
        github.rest.repos.getContent({ ...context.repo, path: '.github/workflows/ci.yml', ref: pr.merge_commit_sha }),
        github.rest.git.getCommit({ ...context.repo, commit_sha: pr.merge_commit_sha })
      ]);
    } catch (error) {
      if (error.status !== 404) throw error;
      core.info('The tested merge commit or CI definition is no longer available.');
      return;
    }
    const parents = testedMerge.data.parents;
    if (parents.length !== 2 || parents[0].sha !== pr.base.sha || parents[1].sha !== pr.head.sha) {
      core.info('CI must test the current base and head together.');
      return;
    }
    if (baseCI.data.type !== 'file' || mergeCI.data.type !== 'file' || baseCI.data.sha !== mergeCI.data.sha) {
      core.info('The pull request changes .github/workflows/ci.yml. Review it locally before merging.');
      return;
    }
    verifiedMerges.add(mergeKey);
  }

  if (!await currentAttempt(latest.id, latest.run_attempt)) {
    core.info('The verified CI run or attempt changed before review.');
    return;
  }

  const reselected = await selectCandidate({ pinned: latest });
  if (!reselected || !sameAttempt(reselected.run, latest) || !isSuccessful(reselected.run)) {
    core.info('The latest matching CI run or attempt changed during validation.');
    return;
  }

  async function liveSnapshotMatches() {
    const { data: livePR } = await github.rest.pulls.get({
      ...context.repo,
      pull_number: pullNumber
    });
    return eligiblePR(livePR) && snapshotIDsMatch({
      prNumber: pr.number,
      baseSha: pr.base.sha,
      headSha: pr.head.sha,
      headRepoId: pr.head.repo.id,
      mergeSha: pr.merge_commit_sha
    }, livePR) && livePR.base.ref === pr.base.ref && livePR.head.ref === pr.head.ref;
  }

  if (!await liveSnapshotMatches()) {
    core.info('The pull request changed during CI validation.');
    return;
  }

  if (expectedPR) {
    core.setOutput('matches', 'true');
    return;
  }

  core.setOutput('pr_number', pr.number);
  core.setOutput('base_ref', pr.base.ref);
  core.setOutput('base_sha', pr.base.sha);
  core.setOutput('head_ref', pr.head.ref);
  core.setOutput('head_sha', pr.head.sha);
  core.setOutput('head_repo_id', pr.head.repo.id);
  core.setOutput('merge_sha', pr.merge_commit_sha);
  core.setOutput('ci_run_id', latest.id);
  core.setOutput('ci_run_attempt', latest.run_attempt);
  core.setOutput('ci_run_number', latest.run_number);
  core.setOutput('snapshot_id', require('node:crypto').createHash('sha256')
    .update(JSON.stringify([pr.number, pr.base.ref, pr.base.sha, pr.head.ref, pr.head.sha,
      pr.head.repo.id])).digest('hex'));
};
