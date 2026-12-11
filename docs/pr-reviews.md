# Automated pull request reviews

Bearforge uses [OpenCodeReview](https://github.com/alibaba/open-code-review) to
review GitHub pull requests with GPT-6.1 Sol (`gpt-6.1-sol`). Both OCR's review
effort and the model's reasoning effort are set to `high` in
[the workflow](https://github.com/devjvao/bearforge/blob/main/.github/workflows/ocr-review.yml).

## GitHub Actions configuration

In the repository's **Settings > Secrets and variables > Actions**, configure:

| Type | Name | Value | Required |
| --- | --- | --- | --- |
| Secret | `OCR_LLM_AUTH_TOKEN` | An OpenAI API key with access to `gpt-6.1-sol` and available API credits | Yes |
| Secret | `OCR_APP_PRIVATE_KEY` | Full PEM private key generated for the GitHub App | Yes |
| Variable | `OCR_APP_CLIENT_ID` | The GitHub App's Client ID, from its General settings | Yes |
| Variable | `OCR_LLM_MODEL` | `gpt-6.1-sol` | No; this is the workflow default |
| Variable | `OCR_LLM_URL` | `https://api.openai.com/v1/responses` | No; this is the workflow default |

The OpenAI model and endpoint have defaults; the OpenAI API key and GitHub App
credentials must be configured before reviews can run. Review jobs use a
read-only `GITHUB_TOKEN` for resolving PR context and checking trusted base
content. The cancellation-only job also gets `Actions: write` so it can stop
stale runs. A separate App installation token posts the review comments.

The workflow explicitly selects `openai-responses` and sends
`{"reasoning":{"effort":"high"}}`. GPT-6.1 Sol requires the Responses API for
tool calling, which OCR uses during reviews. Keep the Responses endpoint when
using this model. The action's `llm_reasoning_effort` shortcut sends the Chat
Completions field instead, so this workflow supplies the nested Responses field
through `llm_extra_body`. See the
[OpenAI model documentation](https://developers.openai.com/api/docs/models/gpt-6.1-sol)
and [OCR action inputs](https://github.com/alibaba/open-code-review/blob/178543d92fecb7fcfe2da55ffcdc4486997fa75b/action.yml).

## GitHub App identity

1. Open your personal **Settings > Developer settings > GitHub Apps > New GitHub
   App**, or configure an existing App you own. Choose the review bot's display
   name, for example `Devjvao Code Review`, and use `https://github.com/devjvao`
   as its homepage. Disable **Active** under **Webhook**; this workflow does not
   need a webhook endpoint or event subscriptions.
2. Grant these **Repository permissions**: **Contents: Read-only**, **Pull
   requests: Read and write**, and the automatically included **Metadata:
   Read-only**. Select **Only on this account** under where the App can be
   installed to keep it available for repositories in your account.
3. Create the App, then copy its **Client ID** from General settings into the
   Actions variable `OCR_APP_CLIENT_ID`. Use the Client ID, not the numeric App
   ID or a client secret.
4. Under **Private keys**, generate a key. Store the complete downloaded PEM
   contents, including its header, footer, and newlines, in the Actions secret
   `OCR_APP_PRIVATE_KEY`.
5. Under **Install App**, install it on `devjvao`, select **Only select
   repositories**, and include `bearforge` alongside any other repositories
   that will use the App. App registration alone does not grant access to the
   repository. The same App can serve multiple repositories; this workflow
   requests a token scoped only to Bearforge.

The pinned `actions/create-github-app-token` action creates a token scoped to
this repository with only Contents read and Pull requests write permissions.
It revokes the token at job completion. Installation tokens last up to one hour,
so the workflow's 30-minute limit stays within their lifetime. No installation
ID or personal access token is needed. See
[GitHub's App registration guide](https://docs.github.com/en/apps/creating-github-apps/registering-a-github-app/registering-a-github-app)
and [the token action](https://github.com/actions/create-github-app-token).

New review comments are authored by the App's bot account, typically
`<app-slug>[bot]`. Existing comments retain their original author. The pinned
OCR action cannot reliably recognize custom App comments for inline
deduplication or sticky summary ownership, so this workflow uses
`sticky_summary: 'false'` and `incremental: 'false'`. Each run posts a fresh App
summary and its inline findings; a re-review can repeat findings from an earlier
run. This keeps all existing comments and ensures each new summary is authored
by the configured App.

## Automatic and manual reviews

After this workflow is merged into the default branch, automatic reviews run
only for non-draft PRs authored by the repository owner (`devjvao`), after the
latest CI run succeeds for that PR's exact head, base, and merge commit. Opening
or updating an owner PR, retargeting it, reopening it, or marking it ready can
start CI; OCR waits for a successful run. Outside contributors' PRs do not start
paid reviews automatically.

To approve a review of a contributor's PR, or request a review again, the owner
posts a new PR conversation comment beginning with:

```text
/open-code-review
```

Only the repository owner can request or rerun OCR reviews. Other commenters,
including collaborators, cannot trigger them. Bot comments, regular issues, and
unrelated comments are ignored. Manual requests can review draft PRs, but closed
PRs are skipped. Post the command only after CI succeeds for the current PR
snapshot. A command posted while contributor CI is running is dropped, not
queued, and its completion does not start an automatic review; post the command
again after that CI run succeeds. The workflow resolves and rechecks the PR's
current base, head, and merge commit for each request. Further commits by an
outside contributor do not start another review; the owner must wait for fresh
CI and post a new command.

Each review is tied to a specific successful CI run and attempt. A newer request
for that same CI attempt replaces its previous run. A head update, target-branch
change, or PR close cancels any active OCR run for the older snapshot, including
while the review action is running. Ordinary comments do not cancel a review.
Findings appear as inline comments from the configured App, with a fresh summary
for each run. Existing inline comments are preserved. Each run reviews the full
PR diff.

CI run eligibility uses GitHub's PR association when available and checks the
tested base/head SHAs plus the synthetic merge SHA. If GitHub omits that
association, the run title must contain the exact base/head refs and SHA
snapshot and is checked against the PR API, including when multiple open PRs
share a source branch. A `pull_request` run is eligible only when
`.github/workflows/ci.yml` has the same
blob at the PR base and merge commit; a PR cannot weaken the test gate it asks
OCR to trust. CI workflow changes therefore need a trusted run from the version
on `main` before OCR can use them. A PR that changes `ci.yml` cannot use its own
PR-triggered CI for OCR; this check fails closed until trusted CI is available.
When a change to `ci.yml` reaches `main`, the CI rollout workflow dispatches a
fresh, exact-snapshot CI run for each open same-repository PR with a complete
GitHub merge snapshot. It skips fork PRs so it does not bypass GitHub's
contributor approval policy. Its validation job rejects a PR that changed while
the rollout was in flight. The rollout also supplies fresh run metadata for PRs
that only have old CI runs. Legacy CI runs for fork PRs remain eligible when
GitHub's run association proves the exact PR and tested base/head SHAs. If
GitHub omitted that association, the owner can run **CI > Run workflow** on
`main` after reviewing the fork PR and enter its current snapshot values; the
dispatch validates and tests that exact snapshot. Contributor PRs still need
the owner's `/open-code-review` comment after CI passes.

## Approving contributor test CI

The repository's **Settings > Actions > General > Approval for running fork pull
request workflows from contributors** must select **Require approval for all
external contributors**. This is a GitHub repository setting, separate from the
workflow files. It also covers returning contributors, who can bypass a
first-time-contributors-only policy.

The regular [CI workflow](https://github.com/devjvao/bearforge/blob/main/.github/workflows/ci.yml) uses `pull_request`, so
outside fork PR workflow runs wait for approval. Review the proposed changes,
then choose **Awaiting approval > Approve workflows to run** on the PR. GitHub
allows users with repository write access to approve these runs; if more writers
are added, they can approve test CI too. Owner pushes to `main` and the release
workflow's CI checks continue to run automatically.

The review workflow uses `pull_request_target` only to cancel stale OCR runs
after a PR changes or closes. It does not check out or execute PR code in that
job. The paid review starts from a successful CI `workflow_run`; contributor
PRs still require an owner command. Approving test workflows does not start an
OCR review, and `/open-code-review` does not approve test CI. See
[GitHub's approval policy documentation](https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/enabling-features-for-your-repository/managing-github-actions-settings-for-a-repository#controlling-changes-from-forks-to-workflows-in-public-repositories)
and [how to approve a workflow run](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/approve-runs-from-forks).

## Validation and maintenance

Once the credentials are configured and the workflow is merged, open a small
owner PR and check **Actions > OpenCodeReview PR Review**. Confirm that its
review appears and its summary and inline comments show the App's identity.
Then post `/open-code-review` after CI succeeds and confirm the run targets the
same base, head, and merge SHAs. For an outside PR, confirm test CI waits for
approval and OCR skips automatically; approve the test workflow, wait for it to
pass, then post the owner command. A command sent before CI passes is not queued.
For a change to `ci.yml`, confirm the trusted-main rollout dispatches exact
snapshots for the other open PRs. Raw review output and logs are uploaded as
workflow artifacts by the OCR action. Reviews consume OpenAI API tokens,
including when manually requested again.

The workflow pins the action to an immutable commit and the OCR CLI to `1.13.11`.
Update both deliberately, checking the action inputs and Responses support.
The review uses `workflow_run` after CI and `issue_comment` for owner requests.
The cancellation-only `pull_request_target` job uses read-only PR metadata and
the Actions cancellation API. The review action reads trusted base content and
PR head blobs through Git; keep execution of PR code in the separate CI
workflow.
