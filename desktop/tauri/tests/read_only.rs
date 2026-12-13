use std::{
    cell::Cell,
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use bearforge_tauri::{FolderInspection, RowStatus, WorkspaceStore, WorkspaceSummary};
use serde_json::json;

fn git(path: &Path, arguments: &[&str]) {
    let result = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(arguments)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn create_workspace(root: &Path) -> (WorkspaceStore, WorkspaceSummary) {
    let folder = root.join("review");
    fs::create_dir(&folder).unwrap();
    let store = WorkspaceStore::new(root.join("app-data"));
    let FolderInspection::Empty(review) = store.inspect_folder(&folder).unwrap() else {
        panic!("new workspace folder was not recognized as empty");
    };
    let workspace = store.create_workspace(review).unwrap();
    (store, workspace)
}

fn configure_storage(root: &Path, store: &WorkspaceStore) {
    let folder = root.join("bare-clones");
    fs::create_dir(&folder).unwrap();
    let review = store.review_bare_storage(&folder).unwrap();
    store.confirm_bare_storage(review).unwrap();
}

fn create_seed(root: &Path) {
    let seed = root.join("seed");
    git(root, &["init", "--initial-branch=main", "seed"]);
    fs::write(seed.join("tracked.txt"), "committed").unwrap();
    git(&seed, &["add", "tracked.txt"]);
    git(
        &seed,
        &[
            "-c",
            "user.name=Bearforge test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-m",
            "fixture",
        ],
    );
}

fn set_members(root: &Path, workspace: &WorkspaceSummary) {
    let path = root.join("app-data/state.json");
    let mut state: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let origin = root.join("seed");
    state["repositories"] = json!({"api": {"origin": origin}, "missing": {"origin": origin}});
    state["workspaces"][&workspace.id]["members"] =
        json!({"api": {"branch": "review"}, "missing": {"branch": "review"}});
    fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
}

#[test]
fn observes_managed_worktree_without_refreshing_its_index() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let (store, workspace) = create_workspace(root);
    create_seed(root);
    configure_storage(root, &store);
    git(root, &["clone", "--bare", "seed", "bare-clones/api.git"]);
    git(root, &["init", "--bare", "bare-clones/missing.git"]);
    set_members(root, &workspace);
    let bare = root.join("bare-clones/api.git");
    let checkout = root.join("review/api");
    git(
        &bare,
        &[
            "worktree",
            "add",
            "-b",
            "review",
            "../../review/api",
            "main",
        ],
    );

    let index = bare.join("worktrees/api/index");
    let original_index_time = fs::metadata(&index).unwrap().modified().unwrap();
    let initial = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(initial.rows[0].status, RowStatus::Clean);
    assert_eq!(initial.rows[1].status, RowStatus::Missing);
    let clean_observation =
        serde_json::to_value(&initial.rows[0]).unwrap()["checkoutObservationStarted"]
            .as_u64()
            .expect("verified checkout must have an observation start");
    let missing = serde_json::to_value(&initial.rows[1]).unwrap();
    assert!(missing.get("checkoutObservationStarted").is_none());
    fs::write(checkout.join("tracked.txt"), "local changes").unwrap();
    let changed = store.workspace_status(&workspace.id).unwrap();
    let changed_observation =
        serde_json::to_value(&changed.rows[0]).unwrap()["checkoutObservationStarted"]
            .as_u64()
            .expect("verified checkout must have an observation start");
    assert!(changed_observation > clean_observation);
    assert_eq!(changed.rows[0].status, RowStatus::Dirty);
    assert_eq!(changed.rows[0].branch, "review");
    assert_eq!(changed.rows[0].head.len(), 40);
    assert_eq!(
        fs::metadata(&index).unwrap().modified().unwrap(),
        original_index_time
    );

    git(&checkout, &["switch", "-c", "(detached)"]);
    let switched = store.workspace_status(&workspace.id).unwrap();
    let row = serde_json::to_value(&switched.rows[0]).unwrap();
    assert_eq!(switched.rows[0].status, RowStatus::Drift);
    assert_eq!(row["expectedBranch"], "review");
    assert_eq!(row["branch"], "(detached)");
    assert_eq!(row["detached"], false);
    assert_eq!(row["issue"]["kind"], "branch_changed");
    assert!(switched.rows[0].detail.contains("1 local change"));

    git(&checkout, &["switch", "--detach"]);
    git(
        &checkout,
        &[
            "-c",
            "user.name=Bearforge test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "private detached commit",
        ],
    );
    let admin = bare.join("worktrees/api");
    let private_head = fs::read_to_string(admin.join("HEAD")).unwrap();
    let files = [
        root.join("app-data/state.json"),
        admin.join("index"),
        admin.join("HEAD"),
        admin.join("logs/HEAD"),
        bare.join("refs/heads/review"),
    ];
    let before = files.each_ref().map(|path| fs::read(path).unwrap());
    let operations = root.join("app-data/operations");
    let journal_exists = operations.exists();
    let detached = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(detached.rows[0].status, RowStatus::Drift);
    assert_eq!(detached.rows[0].head, private_head.trim());
    let row = serde_json::to_value(&detached.rows[0]).unwrap();
    assert_eq!(row["expectedBranch"], "review");
    assert_eq!(row["detached"], true);
    assert_eq!(row["issue"]["kind"], "branch_changed");
    assert_eq!(files.each_ref().map(|path| fs::read(path).unwrap()), before);
    assert_eq!(operations.exists(), journal_exists);
}

#[test]
fn empty_workspace_status_does_not_require_git() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, workspace) = create_workspace(fixture.path());
    let status = store.workspace_status(&workspace.id).unwrap();
    assert!(status.rows.is_empty());
    assert!(status.warnings.is_empty());
}

#[test]
fn status_observes_registered_rows_and_does_not_return_a_partial_snapshot_after_cancellation() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, workspace) = create_workspace(fixture.path());
    set_members(fixture.path(), &workspace);
    let cancel = AtomicBool::new(false);
    let preflight = Cell::new(None);
    let mut observed = Vec::new();
    let result = store
        .workspace_status_stream(
            &workspace.id,
            &cancel,
            |verified| {
                assert_eq!(verified.folder, workspace.folder);
                preflight.set(verified.folder_observation());
            },
            |row| {
                assert!(preflight.get().is_some());
                observed.push(row.id.clone());
                cancel.store(true, Ordering::Release);
            },
        )
        .err()
        .expect("canceling after the first row should refuse a final snapshot");
    assert_eq!(result.code(), "workspace_status_cancelled");
    assert_eq!(observed, ["api"]);

    let status = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(
        status
            .rows
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        ["api", "missing"]
    );
}

#[test]
fn canceling_an_active_row_does_not_launch_its_next_git_process() {
    const PROBE_ROOT: &str = "BEARFORGE_STATUS_PROBE_ROOT";
    if let Some(root) = env::var_os(PROBE_ROOT) {
        let root = PathBuf::from(root);
        let store = WorkspaceStore::new(root.join("app-data"));
        let workspace = store.list_workspaces().unwrap().remove(0).workspace;
        let cancel = AtomicBool::new(false);
        thread::scope(|scope| {
            let scan =
                scope.spawn(|| store.workspace_status_with_cancel(&workspace.id, &cancel, |_| {}));
            let started = root.join("git-started");
            let deadline = Instant::now() + Duration::from_secs(15);
            while !started.is_file() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
            cancel.store(true, Ordering::Release);
            fs::write(root.join("git-release"), b"").unwrap();
            let error = scan.join().unwrap().err().expect("active row was canceled");
            assert_eq!(error.code(), "workspace_status_cancelled");
            assert_eq!(fs::read_to_string(started).unwrap(), "started\n");
        });
        return;
    }

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let (store, workspace) = create_workspace(&root);
    create_seed(&root);
    configure_storage(&root, &store);
    git(&root, &["clone", "--bare", "seed", "bare-clones/api.git"]);
    git(
        &root.join("bare-clones/api.git"),
        &[
            "worktree",
            "add",
            "-b",
            "review",
            "../../review/api",
            "main",
        ],
    );
    set_members(&root, &workspace);

    let executable = if cfg!(windows) { "git.exe" } else { "git" };
    let path = env::var_os("PATH").unwrap();
    let real_git = env::split_paths(&path)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(executable))
        .find(|program| program.is_file())
        .unwrap();
    let probe = root.join(executable);
    let compiler = env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let build = Command::new(compiler)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/status_git_probe.rs"))
        .arg("-o")
        .arg(probe)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let path =
        env::join_paths(std::iter::once(root.clone()).chain(env::split_paths(&path))).unwrap();
    let result = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "canceling_an_active_row_does_not_launch_its_next_git_process",
            "--nocapture",
        ])
        .env("PATH", path)
        .env(PROBE_ROOT, &root)
        .env("BEARFORGE_STATUS_PROBE_GIT", real_git)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn foreign_checkout_is_reported_as_unreadable() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let (store, workspace) = create_workspace(root);
    create_seed(root);
    configure_storage(root, &store);
    git(root, &["clone", "--bare", "seed", "bare-clones/api.git"]);
    git(root, &["clone", "--bare", "seed", "foreign.git"]);
    git(
        &root.join("foreign.git"),
        &["worktree", "add", "-b", "review", "../review/api", "main"],
    );
    set_members(root, &workspace);
    let status = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(status.rows[0].status, RowStatus::Error);
    assert!(status.rows[0].detail.contains("another bare repository"));
    assert_row_issue(
        &status.rows[0],
        "checkout",
        "invalid_git",
        &workspace.folder.join("api"),
    );
}

#[test]
fn missing_checkout_distinguishes_a_registration_at_its_saved_path() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let (store, workspace) = create_workspace(root);
    create_seed(root);
    configure_storage(root, &store);
    git(root, &["clone", "--bare", "seed", "bare-clones/api.git"]);
    set_members(root, &workspace);
    let bare = root.join("bare-clones/api.git");
    git(
        &bare,
        &[
            "worktree",
            "add",
            "-b",
            "review",
            "../../review/api",
            "main",
        ],
    );
    let checkout = workspace.folder.join("api");
    let moved = workspace.folder.join("moved");
    fs::write(checkout.join("untracked.txt"), "keep me").unwrap();
    let registry = root.join("app-data/state.json");
    let registered = fs::read(&registry).unwrap();

    fs::rename(&checkout, &moved).unwrap();
    let stale = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(stale.rows[0].status, RowStatus::Missing);
    assert_row_issue(&stale.rows[0], "checkout", "stale_registration", &checkout);
    let admin_head = bare.join("worktrees/api/HEAD");
    let preserved_admin_head = root.join("saved-registration-head");
    fs::rename(&admin_head, &preserved_admin_head).unwrap();
    let unverified = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(unverified.rows[0].status, RowStatus::Missing);
    assert_row_issue(
        &unverified.rows[0],
        "checkout",
        "registration_unverified",
        &checkout,
    );
    assert!(unverified.rows[0].detail.contains("registration metadata"));
    assert!(!admin_head.exists());
    fs::rename(&preserved_admin_head, &admin_head).unwrap();
    fs::rename(&moved, &checkout).unwrap();
    let restored = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(restored.rows[0].status, RowStatus::Dirty);
    assert!(serde_json::to_value(&restored.rows[0]).unwrap()["issue"].is_null());

    git(
        &bare,
        &["worktree", "move", "../../review/api", "../../review/moved"],
    );
    let missing = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(missing.rows[0].status, RowStatus::Missing);
    assert_row_issue(&missing.rows[0], "checkout", "missing", &checkout);
    assert_eq!(fs::read(moved.join("untracked.txt")).unwrap(), b"keep me");
    assert_eq!(fs::read(&registry).unwrap(), registered);
}

#[test]
fn a_file_or_an_ordinary_clone_at_the_saved_checkout_path_is_occupied() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let (store, workspace) = create_workspace(root);
    create_seed(root);
    configure_storage(root, &store);
    git(root, &["clone", "--bare", "seed", "bare-clones/api.git"]);
    set_members(root, &workspace);
    let checkout = workspace.folder.join("api");

    fs::write(&checkout, "user file").unwrap();
    let file = store.workspace_status(&workspace.id).unwrap();
    assert_row_issue(&file.rows[0], "checkout", "checkout_occupied", &checkout);
    fs::rename(&checkout, root.join("user-file")).unwrap();
    git(root, &["clone", "seed", "review/api"]);
    let clone = store.workspace_status(&workspace.id).unwrap();
    assert_row_issue(&clone.rows[0], "checkout", "checkout_occupied", &checkout);
    assert_eq!(
        fs::read(checkout.join("tracked.txt")).unwrap(),
        b"committed"
    );
}

fn assert_row_issue(row: &bearforge_tauri::Row, asset: &str, kind: &str, path: &Path) {
    let row = serde_json::to_value(row).unwrap();
    assert_eq!(row["issue"]["asset"], asset);
    assert_eq!(row["issue"]["kind"], kind);
    assert_eq!(row["issue"]["path"], json!(path));
}

#[test]
fn unconfigured_storage_keeps_registered_rows_visible() {
    let fixture = tempfile::tempdir().unwrap();
    let (store, workspace) = create_workspace(fixture.path());
    set_members(fixture.path(), &workspace);
    let status = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(status.rows.len(), 2);
    assert!(
        status
            .rows
            .iter()
            .all(|row| row.status == RowStatus::Unavailable)
    );
    assert!(
        status
            .warnings
            .iter()
            .any(|message| message.contains("Settings"))
    );
}

#[test]
fn replaced_bare_store_is_unavailable_even_if_old_repos_still_exist() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let (store, workspace) = create_workspace(root);
    configure_storage(root, &store);
    set_members(root, &workspace);
    fs::rename(root.join("bare-clones"), root.join("original")).unwrap();
    fs::create_dir(root.join("bare-clones")).unwrap();
    fs::create_dir_all(root.join("app-data/repos/api.git")).unwrap();
    let status = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(status.rows.len(), 2);
    assert!(
        status
            .rows
            .iter()
            .all(|row| row.status == RowStatus::Unavailable)
    );
    assert!(!status.warnings.is_empty());
    assert_eq!(status.rows[0].id, "api");
    let storage = root.join("bare-clones").canonicalize().unwrap();
    let issue = serde_json::to_value(&status).unwrap()["storageIssue"].clone();
    assert_eq!(issue["asset"], "storage");
    assert_eq!(issue["kind"], "replaced");
    assert_eq!(
        PathBuf::from(issue["path"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        storage
    );
    assert_eq!(
        serde_json::to_value(&status.rows[0]).unwrap()["issue"],
        issue
    );
}

#[test]
fn checkout_rows_follow_the_original_bare_directory_identity() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let (store, workspace) = create_workspace(root);
    create_seed(root);
    configure_storage(root, &store);
    let cancel = AtomicBool::new(false);
    let review = store.review_clone(&root.join("seed"), "api").unwrap();
    store.confirm_clone(review, &cancel, |_| {}).unwrap();
    let review = store
        .review_worktree_add(&workspace.id, "api", "main")
        .unwrap();
    store.confirm_worktree_add(review, &cancel, |_| {}).unwrap();

    let bare = root.join("bare-clones/api.git");
    let saved_bare = store.bare_storage().unwrap();
    let bearforge_tauri::BareStorageStatus::Verified { folder } = saved_bare else {
        panic!("configured storage should verify");
    };
    let expected = folder.join("api.git");
    let registry = root.join("app-data/state.json");
    let registered = fs::read(&registry).unwrap();
    let original = root.join("original.git");
    fs::rename(&bare, &original).unwrap();
    let missing = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(missing.rows[0].status, RowStatus::Error);
    assert_row_issue(&missing.rows[0], "bare", "missing", &expected);

    git(root, &["clone", "--bare", "seed", "bare-clones/api.git"]);
    let replaced = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(replaced.rows[0].status, RowStatus::Error);
    assert_row_issue(&replaced.rows[0], "bare", "replaced", &expected);
    fs::rename(&bare, root.join("replacement.git")).unwrap();
    fs::rename(&original, &bare).unwrap();

    let head = bare.join("HEAD");
    let preserved_head = root.join("saved-bare-head");
    fs::rename(&head, &preserved_head).unwrap();
    let damaged = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(damaged.rows[0].status, RowStatus::Error);
    assert_row_issue(&damaged.rows[0], "bare", "invalid_git", &expected);
    assert_eq!(
        store.list_repositories().unwrap()[0].issue,
        damaged.rows[0].issue
    );
    assert!(!head.exists());
    fs::rename(&preserved_head, &head).unwrap();

    let restored = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(restored.rows[0].status, RowStatus::Clean);
    assert!(restored.rows[0].issue.is_none());
    assert_eq!(fs::read(&registry).unwrap(), registered);
}

#[test]
fn refreshing_modified_filtered_content_never_writes_an_object() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let (store, workspace) = create_workspace(root);
    create_seed(root);
    configure_storage(root, &store);
    git(root, &["clone", "--bare", "seed", "bare-clones/api.git"]);
    set_members(root, &workspace);
    let bare = root.join("bare-clones/api.git");
    git(
        &bare,
        &[
            "worktree",
            "add",
            "-b",
            "review",
            "../../review/api",
            "main",
        ],
    );
    let checkout = root.join("review/api");
    // Like Git LFS clean, this local driver stores content when Git asks it to convert a file.
    fs::write(bare.join("info/attributes"), "tracked.txt filter=record\n").unwrap();
    git(
        &bare,
        &[
            "config",
            "filter.record.clean",
            "git hash-object -w --stdin",
        ],
    );
    fs::write(checkout.join("tracked.txt"), "modified!").unwrap();
    let oid = Command::new("git")
        .current_dir(&checkout)
        .args(["hash-object", "--no-filters", "tracked.txt"])
        .output()
        .unwrap();
    assert!(oid.status.success());
    let oid = std::str::from_utf8(&oid.stdout).unwrap().trim();
    let object = bare.join("objects").join(&oid[..2]).join(&oid[2..]);
    assert!(!object.exists());
    let status = store.workspace_status(&workspace.id).unwrap();
    assert!(
        !object.exists(),
        "refresh invoked the content filter and wrote a new object"
    );
    assert_eq!(status.rows[0].status, RowStatus::Error);
    assert!(status.rows[0].detail.contains("filter"));
    assert_row_issue(
        &status.rows[0],
        "checkout",
        "status_unavailable",
        &workspace.folder.join("api"),
    );

    // A higher-precedence empty value turns this cleaner off in Git.
    git(&bare, &["config", "--add", "filter.record.clean", ""]);
    let unfiltered = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(unfiltered.rows[0].status, RowStatus::Dirty);
    assert!(!object.exists());
}
