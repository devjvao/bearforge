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
fn advisory_scan_checks_the_displayed_folder_before_opening_current_locations() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let workspace = root.join("workspace");
    let workspace_id = register_workspace(&store, &workspace);
    let storage = root.join("storage");
    fs::create_dir(&storage).unwrap();
    store
        .confirm_bare_storage(store.review_bare_storage(&storage).unwrap())
        .unwrap();
    let cancel = AtomicBool::new(false);
    for (scope, saved) in [
        (AdvisoryScope::Workspace(&workspace_id), workspace),
        (AdvisoryScope::Storage, storage),
    ] {
        let scan = store
            .scan_path_advisories_at(scope, &saved, &cancel)
            .unwrap();
        assert!(scan.advisories.is_empty());
        fs::remove_dir(&saved).unwrap();
        let error = store
            .scan_path_advisories_at(scope, &root.join("previous"), &cancel)
            .unwrap_err();
        assert_eq!(error.code(), "advisory_folder_changed");
    }
}

fn supports_distinct_case_names(folder: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_CASE_SENSITIVE_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
            FileCaseSensitiveInfo, SetFileInformationByHandle,
        };

        if let Ok(handle) = fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(folder)
        {
            let mode = FILE_CASE_SENSITIVE_INFO { Flags: 1 };
            // This test owns the empty directory and starts with no open Git metadata.
            unsafe {
                SetFileInformationByHandle(
                    handle.as_raw_handle(),
                    FileCaseSensitiveInfo,
                    (&raw const mode).cast(),
                    std::mem::size_of::<FILE_CASE_SENSITIVE_INFO>() as u32,
                );
            }
        }
    }
    let lower = folder.join("case-probe");
    let upper = folder.join("CASE-PROBE");
    fs::create_dir(&lower).unwrap();
    let distinct = fs::create_dir(&upper).is_ok();
    if distinct {
        fs::remove_dir(upper).unwrap();
    }
    fs::remove_dir(lower).unwrap();
    distinct
}

#[test]
fn advisory_scan_respects_case_distinct_folders_and_checkout_backlinks() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let workspace = root.join("workspace");
    let id = register_workspace(&store, &workspace);
    let storage = root.join("storage");
    fs::create_dir(&storage).unwrap();
    if !supports_distinct_case_names(&workspace) || !supports_distinct_case_names(&storage) {
        eprintln!("Skipping case-distinct advisory fixture on a case-insensitive filesystem.");
        return;
    }
    store
        .confirm_bare_storage(store.review_bare_storage(&storage).unwrap())
        .unwrap();

    let seed = root.join("seed");
    git(&root, &["init", "-q", "--initial-branch=main", "seed"]);
    git(
        &seed,
        &[
            "-c",
            "user.name=Bearforge test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "fixture",
        ],
    );
    let cancel = AtomicBool::new(false);
    store
        .confirm_clone(store.review_clone(&seed, "api").unwrap(), &cancel, |_| {})
        .unwrap();
    store
        .confirm_worktree_add(
            store.review_worktree_add(&id, "api", "main").unwrap(),
            &cancel,
            |_| {},
        )
        .unwrap();
    git(&workspace, &["init", "-q", "API"]);
    git(&storage, &["init", "-q", "--bare", "API.git"]);
    let bare = storage.join("api.git");
    git(
        &bare,
        &[
            "worktree",
            "add",
            "-b",
            "outside",
            "../../workspace/linked",
            "main",
        ],
    );
    let linked = workspace.join("linked");
    let impostor = workspace.join("LINKED");
    fs::create_dir(&impostor).unwrap();
    fs::hard_link(linked.join(".git"), impostor.join(".git")).unwrap();

    let worktrees = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &cancel)
        .unwrap();
    let repositories = store
        .scan_path_advisories(AdvisoryScope::Storage, &cancel)
        .unwrap();
    let observed = worktrees
        .advisories
        .into_iter()
        .map(|item| (item.path, item.kind))
        .collect::<Vec<_>>();
    let observed_bare = repositories
        .advisories
        .into_iter()
        .map(|item| (item.path, item.kind))
        .collect::<Vec<_>>();
    assert_eq!(
        (observed, observed_bare),
        (
            vec![
                (workspace.join("API"), AdvisoryKind::UnmanagedClone),
                (linked.clone(), AdvisoryKind::UnmanagedLinkedWorktree),
            ],
            vec![(storage.join("API.git"), AdvisoryKind::UnregisteredBare)],
        )
    );

    // A verified registration under "worktrees" cannot stand in for a
    // distinct parent named "WORKTREES" in the checkout's pointer.
    if supports_distinct_case_names(&bare) {
        fs::create_dir(bare.join("WORKTREES")).unwrap();
        let pointer = linked.join(".git");
        let original = fs::read_to_string(&pointer).unwrap();
        let alternate = original
            .replace("/worktrees/", "/WORKTREES/")
            .replace("\\worktrees\\", "\\WORKTREES\\");
        assert_ne!(alternate, original);
        fs::write(&pointer, alternate).unwrap();
        let scan = store
            .scan_path_advisories(AdvisoryScope::Workspace(&id), &cancel)
            .unwrap();
        assert!(
            scan.advisories.iter().all(|item| item.path != linked),
            "{scan:?}"
        );
        fs::write(pointer, original).unwrap();
    }

    // The registration's common-directory pointer must resolve to the
    // verified managed bare, even when both spellings are plausible.
    let commondir = bare.join("worktrees/linked/commondir");
    let original = fs::read(&commondir).unwrap();
    fs::write(&commondir, "../../../API.git\n").unwrap();
    let scan = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &cancel)
        .unwrap();
    assert!(scan.inaccessible, "{scan:?}");
    assert!(
        scan.advisories.iter().all(|item| item.path != linked),
        "{scan:?}"
    );
    fs::write(commondir, original).unwrap();

    fs::rename(workspace.join("api"), root.join("retained-checkout")).unwrap();
    fs::write(workspace.join("api"), "ordinary file at the saved path").unwrap();
    let replaced_checkout = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &cancel)
        .unwrap();
    assert!(replaced_checkout.advisories.iter().any(|item| {
        item.path == workspace.join("API") && item.kind == AdvisoryKind::UnmanagedClone
    }));

    fs::rename(bare, root.join("retained-repository.git")).unwrap();
    fs::write(storage.join("api.git"), "ordinary file at the saved path").unwrap();
    let replaced_bare = store
        .scan_path_advisories(AdvisoryScope::Storage, &cancel)
        .unwrap();
    assert!(!replaced_bare.inaccessible, "{replaced_bare:?}");
    assert_eq!(replaced_bare.advisories.len(), 1);
    assert_eq!(replaced_bare.advisories[0].path, storage.join("API.git"));
    assert_eq!(
        replaced_bare.advisories[0].kind,
        AdvisoryKind::UnregisteredBare
    );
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

    #[cfg(windows)]
    {
        let linked_alias = workspace.join("LINKED");
        if linked_alias.is_dir() {
            fs::write(
                bare.join("worktrees/linked/gitdir"),
                format!("{}\n", linked_alias.join(".git").display()),
            )
            .unwrap();
            fs::rename(workspace.join("api"), workspace.join("case-rename")).unwrap();
            fs::rename(workspace.join("case-rename"), workspace.join("API")).unwrap();
            fs::rename(&bare, storage.join("case-rename")).unwrap();
            fs::rename(storage.join("case-rename"), storage.join("API.git")).unwrap();

            let workspace_aliases = store
                .scan_path_advisories(AdvisoryScope::Workspace(&id), &cancel)
                .unwrap();
            assert_eq!(workspace_aliases.advisories, rows);
            let storage_aliases = store
                .scan_path_advisories(AdvisoryScope::Storage, &cancel)
                .unwrap();
            assert_eq!(storage_aliases.advisories.len(), 2);
            assert!(storage_aliases.advisories.iter().any(|item| {
                item.kind == AdvisoryKind::OriginChanged
                    && item.repository_id.as_deref() == Some("api")
            }));
        }
    }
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

#[test]
fn advisory_checkout_metadata_must_describe_the_scanned_checkout() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let workspace = root.join("workspace");
    let id = register_workspace(&store, &workspace);
    git(&workspace, &["init", "-q", "redirected"]);
    git(&workspace, &["init", "-q", "verified"]);
    git(&workspace, &["init", "-q", "override"]);
    git(
        &workspace.join("redirected"),
        &["config", "core.worktree", "../.."],
    );
    git(
        &workspace.join("verified"),
        &["config", "core.worktree", ".."],
    );
    let override_checkout = workspace.join("override");
    git(
        &override_checkout,
        &["config", "extensions.worktreeConfig", "true"],
    );
    git(
        &override_checkout,
        &[
            "config",
            "--file",
            ".git/config.worktree",
            "core.worktree",
            "../..",
        ],
    );

    let scan = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &AtomicBool::new(false))
        .unwrap();
    assert_eq!(scan.advisories.len(), 1, "{scan:?}");
    assert_eq!(scan.advisories[0].kind, AdvisoryKind::UnmanagedClone);
    assert_eq!(scan.advisories[0].path, workspace.join("verified"));
}

#[test]
fn advisory_scans_a_separate_gitdir_only_inside_the_workspace() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let workspace = root.join("workspace");
    let id = register_workspace(&store, &workspace);
    git(&root, &["init", "-q", "--initial-branch=main", "seed"]);
    git(
        &root.join("seed"),
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "fixture",
        ],
    );
    fs::create_dir(workspace.join("metadata")).unwrap();
    git(
        &root,
        &[
            "clone",
            "-q",
            "--separate-git-dir",
            "workspace/metadata/local.git",
            "seed",
            "workspace/separate",
        ],
    );
    git(
        &root,
        &[
            "clone",
            "-q",
            "--separate-git-dir",
            "outside-metadata",
            "seed",
            "workspace/outside",
        ],
    );
    fs::rename(root.join("outside-metadata/HEAD"), root.join("kept-head")).unwrap();
    git(&workspace, &["init", "-q"]);
    git(
        &workspace,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "../seed",
            "module",
        ],
    );
    let gitfile = workspace.join("separate/.git");
    let before = fs::read(&gitfile).unwrap();

    let scan = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &AtomicBool::new(false))
        .unwrap();
    assert_eq!(scan.advisories.len(), 1, "{scan:?}");
    assert_eq!(scan.advisories[0].kind, AdvisoryKind::UnmanagedClone);
    assert_eq!(scan.advisories[0].path, workspace.join("separate"));
    assert!(!scan.inaccessible, "{scan:?}");
    assert_eq!(fs::read(gitfile).unwrap(), before);
}

#[test]
fn advisory_scans_infer_repository_mode_at_conventional_locations() {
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
    let ordinary = workspace.join("ordinary");
    git(&ordinary, &["config", "--unset", "core.bare"]);
    git(&storage, &["init", "--bare", "-q", "manual.git"]);
    let bare = storage.join("manual.git");
    git(&bare, &["config", "--unset", "core.bare"]);
    let cancel = AtomicBool::new(false);

    let checkouts = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &cancel)
        .unwrap();
    let bares = store
        .scan_path_advisories(AdvisoryScope::Storage, &cancel)
        .unwrap();
    assert_eq!(checkouts.advisories.len(), 1, "{checkouts:?}");
    assert_eq!(checkouts.advisories[0].kind, AdvisoryKind::UnmanagedClone);
    assert_eq!(checkouts.advisories[0].path, ordinary);
    assert_eq!(bares.advisories.len(), 1, "{bares:?}");
    assert_eq!(bares.advisories[0].kind, AdvisoryKind::UnregisteredBare);
    assert_eq!(bares.advisories[0].path, bare);
}

#[cfg(unix)]
#[test]
fn non_utf8_advisory_does_not_discard_valid_ipc_rows() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let workspace = root.join("workspace");
    let id = register_workspace(&store, &workspace);
    git(&workspace, &["init", "-q", "valid"]);
    git(&root, &["init", "-q", "renamed"]);
    let has_non_utf8_child = match fs::rename(
        root.join("renamed"),
        workspace.join(OsStr::from_bytes(b"non-utf8-\xff")),
    ) {
        Ok(()) => true,
        // Some filesystems reject non-UTF-8 names. The source stays outside
        // the workspace so the valid checkout can still exercise IPC.
        Err(error) if error.raw_os_error() == Some(libc::EILSEQ) => false,
        Err(error) => panic!("could not prepare the non-UTF-8 checkout fixture: {error}"),
    };

    let scan = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &AtomicBool::new(false))
        .unwrap();
    let payload = serde_json::to_value(scan).expect("valid sibling must survive IPC");
    assert_eq!(payload["inaccessible"], has_non_utf8_child);
    assert_eq!(payload["advisories"].as_array().unwrap().len(), 1);
    assert_eq!(
        payload["advisories"][0]["path"],
        serde_json::json!(workspace.join("valid"))
    );
}

#[test]
fn advisory_does_not_classify_an_unsupported_repository_format() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let workspace = root.join("workspace");
    let id = register_workspace(&store, &workspace);
    git(&workspace, &["init", "-q", "invalid"]);
    git(&workspace, &["init", "-q", "valid"]);
    fs::write(
        workspace.join("invalid/.git/config"),
        "[core]\nrepositoryFormatVersion = 999\nbare = false\n",
    )
    .unwrap();

    let scan = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &AtomicBool::new(false))
        .unwrap();
    assert!(scan.inaccessible);
    assert_eq!(scan.advisories.len(), 1, "{scan:?}");
    assert_eq!(scan.advisories[0].path, workspace.join("valid"));
}

#[test]
fn separate_git_directory_cannot_cross_a_nested_workspace_boundary() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let workspace = root.join("workspace");
    let id = register_workspace(&store, &workspace);
    let nested = workspace.join("nested");
    register_workspace(&store, &nested);
    git(&nested, &["init", "--bare", "-q", "claimed.git"]);
    git(
        &nested.join("claimed.git"),
        &["config", "--unset", "core.bare"],
    );
    let outside = workspace.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join(".git"), "gitdir: ../nested/claimed.git\n").unwrap();

    let scan = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &AtomicBool::new(false))
        .unwrap();
    assert!(scan.advisories.is_empty(), "{scan:?}");
}

#[test]
fn incomplete_pending_claims_suppress_unmanaged_findings() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let workspace = root.join("workspace");
    let id = register_workspace(&store, &workspace);
    git(&workspace, &["init", "-q", "unknown"]);
    let pending = store.data_dir().join("operations/pending");
    fs::create_dir_all(&pending).unwrap();
    // A journal that cannot be opened might own a candidate destination.
    fs::create_dir(pending.join("add.json")).unwrap();
    for index in 0..260 {
        fs::write(pending.join(format!("unverified-{index}")), []).unwrap();
    }

    let scan = store
        .scan_path_advisories(AdvisoryScope::Workspace(&id), &AtomicBool::new(false))
        .unwrap();
    assert!(scan.capped);
    assert!(scan.advisories.is_empty(), "{scan:?}");
}
