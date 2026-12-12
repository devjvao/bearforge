# Bearforge desktop external changes recovery plan

**Goal.** When a user changes Git or the filesystem outside Bearforge, show what changed, which workspace or repository it affects, and the safest available recovery action.

**Architecture.** Keep saved intent in the desktop registry. Derive a separate read-only observation from verified filesystem and Git state. Route any later repair that changes Git or disk through reviewed confirmation, the existing desktop store lock, and a resumable journal.

**Scope.** This audit covers the native Windows Tauri app at `46a0f5c` in the Orca worktree `desktop-drift-audit`. The proposal targets the Rust desktop store and frontend. It requires no changes to the Go CLI contract or provider operations.

## Reproduction and current behavior

The fixture used two registered folders, `workspace` and `empty`, plus a separate `storage` folder and a local seed repository. Bearforge registered `api` and added its `main` checkout to `workspace`. Same-volume renames simulated path deletion during read-only observation so that the original folder could be restored. A separate test really removed the disposable checkout with Git, then recreated it. The probe checked that observations and failed reviews preserved the registry bytes, the recorded branch tip, and an untracked file that had been moved aside with its checkout. No provider or network was needed.

The Windows Rust probe reproduced every case W1–W4 and B1–B3, plus registry loss and detached HEAD. The focused existing suites passed 93 Rust tests and 55 JavaScript tests. A native Windows build with separate app data and a disposable WebView profile also verified card open and failed reopen, disabled Add after a failed refresh, the checkout and storage status labels, the hidden manual bare, and both unmanaged checkout types in a workspace with zero managed worktrees. The native run returned to Clean after restoring the original workspace and confirmed that the registry bytes were unchanged. [Workspace session](../../../desktop/tauri/frontend/workspace-session.mjs) · [Desktop renderer](../../../desktop/tauri/frontend/app.js)

| Case | Reproduction and current behavior | Proposed handling and acceptance |
| --- | --- | --- |
| W1. Workspace folder deleted or moved | Rename `workspace` out of the way, then open its card or refresh it while open. The card and registered count remain. Open and refresh both return `invalid_folder`. A different directory created at the same path returns `workspace_changed`. Restoring the original path brings the checkout back to **Clean**. | Keep the card and show **Workspace folder missing**, **Folder replaced**, or **Folder inaccessible**, including its path and **Check again**. Offer **Locate original** only after a reviewed rebind can prove directory identity, validate the destination relationship to other roots, and report the viability of each member. If the original is gone, review recreation in a verified empty directory and list each member's recoverability. Test that an empty replacement or an unrelated clone never inherits the saved workspace automatically. |
| B1. One managed bare repository deleted | Rename `storage/api.git` out of the way, then refresh. Settings still verifies the storage root and the Library retains `api`. Its linked checkout becomes **Unreadable** with “The managed bare repository is missing or replaced.” Clone with the same ID is refused because it is registered. A new bare clone at the original path is rejected as a replacement. Restoring the original bare directory restores **Clean**. | Mark the repository **Managed bare missing** or **Managed bare replaced** in the Library and link the affected workspace rows. Prioritize restoring the original folder and checking again. If genuinely lost, a later reviewed recovery may restore from a verified backup or stage a fresh clone with a different identity. Verify history and every affected checkout before rebinding. A fresh clone cannot restore private refs, reflogs, unpublished objects, or checkout registrations by itself. Test that a same-origin replacement stays untrusted and remains untouched. |
| B2. Bare repository created manually | Run `git clone --bare seed storage/manual.git`. The Library stays at one registered repository. Clone review for `manual` returns `clone_conflict` with “The bare clone destination is already occupied.” The extra bare and its ref remain intact. | Show an **Unregistered bare repository** advisory and the occupied path. Offer a different ID or copying the existing bare through **Clone → Local folder** to a new managed destination after review. Test that checking the catalog makes no writes, never adds a membership or changes an origin, and does not treat an ordinary directory as a bare repository. |
| W2. Ordinary Git clone inside a workspace | Run `git clone seed workspace/ordinary` or `git clone seed empty/api`. Existing managed status remains **Clean** and a workspace with zero mappings still reports no worktrees. At the expected destination, Add returns `worktree_add_conflict` and asks the user to move the folder or choose another workspace. A normal clone replacing a mapped checkout gives **Unreadable** with “The checkout's Git link is not a regular file.” | Show **Unmanaged Git clone** outside the managed list and **Managed checkout path occupied** on a mapped collision. Tell the user where the clone lives and offer a different workspace or manual move, with an explicit local clone path as a source if desired. Test that tracked, staged, untracked, and ignored fixture files all survive. |
| W3. Linked worktree added with raw Git | Run `git worktree add` from the managed bare into an unmapped workspace child. That checkout is absent from workspace status. Using the same path for Add gives a destination conflict. Using its branch in an otherwise empty workspace gives “This branch is already checked out in another worktree.” The branch remains blocked after the external checkout directory disappears. | Report a verified **Unmanaged linked worktree** with its path, actual branch, and relationship to the managed bare. Distinguish an occupied path, a live branch elsewhere, and a stale registration. Help the user choose another branch or review the conflicting checkout. A missing path alone does not prove the registration can be safely removed. Test a linked worktree at the exact destination, a different path with the same branch, a locked or stale registration, and a linked worktree belonging to a different bare. |
| W4. Managed worktree removed or renamed | Rename `workspace/api` away, or remove it using Git. Either way the row shows **Checkout missing**. The registry retains membership, and adding `api` again is refused. Returning the original checkout restores its **Modified** status and untracked file. A matching worktree manually recreated at the saved path, with a valid Git registration to the same bare and expected branch, currently reads **Clean**. | Keep membership visible and distinguish **Checkout missing**, **Checkout moved**, and **Git registration stale or invalid** using the saved path and verified Git registrations. A raw rename can leave Git pointing at the old path. Report it as missing until the user presents a candidate that Git linkage and independent identity evidence can verify. A branch-name match alone is insufficient. Test raw renames separately from moves that update Git registration. Restore the original when available. Review journaled repair or recreation from the saved local branch only when the expected path is absent or occupied by an empty reservation created and verified by the repair, no other live checkout or saved workspace reserves that branch, and surviving metadata has been preserved. Keep accepting a matching, fully verified reattachment at the registered path. Test private commits and per-worktree refs, dirty or ignored files in a moved checkout, a wrong-bare replacement, a locked registration, and a collision that appears after review. |

### Additional cases

| Case | Evidence and proposed handling |
| --- | --- |
| B3. Entire storage folder moved, replaced, or unavailable | The probe observed **Unavailable** for dependent rows and restored availability by returning the original directory. Keep the configured path visible in Settings. Put a single root-level diagnostic first and preserve the member rows. Test an offline volume, access denied, a replacement directory, and a member missing at the same time as its bare. |
| R1. Registry deleted, malformed, or partially restored | The probe observed empty Workspaces and Repositories after removing `state.json`, and `invalid_registry` for malformed JSON. Check for independent evidence of prior state or pending operations before offering fresh setup. Surface a readable error, preserve a bad file, and offer reviewed restore from a known backup. A missing registry with no independent evidence is indistinguishable from first run. Test a new install, malformed and oversized registry, and a restored registry whose pending journal or directory identities do not match. |
| G1. Branch switched or HEAD detached | The probe observed **Branch changed** for detached HEAD. Source and existing tests show that a valid switched branch is used for a fresh PR lookup, while local Refresh status leaves prior PR observations visible. Show expected and observed branches. Identify prior PR results as belonging to a previous branch when detected. Test a dirty switched checkout and a detached private commit. Status should preserve both and remain local. |
| G2. Bare origin changed without moving it | Source inspection shows local working-tree status can stay clean while Add and Pull requests verify the saved origin. Show **Origin changed** with sanitized information and require a separate verified origin change before updating connection or grant metadata. Test an equivalent local path, a foreign installation, and a URL with credentials or control characters. |
| G3. Broken Git link, foreign checkout, or inaccessible path | Existing tests cover a foreign Git link and a wrong registration backlink. Distinguish an invalid link or index, an ordinary clone, and an unreadable path. Test a file in place of a directory, symlink/junction, mismatched backlink, submodule marker, and case-equivalent names on Windows. Diagnostic scans should not follow links or inspect outside the selected roots. |
| R2. External change between review and confirmation | Existing tests refuse changed identities or a newly occupied checkout destination. Require a fresh review if a path, registry revision, branch tip, registration, or journal changes. Test a second desktop process confirming at the same time and folder replacement between validation and publication. |
| W5. Nested workspace or a directory with many unrelated children | Source inspection shows workspace identity is registered per folder. In the proposed advisory scanner, stop at boundaries of separately registered roots, never traverse ordinary scratch directories recursively, and label capped results. Verify cancellation and that an earlier scan cannot replace rows for a newly opened workspace. |

The existing **Operations and recovery** screen reads unfinished operation journals. Manual drift on its own did not create journal records in the probe. Recovery for this feature should start on the affected workspace, repository, or Storage screen. A confirmed repair can then appear in Operations and recovery if interrupted.

## Implementation order

### 1. Give saved assets an actionable status

- [x] Extend observation in [workspace.rs](../../../desktop/tauri/src/workspace.rs), [workspace_status.rs](../../../desktop/tauri/src/workspace_status.rs), and [bare_storage.rs](../../../desktop/tauri/src/bare_storage.rs) to distinguish missing, replaced, inaccessible, and mismatched Git state. Expose the affected path and reason alongside the current managed counts and row data. Check root identity before inspecting descendants.
- [x] Use those reasons in the Workspaces cards and detail header, the Repository Library and row detail, and Settings Storage. Reuse the workspace-session request guards. Preserve the saved list entry on an open failure and present **Check again**. Mark unchanged, timestamped PR results with the branch they describe when G1 identifies a different branch.
- [x] Add regression tests in `workspace_store.rs`, `read_only.rs`, and `workspace_ui.mjs` for W1, B1, W4, B3, G1, and G3. Assert that restoring the original paths clears the warnings, a replacement remains refused, and status never changes the registry, index, refs, or journal.

A checkout moved with `git worktree move` still appears missing at its saved path. The registry lacks an independent checkout identity to verify the new location.

### 2. Detect external Git directories and explain conflicts

- [x] Add an on-demand, bounded inspection of direct workspace children and expected bare-storage entries. Return advisories separately from managed rows and counts. Recognize Git types using the existing validated Git boundary. Use verified matching registrations and backlinks for linked worktrees. Skip linked filesystem paths and nested registered roots. Report if a scan stopped early or found inaccessible entries.
- [x] Reuse the findings in read-only clone and Add reviews. Include the occupied path or conflicting registration and a next step. Keep collision checks at confirmation. Implement B2, W2, W3, G2, and W5 in this slice.
- [x] Cover the three unmanaged fixture types in `repository_clone.rs`, `worktree_add.rs`, and desktop renderer tests. Exercise a stale branch registration, a foreign registration, path/case aliases, an interrupted scan, and changed conditions at confirmation. Verify that finding advisory rows neither claims a folder nor starts network work.

### 3. Add explicit recovery with preservation

- [x] Start with **Locate original** and **Recreate missing checkout** reviews for W1 and W4. Show saved versus observed paths and identity, actual and expected branch/head, other registrations, what will be preserved, and what a replacement cannot recover. Prefer restoring the original and verifying registrations. When recreating, require an absent destination or the repair's own verified empty reservation. Validate the intended branch and surviving refs. A manually switched or locked checkout requires separate resolution.
- [x] Define how reviewed restore works for B1, B3, and R1. Support verified backups before considering remote reconstruction. A replacement or backup with different identity requires explicit review of each affected member and its branch/registration viability. Keep invalid state and pending journals available for inspection. Avoid silently treating copies as the original identity. Put known unavailable cases behind clear guidance until reviewed repair exists.
- [x] For any mutating repair, revalidate identities, registry revision, Git refs and registrations, and journal state under the existing lock before applying effects. The lock serializes Bearforge operations. External writers can still race it, so recheck identity around Git and filesystem effects and before publication. Persist the reviewed intent, preserve the surviving registration state or private history needed for recovery, verify each effect, and resume only effects that still need work. The Go CLI's [missing worktree](../../../internal/app/missing_worktree.go) and [reclone](../../../internal/app/reclone.go) workflows illustrate history preservation. The desktop owns its registry and journals.
- [x] Test R2 and interruption after each effect, including a restarted app with a live replacement directory, ambiguous or locked registration, surviving private refs/reflogs, and an out-of-date review. Validate both successful restoration and safe refusals with real, disposable local Git repositories. Keep broad prune, force, reset, and destructive cleanup outside automatic recovery.

Confirmed workspace relocation and checkout recreation use resumable journals. Backup reviews provide manual restore guidance for verified original folders and compatible registry backups. Replacements with different folder identities and unresolved Git effects stay blocked for inspection.

## OCR follow-up

### Batch A. Filesystem identity and operation boundaries

- [x] Keep checkout reservation publication bound to the verified source and parent. [OCR 46](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554544)

- [x] Bind checkout Git writes to the verified bare repository and checkout directories, or refuse the write when that guarantee is unavailable. [OCR 49](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554558)

- [x] Parse a bounded, verified config snapshot without following links. [OCR 57](https://github.com/devjvao/bearforge/pull/36#discussion_r4896563796)

- [x] Open linked-worktree administration directories and metadata relative to verified handles. [OCR 58](https://github.com/devjvao/bearforge/pull/36#discussion_r4896564125)

- [x] Reject a substituted non-directory at Unix directory open. [OCR 76](https://github.com/devjvao/bearforge/pull/36#discussion_r4896569264)

- [x] Revalidate the clone conflict candidate and storage root before a Git probe. [OCR 77](https://github.com/devjvao/bearforge/pull/36#discussion_r4896569519)

- [x] Recheck every inspected member at the workspace relocation publication boundary and retain handles that protect against renames. [OCR 87](https://github.com/devjvao/bearforge/pull/36#discussion_r4896572499)

- [x] Bind recovery locks, journal updates, registry publication, and journal cleanup to verified app-data directories. [OCR 88](https://github.com/devjvao/bearforge/pull/36#discussion_r4896572872)

Automatic checkout recreation is available on Windows, where the app holds the verified folders and their ancestors against renames during writes. On Linux and macOS, checkout recovery offers read-only review, manual recovery guidance, and verification-only resume for existing records. Pending records that still require checkout writes remain available for inspection.

### Batch B. Git configuration and metadata trust

- [x] Honor the main worktree’s local bare configuration when `extensions.worktreeConfig` is active while rejecting redirected metadata. [OCR 42](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554534)

- [x] Detect branch aliases on the active ref backend and filesystem before authorizing checkout recreation. [OCR 43](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554536)

- [x] Validate advisory symbolic refs and detached object IDs using the repository’s object format. [OCR 60](https://github.com/devjvao/bearforge/pull/36#discussion_r4896564644)

- [x] Verify local origin aliases are traversable before publishing a clone and keep the exact-path match for a moved source. [OCR 61](https://github.com/devjvao/bearforge/pull/36#discussion_r4896564887)

- [x] Distinguish a missing local branch from a fatal ref lookup failure. [OCR 62](https://github.com/devjvao/bearforge/pull/36#discussion_r4896565279)

- [x] Prevent an unreviewed content filter from becoming active in the new linked worktree’s configuration. [OCR 63](https://github.com/devjvao/bearforge/pull/36#discussion_r4896565483)

- [x] Keep incomplete Git administrative entries with surviving private metadata visible as recovery blockers. [OCR 64](https://github.com/devjvao/bearforge/pull/36#discussion_r4896565794)

- [x] Require the object store paths used for backup verification to stay inside the verified candidate. [OCR 69](https://github.com/devjvao/bearforge/pull/36#discussion_r4896567256)

- [x] Reject unverified config includes before running backup Git probes. [OCR 71](https://github.com/devjvao/bearforge/pull/36#discussion_r4896567809)

- [x] Verify that the candidate’s active ref storage stays within the backup before running Git probes. [OCR 73](https://github.com/devjvao/bearforge/pull/36#discussion_r4896568392)

- [x] Reject linked refs directories when probing an occupied clone destination. [OCR 78](https://github.com/devjvao/bearforge/pull/36#discussion_r4896569751)

### Batch C. Path claims and checkout viability

- [x] Distinguish case-distinct advisory candidates on filesystems where both entries can exist. [OCR 36](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554515)

- [x] Verify that the Git registration backlink names the actual checkout instead of a case-distinct sibling. [OCR 59](https://github.com/devjvao/bearforge/pull/36#discussion_r4896564423)

- [x] Keep a verified workspace accessible or relocatable after a non-ASCII case-only rename. [OCR 80](https://github.com/devjvao/bearforge/pull/36#discussion_r4896570345)

- [x] Block a parent workspace relocation when a nested saved workspace moved with it or still conflicts with the destination. [OCR 81](https://github.com/devjvao/bearforge/pull/36#discussion_r4896570618)

- [x] Check every prospective relocated checkout against other saved workspace roots. [OCR 82](https://github.com/devjvao/bearforge/pull/36#discussion_r4896570913)

- [x] Account for resolved ancestor aliases when checking workspace and checkout overlaps. [OCR 83](https://github.com/devjvao/bearforge/pull/36#discussion_r4896571164)

- [x] Verify that Git uses the located checkout as its effective working-tree root before relocation. [OCR 85](https://github.com/devjvao/bearforge/pull/36#discussion_r4896571810)

- [x] Validate the checkout index read-only and preserve staged and unstaged changes during relocation. [OCR 86](https://github.com/devjvao/bearforge/pull/36#discussion_r4896572173)

- [x] Use consistent path equivalence for workspace relocation review, publication, and journal replay. [OCR 91](https://github.com/devjvao/bearforge/pull/36#discussion_r4896573707)

### Batch D. Journal progress and finalization

- [x] Verify tracked checkout paths on resume even when index flags hide missing files. [OCR 45](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554542)

- [x] Check checkout path case collisions before publishing the reserved destination. [OCR 47](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554545)

- [x] Allow retry of proven no-effect Git failures and preserve records with uncertain effects. [OCR 50](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554564)

- [x] Verify the reviewed commit’s index and materialized checkout before marking a successful Git command verified. [OCR 51](https://github.com/devjvao/bearforge/pull/36#discussion_r4896561970)

- [x] Persist the verified checkout and Git registration before advancing the journal to Verified. [OCR 52](https://github.com/devjvao/bearforge/pull/36#discussion_r4896562275)

- [x] Finalize a verified checkout while preserving subsequent commits and edits. [OCR 53](https://github.com/devjvao/bearforge/pull/36#discussion_r4896562535)

- [x] Show copied relocation records as inspectable and disable Resume when their app-data binding differs. [OCR 89](https://github.com/devjvao/bearforge/pull/36#discussion_r4896573145)

- [x] Finish a published relocation without requiring historical Git observations to stay unchanged. [OCR 90](https://github.com/devjvao/bearforge/pull/36#discussion_r4896573487)

- [x] Assert that read-only checkout review creates no checkout-recovery journal. [OCR 97](https://github.com/devjvao/bearforge/pull/36#discussion_r4896575571)

### Batch E. Cancellation and deadlines

- [x] Enforce one advisory deadline across all candidate and Git probes and report deadline exhaustion as a capped scan. [OCR 33](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554508)

- [x] Carry the operation cancellation flag through checkout confirmation revalidation and its Git reads. [OCR 44](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554540)

- [x] Honor Pause during final checkout preflight and immediately before Git starts writing, leaving a resumable journal. [OCR 48](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554552)

- [x] Cancel the matching backup review worker when its review closes or is superseded. [OCR 54](https://github.com/devjvao/bearforge/pull/36#discussion_r4896562876)

- [x] Honor Pause during locked workspace relocation verification and report cancellation separately from changed evidence. [OCR 84](https://github.com/devjvao/bearforge/pull/36#discussion_r4896571490)

### Batch F. Registry loss and backup review

- [x] Check candidate storage writability before recommending a move back. [OCR 65](https://github.com/devjvao/bearforge/pull/36#discussion_r4896566030)

- [x] Report checkouts whose Git registrations survive but whose memberships are absent from the registry backup. [OCR 66](https://github.com/devjvao/bearforge/pull/36#discussion_r4896566437)

- [x] Require a final check of the active registry and pending journals after closing the app before restoring a registry backup. [OCR 67](https://github.com/devjvao/bearforge/pull/36#discussion_r4896566707)

- [x] Compare a candidate repository’s origin with the saved registry value. [OCR 68](https://github.com/devjvao/bearforge/pull/36#discussion_r4896567031)

- [x] Verify that saved-branch objects are available locally before recommending a restore. [OCR 70](https://github.com/devjvao/bearforge/pull/36#discussion_r4896567543)

- [x] Account for other linked worktrees before recommending a repository or storage move. [OCR 72](https://github.com/devjvao/bearforge/pull/36#discussion_r4896568048)

- [x] Interpret relative worktree registration paths at the saved repository location. [OCR 74](https://github.com/devjvao/bearforge/pull/36#discussion_r4896568643)

- [x] Verify the candidate’s checkout index with a read-only Git check. [OCR 75](https://github.com/devjvao/bearforge/pull/36#discussion_r4896568977)

- [x] Keep durable evidence of registry initialization after ordinary writes so a missing registry enters recovery. [OCR 79](https://github.com/devjvao/bearforge/pull/36#discussion_r4896570085)

- [x] Assert positive move-back guidance for both valid repository and storage backups. [OCR 101](https://github.com/devjvao/bearforge/pull/36#discussion_r4896576900)

### Batch G. Read-only diagnostics

- [x] Preserve actionable storage I/O errors and explain the required access. [OCR 37](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554520)

- [x] Identify a replacement storage root before checking writable access. [OCR 38](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554525)

- [x] Recheck storage root identity after a bare repository lookup, including failed lookups. [OCR 39](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554528)

- [x] Check search permission on the verified bare directory. [OCR 40](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554530)

- [x] Report a legacy repository without a saved identity as unverified. [OCR 41](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554531)

- [x] Diagnose damaged managed bare metadata before diagnosing its checkout. [OCR 92](https://github.com/devjvao/bearforge/pull/36#discussion_r4896574045)

- [x] Distinguish a failed worktree registration lookup from a verified absent registration. [OCR 93](https://github.com/devjvao/bearforge/pull/36#discussion_r4896574346)

- [x] Explain when checkout status is unavailable without mislabeling the Git state. [OCR 94](https://github.com/devjvao/bearforge/pull/36#discussion_r4896574667)

### Batch H. Advisory scope and classification

- [x] Bind each advisory request to the saved folder shown when the user starts the scan. [OCR 2](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554361)

- [x] Explain the effect of an occupied checkout destination when suggesting ways to proceed. [OCR 3](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554365)

- [x] Hide stale workspace advisories and disable the scan when registry reads fail. [OCR 8](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554389)

- [x] Identify repositories and worktrees owned by pending Bearforge operations. [OCR 32](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554506)

- [x] Exclude redirected working-tree metadata from ordinary clone advisories. [OCR 34](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554510)

- [x] Recognize confined standalone clones that use a separate Git directory. [OCR 35](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554512)

- [x] Handle a valid unset core.bare using the verified location and repository metadata. [OCR 55](https://github.com/devjvao/bearforge/pull/36#discussion_r4896563199)

### Batch I. Workspace and PR observation order

- [x] Order PR and local checkout observations by verification time. [OCR 9](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554393)

- [x] Avoid presenting an older checkout observation as the current state in PR results. [OCR 23](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554459)

- [x] Preserve a newer workspace diagnosis when an older status scan finishes later. [OCR 29](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554490)

- [x] Reconcile diagnoses with the first authoritative status updates during refresh. [OCR 30](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554493)

- [x] Refresh the active workspace folder when relocation publishes before journal finalization. [OCR 31](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554499)

- [x] Exercise opening the relocated workspace and verify its new detail path. [OCR 95](https://github.com/devjvao/bearforge/pull/36#discussion_r4896574901)

- [x] Cover a fresh PR observation arriving after an older worktree snapshot. [OCR 102](https://github.com/devjvao/bearforge/pull/36#discussion_r4896576904)

### Batch J. Catalog retry and registry errors

- [x] Retry related storage and catalog reads together after a registry failure. [OCR 12](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554407)

- [x] Keep storage recovery actions visible when the configured folder is missing and the catalog is empty. [OCR 26](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554475)

- [x] Prevent failed catalog refreshes from leaving actions on stale rows enabled. [OCR 27](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554483)

- [x] Exercise the transition from verified storage to failed registry reads in the browser fixture. [OCR 96](https://github.com/devjvao/bearforge/pull/36#discussion_r4896575270)

- [x] Assert that catalog and storage sessions retain the registry error code. [OCR 100](https://github.com/devjvao/bearforge/pull/36#discussion_r4896576586)

### Batch K. Repair dialog lifecycle

- [x] Tie Pause availability to an active repair request while follow-up reads finish. [OCR 5](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554376)

- [x] Keep the repaired repository selected when it leaves the Needs attention filter. [OCR 6](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554384)

- [x] Revoke a repair review token that is still live after a failed confirmation. [OCR 13](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554412)

- [x] Show recovery and Resume guidance alongside native repair errors. [OCR 14](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554414)

- [x] Keep the repair dialog controls in sync with operation completion and refresh. [OCR 20](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554440)

- [x] Exercise native-shaped repository backup responses and a mismatching repository ID. [OCR 98](https://github.com/devjvao/bearforge/pull/36#discussion_r4896575911)

- [x] Assert that confirming a read-only backup never calls the repair handler. [OCR 99](https://github.com/devjvao/bearforge/pull/36#discussion_r4896576168)

### Batch L. Accessibility and small windows

- [x] Keep keyboard focus available throughout an advisory scan and when it finishes. [OCR 4](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554370)

- [x] Restore focus to a suitable workspace or repository control after a repair reload. [OCR 10](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554396)

- [x] Format saved workspace paths in backup evidence for display. [OCR 16](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554423)

- [x] Handle a recovery dialog opener that was replaced during the workspace reload. [OCR 17](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554431)

- [x] Announce completed backup and recovery reviews to assistive technology. [OCR 19](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554437)

- [x] Keep progress, errors, and actions visible when long recovery evidence scrolls. [OCR 21](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554445)

- [x] Keep catalog rows reachable within the smallest supported window when advisories are open. [OCR 28](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554487)

### Batch M. Style cleanup

- [x] Use strict checks for an unassigned advisory request ID. [OCR 1](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554344)

- [x] Use explicit branches for the workspace status description. [OCR 7](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554387)

- [x] Use strict absence checks for counts while preserving zero. [OCR 11](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554402)

- [x] Use explicit states and boolean checks for backup evidence. [OCR 15](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554421)

- [x] Use per-kind text for recovery review titles and progress. [OCR 18](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554434)

- [x] Use strict absence checks for observation timestamps while preserving zero. [OCR 22](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554450)

- [x] Group recovery operation titles and fields by workflow. [OCR 24](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554466)

- [x] Use workflow labels and command lookups in the recovery views and session. [OCR 25](https://github.com/devjvao/bearforge/pull/36#discussion_r4896554471)

### Already addressed

- [x] Reject multiple origin values through the control-character check on Git’s NUL-delimited output. [OCR 56](https://github.com/devjvao/bearforge/pull/36#discussion_r4896563596)

## Validation

Use throwaway roots and local Git fixtures. The automated paths are the Rust integration suites, the controller tests in `desktop/tauri/tests/*.mjs`, and a native Windows smoke run with a dedicated Tauri app data directory. Before each prospective fix, add a case that reproduces the current gap. Keep native checks for list, open, refresh, occupancy, recovery entry points and restore behavior. Re-run the native test/build matrix before shipping filesystem changes to Linux or macOS.

```powershell
cargo test --locked --no-default-features --manifest-path desktop/tauri/Cargo.toml --target-dir bin/tauri --test bare_storage --test workspace_store --test read_only --test worktree_add --test repository_clone --test workspace_relocation --test checkout_recovery --test recovery_backup
node --test (Get-ChildItem desktop/tauri/tests/*.mjs).FullName
```
