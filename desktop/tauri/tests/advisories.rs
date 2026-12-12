use bearforge_tauri::{AdvisoryKind, AdvisoryScope, FolderInspection, WorkspaceStore};
use std::{fs, path::Path, process::Command, sync::atomic::AtomicBool};

fn git(path: &Path, args: &[&str]) -> String {
    let result = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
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
    String::from_utf8(result.stdout).unwrap().trim().to_owned()
}

fn register_workspace(store: &WorkspaceStore, folder: &Path) -> String {
    fs::create_dir(folder).unwrap();
    let FolderInspection::Empty(review) = store.inspect_folder(folder).unwrap() else {
        panic!("fixture workspace should be empty");
    };
    store.create_workspace(review).unwrap().id
}

#[test]
fn scans_direct_git_repositories_without_claiming_folders_or_touching_user_state() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let workspace = root.join("workspace");
    let id = register_workspace(&store, &workspace);
    let storage = root.join("storage");
    fs::create_dir(&storage).unwrap();
    store
        .confirm_bare_storage(store.review_bare_storage(&storage).unwrap())
        .unwrap();

    let cancel = AtomicBool::new(false);
    let seed = root.join("seed");
    git(&root, &["init", "-q", "--initial-branch=main", "seed"]);
    fs::write(seed.join("tracked"), "original").unwrap();
    fs::write(seed.join(".gitignore"), "ignored\n").unwrap();
    git(&seed, &["add", "."]);
    git(
        &seed,
        &[
            "-c",
            "user.name=Bearforge test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    );
    let reviewed = store.review_clone(&seed, "api").unwrap();
    store.confirm_clone(reviewed, &cancel, |_| {}).unwrap();
    let known = store.review_worktree_add(&id, "api", "main").unwrap();
    store.confirm_worktree_add(known, &cancel, |_| {}).unwrap();

    let ordinary = workspace.join("ordinary");
    git(&root, &["clone", "-q", "seed", "workspace/ordinary"]);
    fs::write(ordinary.join("tracked"), "staged").unwrap();
    git(&ordinary, &["add", "tracked"]);
    fs::write(ordinary.join("tracked"), "working").unwrap();
    fs::write(ordinary.join("untracked"), "untracked").unwrap();
    fs::write(ordinary.join("ignored"), "ignored").unwrap();
    let manual = storage.join("manual.git");
    git(
        &root,
        &["clone", "-q", "--bare", "seed", "storage/manual.git"],
    );
    let scratch_bare = storage.join("scratch.git");
    fs::create_dir(&scratch_bare).unwrap();
    fs::write(scratch_bare.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(scratch_bare.join("config"), "[core]\n\tbare = true\n").unwrap();

    let bare = storage.join("api.git");
    git(
        &bare,
        &[
            "worktree",
            "add",
            "-b",
            "external",
            "../../workspace/linked",
            "main",
        ],
    );
    let duplicate = workspace.join("foreign-backlink");
    fs::create_dir(&duplicate).unwrap();
    fs::copy(workspace.join("linked/.git"), duplicate.join(".git")).unwrap();
    git(
        &manual,
        &[
            "worktree",
            "add",
            "--detach",
            "../../workspace/foreign",
            "main",
        ],
    );
    let nested = workspace.join("nested");
    register_workspace(&store, &nested);
    git(&nested, &["init", "-q"]);
    #[cfg(windows)]
    {
        let intermediate = workspace.join("nested-rename");
        fs::rename(&nested, &intermediate).unwrap();
        fs::rename(intermediate, workspace.join("NESTED")).unwrap();
    }
    fs::create_dir(workspace.join("scratch")).unwrap();
    git(&workspace, &["init", "-q", "scratch/deeper"]);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&ordinary, workspace.join("linked-directory")).unwrap();

    let registry = store.data_dir().join("state.json");
    let before = fs::read(&registry).unwrap();
    let index_path = ordinary.join(".git/index");
    let index = fs::read(&index_path).unwrap();
    let manual_head = git(&manual, &["rev-parse", "HEAD"]);
    let workspace_scan = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &cancel)
        .unwrap();
    assert!(!workspace_scan.capped);
    assert!(workspace_scan.inaccessible);
    let rows = workspace_scan.advisories;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].kind, AdvisoryKind::UnmanagedLinkedWorktree);
    assert_eq!(rows[0].path, workspace.join("linked"));
    assert_eq!(rows[0].branch.as_deref(), Some("external"));
    assert_eq!(rows[0].repository_id.as_deref(), Some("api"));
    assert_eq!(rows[1].kind, AdvisoryKind::UnmanagedClone);
    assert_eq!(rows[1].path, ordinary);

    let storage_scan = store
        .scan_path_advisories(AdvisoryScope::Storage, &cancel)
        .unwrap();
    assert!(!storage_scan.capped);
    assert_eq!(storage_scan.advisories.len(), 1, "{storage_scan:?}");
    assert_eq!(
        storage_scan.advisories[0].kind,
        AdvisoryKind::UnregisteredBare
    );
    assert_eq!(storage_scan.advisories[0].path, manual);

    let equivalent_origin = storage.join("../seed");
    git(
        &bare,
        &[
            "config",
            "remote.origin.url",
            equivalent_origin.to_str().unwrap(),
        ],
    );
    let equivalent = store
        .scan_path_advisories(AdvisoryScope::Storage, &cancel)
        .unwrap();
    assert_eq!(equivalent.advisories, storage_scan.advisories);

    let foreign_origin = "https://user:fixture-secret@foreign.invalid/team/api.git";
    git(&bare, &["config", "remote.origin.url", foreign_origin]);
    let changed = store
        .scan_path_advisories(AdvisoryScope::Storage, &cancel)
        .unwrap();
    assert_eq!(changed.advisories.len(), 2, "{changed:?}");
    assert_eq!(changed.advisories[0].kind, AdvisoryKind::OriginChanged);
    assert_eq!(changed.advisories[0].path, bare);
    assert_eq!(changed.advisories[0].repository_id.as_deref(), Some("api"));
    let serialized = serde_json::to_string(&changed).unwrap();
    assert!(!serialized.contains("fixture-secret"));
    assert!(!serialized.contains("foreign.invalid"));
    assert_eq!(
        git(&bare, &["config", "--get", "remote.origin.url"]),
        foreign_origin
    );

    assert_eq!(store.list_repositories().unwrap().len(), 1);
    assert_eq!(store.workspace_with_members(&id).unwrap().1.len(), 1);
    assert!(store.list_clone_operations().unwrap().is_empty());
    assert!(store.list_worktree_add_operations().unwrap().is_empty());
    assert_eq!(fs::read(registry).unwrap(), before);
    assert_eq!(fs::read(index_path).unwrap(), index);
    assert_eq!(fs::read(ordinary.join("tracked")).unwrap(), b"working");
    assert_eq!(fs::read(ordinary.join("untracked")).unwrap(), b"untracked");
    assert_eq!(fs::read(ordinary.join("ignored")).unwrap(), b"ignored");
    assert_eq!(git(&manual, &["rev-parse", "HEAD"]), manual_head);
}

#[test]
fn caps_flat_scans_and_refuses_a_cancelled_or_replaced_workspace() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let workspace = root.join("workspace");
    let id = register_workspace(&store, &workspace);
    for index in 0..600 {
        fs::write(workspace.join(format!("scratch-{index}")), []).unwrap();
    }
    let scope = AdvisoryScope::Workspace(&id);
    assert!(
        store
            .scan_path_advisories(scope, &AtomicBool::new(true))
            .is_err()
    );
    let cancel = AtomicBool::new(false);
    let scan = store.scan_path_advisories(scope, &cancel).unwrap();
    assert!(scan.capped);
    assert!(scan.advisories.is_empty());
    assert!(!scan.inaccessible);

    fs::rename(&workspace, root.join("retained")).unwrap();
    fs::create_dir(&workspace).unwrap();
    git(&workspace, &["init", "-q", "unknown"]);
    let error = store.scan_path_advisories(scope, &cancel).unwrap_err();
    assert_eq!(error.code(), "workspace_changed");
}

#[test]
fn unavailable_saved_storage_marks_workspace_advisories_incomplete() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let workspace = root.join("workspace");
    let id = register_workspace(&store, &workspace);
    let storage = root.join("storage");
    fs::create_dir(&storage).unwrap();
    store
        .confirm_bare_storage(store.review_bare_storage(&storage).unwrap())
        .unwrap();

    git(&workspace, &["init", "-q", "ordinary"]);
    fs::create_dir(workspace.join("linked")).unwrap();
    fs::write(
        workspace.join("linked/.git"),
        "gitdir: ../../storage/api.git/worktrees/linked\n",
    )
    .unwrap();
    fs::rename(&storage, root.join("retained-storage")).unwrap();
    let scan = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &AtomicBool::new(false))
        .unwrap();
    assert!(scan.inaccessible);
    assert_eq!(scan.advisories.len(), 1, "{scan:?}");
    assert_eq!(scan.advisories[0].kind, AdvisoryKind::UnmanagedClone);
    assert_eq!(scan.advisories[0].path, workspace.join("ordinary"));
}

#[cfg(windows)]
#[test]
fn nested_workspace_keeps_its_scan_boundary_after_a_unicode_case_rename() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let workspace = root.join("workspace");
    let id = register_workspace(&store, &workspace);
    let nested = workspace.join("nestéd");
    register_workspace(&store, &nested);
    git(&nested, &["init", "-q"]);
    let intermediate = workspace.join("nested-rename");
    fs::rename(&nested, &intermediate).unwrap();
    fs::rename(intermediate, workspace.join("NESTÉD")).unwrap();

    let scan = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &AtomicBool::new(false))
        .unwrap();
    assert!(scan.advisories.is_empty(), "{scan:?}");
}
