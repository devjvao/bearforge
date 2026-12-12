module.exports = async function checkCI({ github, context, core }) {
  const upstream = context.payload.workflow_run;
  const titlePattern = /^CI PR #([1-9][0-9]*) base-ref=([^ ]+) base-sha=([0-9a-f]{40}) head-ref=([^ ]+) head-sha=([0-9a-f]{40}) head-repo=([1-9][0-9]*) merge-sha=([0-9a-f]{40})$/;
  const owner = context.repo.owner.toLowerCase();
  const repositoryID = context.payload.repository.id;

  function parseSnapshot(title) {
    const match = titlePattern.exec(title || '');
    if (!match) return null;
    return {
      prNumber: Number(match[1]),
      baseRef: match[2],
      baseSha: match[3],
      headRef: match[4],
      headSha: match[5],
      headRepoId: Number(match[6]),
      mergeSha: match[7]
    };
  }

  function associatedPRNumber(run) {
    const associated = (run.pull_requests || []).map(pr => Number(pr.number));
    if (associated.length === 1) return associated[0];
    // Legacy CI titles can come from the pull request itself.
    const title = run.display_title || '';
    const number = parseSnapshot(title)?.prNumber
      || Number(/^CI for PR #([1-9][0-9]*) targeting /.exec(title)?.[1]);
    return associated.includes(number) ? number : 0;
  }

  function snapshotMatches(snapshot, pr) {
    return snapshot?.prNumber === pr.number
      && snapshot.baseSha === pr.base.sha
      && snapshot.baseRef === pr.base.ref
      && snapshot.headRef === pr.head.ref
      && snapshot.headSha === pr.head.sha
      && snapshot.headRepoId === pr.head.repo?.id
      && snapshot.mergeSha === pr.merge_commit_sha;
  }

  function eligiblePR(pr) {
    return pr.state === 'open'
      && pr.base.repo?.id === repositoryID
      && pr.head.repo?.id === repositoryID
      && pr.user.login.toLowerCase() === owner
      && (!upstream || !pr.draft);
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

  const pullNumber = upstream ? associatedPRNumber(upstream) : context.issue.number;
  if (!Number.isSafeInteger(pullNumber) || pullNumber < 1) {
    core.info('The CI run did not identify one pull request.');
    return;
  }

  const { data: pr } = await github.rest.pulls.get({
    ...context.repo,
    pull_number: pullNumber
  });
  const expectedPR = process.env.OCR_EXPECTED_PR_NUMBER;
  if (!eligiblePR(pr)) {
    core.info('This review requires an open pull request from the owner in this repository.');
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

  const pullRequestRuns = await github.paginate(
    github.rest.actions.listWorkflowRuns,
    {
      ...context.repo,
      workflow_id: 'ci.yml',
      event: 'pull_request',
      branch: pr.head.ref,
      head_sha: pr.head.sha,
      per_page: 100
    }
  );

  function matchesPullRequestRun(run) {
    // listWorkflowRuns is already scoped to ci.yml. GitHub can
    // append a ref to the path returned in the run object.
    if (run.event !== 'pull_request'
        || run.head_branch !== pr.head.ref
        || run.head_sha !== pr.head.sha
        || run.head_repository?.id !== repositoryID
        || (upstream && (run.actor?.login?.toLowerCase() !== owner
            || run.triggering_actor?.login?.toLowerCase() !== owner))
        || /^CI skipped metadata edit for PR #[1-9][0-9]*$/.test(run.display_title || '')) {
      return false;
    }

    const snapshot = parseSnapshot(run.display_title);
    const associations = Array.isArray(run.pull_requests) ? run.pull_requests : [];
    // A title comes from the workflow itself. Require GitHub to
    // identify the PR, then corroborate the checkout below.
    return associations.some(association => associationMatches(association, pr))
      && (!snapshot || snapshotMatches(snapshot, pr));
  }

  async function effectiveJobs(run) {
    const jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRun, {
      ...context.repo,
      run_id: run.id,
      filter: 'all',
      per_page: 100
    });
    const latestJobs = new Map();
    for (const job of jobs) {
      const previous = latestJobs.get(job.name);
      // A partial rerun can reuse successful jobs from earlier attempts.
      if (job.run_attempt <= run.run_attempt && (!previous || job.run_attempt > previous.run_attempt)) {
        latestJobs.set(job.name, job);
      }
    }
    return latestJobs;
  }

  async function checkedOutMerge(jobs) {
    // The run head SHA is the branch tip, and GitHub's PR
    // association tracks the live PR. Verify the actual checkout.
    const scale = jobs.get('scale');
    const recorded = scale?.steps?.find(step => step.name.startsWith('OCR CI checkout '));
    if (recorded) {
      const match = /^OCR CI checkout refs\/pull\/([1-9][0-9]*)\/merge ([0-9a-f]{40})$/.exec(recorded.name);
      return recorded.conclusion === 'success' && Number(match?.[1]) === pr.number
        ? match[2] : null;
    }

    // Legacy CI did not record checkout evidence in the step metadata.
    const checkout = scale?.steps?.find(step =>
      step.number === 2 && step.conclusion === 'success'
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

    // Use only the first Run group, before any PR code executes.
    const lines = jobLog.split(/\r?\n/);
    const runGroup = /^[0-9T:.Z-]+ ##\[group\]Run /;
    const start = lines.findIndex(line => runGroup.test(line));
    if (start < 0 || !lines[start].endsWith(` ##[group]${checkout.name}`)) return null;
    const end = lines.findIndex((line, index) => index > start && runGroup.test(line));
    if (end < 0) return null;
    const checkoutLog = lines.slice(start + 1, end).join('\n');
    const checkedPR = /\[command\]\/usr\/bin\/git checkout --progress --force refs\/remotes\/pull\/([1-9][0-9]*)\/merge$/m.exec(checkoutLog);
    const checkedSHA = /\[command\]\/usr\/bin\/git log -1 --format=%H\n[0-9T:.Z-]+ ([0-9a-f]{40})$/m.exec(checkoutLog);
    return Number(checkedPR?.[1]) === pr.number ? checkedSHA?.[1] ?? null : null;
  }

  const candidates = pullRequestRuns.filter(matchesPullRequestRun)
    .sort((a, b) => b.run_number - a.run_number || b.run_attempt - a.run_attempt);
  const cancellationWakeUp = upstream && cancelledFirstAttempt(upstream);
  const cancelledRun = cancellationWakeUp
    ? candidates.find(candidate => candidate.id === upstream.id && cancelledFirstAttempt(candidate))
    : null;
  if (cancellationWakeUp && !cancelledRun) {
    core.info('The cancelled completion did not match a current first-attempt CI run.');
    return;
  }

  let latest;
  let verifiedJobs;
  for (const candidate of candidates) {
    // A cancelled first attempt may have stopped before checkout.
    if (cancelledFirstAttempt(candidate)) continue;
    let jobs;
    if (!parseSnapshot(candidate.display_title)) {
      jobs = await effectiveJobs(candidate);
      const merge = await checkedOutMerge(jobs);
      if (!merge) {
        core.info('Checkout evidence for the newest possible CI run is unavailable. Wait for CI on the current merge commit.');
        return;
      }
      if (merge !== pr.merge_commit_sha) continue;
    }
    verifiedJobs = jobs;
    latest = candidate;
    break;
  }

  if (!latest || latest.status !== 'completed' || latest.conclusion !== 'success') {
    core.info('Wait for CI on the current PR merge commit before requesting review. If the target branch advanced, update the PR branch first.');
    return;
  }

  // Concurrent first attempts can finish out of run-number order.
  // A cancellation can wake an earlier success that had to wait.
  if (upstream && (cancelledRun
      ? latest.run_number >= cancelledRun.run_number
      : latest.id !== upstream.id || latest.run_attempt !== upstream.run_attempt)) {
    core.info('A newer exact CI run or attempt superseded this completion.');
    return;
  }

  if (expectedPR && (latest.id !== Number(process.env.OCR_EXPECTED_CI_RUN_ID)
      || latest.run_attempt !== Number(process.env.OCR_EXPECTED_CI_RUN_ATTEMPT))) {
    core.info('The verified CI run or attempt changed before review.');
    return;
  }

  const requiredJobs = ['scale', 'Desktop frontend',
    'test (ubuntu-latest)', 'test (macos-latest)', 'test (windows-latest)',
    'Desktop native (ubuntu-24.04)', 'Desktop native (macos-latest)', 'Desktop native (windows-latest)'];
  const latestJobs = verifiedJobs || await effectiveJobs(latest);
  if (!requiredJobs.every(name => latestJobs.get(name)?.conclusion === 'success')) {
    core.info('CI did not pass every required job and matrix leg for this pull request.');
    return;
  }

  if (!verifiedJobs && await checkedOutMerge(latestJobs) !== pr.merge_commit_sha) {
    core.info('CI checkout evidence for this merge commit is unavailable. Update the PR branch and wait for fresh CI.');
    return;
  }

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

  let current;
  try {
    ({ data: current } = await github.rest.actions.getWorkflowRun({ ...context.repo, run_id: latest.id }));
  } catch (error) {
    if (error.status !== 404) throw error;
    core.info('The verified CI run is no longer available.');
    return;
  }
  if (current.id !== latest.id || current.run_attempt !== latest.run_attempt
      || current.status !== 'completed' || current.conclusion !== 'success'
      || !matchesPullRequestRun(current)) {
    core.info('The verified CI run or attempt changed before review.');
    return;
  }

  const { data: livePR } = await github.rest.pulls.get({
    ...context.repo,
    pull_number: pullNumber
  });
  if (!eligiblePR(livePR) || !snapshotMatches({
    prNumber: pr.number,
    baseRef: pr.base.ref,
    baseSha: pr.base.sha,
    headRef: pr.head.ref,
    headSha: pr.head.sha,
    headRepoId: pr.head.repo.id,
    mergeSha: pr.merge_commit_sha
  }, livePR)) {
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
