# Bearforge desktop

## Install on Windows

Search the Releases page for `desktop-v` and choose a tag such as
`desktop-v0.1.0` for desktop version `0.1.0`. Download
`bearforge-desktop_X.Y.Z_windows_amd64_setup.exe`, the matching
`bearforge-desktop_X.Y.Z_windows_amd64.cer`, `checksums.txt` and
`checksums.txt.sigstore.json` from that release. The installer uses a
self-signed Authenticode certificate. Verify the downloads and the certificate's
known SHA-256 fingerprint before choosing to trust it for your Windows account.
Then check the installer's signature. Microsoft Defender SmartScreen may still
show a warning. [GitHub Releases](https://github.com/devjvao/bearforge/releases) ·
[Installer verification](../docs/releases.md#verify-the-windows-installer)

Run the verified setup file to install Bearforge Desktop for your Windows account.
The app uses the Microsoft Edge WebView2 Runtime. If the runtime is missing, the
installer needs an internet connection to download it. Install Git 2.40 or later
and make sure `git` is available on `PATH` before opening the app. Automatic recreation
of a missing checkout requires Git 2.46 or later. [WebView2 installer behavior](https://v2.tauri.app/distribute/windows-installer/#downloaded-bootstrapper)

## Open the app

The Tauri desktop app opens on **Workspaces**. Search by name or path, switch between cards and a list, or reopen the last workspace you used. Select **Add Workspace**, enter a name, and choose **Create workspace**. Bearforge creates an empty folder for that name in the configured **Workspace Root** and opens the workspace. The dialog links to Storage settings if the root needs setup or is unavailable.

Select **Add Existing Workspace** to choose an empty folder and confirm registration. The picker can also reopen a registered workspace. Other nonempty folders show a warning, including folders with ordinary Git clones or Go Bearforge data.

Bearforge registers workspaces in Windows app-local data under `com.bearforge.desktop`. A new workspace stays empty until you add worktrees. **Repositories** reads the Rust catalog and displays each bare repository’s workspace count and links. Filter by repository or workspace name, then select a workspace link to open it with that repository selected. Clone a repository from its HTTPS or SSH URL, or choose a local Git folder as the source. Use **Import** to discover and clone several repositories through a saved connection. Inside a workspace, **Pull requests** inspects its checked-out branches on demand. Use the header Settings gear to configure storage or resume an interrupted operation.

## Set up Storage

Open **Settings → Storage → Workspace Root** to choose and confirm a writable folder on a local drive. It can contain existing workspace folders. Changing the root applies to future named workspaces. Existing workspaces keep their registered paths. If the root is missing, replaced, or inaccessible, restore access to the saved folder and recheck, or choose another root. **Add Existing Workspace** is available while the root is unset or unavailable.

On Linux and macOS, named creation needs protected staging on the same filesystem. If other users can replace entries in the Workspace Root, Bearforge uses protected app-local storage on that filesystem when available. Choose a different root if neither location can protect the staging folder.

If Bearforge reports that it created a folder but could not register it, use **Add Existing Workspace** to register the reported folder if it is still empty. If registration is unconfirmed, refresh **Workspaces** and check for the new entry before retrying.

Under **Bare repository location**, choose and confirm a dedicated empty folder on a local drive. Bearforge checks its saved identity when reading worktree status. You can create or reopen a workspace before setting this location. If the bare repository folder moves or is replaced, Settings shows the saved path and affected worktrees remain visible as unavailable. Restore the original folder at that path and recheck storage. The app allows switching to another empty folder while the store has no managed repositories or pending operations.

After saving **Workspace Root**, use a desktop version that supports this setting. Earlier desktop versions reject the new registry field.

## Connect a provider account

Open **Connections → Add connection** and give the connection a name that distinguishes the account and installation. Select a provider and enter credentials with read access to the account and repositories you intend to use.

| Provider | Fields |
| --- | --- |
| GitHub | Installation URL and personal access token. Use `https://github.com` for GitHub.com or the web installation URL for GitHub Enterprise Server. |
| Bitbucket Cloud | Workspace slug, Atlassian account email and Atlassian API token. Discovery uses the specified workspace. |
| Bitbucket Server / Data Center | HTTPS installation base URL, Bitbucket username and a personal HTTP access token. |

For Bitbucket Server / Data Center, use the installation base URL as seen in your browser, such as `https://git.example.org/bitbucket`. Include the configured context path and port. Use your Bitbucket login for HTTPS Git and a personal token from **Manage account → HTTP access tokens** (called **Personal access tokens** on older versions). The account and token need read access to the repositories you want to use. [Atlassian HTTP access token documentation](https://confluence.atlassian.com/bitbucketserver/http-access-tokens-939515499.html)

If your installation uses a reverse proxy, configure it to forward verification requests to Bitbucket with their authorization and query parameters intact. Keep the authenticated `X-AUSERNAME` response header and bypass the cache for authenticated REST requests.

Choose **Verify and save**. Bearforge checks the provider identity before saving the connection. **Verify API** repeats the check. On Windows the token lives in Windows Credential Manager and the connection metadata lives in the desktop app’s local data. On macOS and Linux, Connections and Clone explain that native credential storage is unavailable before asking for a token.

For GitHub, **Verify API** recognizes the same account after a username change and updates its displayed login. Older connections stored only the login. Verify an older connection while its original login still matches to record the account ID. If the login has already changed, use **Add connection** to verify the renamed account.

Use **Replace token** on a saved connection to verify a new token for the same account and installation. Bearforge keeps the connection and its Git grants. Use **Verify API** to refresh the displayed account name after a provider-side rename.

Provider API access supports discovery and pull-request inspection. Clone can use the same account when an HTTPS repository requires authentication. The connection’s **Git access** lists the authorized repository URLs. Choose **Revoke** to withdraw access to one repository or **Verify and grant** to authorize a URL manually. **Remove** removes the connection from the desktop app.

If you remove the connection used by a managed repository, open **Repositories** and choose **Reassign connection** on that repository. Select an account for the same installation. If the account needs a Git grant for the displayed HTTPS URL, choose **Authorize Git access**. Choose **Verify and reassign** to check access and save the new connection.

Bearforge verifies the registered bare folder and its single saved `origin` before checking access and again before saving the account. If the URL changed or Git reports multiple URLs, check the repository and restore its original configuration before retrying.

## Clone a repository

Open **Repositories → Clone repository**. **Remote URL** accepts an HTTPS URL such as `https://github.com/owner/api.git`, an SSH address such as `git@github.com:owner/api.git`, or an SSH URL such as `ssh://git@host.example:2222/team/api.git`. Check the suggested repository ID and the absolute destination, such as `D:\Bearforge\repositories\api.git`. For HTTPS, select **Clone**. Bearforge contacts the host and registers the verified bare clone with the pasted URL as its `origin`.

Bearforge checks HTTPS read access anonymously first. Public repositories clone without a token. If the host asks for authentication or hides the repository, Bearforge uses a matching saved connection and verifies access to that exact URL. If several accounts match, choose one in the clone dialog. If none match, choose **Add connection** there. Once Bearforge verifies the account’s read access, it saves the authorization for later Git reads, even if the subsequent transfer fails. A previously revoked repository requires an explicit account choice before Bearforge authorizes it again. If the account cannot read the repository, check both the URL and the account’s read access. Network, TLS, and rate-limit errors appear directly.

SSH uses an existing key or agent and a host key already trusted by OpenSSH. Review and confirm the SSH source and destination before transfer.

Choose **Local folder** for an offline repository or one with unpublished commits. Select the root of a working tree or a bare repository. The new bare clone has the selected folder as its `origin` and contains committed Git history. Working files and uncommitted edits stay in the original checkout. For future operations against the upstream server, choose its URL.

Clone and Import create only the advertised default branch locally. For example, if the default is `trunk`, the bare repository’s `HEAD` points to `refs/heads/trunk` and that branch tracks `origin/trunk`. All advertised branches are available under `refs/remotes/origin/`, along with `origin/HEAD` when that name is free. The clone includes tags, even those reachable only from another branch. An empty repository has no local branches yet. A nonempty origin with no usable default needs its `HEAD` corrected before retrying.

On a case-insensitive drive, names such as `Feature` and `feature` can otherwise share a ref file. For a new clone with conflicting spellings, Bearforge uses Git’s reftable backend and verifies the exact names and commits. If Git lacks reftable support, update Git or use compatible storage. Existing repositories keep their branches and storage format. Add refuses ambiguous refs in those repositories. Folder deletion and release of a missing checkout require verifiable private Git history and are unavailable for reftable repositories.

If Git refuses a remote URL or denies access and leaves an empty stage, open **Clone repository** again to correct the URL or use SSH.

To stop an active clone, choose **Pause clone**. After a pause or interruption, open **Settings → Operations and recovery**. **Resume clone** checks the recorded operation and completes any remaining work. If publication already succeeded, Bearforge verifies the clone before finishing registration. An occupied destination is preserved. Bearforge checks the 2 MiB catalog limit before starting a clone. If an older version paused at that limit, choose **Resume clone**. Bearforge reports the path of any repository or staging data it preserves and releases the operation so you can continue using the app.

To release a paused standalone clone so you can start another operation, choose **Abandon** in recovery. Review the source, destination, and staging paths before confirming. Bearforge clears the pending operation, keeps any files and existing catalog entries, and reports the paths it kept.

If an interrupted transfer left files in staging, Resume preserves the old folder and retries in a fresh one. On Linux and macOS, this also applies when the previous Git process may still be writing.

## Import several repositories

1. In **Repositories**, select **Import**. Set up storage in **Settings → Storage** and add a provider connection in **Connections** if prompted.
2. Choose the account and select **Discover repositories**. Search by owner or repository name. Check individual repositories or choose **Select all matches** to select every eligible result for that search. **Deselect all matches** clears only the matching selections. The count includes selections hidden by the filter. Already-managed repositories show why they cannot be selected. Edit **Local ID** on a selected repository to change its bare storage name. For example, select both `team/api` and `other/api` and give them different local IDs.
3. Select **Review selection** to see each repository and its absolute bare destination. **Back** keeps the search, selections, and local IDs so you can resolve destination conflicts and review again. If the selection exceeds the import size limit, uncheck some repositories and review again. Your search and selections stay available. Closing Import or switching connections stops further discovery pages. Choosing another connection starts a new selection.
4. Confirm with **Clone … repositories** to save Git access for each reviewed repository as its import begins. These grants remain on the connection after the import, including when a later Git transfer fails. You can retry a failed transfer from **Clone repository** using the grant for its exact HTTPS URL. To remove a grant, use **Connections → Git access → Revoke**. Bearforge reports the outcome for each clone. Completed repositories appear in the library, including when another clone in the batch fails.

Bitbucket Server and Data Center suggestions include the project, so `OPS/Service1` and `TEST/Service1` become `ops-service1` and `test-service1`. You can edit these IDs before review. Existing folders keep their names.

Import confirmation requires Git on `PATH`. If Git is unavailable, restore it and confirm a fresh review. Use **Pause import** to stop between steps. Open **Settings → Operations and recovery → Resume import** to continue interrupted work with the reviewed local destinations. To check out one of the imported repositories, add it to a workspace.

## Add a repository to a workspace

Open a workspace and select **Worktrees → Add worktree**. Choose one or more managed repositories and enter the exact branch name for each, such as `feature/invoices`. If a repository is missing from the list, clone it from **Repositories** first. Each workspace can contain one checkout of a given managed repository.

By default, Add checks the exact branch on `origin`. Review shows the checkout path and proposed commit for each repository. Checking origin can require network access. Review leaves the local refs and objects unchanged.

- For a remote-only branch, confirmation creates the local branch at the reviewed commit and sets the same-name upstream. For example, adding `feature/report` creates a branch tracking `origin/feature/report`.
- If a local branch already tracks the matching remote branch, Add keeps local commits that are ahead. A branch that is behind can fast-forward after confirmation. When the commit is unavailable locally, Bearforge verifies ancestry after fetching it. Diverged history, conflicting upstream settings and changed review evidence stop the operation.
- If the branch is absent both locally and on origin, Add creates an untracked local branch at the bare repository’s current `HEAD`. This requires a starting commit.
- Choose **Local branches only (offline)** to use existing local commits and keep their upstream settings without contacting origin. Use this option if you deliberately left a local branch untracked and a branch of the same name exists on origin.

An occupied folder or a branch already in use stops the add. If the reviewed commit changes before confirmation, review again. Bearforge also checks for filename collisions on case-insensitive volumes and external Git content filters.

Confirm to create `<workspace>/<repository-id>` as a linked Git worktree. It shares history with the managed bare clone and has its own working files. The member appears in **Worktrees** with its branch and Git status. A pause requested while Git writes the checkout takes effect after that step finishes. After an interruption, open **Settings → Operations and recovery** and resume the Add. Bearforge verifies the checkout before completing registration. If Git fails before registering a checkout and the reserved folder is gone, you can review another branch immediately. On Windows, Bearforge also releases an empty folder it can verify it created. On Linux and macOS, if that folder remains, the recovery message shows which empty folder to move aside before choosing Resume. For a failure saved by an older version, choose **Resume adding worktree** to run the same check. A replaced folder or partial checkout stays available for inspection.

For a selection of several repositories, one confirmation starts the reviewed additions in order. If the batch stops, completed worktrees stay registered and the result shows which repositories still need attention. Resume a pending addition in **Operations and recovery**. Start a fresh review for any additions that did not begin.

When a reviewed tree contains Git LFS pointers, Add shows the affected file count and up to ten paths. Accepting the pointer files writes the small text files containing the LFS object ID and size. The checkout contains these pointers even when the asset is already cached. For a commit available only on origin, review explains that inspection follows the confirmed fetch. You can then accept the pointers or **Decline and stop Add** before Bearforge creates the branch or checkout. Resuming a pending decision shows the same warning.

If the Add paused after checkout verification and before registration, you can resume after making commits or edits in the worktree. Keep the reviewed branch checked out and its reviewed commit in the branch's history. Resume preserves your changes while registering the worktree.

Refreshing worktree status verifies the managed bare repository and linked checkout against their saved identity and Git registration. Rows appear as their checks finish. Leaving the workspace or refreshing again stops the superseded scan from starting more checks. Status stays local and reports staged submodule revision changes from the parent index. If inspecting a tracked file would require an external clean filter, such as Git LFS, the affected worktree shows an inspection error.

## Recover an interrupted operation or a missing folder

For a paused Import or Add, try **Resume** in **Settings → Operations and recovery** first. To stop permanently, choose **Stop and archive…** and review the paths and registrations. Confirmation saves the record in `operations/archived` under desktop app data and removes it from the pending list. Archived operations cannot resume. Completed rows, files, Git refs and registrations remain. An incomplete checkout may still reserve its branch or folder.

If a checkout moved, restore the original folder to its saved path. If the checkout or its `.git` link was lost, select the worktree and choose **Review missing checkout**. When Git still has one matching registration, **Review releasing this checkout…** checks its lock, index, branch and private history. Only confirm **Release checkout** when you have checked for moved files and will no longer use the old Git link. This action removes that one workspace member and retains the registration under `.bearforge-released` inside the bare repository. The branch and remaining files stay in place. Preserve and move any residual files before using **Add worktree** at that path again.

For a missing bare repository, prefer restoring the original folder or a verified backup. If no saved workspace uses it, **Repositories → Review rebuild** can clone from the saved origin into the vacant path and register the new folder under the same ID. Check for external worktrees first. Rebuilding cannot recover local-only history or reconnect those worktrees. Bearforge refuses to replace an occupied path or rebuild a repository still used by a saved workspace.

## Remove a workspace

Open the workspace and choose **Remove workspace…**. Check the folder and registered repositories, then confirm **Remove workspace** to unregister it from Bearforge. The folder, your edits and Git worktree registrations stay in place. Git still considers those branches checked out. Bearforge cannot automatically register a nonempty folder again.

To delete the folder as well, choose **Advanced · Review folder deletion…**. Bearforge checks each checkout, its Git registration and the local history. It lists paths that need attention, including staged or unstaged changes, untracked or ignored files, other repositories and files outside the managed checkouts. If a check is incomplete or private Git history could be lost, deletion stays unavailable. Preserve the affected work and review the folder again.

**Delete folder and contents** permanently removes the reviewed worktrees and their Git registrations, then removes the empty workspace folder and its entry in Bearforge. Shared bare repositories, branches and other workspaces stay in place. Bearforge rechecks the review before starting and verifies each removal.

If deletion pauses or fails partway through, open **Settings → Operations and recovery** and choose **Resume folder deletion**. Completed removals stay in effect. Bearforge stops if a remaining checkout has changed or it cannot verify an earlier step. Preserve any new work and keep the pending record for inspection. A changed branch tip can prevent automatic recovery.

## Inspect workspace pull requests

Bearforge lists open pull requests whose source branch and destination both belong to the managed repository.

Open a workspace and select **Pull requests**. **Match repository origins** uses the repository’s saved connection. An unbound repository can use a single matching account. If the saved connection was removed, explicitly choose an account for the inspection or reassign the repository. The connection must match the hosting installation for each repository it inspects.

Choose **Inspect pull requests**. Bearforge verifies each registered checkout and reads its current branch, then looks up open pull requests originating from that repository and branch. Each row shows its observation time, the matches, or the reason it could not be inspected. Each match shows the checked-out branch, its target branch, and its state. Choose **Open** next to the pull request title to view it in your default browser. A workspace built using **Clone repository** and **Add worktree** can be inspected this way.

**Refresh pull requests** runs a new lookup. Switching workspaces or connections during an inspection stops subsequent requests for the previous selection. **Refresh status** reads local Git state and leaves the timestamped provider observations in place.

If Bitbucket Cloud reports an incomplete final page during discovery or inspection, or GitHub returns an unknown pull request state, Bearforge reports an error. Retry the request before relying on the results.

## Build on Windows

Run these commands in PowerShell from the repository root.

Install stable Rust and the [Tauri Windows prerequisites](https://v2.tauri.app/start/prerequisites/), including WebView2. Cloning, adding worktrees and inspecting member status require Git 2.40 or later on `PATH`.

Automatic recreation of a missing checkout on Windows requires Git 2.46 or later. Bearforge uses one Git ref transaction to verify the reviewed branch tip and attach the recreated checkout.

```powershell
cargo build --locked --release --manifest-path desktop/tauri/Cargo.toml --target-dir bin/tauri
.\bin\tauri\release\bearforge-tauri.exe
```

With the Windows GNU Rust target, keep the generated `WebView2Loader.dll` alongside `bearforge-tauri.exe`. The GNU linker can warn about multiple Windows manifests. The verified GNU build retains Tauri's default application manifest for WebView2 startup.

## Automated checks

Use the [desktop development guidelines](AGENTS.md) when implementing or reviewing changes to the app.

The repository CI runs Clippy, the native Rust tests, and a build of the Tauri application on Windows, macOS, and Linux. Linux also checks Rust formatting. A separate Windows job runs the JavaScript unit tests and exercises the rendered workflows in headless Edge at 1280×800 and 320×480. The browser tests use fixture responses and disposable profiles. [CI workflow](../.github/workflows/ci.yml)

Run **Desktop package preview** in GitHub Actions to build an unsigned Windows x64
installer for testing. Download `desktop-windows-amd64-unsigned` from the
completed run. [Desktop package preview](../.github/workflows/desktop-package-preview.yml)

## Verify the Rust workspace flow

1. On Windows, open **Add Workspace** before setting a Workspace Root. Follow the link to **Storage**, choose a disposable root, cancel the review, then choose it again and save.
2. Start **Add Workspace** and cancel once. Reopen it and create `Release Notes`. Check that the empty folder appears under the root and the app opens the new workspace. Return to Workspaces and try the same name to check the collision message.
3. Restart and verify the saved root and workspace. Change the root and create a second named workspace. Verify both folders still open at their registered paths. Move the current root aside and check that the name dialog shows its saved path and directs you to Settings.
4. With the root still unavailable, select **Add Existing Workspace**, cancel the picker, then choose a disposable empty folder outside the root and cancel its confirmation. Choose it again, confirm, and reopen the registered folder from the picker.
5. Try an unregistered folder with a hidden file or an ordinary Git clone and check that the picker refuses it. Add a file to a different empty folder after picking it and before confirming to verify that registration rechecks the folder.

In **Bare repository location**, choose a separate empty storage folder and cancel the review. Select it again, confirm, then restart and verify the saved path. Rename the disposable bare storage folder and recheck its availability. Restore its name and recheck.

Check that the dark interface remains legible at narrow window widths and that the window icon shows the curled bear. Run the focused tests from the repository root with Cargo and Node.js.

```powershell
cargo test --locked --no-default-features --manifest-path desktop/tauri/Cargo.toml --target-dir bin/tauri
cargo test --locked --manifest-path desktop/tauri/Cargo.toml --target-dir bin/tauri --bin bearforge-tauri
node --test (Get-ChildItem desktop/tauri/tests/*.mjs).FullName
```

Run the following command from the repository root to exercise the rendered Workspaces, Storage, Connections, Import, recovery and Pull requests screens in Edge. The test launches a headless browser with a temporary profile and supplies fixture responses at the Tauri command boundary. It requires Node.js and an installed Chromium-based browser. On Windows it locates Edge in its default installation folder. To use another browser or viewport, pass its executable path and the desired width and height.

```powershell
node desktop/tauri/tests/browser/provider-smoke.mjs
```
