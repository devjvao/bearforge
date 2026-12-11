use std::{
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
    fs::write(checkout.join("tracked.txt"), "local changes").unwrap();
    let changed = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(changed.rows[0].status, RowStatus::Dirty);
    assert_eq!(changed.rows[0].branch, "review");
    assert_eq!(changed.rows[0].head.len(), 40);
    assert_eq!(
        fs::metadata(&index).unwrap().modified().unwrap(),
        original_index_time
    );

    git(&checkout, &["switch", "--detach"]);
    let detached = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(detached.rows[0].status, RowStatus::Drift);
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
    let mut observed = Vec::new();
    let result = store
        .workspace_status_with_cancel(&workspace.id, &cancel, |row| {
            observed.push(row.id.clone());
            cancel.store(true, Ordering::Release);
        })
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

    // A higher-precedence empty value turns this cleaner off in Git.
    git(&bare, &["config", "--add", "filter.record.clean", ""]);
    let unfiltered = store.workspace_status(&workspace.id).unwrap();
    assert_eq!(unfiltered.rows[0].status, RowStatus::Dirty);
    assert!(!object.exists());
}
