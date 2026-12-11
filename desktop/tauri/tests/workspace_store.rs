use std::{fs, path::Path, sync::Barrier, thread};

use bearforge_tauri::{FolderInspection, FolderReview, WorkspaceStore};

fn review_empty(store: &WorkspaceStore, folder: &Path) -> FolderReview {
    match store.inspect_folder(folder).unwrap() {
        FolderInspection::Empty(review) => review,
        result => panic!("expected empty folder, got {result:?}"),
    }
}

#[test]
fn listing_a_fresh_registry_does_not_create_app_data() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("app-data");
    let store = WorkspaceStore::new(data.clone());

    assert!(store.list_workspaces().unwrap().is_empty());
    assert!(store.list_repositories().unwrap().is_empty());
    assert!(!data.exists());
}

#[test]
fn repository_library_lists_saved_memberships_by_id_including_duplicate_names() {
    use serde_json::{Value, json};

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("app-data");
    let store = WorkspaceStore::new(data.clone());
    let mut workspaces = Vec::new();
    for name in ["first/Atlas", "second/Atlas"] {
        let path = temp.path().join(name);
        fs::create_dir_all(&path).unwrap();
        workspaces.push(store.create_workspace(review_empty(&store, &path)).unwrap());
    }
    let file = data.join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    state["repositories"] = json!({"web":{"origin":"local-web"},"api":{"origin":"local-api"},"tools":{"origin":"local-tools"}});
    for workspace in &workspaces {
        state["workspaces"][&workspace.id]["members"] = json!({"api":{"branch":"main"}});
    }
    state["workspaces"][&workspaces[0].id]["members"]["tools"] = json!({"branch":"main"});
    let bytes = serde_json::to_vec(&state).unwrap();
    fs::write(&file, &bytes).unwrap();
    let tools = serde_json::to_value(&workspaces[0]).unwrap();
    workspaces.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!(
        serde_json::to_value(store.list_repositories().unwrap()).unwrap(),
        json!([
            {"id":"api","workspaceCount":2,"workspaces":workspaces},
            {"id":"tools","workspaceCount":1,"workspaces":[tools]},
            {"id":"web","workspaceCount":0,"workspaces":[]}
        ])
    );
    assert_eq!(fs::read(file).unwrap(), bytes);
}

#[test]
fn listing_uses_saved_membership_and_keeps_missing_folders() {
    use serde_json::{Value, json};

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("app-data");
    let store = WorkspaceStore::new(data.clone());
    let mut registered = Vec::new();
    for path in ["Zulu", "first/Atlas", "second/Atlas"] {
        let folder = temp.path().join(path);
        fs::create_dir_all(&folder).unwrap();
        registered.push(
            store
                .create_workspace(review_empty(&store, &folder))
                .unwrap(),
        );
    }

    let missing = &registered[0];
    let state_path = data.join("state.json");
    let mut state: Value = serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["repositories"] = json!({"api": {"origin": "local-source"}});
    state["workspaces"][&missing.id]["members"] = json!({"api": {"branch": "main"}});
    let bytes = serde_json::to_vec(&state).unwrap();
    fs::write(&state_path, &bytes).unwrap();
    fs::remove_dir(&missing.folder).unwrap();

    let entries = WorkspaceStore::new(data).list_workspaces().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].workspace.name, "Atlas");
    assert_eq!(entries[1].workspace.name, "Atlas");
    assert!(entries[0].workspace.id < entries[1].workspace.id);
    assert_eq!(entries[0].worktree_count, 0);
    assert_eq!(entries[1].worktree_count, 0);
    assert_eq!(
        serde_json::to_value(&entries[2]).unwrap(),
        json!({
            "id": missing.id,
            "name": "Zulu",
            "folder": missing.folder,
            "worktreeCount": 1,
        })
    );
    assert!(store.open_workspace(&missing.id).is_err());
    assert_eq!(fs::read(state_path).unwrap(), bytes);
}

#[test]
fn inspect_distinguishes_empty_known_and_unmanaged_folders() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("app-data");
    let folder = temp.path().join("Release Québec");
    fs::create_dir(&folder).unwrap();
    let store = WorkspaceStore::new(data.clone());

    let review = review_empty(&store, &folder);
    assert_eq!(review.folder(), folder.canonicalize().unwrap());
    assert!(!data.exists());

    let created = store.create_workspace(review).unwrap();
    fs::write(folder.join("retained.txt"), "existing work").unwrap();
    let FolderInspection::Managed(opened) = store.inspect_folder(&folder).unwrap() else {
        panic!("expected a managed workspace after adding a file");
    };
    assert_eq!(opened.id, created.id);
    assert_eq!(opened.name, "Release Québec");
    assert_eq!(
        fs::read_to_string(folder.join("retained.txt")).unwrap(),
        "existing work"
    );
}

#[test]
fn inspection_is_read_only_for_legacy_and_hidden_entries() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("app-data");
    let store = WorkspaceStore::new(data.clone());

    for name in [".git", ".hidden", ".bearforge"] {
        let folder = temp.path().join(format!("fixture-{name}"));
        fs::create_dir(&folder).unwrap();
        let entry = folder.join(name);
        fs::write(&entry, "opaque old data").unwrap();
        assert!(matches!(
            store.inspect_folder(&folder).unwrap(),
            FolderInspection::UnmanagedNonempty
        ));
        assert_eq!(fs::read_to_string(&entry).unwrap(), "opaque old data");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }

    let file = temp.path().join("file.txt");
    fs::write(&file, "file contents").unwrap();
    assert!(store.inspect_folder(&file).is_err());
    assert!(store.inspect_folder(&temp.path().join("missing")).is_err());
    assert!(!data.exists());
}

#[test]
fn replaced_managed_folder_is_not_recognized() {
    let temp = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(temp.path().join("app-data"));
    let folder = temp.path().join("workspace");
    fs::create_dir(&folder).unwrap();
    let created = store
        .create_workspace(review_empty(&store, &folder))
        .unwrap();

    fs::rename(&folder, temp.path().join("original")).unwrap();
    fs::create_dir(&folder).unwrap();
    assert_eq!(
        store.inspect_folder(&folder).unwrap_err().code(),
        "workspace_changed"
    );
    assert_eq!(
        store.open_workspace(&created.id).unwrap_err().code(),
        "workspace_changed"
    );
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

#[test]
fn create_empty_workspace_reopens_from_fresh_store() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("app-data");
    let folder = temp.path().join("workspace");
    fs::create_dir(&folder).unwrap();
    let store = WorkspaceStore::new(data.clone());
    let created = store
        .create_workspace(review_empty(&store, &folder))
        .unwrap();

    let fresh = WorkspaceStore::new(data);
    let (opened, members) = fresh.workspace_with_members(&created.id).unwrap();
    assert_eq!(opened.id, created.id);
    assert_eq!(opened.folder, folder.canonicalize().unwrap());
    assert!(members.is_empty());
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

#[test]
fn create_refuses_content_added_after_review() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("app-data");
    let store = WorkspaceStore::new(data.clone());
    let folder = temp.path().join("workspace");
    fs::create_dir(&folder).unwrap();
    let review = review_empty(&store, &folder);
    fs::write(folder.join("keep.txt"), "important").unwrap();

    assert_eq!(
        store.create_workspace(review).unwrap_err().code(),
        "not_empty"
    );
    assert_eq!(
        fs::read_to_string(folder.join("keep.txt")).unwrap(),
        "important"
    );
    assert!(!data.join("state.json").exists());
}

#[test]
fn concurrent_create_has_one_registration() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("app-data");
    let first = WorkspaceStore::new(data.clone());
    let second = WorkspaceStore::new(data);
    let folder = temp.path().join("workspace");
    fs::create_dir(&folder).unwrap();
    let first_review = review_empty(&first, &folder);
    let second_review = review_empty(&second, &folder);
    let start = Barrier::new(2);

    let (first_result, second_result) = thread::scope(|threads| {
        let first_attempt = threads.spawn(|| {
            start.wait();
            first.create_workspace(first_review)
        });
        let second_attempt = threads.spawn(|| {
            start.wait();
            second.create_workspace(second_review)
        });
        (
            first_attempt.join().unwrap(),
            second_attempt.join().unwrap(),
        )
    });
    assert_ne!(first_result.is_ok(), second_result.is_ok());
    let winner = first_result.or(second_result).unwrap();
    assert_eq!(first.open_workspace(&winner.id).unwrap().id, winner.id);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

#[cfg(windows)]
#[test]
fn registry_write_failure_preserves_previous_state() {
    use std::os::windows::fs::OpenOptionsExt;

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("app-data");
    let store = WorkspaceStore::new(data.clone());
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let created = store
        .create_workspace(review_empty(&store, &first))
        .unwrap();
    let review = review_empty(&store, &second);
    let state_path = data.join("state.json");
    let before = fs::read(&state_path).unwrap();
    let target_forbids_replacement = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&state_path)
        .unwrap();

    assert!(store.create_workspace(review).is_err());
    drop(target_forbids_replacement);
    assert_eq!(fs::read(&state_path).unwrap(), before);
    assert_eq!(store.open_workspace(&created.id).unwrap().id, created.id);
    review_empty(&store, &second);
}
