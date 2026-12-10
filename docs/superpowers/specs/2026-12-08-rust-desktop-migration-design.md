# Bearforge Rust desktop design

This specification defines workspace, repository, and provider behavior for the Rust desktop app. Milestone order, implementation steps, verification, and progress are recorded in the migration plan. [Desktop migration plan](../plans/2026-12-08-rust-desktop-migration.md)

The approved mockup uses sample data to illustrate workspace management, connection setup, batch import, and pull requests. [Open the interactive Workspace Atlas v2 mockup](../../design/mockups/workspace-atlas/index.html).

## Product model

The desktop app lets a user create a workspace and add repositories on branches they choose. Bearforge keeps each repository as a managed bare clone. Adding a repository creates a linked Git worktree in the workspace from that bare clone. The catalog can serve multiple workspaces, subject to Git's branch checkout rules.

This is a fresh Tauri and Rust application in the current source repository. It owns its workspace data, bare repository catalog, and operations. The Go implementation informs the product behavior. The Rust app and Go CLI use separate managed roots, metadata, and recovery paths.

## Desktop navigation

The branded rail provides navigation to **Workspaces**, **Repositories**, and **Connections**. The rail and header stay in view across pages, with workspace search and the **Settings** gear always accessible. At compact widths the rail becomes a stationary top navigation bar. Keep workspace and repository actions on their own pages.

In **Repositories**, the catalog rows scroll beneath the fixed page actions and catalog heading. On **Workspaces**, workspace details (both Worktrees and Pull requests), **Connections**, and **Settings**, the entire page below the global header scrolls together. Workspace titles, paths, tabs, results, and details keep their normal spacing in short windows. On narrow windows, long labels wrap and details stack below their list. Both the page and the catalog support keyboard scrolling.

Operation notifications, including import results, have a keyboard-accessible dismiss button. Dismissing a notification clears the message and preserves the operation and its result.

The app opens on **Workspaces**. In the workspace library, image-free cards and list rows show saved workspace names, absolute folder paths, and registered worktree counts. Search filters by name or folder. The **Add workspace** action opens the native folder flow for creating a workspace or reopening a verified one. Selecting a saved workspace verifies its physical directory identity before opening its **Worktrees** view. A missing or replaced folder produces an error on the list. The detail view links back to the library. Opening a workspace and refreshing worktree status use only local data. The **Pull requests** view belongs inside workspace details and has explicit lookup and refresh actions.

The **Last opened** card appears after a verified open or a completed creation. It shows the saved folder and worktree count and offers a shortcut to reopen it. **Needs attention** uses the most recent local worktree inspection for that workspace. Selecting an item reopens the workspace and focuses the corresponding worktree. Searching the library gives the matching cards or rows the full content area.

**Repositories** lists bare repositories and the number of workspaces linked to each repository. **Clone repository** and **Import** live on this page. **Connections** has one **Add connection** action. When connection setup is available, the form shows the installation and account fields for the selected provider.

The header gear opens Settings for **Storage**, **Operations and recovery**, and **Diagnostics** as their workflows become available. Show progress and results where the user starts an operation. When interrupted work needs attention, link directly to its recovery details and keep local inspection available.

### Branding and responsive layout

Workspace Atlas uses a dark palette. The rail and repository README use the same cream wordmark on charcoal. Desktop icons use the bear from that wordmark on the same charcoal background. [Wordmark](../../design/brand/bearforge-curled-logo-dark.svg) · [Desktop icon](../../design/brand/bearforge-curled-icon.png)

Bundle the webview assets locally under Tauri's content security policy. At narrow widths, move navigation above the content, stack card content and form fields, and let long paths and action buttons wrap. Keep the workspace library, worktree details, search, and Settings usable by keyboard.

## M1 · Workspace foundation

The user can create a workspace in an empty local folder or reopen a workspace created by the Rust app. Creation records the workspace ID, canonical folder and physical directory identity in the app-local Rust registry. The folder can remain empty until its first linked checkout.

The user chooses a folder. The app classifies it before offering an action.

| Selected folder | What the app does |
| --- | --- |
| Empty, unregistered folder | Offer to create an empty workspace. Confirm and check that the folder is still empty before recording it. |
| Verified Rust-managed workspace folder | Open the recorded workspace in place. Load its existing membership and report any missing or changed worktrees. |
| Any other nonempty folder | Refuse to import the folder. Explain that workspaces use worktrees linked to Bearforge's bare clones. Point the user toward an empty workspace and Bearforge's clone-and-add workflow. |

An empty folder contains zero entries, including hidden files and `.git`. Folder selection checks directory entries and Rust ownership records. Legacy Go files and ordinary clones count as directory entries. Reopen a registered workspace, even an empty one, only when both its saved path and physical directory identity match. If only one matches, report that the folder changed. Folder inspection is read-only. A refusal preserves the folder, its files, and any repositories it contains.

The app shows this warning for an ordinary nonempty folder.

> This folder contains files and could not be opened as a Bearforge workspace. Choose an empty folder for your workspace. Use Bearforge to clone your repositories into its managed storage, then add them to the workspace.

When a registered workspace has members, the app inspects their local Git registrations and reports status. An empty workspace opens with zero worktrees.

## M2 · Workspace Atlas shell and library

The library and all three rail destinations use the approved layout. **Repositories** shows the Rust catalog and its linked workspace counts. When a workflow is unavailable, its control explains the prerequisite or takes the user to the relevant setting.

## M3 · Bare repository storage

Local worktree inspection resolves each member’s bare repository under the verified storage folder. If storage is unconfigured or unavailable, keep affected members visible with a storage status. Empty workspaces can always open before configuration.

The user chooses a dedicated local folder in **Settings → Storage** before the first clone or repository import. When storage is unconfigured, Clone and Import direct the user to that setting. Workspace creation and reopening are available before storage setup.

Settings shows the canonical absolute folder path. Clone reviews show the absolute destination inside it. For example, selecting `D:\Bearforge\repositories` places the bare clone for `api-gateway` at `D:\Bearforge\repositories\api-gateway.git`. The registry and operation journals live in app-local storage. Stage each clone on the destination volume so publication can use a same-volume move.

Accept an empty, writable local folder whose physical path is separate from every registered workspace. Reject links, folders on network storage, and overlap in either direction with a workspace. Recheck the saved folder's identity before publishing a clone. If configured storage is missing or has been replaced, show the recorded path and an error so the user can restore access. Once the folder contains managed clones or has a pending operation, changing storage requires a future migration workflow that can preserve worktree links and recovery state.

## M4 · Clone one managed bare repository

A fresh Rust catalog starts empty. In **Repositories → Clone repository**, the user reviews one source and the absolute bare destination.

The default **Remote URL** accepts HTTPS, SSH URLs and Git’s SCP-style SSH addresses. Pasting an HTTPS URL and editing the repository ID stay offline. A single **Clone** action checks the reviewed destination, then attempts anonymous Git access. Clone public repositories without a saved account. When the HTTPS response indicates that credentials may help, use the single matching connection, offer a choice among several, or open **Add connection** from the clone dialog. Authenticate only within the chosen installation and repository scope. Report connectivity, certificate, and rate-limit failures directly. SSH uses an offline review and existing noninteractive key access to a trusted host. **Local folder** accepts the root of a working tree or a bare repository, including a checkout trusted by the user’s Git ownership settings. The bare clone’s `origin` is the reviewed URL or the selected local folder.

Confirmation creates a bare clone in staged storage and registers the verified published result in the Rust catalog. A failed remote transfer with an empty stage allows immediate correction and retry. An interrupted clone links to its operation in **Settings → Operations and recovery**. Recovery checks existing effects before continuing. A successful clone is available for addition to a workspace.

## M5 · Add a linked worktree on an exact branch

To add a repository, the user selects a registered bare clone and supplies a branch. Attach an available existing local branch at its tip. If the name is missing locally, look for the exact branch on `origin`. Use its tip when present. When the remote confirms the name is absent, create a new local branch from the managed bare repository’s local `HEAD` commit. If the remote lookup fails or the bare repository has no starting commit, show the error and leave the workspace and refs untouched. Local creation leaves upstream tracking unset.

The **Add worktree** review in workspace details shows the workspace, repository, destination, branch, and pinned commit. For a branch that exists only on `origin`, preview reads the remote branch, and confirmation fetches the reviewed commit if the bare repository needs it. If the reviewed branch or tip changed, require a fresh review. Confirming creates the linked worktree from the registered bare repository and publishes membership after verifying the expected Git registration. Refuse a conflicting destination or a branch reserved by another worktree. An interrupted Add links to the operation for verified recovery.

## M6 · Scoped provider connections and Git credentials

**Connections → Add connection** creates a named connection. Selecting GitHub or Bitbucket determines which installation and account fields appear. Scope provider API requests to the selected installation. For authenticated HTTPS clones, verify Git access and save an exact repository grant during Clone. A revoked grant requires an explicit account choice before reauthorization. Connections also exposes manual grant management. Save secrets in native credential storage and keep them out of project data, operation records, URLs, process arguments, and diagnostics.

## M7 · Provider discovery and multi-repository import

From **Repositories**, **Import** checks for configured bare storage and a saved provider connection. If a prerequisite is missing, link to **Settings → Storage** or **Connections** as appropriate. Select a connection and explicitly request discovery. Use the authenticated provider's actual repository results.

Show a searchable list with independent checkboxes. Show already-cloned repositories and destination-name collisions as disabled rows with a reason. **Select all matches** adds all eligible matches for the current search. Changing search terms preserves every selection, including filtered-out repositories, and the selection count reflects the whole batch. Returning from review preserves search and selection. Choosing a different connection starts a new selection.

The review lists every selected repository and its absolute bare clone destination in the configured folder. Confirmation revalidates storage identity, catalog identity, and availability of all reviewed destinations, then uses the Rust clone and recovery workflow. Report each repository's result and retain completed clones if a later clone fails. Import registers managed bare repositories. Adding their linked worktrees is a separate action inside a workspace.

## M8 · Read-only workspace pull requests

In the workspace detail view, **Pull requests** uses the verified worktree branch and a scoped, read-only provider connection matching the repository origin to look up observations on demand. Show when each result was observed. Under the repository name, show the checked-out branch pointing to the target branch reported for each match, followed by a state badge. Place an **Open** action alongside each pull request title to open that request in the system browser. Local worktree refresh stays offline. A workspace populated through single-repository Clone and Add can use this feature as soon as its provider connection and PR adapter are available. Batch import is an independent workflow.

## Safety and recovery as writes expand

- Treat Rust workspace metadata as intent. Verify actual Git refs, worktree registrations, and folder identity when taking action. Use installed Git through a controlled boundary and keep local inspection offline.
- Serialize mutations within each Rust root. Recheck reviewed inputs under the lock and verify the relevant Git state at the point of mutation. Refuse a stale review or changed destination and explain how to review again.
- Record intent before a Git mutation. On interruption, reconcile verified prior effects and preserve user work. Distinguish a branch created without a worktree, a worktree created before membership publication, and membership already published. The last case must preserve legitimate edits and later commits.
- Show unsupported or unreadable operation state for inspection and refuse unrelated writes while it is unresolved. Rust owns its recovery workflow and its records.

## Later desktop capabilities

Expand workspace and repository management after the local create, clone, and add flow. The current Go CLI and dashboard document the behavior to consider for status, safe removal, retirement and restoration, sync, branch updates, and recovery. Running user-supplied commands across worktrees belongs to the Go CLI.

## Acceptance criteria

### M1 and M2 · Windows baseline

- Create a workspace in a selected empty folder and reopen it after restarting the app. It appears with zero members.
- A folder with a hidden file, an ordinary clone, or old Go data is refused as nonempty when it is unregistered. A folder replaced at a registered path fails the identity check. Refusals leave the folder untouched.
- Files placed in the folder between inspection and confirmation cause creation to be refused. A verified workspace with a missing or changed managed worktree opens with that issue visible.
- Run these checks in a native Windows build and use disposable folders.
- Start on Workspaces, search by name and folder, and open a saved workspace from a card or list row. Verify identity checks, return to the library, and switch between two registered workspaces while a status request is pending. The visible details belong to the current selection.
- Open Repositories and Connections from the rail. Verify real catalog entries and linked workspace counts. Check that Clone, Import, and Add connection explain why they are unavailable.
- Check the dark interface at narrow and desktop widths, including the wordmark, header Settings, wrapped paths and actions, and desktop icons.

### M3 · Configurable storage

- With a fresh app profile, create a workspace before setting up bare storage. Choose a local folder on a separate path, restart, and verify Settings shows the saved absolute path.
- Refuse an occupied, unsafe, or overlapping storage folder. If configured storage disappears or is replaced, identify its saved location and keep affected memberships visible. Preserve storage bindings for managed clones and pending operations.

### M4 · Single bare clone and recovery

- Start Clone without a configured destination and follow the link to Storage. After configuration, verify the form shows the absolute destination. Paste a public HTTPS URL and select Clone. Verify that the registered bare clone appears in Repositories and that the saved account receives no Git grant.
- Interrupt a clone during staging or publication. Open recovery from the interrupted operation, verify its effects, and resume safely. Refuse to publish into a replaced destination.

### M5 · Linked worktree Add and recovery

- Verify Add with an existing local branch, an origin-only branch and a new branch missing from both. Verify that a failed origin lookup leaves the requested branch and checkout absent. Confirm the starting commit, writable linked checkout and workspace membership. A newly created local branch has no upstream, and the remote refs stay unchanged.
- Open an interrupted Add from Settings and resume it. Recovery preserves completed effects, membership, and subsequent user work.

### M6 · Scoped connections

- Save a scoped connection through the provider-specific form. Verify API access and the authorization required for Git transport separately.

### M7 · Discovery and import

- Select a saved connection and discover real repositories through its provider adapter. Verify freshly registered duplicates and destination collisions remain visible with disabled checkboxes and clear reasons.
- Select eligible repositories across multiple searches, use **Select all matches**, and review the full selection with absolute destinations. Return to the results and confirm that selections and search terms persist. Cancel before confirmation without creating clones.
- Confirm a reviewed import into verified bare storage. Refuse a stale review, and verify that an interrupted batch preserves completed clones and identifies unresolved work for recovery.

### M8 · Workspace pull requests

- Inspect pull requests for a workspace with a verified worktree and a saved connection. Verify a local status refresh makes zero provider requests and explicit PR refresh updates the observation.

## References

- [Existing Go workspace and repository behavior](../../onboarding.md)
- [Current Go dashboard workflows](../../dashboard.md)
