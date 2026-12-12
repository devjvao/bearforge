use bearforge_tauri::{BareStorageStatus, FolderInspection, WorkspaceStore};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn directory(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    fs::create_dir_all(&path).unwrap();
    path.canonicalize().unwrap()
}

fn save(store: &WorkspaceStore, path: &Path) -> BareStorageStatus {
    let reviewed = store.review_bare_storage(path).unwrap();
    store.confirm_bare_storage(reviewed).unwrap()
}

#[test]
fn reviews_without_writes_and_reopens_the_saved_location() {
    let temp = tempfile::tempdir().unwrap();
    let path = directory(temp.path(), "bare");
    let app = temp.path().join("app");
    let store = WorkspaceStore::new(app.clone());
    assert!(matches!(
        store.bare_storage().unwrap(),
        BareStorageStatus::Unconfigured
    ));
    let review = store.review_bare_storage(&path).unwrap();
    assert_eq!(review.folder(), path);
    assert!(!app.exists());
    assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
    store.confirm_bare_storage(review).unwrap();
    fs::create_dir(path.join("first.git")).unwrap();
    let fresh = WorkspaceStore::new(app);
    assert_eq!(
        serde_json::to_value(fresh.bare_storage().unwrap()).unwrap(),
        json!({"kind":"verified","folder":path})
    );
}

#[test]
fn legacy_registry_is_unconfigured_without_being_rewritten() {
    let temp = tempfile::tempdir().unwrap();
    let data = directory(temp.path(), "app");
    let bytes = br#"{"schema_version":1,"workspaces":{},"repositories":{}}"#;
    fs::write(data.join("state.json"), bytes).unwrap();
    let store = WorkspaceStore::new(data.clone());
    assert!(matches!(
        store.bare_storage().unwrap(),
        BareStorageStatus::Unconfigured
    ));
    assert_eq!(fs::read(data.join("state.json")).unwrap(), bytes);
}

#[test]
fn refuses_occupied_or_replaced_folders_after_review_and_preserves_state() {
    let temp = tempfile::tempdir().unwrap();
    let app = temp.path().join("app");
    let store = WorkspaceStore::new(app.clone());
    save(&store, &directory(temp.path(), "original"));
    let before = fs::read(app.join("state.json")).unwrap();
    let target = directory(temp.path(), "candidate");
    let review = store.review_bare_storage(&target).unwrap();
    fs::write(target.join(".keep"), b"contents").unwrap();
    assert!(store.confirm_bare_storage(review).is_err());
    assert!(store.review_bare_storage(&target).is_err());
    assert_eq!(fs::read(target.join(".keep")).unwrap(), b"contents");
    let target = directory(temp.path(), "second");
    let review = store.review_bare_storage(&target).unwrap();
    fs::rename(&target, temp.path().join("retained")).unwrap();
    fs::create_dir(&target).unwrap();
    assert!(store.confirm_bare_storage(review).is_err());
    assert_eq!(fs::read(app.join("state.json")).unwrap(), before);
}

#[test]
fn another_settings_window_cannot_overwrite_a_new_binding() {
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path().join("app"));
    let old = store
        .review_bare_storage(&directory(temp.path(), "old"))
        .unwrap();
    let chosen = directory(temp.path(), "chosen");
    save(&store, &chosen);
    assert!(store.confirm_bare_storage(old).is_err());
    let empty = directory(temp.path(), "alternative");
    assert!(
        matches!(save(&store, &empty), BareStorageStatus::Verified { folder } if folder == empty)
    );
}

#[test]
fn unavailable_setting_retains_its_saved_path_until_the_original_returns() {
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path().join("app"));
    let target = directory(temp.path(), "bare");
    save(&store, &target);
    let state = store.data_dir().join("state.json");
    let saved = fs::read(&state).unwrap();
    let assert_issue = |kind: &str| {
        let status = serde_json::to_value(store.bare_storage().unwrap()).unwrap();
        assert_eq!(status["kind"], "unavailable");
        assert_eq!(status["folder"], json!(target));
        assert_eq!(status["issue"]["asset"], "storage");
        assert_eq!(status["issue"]["kind"], kind);
        assert_eq!(status["issue"]["path"], json!(target));
        assert!(!status["issue"]["message"].as_str().unwrap().is_empty());
    };
    let retained = temp.path().join("retained");
    fs::rename(&target, &retained).unwrap();
    assert_issue("missing");
    fs::create_dir(&target).unwrap();
    assert_issue("replaced");
    fs::remove_dir(&target).unwrap();
    fs::rename(retained, &target).unwrap();
    assert!(
        matches!(store.bare_storage().unwrap(), BareStorageStatus::Verified { folder } if folder == target)
    );
    assert_eq!(fs::read(state).unwrap(), saved);
}

#[test]
fn workspace_and_storage_refuse_overlaps_even_after_review() {
    let temp = tempfile::tempdir().unwrap();
    let app = temp.path().join("app");
    let store = WorkspaceStore::new(app.clone());
    let reserved = directory(temp.path(), "workspace");
    let storage_review = store.review_bare_storage(&reserved).unwrap();
    let FolderInspection::Empty(workspace_review) = store.inspect_folder(&reserved).unwrap() else {
        panic!()
    };
    store.create_workspace(workspace_review).unwrap();
    assert!(store.confirm_bare_storage(storage_review).is_err());
    assert!(store.review_bare_storage(&reserved).is_err());
    assert!(
        store
            .review_bare_storage(&directory(&reserved, "inside"))
            .is_err()
    );
    let bare = directory(temp.path(), "bare");
    let FolderInspection::Empty(workspace_review) = store.inspect_folder(&bare).unwrap() else {
        panic!()
    };
    save(&store, &bare);
    assert!(store.create_workspace(workspace_review).is_err());
    assert!(store.inspect_folder(&directory(&bare, "nested")).is_err());
    assert!(
        store
            .review_bare_storage(&directory(&app, "child"))
            .is_err()
    );
    assert!(store.review_bare_storage(Path::new("relative")).is_err());
    #[cfg(windows)]
    assert!(
        store
            .review_bare_storage(Path::new(r"\\server\share\bare"))
            .is_err()
    );
}

#[test]
fn refuses_stale_switch_after_catalog_or_pending_operations_change() {
    for pending in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let app = temp.path().join("app");
        let store = WorkspaceStore::new(app.clone());
        save(&store, &directory(temp.path(), "bare"));
        let candidate = directory(temp.path(), "other");
        let review = store.review_bare_storage(&candidate).unwrap();
        let state = app.join("state.json");
        if pending {
            let journals = directory(&app, "operations/pending");
            fs::write(journals.join("one.json"), b"incomplete").unwrap();
        } else {
            let mut registry: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
            registry["repositories"] = json!({"api":{"origin":"local"}});
            fs::write(&state, serde_json::to_vec(&registry).unwrap()).unwrap();
        }
        let before = fs::read(&state).unwrap();
        assert!(store.confirm_bare_storage(review).is_err());
        assert!(store.review_bare_storage(&candidate).is_err());
        assert_eq!(fs::read(&state).unwrap(), before);
    }
}

#[cfg(windows)]
#[test]
fn confirmation_requires_write_access_without_creating_a_probe() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ};
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path().join("app"));
    let candidate = directory(temp.path(), "bare");
    let review = store.review_bare_storage(&candidate).unwrap();
    let deny_writes = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&candidate)
        .unwrap();
    assert!(store.confirm_bare_storage(review).is_err());
    drop(deny_writes);
    assert_eq!(fs::read_dir(&candidate).unwrap().count(), 0);
    assert!(matches!(
        store.bare_storage().unwrap(),
        BareStorageStatus::Unconfigured
    ));

    save(&store, &candidate);
    let state = store.data_dir().join("state.json");
    let saved = fs::read(&state).unwrap();
    let deny_writes = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(&candidate)
        .unwrap();
    let status = serde_json::to_value(store.bare_storage().unwrap()).unwrap();
    assert_eq!(status["kind"], "unavailable");
    assert_eq!(status["issue"]["kind"], "inaccessible");
    assert_eq!(status["issue"]["path"], json!(candidate));
    drop(deny_writes);
    assert!(matches!(
        store.bare_storage().unwrap(),
        BareStorageStatus::Verified { .. }
    ));
    assert_eq!(fs::read(state).unwrap(), saved);
    assert_eq!(fs::read_dir(candidate).unwrap().count(), 0);
}

#[test]
fn both_ancestor_claims_are_refused_before_new_configuration_is_published() {
    let temp = tempfile::tempdir().unwrap();
    let app = temp.path().join("unused").join("nested-app");
    let app_parent = directory(temp.path(), "unused");
    let store = WorkspaceStore::new(app.clone());
    assert_eq!(
        store.review_bare_storage(&app_parent).unwrap_err().code(),
        "reserved_folder"
    );
    assert!(!app.exists());

    let workspace_parent = directory(temp.path(), "parent");
    let workspace = directory(&workspace_parent, "ws");
    let FolderInspection::Empty(review) = store.inspect_folder(&workspace).unwrap() else {
        panic!()
    };
    store.create_workspace(review).unwrap();
    assert_eq!(
        store
            .review_bare_storage(&workspace_parent)
            .unwrap_err()
            .code(),
        "storage_overlap"
    );

    let storage_parent = directory(temp.path(), "third");
    let storage = directory(&storage_parent, "stored");
    save(&store, &storage);
    assert_eq!(
        store.inspect_folder(&storage_parent).unwrap_err().code(),
        "storage_overlap"
    );
}

#[test]
fn rejects_a_linked_folder_and_its_descendants() {
    let temp = tempfile::tempdir().unwrap();
    let target = directory(temp.path(), "target");
    let link = temp.path().join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link).unwrap();
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J", "link", "target"])
            .current_dir(temp.path())
            .output()
            .unwrap()
            .status
            .success()
    );
    let store = WorkspaceStore::new(temp.path().join("app"));
    assert!(store.review_bare_storage(&link).is_err());
    directory(&target, "child");
    assert!(store.review_bare_storage(&link.join("child")).is_err());
    assert!(!store.data_dir().exists());
}
