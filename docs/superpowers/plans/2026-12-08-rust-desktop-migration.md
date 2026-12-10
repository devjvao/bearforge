# Bearforge Rust desktop migration plan

This plan tracks delivery of the independent Rust desktop app, starting with local workspaces on Windows. The design spec defines product behavior and acceptance criteria. The Workspace Atlas mockup illustrates the intended interactions with sample data. [Desktop design spec](../specs/2026-12-08-rust-desktop-migration-design.md) · [Approved Workspace Atlas mockup](../../design/mockups/workspace-atlas/index.html)

## Milestones

| Milestone | Status | User-visible completion condition |
| --- | --- | --- |
| M1 · Create, reopen, and inspect a workspace | Implemented on Windows | Choose an unregistered empty folder, confirm creation, restart, and reopen it by its saved path and physical directory identity. An unregistered nonempty folder receives a refusal. Existing registered members have local worktree status. |
| M2 · Workspace Atlas library and desktop shell | Implemented on Windows | Search saved workspaces by name or path, switch cards and list, reopen Last opened, and inspect observed issues. Repositories shows the Rust catalog and linked workspace counts. The rail opens Connections and the header gear opens Settings. |
| M3 · Configure bare storage | Implemented on Windows | Choose a dedicated absolute local folder in Settings → Storage. Its verified identity survives restart. Opening and creating workspaces still works before setup. |
| M4 · Clone one managed bare repository | Implemented on Windows | In Repositories, review one source and its absolute destination, clone into configured storage, and see the registered result. An interrupted clone can be inspected and recovered. The default source is an HTTPS or SSH URL. A local Git folder is optional. |
| M5 · Add one linked worktree | Implemented on Windows | In an open workspace, select a managed bare repository and supply an exact branch. Review and confirm, then see the verified linked checkout in Worktrees. Recovery preserves a checkout or branch already created. |
| M6 · Provider connections and scoped credentials | Implemented on Windows | Add a named connection in Connections. Selecting GitHub, Bitbucket Cloud, or Bitbucket Server/Data Center reveals the relevant fields. Verify the provider identity, distinguish API access from Git access, and remove a saved connection. |
| M7 · Discover and import multiple repositories | Implemented on Windows | Select a saved connection in Repositories → Import, discover real repositories, keep selections across searches, review every bare destination, and confirm the batch. Report each result and recover unfinished clones. |
| M8 · Inspect workspace pull requests | Implemented on Windows | Open Pull requests inside a workspace and explicitly fetch timestamped observations for its actual checked-out branches. Support refresh and per-repository errors. Ordinary workspace status stays offline. |

## M1 · Workspace foundation

The native picker classifies a selected folder. An empty, unregistered folder gets a single-use creation review. Under the app-local lock, confirmation rechecks its physical identity and emptiness, then atomically publishes the registration to `state.json`. The workspace folder stays empty. A registered folder reopens by identity. An unregistered nonempty folder gets the same refusal whether it contains a hidden file, a normal checkout or Go Bearforge data. The Rust app owns its registry under the Windows app identifier `com.bearforge.desktop`. [Workspace store](../../../desktop/tauri/src/workspace.rs) · [Registry](../../../desktop/tauri/src/state.rs) · [Tauri commands](../../../desktop/tauri/src/main.rs)

Status reads registered members and checks their worktrees against the expected common Git directory. Empty workspaces open without Git. Regression tests cover a replaced directory, a file added during review, concurrent creation, failed publication, reopening from a fresh store, a foreign checkout and index preservation. [Member status](../../../desktop/tauri/src/workspace_status.rs) · [Store tests](../../../desktop/tauri/tests/workspace_store.rs) · [Real-Git status tests](../../../desktop/tauri/tests/read_only.rs)

## M2 · Workspace Atlas shell and library

Workspaces opens on a searchable grid or list. Selecting a workspace verifies the folder and opens Worktrees. The library reads names, paths and member counts from Rust state. Repositories reads the catalog and counts linked workspaces. All desktop views use the Workspace Atlas dark palette. Session tests exercise navigation, cancelled reviews and stale results after the user switches workspace. [Desktop guide](../../../desktop/README.md) · [Desktop frontend](../../../desktop/tauri/frontend/) · [Workspace session tests](../../../desktop/tauri/tests/workspace_ui.mjs)

## M3 · Configure bare repository storage

**Outcome.** From Settings → Storage, choose an absolute local folder shared by all Rust workspaces. Restarting the app shows the saved path and its availability.

1. Extend the Rust registry with an optional canonical storage path and native directory identity. Existing registries without this field open as unconfigured. Keep the registry, lock and future journals in app-local data. Expose unconfigured, verified and unavailable states to the UI.
2. Add native folder selection, review and confirmation to Settings. Review checks an existing empty local directory without writing. Reject relative paths, network paths, symlinks or reparse points, and overlap with a workspace in either direction. At confirmation recheck the reviewed identity, emptiness and writability under the registry lock. Apply the overlap check when registering workspaces too.
3. Prevent switching a configured store while catalog entries or an unresolved operation depend on it. Replace the app-local `repos` lookup in member inspection with the verified configuration and update the real-worktree fixtures. Keep the workspace list and empty workspaces usable before setup. For a missing or replaced store, show its saved path in Settings, keep registered members visible with an unavailable-storage result and refuse Git writes.
4. Verify persistence after restart, a folder occupied or replaced between review and confirmation, prohibited paths, overlap, blocked switching and a missing configured store. Assert review and refusals preserve files and registry contents. Run the store and read-only suites with the new storage tests, then exercise the picker and confirmation in the Windows app.

Windows verification covered the native picker, cancellation, refusal of a nonempty folder, confirmation, restart, and detection of missing or replaced storage. The automated checks also cover stale reviews across windows, overlapping paths, junctions, write access, and preserving worktree rows when storage is unavailable. [Storage tests](../../../desktop/tauri/tests/bare_storage.rs) · [Worktree status tests](../../../desktop/tauri/tests/read_only.rs) · [Desktop UI tests](../../../desktop/tauri/tests/workspace_ui.mjs)

## M4 · Clone and register one bare repository

**Outcome.** In Repositories, **Clone repository** reviews one explicit source and the absolute destination `<configured-folder>/<repository-id>.git`. A completed clone appears in the catalog. Unconfigured storage links directly to Settings → Storage.

1. Default to a remote HTTPS or SSH URL and offer a local repository folder as an alternative. Suggest a portable repository ID. Pin the validated URL or local directory identity, storage identity, destination and registry revision in the review. Review works offline and makes no local writes. SSH uses existing noninteractive public-key access. Saved provider credentials follow in M6.
2. On confirmation consume the review under the Rust mutation lock. Recheck the revision, storage identity, destination vacancy and pending operations. Journal intent in app-local storage before the first Git effect. Clone into operation-owned staging on the destination volume, verify bare format and the configured origin, publish without overwriting an existing path, then atomically register the clone.
3. Show progress and per-operation results in the initiating view. An interrupted clone links to its record in Settings → Operations and recovery. Resume verifies staged or published effects under the lock before continuing. Unresolved or unreadable journals block unrelated mutations while read-only navigation remains available.
4. Test HTTPS and SSH URL review, remote transfer and recovery, ordinary and bare local sources, cancellation, an occupied ID or destination, missing configuration, storage replacement after review, failed clone, interruption during staging and interruption after publication before registry save. On retry verify one registered clone, preservation of source and workspace files, and cleanup confined to operation-owned artifacts. Smoke-test review, cancellation, completion and recovery from Repositories.

A remote clone retains its reviewed URL as `origin`. A local clone uses the selected working tree or bare folder as `origin`. After publication, recovery can verify and register either kind offline. [Clone and recovery tests](../../../desktop/tauri/tests/repository_clone.rs) · [Desktop workflow](../../../desktop/README.md#clone-a-repository)

## M5 · Add a managed repository on an exact branch

**Outcome.** **Add worktree** in a selected workspace's Worktrees view chooses a registered bare clone and a branch. Review shows the checkout path, branch source and exact commit before confirmation.

1. Check that the workspace and bare store still match their registered identities. Validate the repository, branch, checkout destination and branch reservations across worktrees. If the branch exists locally, refuse it when it is checked out elsewhere. Otherwise pin its local tip offline. When the local branch is absent, look up the exact origin ref. Pin that ref’s tip if present, or the bare repository’s local `HEAD` commit if the remote confirms the name is absent. Report any origin lookup error and allow the user to retry. Preview may query the origin and makes no local writes or fetches.
2. Consume the review under the mutation lock, verify revisions, paths, reservations and the pinned ref again, and persist intent before touching Git. Preserve the existing local tip. For an origin-only branch, fetch the exact ref into an operation-owned ref if the object is missing, verify its OID and create the local branch at the reviewed commit. For a new local branch, verify the reviewed local base and create the named ref at its pinned commit with operation ownership. Leave upstream tracking unset. Refuse changed inputs and attach the branch with Git worktree add without force.
3. Verify common Git directory, checkout path, branch and reviewed HEAD before publishing membership. Show the result in Worktrees and link interrupted operations to recovery in Settings. Resume verifies each recorded effect. Preserve a subsequent legitimate commit on an already-published worktree.
4. Test existing local and origin-only branches, a new local branch, a similar ref name, a failed origin lookup, an invalid or empty local base, moved refs, an occupied checkout or branch, stale confirmation and cancellation. Snapshot refs, paths and the registry around preview. Interrupt after local branch creation, worktree creation and membership publication. Verify repeat recovery preserves user work and publishes membership once.
5. Exercise the full Windows flow against disposable local origins with fresh app data. Create and reopen an empty workspace, select storage in Settings, clone from Repositories, then add the worktree in the workspace. Restart and inspect the registered member and its Git status.

The Windows desktop flow was exercised through workspace creation, cloning, review, confirmation and restart. Recovery resumed after a checkout succeeded and registry publication was interrupted. Real loopback HTTPS and SSH origins also exercised lookup and fetch of a new branch. [Worktree integration tests](../../../desktop/tauri/tests/worktree_add.rs) · [Desktop workflow](../../../desktop/README.md#add-a-repository-to-a-workspace)

## M6 · Provider connections and scoped credentials

Connections verifies and saves a GitHub, Bitbucket Cloud or Bitbucket Server/Data Center account. Windows Credential Manager holds the token. HTTPS Clone tries anonymous access first, then authorizes the exact URL with a matching account when needed. One eligible account can proceed automatically. Several accounts require a choice, and a missing connection can be added in the clone dialog. Authenticated transfers and origin-only worktree operations recheck the grant before using its credential. Removing a connection or revoking and reissuing a grant invalidates the old binding. [Connections](../../../desktop/tauri/src/connections.rs) · [Provider tests](../../../desktop/tauri/src/connections/tests.rs)

## M7 · Discover and import managed repositories

Repositories → Import uses the selected connection for paginated discovery. Review preserves selections across searches, checks every absolute destination and identifies collisions with the catalog and filesystem. Confirmation rechecks storage, registry, destinations and grants before cloning. Each row uses the single-clone workflow and records its progress. A partial result shows which repositories are registered and which need another attempt. Settings can resume an interrupted import after restart. [Import review](../../../desktop/tauri/src/repository_import.rs) · [Batch execution and recovery](../../../desktop/tauri/src/repository_clone/import.rs)

## M8 · Inspect pull requests in a workspace

Workspace → Pull requests explicitly queries open PRs for the verified checkout branch and managed origin. Repositories added through individual Clone and through Import use the same lookup. Where several accounts match, the user can select a connection. Each repository has a timestamp and its own result or error. Opening the workspace or refreshing its worktrees stays offline. Looking up a managed fork against a separately selected upstream target remains a later parity item. [Workspace inspection](../../../desktop/tauri/src/workspace_pull_requests.rs) · [Provider adapters](../../../desktop/tauri/src/connections/pull_requests.rs)

## Verification

Run these checks from the repository root on Windows. Exercise native folder selection and restart in a disposable desktop profile. The desktop guide lists build prerequisites and manual checks. [Desktop guide](../../../desktop/README.md)

```powershell
cargo fmt --manifest-path desktop/tauri/Cargo.toml --all --check
cargo test --locked --no-default-features --manifest-path desktop/tauri/Cargo.toml --target-dir bin/tauri
cargo test --locked --all-targets --manifest-path desktop/tauri/Cargo.toml --target-dir bin/tauri
node --check desktop/tauri/frontend/app.js
node --test (Get-ChildItem desktop/tauri/tests -Filter *.mjs).FullName
node desktop/tauri/tests/browser/provider-smoke.mjs
cargo build --locked --release --manifest-path desktop/tauri/Cargo.toml --target-dir bin/tauri
```

The Windows acceptance run used an isolated WebView2 profile, a disposable Credential Manager entry and a local GitHub-compatible HTTPS server serving real Git repositories. It covered a private single clone, two-repository import, cancellation before confirmation, recovery from a later row failure, worktree creation, and PR inspection after switching branches. Local workspace refresh produced zero provider requests. The provider test suite covers Bitbucket Cloud and Data Center responses, pagination, rate limits and rejected redirects. The Edge smoke test exercises the rendered controls with fixture responses at the desktop command boundary.

## Remaining CLI and dashboard coverage

These workflows are candidates after their underlying desktop operations exist. Their order is open. Use the implemented Go behavior and its tests when scoping each increment. [CLI command reference](../../onboarding.md#command-reference) · [Dashboard workflows](../../dashboard.md)

| Existing workflow | Desktop placement and dependency |
| --- | --- |
| Workspace create/init, list, show/ls, path, status and dashboard navigation | M1–M2 deliver creation, identity-checked opening, visible paths and local member status. Track richer inspection, path actions and large-workspace refresh separately. |
| Repository add, list and inspect, and workspace add | M2 lists registered repositories. M4 and M5 introduce single Clone and Add. Deeper Git registration inspection, batch Add and additional checkout layout choices can build on them. |
| Workspace remove-repo and remove, plus repository reclone, remove/retire, retired and restore | Build on identity, checked mutations and recovery from M3–M5. Review dirty and ignored files, private history and unmanaged linked worktrees before removal or replacement. |
| Sync/repo sync, workspace update, per-worktree fast-forward and rebase | Add explicit fetch and reviewed update operations with per-repository results. Preserve local work and distinguish a ref that advanced before a later checkout failure. |
| Auth login/status/logout, repository rebind, provider discovery/import and PR list | M6–M8 cover connection setup, access checks, import and PR inspection. Scope grant rotation, repository rebind and reassociation of interrupted imports with the workflows that use them. |
| Operations list/show/resume/abandon, config validate and doctor | Introduce operation inspection and recovery with M4, extend them per mutation type, and add read-only Diagnostics in Settings for registry, storage, Git and recovery findings. |
| Version and distribution | Scope build information, desktop packaging and native platform qualification as release work. The implemented baseline is a Windows development build. |

Arbitrary command execution (`exec`), terminal interaction, shell completion, CLI flags, and machine-readable CLI output remain Go CLI responsibilities.
