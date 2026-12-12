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

The OpenAI model and endpoint have defaults. Set the OpenAI API key and GitHub
App credentials before running reviews. The review jobs use a read-only
`GITHUB_TOKEN` to verify CI and read Git content. Only the cancellation job can
stop Actions runs. A separate App installation token posts review comments.

The workflow selects `openai-responses` and sends
`{"reasoning":{"effort":"high"}}`. Keep the Responses endpoint for GPT-6.1 Sol,
which uses it for tool calls during reviews.
[OpenAI model documentation](https://developers.openai.com/api/docs/models/gpt-6.1-sol)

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
`<app-slug>[bot]`. The publisher posts a fresh summary and inline findings in
the App's name. Existing comments keep their original author. A review requested
again can repeat earlier findings.

## Automatic and manual reviews

OCR reviews PRs that the repository owner (`devjvao`) opens from branches in
this repository into `main`, the trusted default branch. OCR reviews non-draft
PRs automatically when CI succeeds for their current base, head, and test
merge commit. Marking a draft ready can use CI that already passed for that
snapshot. Changing a PR's target branch starts fresh CI. Editing its title or
description skips CI and OCR.

After CI succeeds, the owner can request a review, including for a draft, by
posting a PR conversation comment beginning with:

```text
/open-code-review
```

If you post the command while CI is running, post it again after CI passes.
To repeat a review, wait for its publication to finish and post a new
command. Reviews on the same PR run one at a time. Overlapping requests for a
CI attempt share one review. A later request can finish an interrupted
publication using the saved review report.
If the target branch advances, update your PR branch from the target and push
it to start fresh CI. Use **Update branch** on the PR when available. Rerunning
an old CI run tests its original merge commit.

Each review records the PR snapshot and the successful CI attempt. Head
updates, target changes, base pushes, and PR closures stop stale reviews.
The push event on `main` cancels reviews for an earlier base commit.
Converting a PR to draft stops its automatic review. After a newer CI attempt
passes verification, it can stop an active review of an older attempt.
OCR fetches the verified base and head as Git objects. It rechecks the PR and
CI just before generating findings and again before posting them.

OCR requires GitHub to associate the CI run with the PR. It checks the required
jobs and reads the checkout verification step to identify the merge commit
that was tested. For older runs it uses the checkout section of the CI job log.
The merge parents must match the current base and head, and
`.github/workflows/ci.yml` must match the base version. Older CI runs can qualify
when GitHub still has the checkout log and can verify the exact revision.
If the evidence has expired, run fresh CI for the current PR.

For a PR that changes `.github/workflows/ci.yml`, review the changes with the
local OCR CLI before merging. GitHub can run the PR's CI, but the hosted OCR
gate requires the workflow definition already approved on the base branch.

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

Approving fork test CI starts the regular CI checks. OCR eligibility is limited
to the owner's PRs from this repository. See
[GitHub's approval policy documentation](https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/enabling-features-for-your-repository/managing-github-actions-settings-for-a-repository#controlling-changes-from-forks-to-workflows-in-public-repositories)
and [how to approve a workflow run](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/approve-runs-from-forks).

## Validation and maintenance

Once the credentials are configured and the workflow is merged, open a small
owner PR and check **Actions > OpenCodeReview PR Review**. Confirm that its
review appears and its summary and inline comments show the App's identity.
Then post `/open-code-review` after CI succeeds and confirm the run targets the
same base, head, and merge SHAs. The sanitized review report is available in
workflow artifacts. Reviews consume OpenAI API tokens, including manual
requests.

The workflow verifies the SHA-256 of the OCR CLI `1.13.11` release binary
and pins its GitHub comment publisher to an immutable commit. Check the CLI's
JSON output and Responses support when updating either pin.
The review uses `workflow_run` after CI, `pull_request_target` when a draft
becomes ready, and `issue_comment` for owner requests.
The cancellation job uses read-only PR metadata and the Actions cancellation
API. OCR reviews the Git diff from the pinned commits. CI builds and executes
the PR code in its own workflow.
