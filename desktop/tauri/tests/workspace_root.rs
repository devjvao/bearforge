use bearforge_tauri::{FolderInspection, WorkspaceRootStatus, WorkspaceStore};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn directory(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    fs::create_dir_all(&path).unwrap();
    path.canonicalize().unwrap()
}

fn save(store: &WorkspaceStore, root: &Path) -> WorkspaceRootStatus {
    store
        .confirm_workspace_root(store.review_workspace_root(root).unwrap())
        .unwrap()
}

#[test]
fn older_registry_loads_without_rewrite_and_preserves_existing_records() {
    let temp = tempfile::tempdir().unwrap();
    let app = temp.path().join("app");
    let store = WorkspaceStore::new(app.clone());
    let root = directory(temp.path(), "workspaces");
    let bare = directory(temp.path(), "bare");
    assert!(matches!(
        store.workspace_root().unwrap(),
        WorkspaceRootStatus::Unconfigured
    ));
    let unused = store.review_workspace_root(&root).unwrap();
    assert_eq!(unused.folder(), root);
    drop(unused);
    assert!(!app.exists());

    store
        .confirm_bare_storage(store.review_bare_storage(&bare).unwrap())
        .unwrap();
    let child = directory(&root, "existing");
    let FolderInspection::Empty(review) = store.inspect_folder(&child).unwrap() else {
        panic!("expected empty folder");
    };
    let existing = store.create_workspace(review).unwrap();
    let state = app.join("state.json");
    let before = fs::read(&state).unwrap();
    assert!(matches!(
        store.workspace_root().unwrap(),
        WorkspaceRootStatus::Unconfigured
    ));
    assert_eq!(fs::read(&state).unwrap(), before);

    assert!(
        matches!(save(&store, &root), WorkspaceRootStatus::Verified { folder, .. } if folder == root)
    );
    let mut current: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    assert!(
        current
            .as_object_mut()
            .unwrap()
            .remove("workspace_root")
            .is_some()
    );
    assert_eq!(current, serde_json::from_slice::<Value>(&before).unwrap());

    let fresh = WorkspaceStore::new(app);
    assert!(
        matches!(fresh.workspace_root().unwrap(), WorkspaceRootStatus::Verified { folder, .. } if folder == root)
    );
    let next_root = directory(temp.path(), "new-root");
    fs::write(next_root.join("unrelated"), b"keep me").unwrap();
    save(&fresh, &next_root);
    assert_eq!(fresh.open_workspace(&existing.id).unwrap().folder, child);
    assert_eq!(fs::read(next_root.join("unrelated")).unwrap(), b"keep me");
}

#[test]
fn stale_reviews_and_replaced_roots_preserve_the_saved_setting() {
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path().join("app"));
    let first = directory(temp.path(), "first");
    let second = directory(temp.path(), "second");
    let old = store.review_workspace_root(&first).unwrap();
    let current = save(&store, &second);
    let state = store.data_dir().join("state.json");
    let before = fs::read(&state).unwrap();
    assert_eq!(
        store.confirm_workspace_root(old).unwrap_err().code(),
        "stale_workspace_root_review"
    );
    let review = store.review_workspace_root(&first).unwrap();
    let retained = temp.path().join("retained");
    fs::rename(&first, &retained).unwrap();
    fs::create_dir(&first).unwrap();
    assert_eq!(
        store.confirm_workspace_root(review).unwrap_err().code(),
        "workspace_root_replaced"
    );

    let original = temp.path().join("second-original");
    fs::rename(&second, &original).unwrap();
    for expected in ["missing", "replaced"] {
        let status = serde_json::to_value(store.workspace_root().unwrap()).unwrap();
        assert_eq!(status["kind"], "unavailable");
        assert_eq!(status["folder"], serde_json::json!(second));
        assert_eq!(status["issue"]["asset"], "workspace_root");
        assert_eq!(status["issue"]["kind"], expected);
        if expected == "missing" {
            fs::create_dir(&second).unwrap();
        }
    }
    fs::remove_dir(&second).unwrap();
    fs::rename(original, &second).unwrap();
    assert_eq!(
        serde_json::to_value(store.workspace_root().unwrap()).unwrap(),
        serde_json::to_value(current).unwrap()
    );
    assert_eq!(fs::read(state).unwrap(), before);
}

#[test]
fn root_and_bare_setting_refuse_overlaps_in_both_directions() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let storage_parent = directory(&parent, "storage-parent");
    let bare = directory(&storage_parent, "bare");
    let app = parent.join("app");
    let store = WorkspaceStore::new(app.clone());
    assert!(store.review_workspace_root(&parent).is_err());
    assert!(!app.exists());
    store
        .confirm_bare_storage(store.review_bare_storage(&bare).unwrap())
        .unwrap();
    assert!(store.review_workspace_root(&storage_parent).is_err());
    let inside_bare = directory(&bare, "inside");
    assert!(store.review_workspace_root(&inside_bare).is_err());
    let inside_app = directory(&app, "inside");
    assert!(store.review_workspace_root(&inside_app).is_err());

    let root = directory(&parent, "root");
    let child = directory(&root, "child");
    let stale_bare = store.review_bare_storage(&child).unwrap();
    save(&store, &root);
    assert!(store.confirm_bare_storage(stale_bare).is_err());
    assert!(store.review_bare_storage(&child).is_err());
}

#[test]
fn registering_the_root_through_the_existing_flow_blocks_future_named_creation() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(base.join("app"));
    let root = directory(&base, "root");
    let WorkspaceRootStatus::Verified { binding, .. } = save(&store, &root) else {
        panic!("expected a verified root");
    };
    let FolderInspection::Empty(review) = store.inspect_folder(&root).unwrap() else {
        panic!("expected empty folder");
    };
    let existing = store.create_workspace(review).unwrap();
    assert_eq!(store.open_workspace(&existing.id).unwrap().folder, root);
    assert!(matches!(
        store.workspace_root().unwrap(),
        WorkspaceRootStatus::Unavailable { issue: None, .. }
    ));
    assert!(store.review_workspace_root(&root).is_err());
    assert_eq!(
        store
            .create_named_workspace("Child", &binding)
            .unwrap_err()
            .code(),
        "workspace_root_conflict"
    );
    assert!(!root.join("Child").exists());
    let saved = store.list_workspaces().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].workspace.id, existing.id);
}

#[test]
fn a_missing_workspace_keeps_its_filesystem_equivalent_name() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    for (index, (saved_name, alias)) in [
        ("TÉAM", "téam"),
        ("Café", "Cafe\u{301}"),
        ("STRAẞE", "strasse"),
    ]
    .into_iter()
    .enumerate()
    {
        let store = WorkspaceStore::new(base.join(format!("app-{index}")));
        let root = directory(&base, &format!("root-{index}"));
        let WorkspaceRootStatus::Verified { binding, .. } = save(&store, &root) else {
            panic!("expected a verified root");
        };
        let saved = directory(&root, saved_name);
        if !root.join(alias).is_dir() {
            continue;
        }
        let requested = if saved.file_name().and_then(|name| name.to_str()) == Some(alias) {
            saved_name
        } else {
            alias
        };
        let FolderInspection::Empty(review) = store.inspect_folder(&saved).unwrap() else {
            panic!("expected empty folder");
        };
        store.create_workspace(review).unwrap();
        fs::remove_dir(saved).unwrap();
        assert_eq!(
            store
                .create_named_workspace(requested, &binding)
                .unwrap_err()
                .code(),
            "workspace_destination_claimed"
        );
        assert_eq!(fs::read_dir(root).unwrap().count(), 0);
        assert_eq!(store.list_workspaces().unwrap().len(), 1);
    }
}

#[test]
fn a_replaced_workspace_keeps_its_claim_through_a_case_alias() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(base.join("app"));
    let original = directory(&base, "TÉAM");
    let alias = base.join("téam");
    if !alias.is_dir() {
        return;
    }
    let FolderInspection::Empty(review) = store.inspect_folder(&original).unwrap() else {
        panic!("expected empty folder");
    };
    store.create_workspace(review).unwrap();
    fs::rename(original, base.join("retained")).unwrap();
    let candidate = directory(&alias, "Child");
    assert_eq!(
        store.review_workspace_root(&candidate).unwrap_err().code(),
        "workspace_root_conflict"
    );
}

#[cfg(unix)]
#[test]
fn a_traversable_but_unlistable_root_still_claims_its_case_alias() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(base.join("app"));
    let root = directory(&base, "Workspaces");
    let alias = base.join("workspaces");
    if !alias.is_dir() {
        return;
    }
    save(&store, &root);
    directory(&root, "Bare");
    let original = fs::metadata(&root).unwrap().permissions();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o111)).unwrap();
    let result = store.review_bare_storage(&alias.join("Bare"));
    fs::set_permissions(&root, original).unwrap();
    assert_eq!(result.unwrap_err().code(), "storage_overlap");
}

#[cfg(unix)]
#[test]
fn an_unrepresentable_native_root_is_rejected_before_review() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(base.join("app"));
    // Review rejects the path before touching the filesystem, which may also reject these bytes.
    let path = base.join(OsStr::from_bytes(b"workspace-\xff"));
    let error = store.review_workspace_root(&path).unwrap_err();
    assert_eq!(error.code(), "workspace_root_unrepresentable");
    assert!(error.issue().is_none());
    assert!(!store.data_dir().exists());
}

#[cfg(unix)]
#[test]
fn a_link_and_its_descendants_cannot_be_saved_as_the_root() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(parent.join("app"));
    let root = directory(&parent, "root");
    directory(&root, "child");
    let alias = parent.join("alias");
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    assert!(store.review_workspace_root(&alias).is_err());
    assert!(store.review_workspace_root(&alias.join("child")).is_err());
    assert!(!store.data_dir().exists());
}
