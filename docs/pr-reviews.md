# On-demand pull request reviews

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
credentials must be configured before reviews can run. GitHub supplies a
read-only `GITHUB_TOKEN` for resolving PR context and checking out trusted base
content. A separate App installation token posts reviews and reacts to review
requests.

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
2. Grant these **Repository permissions**: **Contents: Read-only**, **Issues:
   Read and write**, **Pull requests: Read and write**, and the automatically included **Metadata:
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
this repository with Contents read, Issues write, and Pull requests write.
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

## Requesting a review

For desktop changes, use the [desktop author checklist](../desktop/AGENTS.md#before-requesting-review) before requesting an automated review.

Once the workflow is on the default branch, the repository owner (`devjvao`)
can review an open PR, including a draft, by posting this exact text as a new
comment in the PR's Conversation tab:

```text
/open-code-review
```

Each request resolves the PR's current base branch and head commit. Post a new
command to review updated commits or retry a review. Each PR has one active
review at a time. The configured App publishes a summary and inline findings
for the full PR diff.

The App adds 👀 to the command before OCR runs. It replaces 👀 with 🎉 after
publishing a completed review, including when OCR finds no issues. A failed or
incomplete review gets 😕.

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

Test workflow approval and `/open-code-review` are independent. See
[GitHub's approval policy documentation](https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/enabling-features-for-your-repository/managing-github-actions-settings-for-a-repository#controlling-changes-from-forks-to-workflows-in-public-repositories)
and [how to approve a workflow run](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/approve-runs-from-forks).

## Validation and maintenance

Once the credentials are configured and the workflow is merged, post
`/open-code-review` on a small open PR and check **Actions > OpenCodeReview PR Review**.
Confirm that it reviews the current PR and publishes under the App's identity.
Raw review output and logs are uploaded as workflow artifacts by the OCR action.
Reviews consume OpenAI API tokens, including when manually requested again.

The workflow pins the action to an immutable commit and the OCR CLI to `1.13.11`.
Update both deliberately, checking the action inputs and Responses support.
It uses `issue_comment` for new PR conversation comments. The action checks out
trusted base content and reads PR head blobs
through Git; keep execution of PR code in the separate CI workflow.
