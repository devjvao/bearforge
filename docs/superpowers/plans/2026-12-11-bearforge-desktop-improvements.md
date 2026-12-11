# Bearforge desktop improvement implementation plan

> For agentic workers, use `superpowers:subagent-driven-development` or `superpowers:executing-plans` to work through the checklist.

**Goal.** Restore desktop recovery after interruptions, make checkout and connection behavior predictable, and improve larger workspace and repository workflows.

**Architecture.** Keep durable operations and Git subprocess policy in the Rust core. Tauri commands expose reviewed actions and cancellable reads to the JavaScript frontend. The requirements and acceptance criteria are recorded below. [Existing desktop design](../specs/2026-12-08-rust-desktop-migration-design.md)

**Tech stack.** Rust, Tauri 2, Git 2.40+, JavaScript modules, Node.js tests, and rendered Edge fixtures.

## Scope and delivery order

This plan covers the desktop app under `desktop/tauri`. Start with the two recovery failures that block unrelated work, then add the import preflight. Ship Milestone 1 as soon as it passes. The connection and checkout fixes can proceed independently. The catalog enhancements can follow.

The Windows audit reproduced the two recovery failures, the LFS pointer checkout, and the connection-list race. For each source-identified issue, first write a regression that demonstrates the behavior. Use disposable local Git repositories, fake provider responses, and test credentials. For every item, run the focused regression before and after the fix and keep the change independently reviewable with its regression.

Keep existing on-disk records readable and exercise recovery with journals created before the change. Update `desktop/README.md` with the relevant changes to recovery, LFS, credential management, navigation, and import. Paths in the milestone checklists and the test commands are relative to `desktop/tauri`.

## Milestone 1 — Restore the ability to work after an interruption

### 1. Resume Add worktree after a user commit

- [x] Extend `tests/worktree_add.rs` to pause at **Registering workspace member**, make a commit and an uncommitted edit, restart, and resume. Verify the commit and edit survive, the workspace lists one member, and another clone can start. Exercise refusal for a replaced checkout, a switched branch, and divergent or unprovable history. Keep the existing case that commits after membership publication.
- [x] In `src/workspace_add.rs`, keep the exact reviewed commit check through initial checkout verification. When resuming a journal already at `Phase::Verified` before membership publication, recheck directory identity, Git registration, and the branch before accepting the reviewed commit or a proven descendant. Use the existing Git boundary in `src/git/worktree.rs` for a local ancestry check with lazy fetch disabled. Publish membership and retire the journal only after those checks pass.
- [x] Run `cargo test --locked --test worktree_add` and document the recovery behavior.

### 2. Add Abandon to recovery for a paused standalone clone

- [x] Extend `tests/repository_clone.rs` to pause before transfer, replace the source, restart, and abandon. Verify an unrelated clone can start. Repeat after staging and after publication, including an existing catalog entry, and verify the files and catalog entries survive. Exercise stale reviews and active operations. In `tests/browser/provider-fixture.mjs`, exercise opening and canceling confirmation, as well as the resulting recovery screen after Abandon.
- [x] Add review and confirmation through `src/repository_clone.rs`, `src/desktop_clone.rs`, `src/main.rs`, `frontend/operation-session.mjs`, and `frontend/recovery-view.mjs`. Show the operation, source, destination, and recorded staging paths before confirmation. Under the mutation lock, recheck that the reviewed standalone clone is still pending and inactive. Compare the journal, staging and destination observations, and relevant catalog entry since publication can advance with the same journal phase. Refuse when a surviving Git process may still be writing. Retire only that journal and report what remains on disk. Use the validated standalone record in `src/repository_clone/journal.rs` so Abandon can succeed after source replacement or loss.
- [x] Run `cargo test --locked --test repository_clone` and the Edge recovery fixture. Confirm a canceled review, an active operation, or a changed operation leaves the journal intact. Document the files Abandon preserves.

### 3. Check for Git before confirming an import

- [x] In `src/repository_clone/import_tests.rs`, simulate Git missing from PATH with a test-scoped resolver or child process. Assert that confirmation gives an actionable error, leaves no pending operation, and permits unrelated workspace creation. Restore Git availability and confirm a fresh import successfully.
- [x] In `src/repository_clone/import.rs::confirm_import`, resolve Git before publishing the initial batch journal and use the resolved executable for the transfer. Keep `resume_import` available for genuinely interrupted transfers.
- [x] Run `cargo test --locked --lib repository_clone::import::tests` and verify existing interrupted imports still resume.

## Milestone 2 — Make checkout contents and connection behavior predictable

### 4. Disclose pointer-only Git LFS checkouts

- [x] Extend `tests/worktree_add.rs` and `tests/worktree_add_ui.mjs`. An LFS file whose asset is already cached still produces a warning with affected paths, a count, and an explanation of the pointer content. An ordinary repository on the same LFS-configured machine produces no warning. Exercise a local branch, a remote-only branch whose reviewed commit is absent locally, and declining the deferred warning. Verify review performs no fetch and declining preserves existing work and releases the pending operation.
- [x] In `src/git/worktree.rs`, inspect effective filter configuration and the tracked attributes of the reviewed tree using Git 2.40-compatible commands that never execute a filter. Account for user and system configuration when detecting LFS and keep checkout execution isolated. Preserve safeguards for other external filters.
- [x] In `src/workspace_add.rs`, `src/desktop_worktree.rs`, `frontend/worktree-add-session.mjs`, and `frontend/worktree-add-view.mjs`, require explicit acceptance before writing a pointer-only checkout. If the tree is only on the remote, disclose the deferred check during review. After the journaled fetch, inspect the pinned tree before creating the local branch or reserving the checkout directory. If the tree contains LFS paths, ask for consent. On decline, use the unapplied Add cleanup path to release the operation-owned fetch ref and retire the journal while preserving existing work. Cover a resumed deferred check so a restart cannot imply consent.
- [x] Run `cargo test --locked --test worktree_add` and `node --test tests/worktree_add_ui.mjs`. Document the warning, the files users will find, and when the deferred check appears.

### 5. Keep the Connections list complete after a save

- [x] In `tests/connections_ui.mjs`, delay the initial list request, save a new account, and complete the calls in both orders. Assert that the old and new accounts each appear once without navigating away. Keep the existing regression for a late list response after removal.
- [x] In `frontend/connections-session.mjs`, update the saved row by connection ID and reconcile it with a fresh authoritative list when a mutation invalidates an overlapping list request. Reject late responses from superseded requests.
- [x] Run `node --test tests/connections_ui.mjs`.

### 6. Check credential-storage support before requesting a token

- [x] Extend `src/connections/tests.rs` and the rendered Connections and Clone fixtures. On macOS and Linux, each **Add connection** entry point explains the limitation before token entry. A direct native save makes zero provider requests and creates no cleanup metadata. Verify the Windows save flow still works.
- [x] Expose the capability of `src/connections/secret.rs` through `src/desktop_connections.rs` and `src/main.rs`. Guard `ConnectionStore::save` in `src/connections.rs` before provider verification or registry writes. Surface the capability in `frontend/app.js`, `frontend/connections-view.mjs`, and `frontend/clone-view.mjs`.
- [x] Run `cargo test --locked --lib connections::tests` on Windows and exercise both entry points in Edge. Document the platform-specific behavior. The native macOS and Linux CI runs cover the unsupported-platform path.

### 7. Support token replacement and repository reassignment

- [x] **Replace token.** In `src/connections.rs`, its native secret adapter, the Tauri connection commands, and the Connections view, add **Replace token**. Verify the same provider installation and account identity using the existing provider identity matching, then update the secret while retaining the connection ID and existing grants. Add regressions for a different identity, a failed secret write, and preservation of revoked grants. Verify a private repository can add a remote-only branch after rotation and that a failed replacement preserves the previous usable credential.
- [x] **Reassign repository.** In the desktop connection and catalog flows, add an explicit reassignment for a repository whose connection was removed. Resolve its exact origin URL from the catalog, verify the selected account's access through the existing Git boundary, and publish the new catalog association only after verification. Exercise an account with an existing grant so reassignment still verifies current access. Verify a private repository can add a remote-only branch after reassignment, failed access verification preserves the prior catalog and grant state, and revoked grants require explicit reauthorization.
- [x] Review and verify rotation and reassignment as separate changes. Run `cargo test --locked --lib connections::tests`, `cargo test --locked --test worktree_add`, and the connection UI and Edge fixtures. Document both actions.

## Milestone 3 — Improve larger workspace and repository workflows

### 8. Cancel obsolete workspace status scans and show completed rows

- [x] Extend `tests/workspace_ui.mjs` and `tests/read_only.rs`. Switch A → B → A during a deliberately slow scan and exercise a refresh during an active scan. Only the newest request may update the view, including its streamed rows. Verify completed rows appear before the last member finishes, canceled requests stop launching Git processes, and final rows are deterministic.
- [x] Pass a request ID from `frontend/workspace-session.mjs` through `src/main.rs::workspace_status` and tie cancellation to that request with `src/desktop_requests.rs::RequestSlot`. In `src/workspace_status.rs`, preserve the existing status entry point and add cancellation and row observation for the Tauri adapter. Bound concurrent Git inspections, stop scheduling when the user leaves or refreshes, and join started workers. Render completed rows as they arrive and reconcile with the final ordered result.
- [x] Run `cargo test --locked --test read_only` and `node --test tests/workspace_ui.mjs`.

### 9. Make repository workspace counts navigable

- [x] Extend `tests/workspace_store.rs` and the rendered catalog fixture for zero, one, and multiple memberships, duplicate workspace display names, and an empty filter result. Exercise keyboard navigation and the compact window layout.
- [x] In `src/workspace.rs`, have `WorkspaceStore::list_repositories` return the IDs and display names of workspaces containing each repository. In `frontend/repository-library.mjs`, add a catalog filter and links that use those IDs. Enter the Workspaces page and use `frontend/app.js::openWorkspace(workspaceId, repositoryId)` to select the repository.
- [x] Run `cargo test --locked --test workspace_store` and both Edge viewport checks. Document filtering and navigation from the repository catalog.

### 10. Allow local destination IDs during import review

- [x] Extend native import tests in `src/repository_import.rs` and `src/repository_clone/import_tests.rs`, plus `tests/import_ui.mjs` and the rendered import fixture. Import either `team/api` or `other/api` alone, or both with distinct local IDs. Reject colliding destinations before transfer, including an existing destination that differs only in case. Pause and resume a renamed import and verify its destination and origin.
- [x] In `src/desktop_import.rs`, `frontend/import-session.mjs`, and `frontend/import-view.mjs`, let the user edit the local ID while keeping the selection tied to the provider repository ID and the URL from the reviewed discovery. In `src/repository_import.rs`, validate portable IDs, case collisions, managed entries, and occupied paths for the selected batch. Recheck the mapping under the lock before journal publication and transfer. Keep it in the existing `ImportRow` stored by the batch journal so resume uses the reviewed destination.
- [x] Run `cargo test --locked --lib repository_import::tests`, `cargo test --locked --lib repository_clone::import::tests`, and `node --test tests/import_ui.mjs`. Document how to edit a destination ID and verify the review before confirming.

## Verification and delivery

Windows verification passed the native and JavaScript suites, formatting, Clippy, the desktop build, and both Edge viewports. Native macOS and Linux verification remains pending.

Run the desktop CI checks from `desktop/tauri`. Run native suites on Windows, macOS, and Linux. [Desktop CI workflow](../../../.github/workflows/ci.yml)

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --locked --bin bearforge-tauri
```

Run JavaScript tests and the rendered workflows on Windows. Extend the fixtures for the recovery, credential, and catalog actions at both viewport sizes.

```powershell
node --test (Get-ChildItem -File tests/*.mjs).FullName
$edge = "${env:ProgramFiles(x86)}/Microsoft/Edge/Application/msedge.exe"
node tests/browser/provider-smoke.mjs "$edge" 1280,800
node tests/browser/provider-smoke.mjs "$edge" 320,480
```

The proposed scope is to preserve files when abandoning a standalone clone, require explicit consent for pointer-only LFS checkouts, and explain unavailable credential storage before token entry.
