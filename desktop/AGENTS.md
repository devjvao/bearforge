# Developing the Bearforge desktop app

Apply these guidelines to changes under `desktop/`. Follow the repository-wide [working conventions](../AGENTS.md) for shared concerns. These rules capture recurring failures from the [desktop recovery review](../docs/superpowers/plans/2026-12-11-desktop-external-changes-recovery.md#ocr-follow-up).

## Put each decision in the right layer

| Layer | Responsibility |
| --- | --- |
| Rust workspace, storage, and operation modules | Verify authority, inspect local state, enforce mutation and recovery rules, and report typed outcomes. |
| `tauri/src/git.rs` and `tauri/src/git/` | Run controlled Git commands and validate Git metadata. Reuse this boundary for new probes and mutations. |
| `tauri/src/main.rs` and `tauri/src/desktop_*.rs` | Validate command inputs, own request and review tokens, launch blocking work, and carry results and errors across IPC. |
| `tauri/frontend/` | Manage request and view state, present evidence, and route explicit user actions to native commands. Durable recovery decisions belong in Rust. |

Before changing a flow, trace it from the button or command to the Rust use case and back to the view. Identify what makes the request current, which facts authorize the next effect, and what each caller sees after a refusal, failure, or cancellation. Keep IPC field names, error codes, and older on-disk records compatible with their existing callers.

## Bind filesystem effects to verified directories

- Treat a saved path as a claim and an opened directory identity as evidence. Verify the applicable workspace, storage, bare repository, checkout, and app-data directories. Use `OpenDirectory` and its bound child and file operations. Recheck the parent after a child lookup succeeds or fails so root drift reaches the correct diagnostic. [Storage helpers](tauri/src/storage.rs)
- Use the same path-claim and overlap rules in review, confirmation, and replay. Account for nested roots, case-only renames, case-distinct siblings, and filesystem links. A normalized or case-folded comparison can locate a candidate. An identity check establishes which directory it names.
- Hold the handles that protect publication and revalidate the location immediately before an effect. If the platform cannot establish the binding a write requires, preserve the existing directory and report the supported recovery path. Use the bound app-data helpers for staged files, pending journals, and registry replacement. [Bound files](tauri/src/storage/bound_file.rs), [pending operations](tauri/src/operation_file.rs)

## Keep local Git inspection read-only

- Use the `Git` adapter for Git execution. Keep its argument handling, isolated environment, prompt suppression, process supervision, output bounds, and diagnostic scrubbing. Explicit network actions use the existing transport and authorization paths. Local inspection stays offline, including for missing objects. [Git adapter](tauri/src/git.rs)
- Establish Git metadata trust before using it. Verify `.git` files, common-directory links, worktree backlinks, and effective checkout roots against the verified directories. Inspect bounded config snapshots and handle `config.worktree` where applicable. Treat external includes, redirected metadata, and unverifiable dependencies as incomplete evidence. Check the active ref backend and object format when reading refs or object IDs. [Git metadata inspection](tauri/src/git/advisory.rs), [checkout recovery ref checks](tauri/src/git/worktree/recovery_refs.rs)
- Preserve the working files, real index, refs, registry, and journals during preview, status, and backup review. Use the existing read-only probes or an isolated scratch snapshot when an inspection would otherwise refresh an index, invoke a content filter, fetch an object, or create metadata. A failed probe should explain which evidence could not be obtained.
- Preserve the distinction between a missing ref and a failed ref lookup. Before recommending a backup restore, verify the evidence relevant to that restore, including directory identity, origin, local objects, checkout links, index usability, and other worktree dependencies. Report unresolved evidence alongside positive findings. [Backup review](tauri/src/recovery_backup.rs)

## Make journal phases correspond to actual effects

1. **Review** the affected paths, branch or commit, and relevant registry and Git evidence without changing application state.
2. **Confirm** under the mutation lock. Re-read the registry, check pending operations, and revalidate the reviewed evidence at the point of use. Request a fresh review if the evidence has changed.
3. **Record** the intent and phase with the existing durable publication helpers before the corresponding effect. Preserve initialization evidence with registry writes so later registry loss leads to recovery. [Registry publication](tauri/src/state.rs)
4. **Apply and verify** the effect. Before marking a checkout verified, check its registration, index, and materialized checkout and use the platform’s existing sync path. [Checkout verification](tauri/src/git/worktree/recovery_checkout.rs)
5. **Resume** from the durable checkpoint. Prove that a failed step had no effect before retrying it. Verify a published effect before finalizing it. Retain the journal and candidate directories when the outcome is uncertain, and preserve user commits and edits made after verification. [Checkout replay](tauri/src/checkout_recovery/journal.rs), [relocation replay](tauri/src/workspace_relocation/journal.rs)

## Order observations and cancel work at the source

- Bind a read to the expected workspace, folder, and request generation. For a scan started from a displayed saved folder, validate that folder against the same registry snapshot that supplies the scan root. Close or supersede the matching request and propagate its cancellation signal into blocking loops and subprocess waits. Ignore late callbacks as a second guard. [Request slots](tauri/src/desktop_requests.rs), [advisory scan](tauri/src/advisories.rs)
- Give a bounded scan one absolute deadline. Pass the remaining budget through nested Git probes, check it again before starting another candidate, and surface budget exhaustion as a capped result. Preserve cancellation, timeout, and ordinary I/O failure as distinct outcomes.
- Honor Pause during verification and at the last safe start boundary. Let an already-started checkout write reach its safe boundary, then verify its effects before deciding what can resume. Keep the durable native outcome independent of follow-up catalog and status refreshes. [Git process supervision](tauri/src/git/local_clone.rs)
- Reconcile observations by verified order. An older folder check that finishes late must leave a newer diagnosis intact. Label a PR branch note as current only when the completed local checkout observation is known to be newer than the PR’s checkout verification. During a refresh, distinguish streamed evidence from the final snapshot. [Workspace status](tauri/src/workspace_status.rs), [PR inspection](tauri/src/workspace_pull_requests.rs), [workspace session](tauri/frontend/workspace-session.mjs)

## Make states and actions explicit in the renderer

- Keep native codes and issue details through the IPC and view layers. Distinguish missing, replaced, inaccessible, damaged, and unverified evidence. Show which asset is affected and what the user can check next. Keep verification failures separate from affirmative findings such as an absent registration. [Path issues](tauri/src/path_issue.rs)
- Treat loading, failure, verified success, and previously observed evidence as separate states. Clear actionable rows after a catalog read fails, including rows that filtering might rebuild. Retry related reads together when they depend on the same registry. While rechecking workspace status, keep the last library finding available and avoid presenting it beside fresh streamed rows as a current result.
- Drive controls from the request that can act. Show Pause for an active native repair and allow the outcome to be dismissed while unrelated reads finish. Show native errors alongside the resume location when a matching pending record permits it. Revoke a failed or dismissed review token when it may still be live.
- Keep keyboard focus through loading and completion. If a dialog opener disappears on refresh, focus a surviving row, card, or heading. Announce review completion in a persistent live region and keep status, errors, and actions reachable when evidence scrolls. Exercise both lists in a compact view by scrolling to real rows.
- Use strict null and undefined checks where zero, false, or an empty value is meaningful. Use explicit Boolean branches for evidence and a lookup for per-workflow titles, prompts, commands, or button labels. Format Windows paths with the shared display helper before rendering. [Recovery view](tauri/frontend/drift-recovery-view.mjs)

## Before requesting review

Use the existing harnesses to exercise the production entry point. For a bug fix, reproduce the old failure with a focused regression. For a safety refusal, assert that the relevant files, registry, Git state, or journal stayed intact. For a successful repair, assert the effect and the guidance or selected state that the user sees.

| Changed behavior | Regression worth demonstrating |
| --- | --- |
| Path checks or publication | Replace a directory between review and apply, or move the root during a child lookup. Verify the replacement is untouched and the diagnosis points to the right asset. |
| Journal or resume logic | Interrupt at the changed checkpoint. Exercise a zero-effect failure and an uncertain or already-published effect where those outcomes are possible. |
| Git metadata or backup review | Cover an allowed repository and the invalid or incomplete evidence being addressed. Use disposable local Git fixtures and check that real metadata is preserved. |
| Request lifecycle or observations | Complete requests in reverse order, switch the target mid-read, or pause a slow probe. Verify cancellation stops further work and stale replies cannot update the active view. |
| IPC, retry, or controls | Use the native response shape, including nested IDs and error codes. Assert that an action actually ran or stayed uncalled, and that a retry updates all dependent views. |
| Focus, dialogs, or layout | Use keyboard focus, an opener replaced by refresh, and enough actual rows to require scrolling. At 320×480, check that the final rows, outcomes, and buttons are reachable. |

From `desktop/tauri`, use the relevant commands from CI. The [native integration tests](tauri/tests/read_only.rs) exercise real disposable Git repositories. The [browser fixtures](tauri/tests/browser/provider-fixture.mjs) exercise the renderer through simulated IPC. Start with the affected test targets and run the checks that cover the final change.

```text
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --locked --bin bearforge-tauri
```

```powershell
node --test (Get-ChildItem -File tests/*.mjs).FullName
$edge = Join-Path ${env:ProgramFiles(x86)} 'Microsoft/Edge/Application/msedge.exe'
node tests/browser/provider-smoke.mjs $edge 1280,800
node tests/browser/provider-smoke.mjs $edge 320,480
```

Use `--no-default-features` for headless Rust iteration and a default-feature check for changes to native commands or startup wiring. Use Node.js 22 for the renderer checks, as CI does. Use native platform tests for filesystem and process guarantees. Record the tested platform and any capability-gated fixture, along with the evidence you could exercise. [Desktop prerequisites](README.md#build-on-windows), [CI workflow](../.github/workflows/ci.yml)

In the PR description, identify the affected desktop boundaries, the behavior the tests cover, and the checks run. Use this guide as an author pass before asking for automated review. [Requesting an OCR review](../docs/pr-reviews.md#requesting-a-review)
