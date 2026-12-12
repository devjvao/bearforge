const assert = require('node:assert/strict');
const { test } = require('node:test');

const checkCI = require('./ocr-ci.cjs');

// Excerpts from hosted scale jobs 150193982791 and 150419409020.
// Keep the runner log framing, with the branch and commit values replaced.
const legacyLog = [
  "2026-12-11T18:12:41.4280546Z ##[group]Run actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
  "2026-12-11T18:12:42.4028141Z [command]/usr/bin/git checkout --progress --force refs/remotes/pull/35/merge",
  "2026-12-11T18:12:42.4481443Z [command]/usr/bin/git log -1 --format=%H",
  "2026-12-11T18:12:42.4510395Z dddddddddddddddddddddddddddddddddddddddd",
  "2026-12-11T18:12:42.4888791Z ##[group]Run actions/setup-go@b7ad1dad31e06c5925ef5d2fc7ad053ef454303e"
].join('\n');
const modernLog = [
  "2026-12-12T00:53:44.1196718Z ##[group]Run actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
  "2026-12-12T00:53:45.0443466Z [command]/usr/bin/git checkout --progress --force refs/remotes/pull/35/merge",
  "2026-12-12T00:53:45.0746746Z [command]/usr/bin/git log -1 --format=%H",
  "2026-12-12T00:53:45.0767243Z dddddddddddddddddddddddddddddddddddddddd",
  "2026-12-12T00:53:45.1939561Z ##[group]Run test \"$(git rev-parse HEAD)\" = \"$GITHUB_SHA\"",
  "2026-12-12T00:53:45.1940590Z \u001b[36;1mtest \"$(git rev-parse HEAD)\" = \"$GITHUB_SHA\"\u001b[0m",
  "2026-12-12T00:53:45.1941642Z \u001b[36;1mprintf 'OCR CI snapshot base-ref=%s head-ref=%s\\n' \"$OCR_CI_BASE_REF\" \"$OCR_CI_HEAD_REF\"\u001b[0m",
  "2026-12-12T00:53:45.1972375Z shell: /usr/bin/bash --noprofile --norc -e -o pipefail {0}",
  "2026-12-12T00:53:45.1973131Z env:",
  "2026-12-12T00:53:45.1973624Z   OCR_CI_BASE_REF: main",
  "2026-12-12T00:53:45.1974261Z   OCR_CI_HEAD_REF: topic",
  "2026-12-12T00:53:45.1974950Z ##[endgroup]",
  "2026-12-12T00:53:45.2051572Z OCR CI snapshot base-ref=main head-ref=topic",
  "2026-12-12T00:53:45.2146766Z ##[group]Run actions/setup-go@b7ad1dad31e06c5925ef5d2fc7ad053ef454303e"
].join('\n');

const mergeSha = 'd'.repeat(40);
const baseSha = 'b'.repeat(40);
const headSha = 'a'.repeat(40);
const checkoutStep = 'Run actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1';
const jobNames = ['scale', 'Desktop frontend', 'test (ubuntu-latest)', 'test (macos-latest)',
  'test (windows-latest)', 'Desktop native (ubuntu-24.04)', 'Desktop native (macos-latest)',
  'Desktop native (windows-latest)'];
let nextRepositoryID = 1;

async function resolve({ modern, log }) {
  const repository = { id: nextRepositoryID++, default_branch: 'main' };
  const pr = {
    number: 35,
    state: 'open',
    user: { login: 'owner' },
    base: { ref: 'main', sha: baseSha, repo: repository },
    head: { ref: 'topic', sha: headSha, repo: repository },
    merge_commit_sha: mergeSha
  };
  const run = {
    id: 321, run_number: 1, run_attempt: 1, event: 'pull_request',
    status: 'completed', conclusion: 'success', head_branch: 'topic', head_sha: headSha,
    head_repository: repository, pull_requests: [pr],
    display_title: modern
      ? `CI PR #35 base-sha=${baseSha} head-sha=${headSha} head-repo=${repository.id} merge-sha=${mergeSha} run=321`
      : 'An editable legacy pull request title'
  };
  const steps = [{ number: 2, name: checkoutStep, conclusion: 'success' }];
  if (modern) {
    steps.push({
      number: 3, name: `OCR CI checkout refs/pull/35/merge ${mergeSha}`, conclusion: 'success'
    });
  }
  const paginate = (method, options) => method(options);
  paginate.iterator = async function* (method, options) {
    yield { data: await method(options) };
  };
  const github = {
    paginate,
    rest: {
      pulls: { get: async () => ({ data: pr }) },
      actions: {
        listWorkflowRuns: async () => [run],
        getWorkflowRun: async () => ({ data: run }),
        listJobsForWorkflowRun: async () => jobNames.map((name, index) => ({
          id: index + 1, name, run_attempt: 1, status: 'completed', conclusion: 'success', steps
        })),
        downloadJobLogsForWorkflowRun: async () => {
          if (log === undefined) throw Object.assign(new Error('Log unavailable'), { status: 404 });
          return { data: log };
        }
      },
      repos: { getContent: async () => ({ data: { type: 'file', sha: 'ci-definition' } }) },
      git: { getCommit: async () => ({ data: { parents: [{ sha: baseSha }, { sha: headSha }] } }) }
    }
  };
  const output = {};
  await checkCI({
    github,
    context: {
      eventName: 'issue_comment',
      issue: { number: pr.number },
      payload: { repository },
      repo: { owner: 'owner', repo: 'bearforge' }
    },
    core: { info() {}, setOutput(name, value) { output[name] = value; } }
  });
  return output;
}

test('accepts archived modern CI checkout and ref proof', async () => {
  const output = await resolve({ modern: true, log: modernLog });
  assert.equal(output.ci_run_id, 321);
  assert.equal(output.head_ref, 'topic');
});

test('accepts archived legacy checkout regardless of editable title', async () => {
  const output = await resolve({ modern: false, log: legacyLog });
  assert.equal(output.ci_run_id, 321);
});

test('refuses a missing checkout log with either CI definition', async () => {
  for (const modern of [true, false]) {
    assert.deepEqual(await resolve({ modern }), {});
  }
});

test('rejects modern ref proof from a later step', async () => {
  const lines = modernLog.split('\n');
  const output = lines.splice(lines.findIndex(line => line.includes('Z OCR CI snapshot ')), 1);
  assert.deepEqual(await resolve({ modern: true, log: lines.concat(output).join('\n') }), {});
});
