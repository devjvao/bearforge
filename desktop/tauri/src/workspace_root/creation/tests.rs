use std::{fs, sync::Barrier};

use super::*;
#[cfg(unix)]
use crate::path_issue::PathIssueKind;
use crate::{FolderInspection, workspace_root::WorkspaceRootStatus};

struct Fixture {
    _temp: tempfile::TempDir,
    store: WorkspaceStore,
    root: PathBuf,
    binding: String,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("Workspaces");
        fs::create_dir(&root).unwrap();
        let store = WorkspaceStore::new(base.join("app-data"));
        let binding = save_root(&store, &root);
        Self {
            _temp: temp,
            store,
            root,
            binding,
        }
    }

    fn create(&self, name: &str) -> Result<WorkspaceSummary, NamedWorkspaceError> {
        self.store.create_named_workspace(name, &self.binding)
    }
}

fn save_root(store: &WorkspaceStore, root: &Path) -> String {
    let review = store.review_workspace_root(root).unwrap();
    let WorkspaceRootStatus::Verified { binding, .. } =
        store.confirm_workspace_root(review).unwrap()
    else {
        panic!("expected a verified root");
    };
    binding
}

#[test]
fn a_named_workspace_preserves_its_name_and_reopens_with_an_empty_folder() {
    let fixture = Fixture::new();
    let workspace = fixture.create("Área 1").unwrap();
    assert_eq!(workspace.name, "Área 1");
    assert_eq!(workspace.folder, fixture.root.join("Área 1"));
    assert_eq!(fs::read_dir(&workspace.folder).unwrap().count(), 0);
    let reopened = WorkspaceStore::new(fixture.store.data_dir().to_path_buf());
    assert_eq!(
        reopened.open_workspace(&workspace.id).unwrap().folder,
        workspace.folder
    );
    assert_eq!(reopened.list_workspaces().unwrap().len(), 1);
    let FolderInspection::Managed(inspected) = reopened.inspect_folder(&workspace.folder).unwrap()
    else {
        panic!("expected picker to recognize the named workspace");
    };
    assert_eq!(inspected.id, workspace.id);
}

#[test]
fn portable_names_are_validated_without_creating_entries() {
    let fixture = Fixture::new();
    for name in [
        "",
        " ",
        ".",
        "..",
        "../Elsewhere",
        "C:\\Temp",
        "Team.",
        "Team ",
        " Team",
        "inner/path",
        "inner\\path",
        "tab\tname",
        "CON.txt",
        "PRN",
        "AUX",
        "nul",
        "CONIN$.txt",
        "CONOUT$",
        "LPT2.txt",
        "com¹",
        "team?",
        &"x".repeat(256),
    ] {
        assert_eq!(
            fixture.create(name).unwrap_err().code(),
            "invalid_workspace_name",
            "{name:?}"
        );
    }
    assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 0);
    assert!(fixture.store.list_workspaces().unwrap().is_empty());
    assert!(fixture.create("Release Notes").is_ok());
}

#[test]
fn absent_and_changed_roots_refuse_without_creating_a_folder() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().canonicalize().unwrap().join("app-data");
    let store = WorkspaceStore::new(data.clone());
    assert_eq!(
        store.create_named_workspace("Team", "").unwrap_err().code(),
        "workspace_root_unconfigured"
    );
    assert!(!data.exists());

    let fixture = Fixture::new();
    let next_root = fixture.root.with_file_name("Next");
    fs::create_dir(&next_root).unwrap();
    let binding = save_root(&fixture.store, &next_root);
    assert_eq!(
        fixture.create("Team").unwrap_err().code(),
        "stale_workspace_root"
    );
    assert!(!fixture.root.join("Team").exists());
    assert!(!next_root.join("Team").exists());
    fs::rename(&next_root, next_root.with_file_name("Moved")).unwrap();
    fs::create_dir(&next_root).unwrap();
    assert!(
        fixture
            .store
            .create_named_workspace("Team", &binding)
            .is_err()
    );
    assert!(!next_root.join("Team").exists());
}

#[test]
fn existing_files_directories_and_missing_workspaces_keep_their_names() {
    let fixture = Fixture::new();
    fs::write(fixture.root.join("file"), b"keep me").unwrap();
    fs::create_dir(fixture.root.join("folder")).unwrap();
    assert_eq!(
        fixture.create("file").unwrap_err().code(),
        "workspace_destination_exists"
    );
    assert_eq!(
        fixture.create("folder").unwrap_err().code(),
        "workspace_destination_exists"
    );
    assert_eq!(fs::read(fixture.root.join("file")).unwrap(), b"keep me");
    assert_eq!(
        fs::read_dir(fixture.root.join("folder")).unwrap().count(),
        0
    );
    let workspace = fixture.create("Missing").unwrap();
    fs::remove_dir(workspace.folder).unwrap();
    assert_eq!(
        fixture.create("Missing").unwrap_err().code(),
        "workspace_destination_claimed"
    );
    assert!(!fixture.root.join("Missing").exists());
    assert_eq!(fixture.store.list_workspaces().unwrap().len(), 1);
}

#[test]
fn destination_case_follows_the_filesystem() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.root.join("Team")).unwrap();
    if fixture.root.join("team").exists() {
        assert_eq!(
            fixture.create("team").unwrap_err().code(),
            "workspace_destination_exists"
        );
    } else if !cfg!(windows) {
        assert_eq!(fixture.create("team").unwrap().name, "team");
    }
    assert_eq!(fs::read_dir(fixture.root.join("Team")).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn a_dangling_link_is_an_occupied_destination() {
    let fixture = Fixture::new();
    let target = fixture.root.join("Absent");
    let link = fixture.root.join("Link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_eq!(
        fixture.create("Link").unwrap_err().code(),
        "workspace_destination_exists"
    );
    assert_eq!(fs::read_link(link).unwrap(), target);
    assert!(!target.exists());
}

#[test]
fn publication_preserves_a_destination_that_appears_after_preflight() {
    let fixture = Fixture::new();
    let error = fixture
        .store
        .create_named_workspace_with(
            "Team",
            &fixture.binding,
            |destination| fs::write(destination, b"concurrent file").unwrap(),
            |sync| sync(),
            publish_workspace,
        )
        .unwrap_err();
    assert_eq!(error.code(), "workspace_destination_exists");
    assert_eq!(
        fs::read(fixture.root.join("Team")).unwrap(),
        b"concurrent file"
    );
    assert!(fixture.store.list_workspaces().unwrap().is_empty());
    assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 1);
}

#[test]
fn publication_keeps_the_identity_of_a_late_empty_destination() {
    let fixture = Fixture::new();
    let mut original = None;
    let error = fixture
        .store
        .create_named_workspace_with(
            "Team",
            &fixture.binding,
            |destination| {
                fs::create_dir(destination).unwrap();
                original = Some(storage::open_directory(destination).unwrap().identity);
            },
            |sync| sync(),
            publish_workspace,
        )
        .unwrap_err();
    let destination = fixture.root.join("Team");
    assert_eq!(error.code(), "workspace_destination_exists");
    assert_eq!(
        Some(storage::open_directory(&destination).unwrap().identity),
        original
    );
    assert_eq!(fs::read_dir(&destination).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 1);
    assert!(fixture.store.list_workspaces().unwrap().is_empty());
}

#[test]
fn failed_workspace_root_sync_keeps_the_folder_without_activating_registry_publication() {
    let fixture = Fixture::new();
    let error = fixture
        .store
        .create_named_workspace_with(
            "Team",
            &fixture.binding,
            |_| {},
            |_| Err(io::Error::other("injected workspace root sync failure")),
            |_, _, _| panic!("publication must wait for the workspace root sync"),
        )
        .unwrap_err();
    assert_eq!(error.code(), "workspace_creation_unconfirmed");
    assert_eq!(error.path().unwrap(), fixture.root.join("Team"));
    assert!(
        error
            .to_string()
            .contains("injected workspace root sync failure")
    );
    assert!(!error.to_string().contains("Add Existing Workspace"));
    assert_eq!(fs::read_dir(error.path().unwrap()).unwrap().count(), 0);
    assert!(fixture.store.list_workspaces().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn a_replaced_or_populated_stage_is_preserved_in_its_private_namespace() {
    for replacement in [false, true] {
        let fixture = Fixture::new();
        let error = fixture
            .store
            .create_named_workspace_with(
                "Team",
                &fixture.binding,
                |_| {
                    let namespace = stage_namespace(&fixture.root);
                    assert!(
                        storage::open_directory(&namespace)
                            .unwrap()
                            .has_owner_only_access()
                            .unwrap()
                    );
                    let stage = namespace.join("workspace");
                    if replacement {
                        fs::rename(&stage, namespace.join("original")).unwrap();
                        fs::create_dir(&stage).unwrap();
                    }
                    fs::write(stage.join("keep"), b"concurrent data").unwrap();
                },
                |sync| sync(),
                publish_workspace,
            )
            .unwrap_err();
        assert_eq!(error.code(), "workspace_creation_failed");
        assert!(!fixture.root.join("Team").exists());
        assert_eq!(
            fs::read(error.path().unwrap().join("workspace/keep")).unwrap(),
            b"concurrent data"
        );
        assert!(fixture.store.list_workspaces().unwrap().is_empty());
    }
}

#[cfg(unix)]
fn stage_namespace(parent: &Path) -> PathBuf {
    fs::read_dir(parent)
        .unwrap()
        .filter_map(Result::ok)
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".bearforge-workspace-")
        })
        .expect("the workspace creation should have reserved its stage")
        .path()
}

#[cfg(unix)]
#[test]
fn a_shared_workspace_root_uses_same_volume_protected_app_data_for_staging() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    fs::set_permissions(&fixture.root, fs::Permissions::from_mode(0o777)).unwrap();
    let mut namespace = None;
    let workspace = fixture
        .store
        .create_named_workspace_with(
            "Team",
            &fixture.binding,
            |destination| {
                assert!(!destination.exists());
                assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 0);
                namespace = Some(stage_namespace(fixture.store.data_dir()));
            },
            |sync| sync(),
            publish_workspace,
        )
        .unwrap();
    assert!(!namespace.unwrap().exists());
    assert_eq!(workspace.folder, fixture.root.join("Team"));
}

#[cfg(unix)]
#[test]
fn a_moved_app_data_directory_after_publication_reports_uncertainty() {
    let fixture = Fixture::new();
    let data_path = fixture.store.data_dir();
    let moved = data_path.with_file_name("Original app data");
    let original_state = fs::read(data_path.join("state.json")).unwrap();
    let error = fixture
        .store
        .create_named_workspace_with(
            "Team",
            &fixture.binding,
            |_| {},
            |sync| sync(),
            |registry, data, folder| {
                publish_workspace(registry, data, folder)?;
                fs::rename(data_path, &moved).unwrap();
                fs::create_dir(data_path).unwrap();
                fs::write(data_path.join("state.json"), &original_state).unwrap();
                Ok(())
            },
        )
        .unwrap_err();
    assert_eq!(error.code(), "workspace_creation_unconfirmed");
    assert_eq!(error.path().unwrap(), fixture.root.join("Team"));
    assert_eq!(fs::read_dir(error.path().unwrap()).unwrap().count(), 0);
    assert_eq!(
        fs::read(data_path.join("state.json")).unwrap(),
        original_state
    );
    assert!(fixture.store.list_workspaces().unwrap().is_empty());
    assert_eq!(
        WorkspaceStore::new(moved).list_workspaces().unwrap().len(),
        1
    );
}

#[cfg(target_os = "macos")]
#[test]
fn an_extended_acl_prevents_a_mode_protected_root_from_supplying_a_stage() {
    let fixture = Fixture::new();
    let chmod = std::process::Command::new("/bin/chmod")
        .args([
            "+a",
            "everyone allow add_file,add_subdirectory,delete_child",
        ])
        .arg(&fixture.root)
        .output()
        .unwrap();
    assert!(
        chmod.status.success(),
        "{}",
        String::from_utf8_lossy(&chmod.stderr)
    );
    let root = storage::open_directory(&fixture.root).unwrap();
    assert!(!root.owner_controls_names().unwrap());
    let workspace = fixture
        .store
        .create_named_workspace_with(
            "Team",
            &fixture.binding,
            |_| {
                assert!(stage_namespace(fixture.store.data_dir()).is_dir());
                assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 0);
            },
            |sync| sync(),
            publish_workspace,
        )
        .unwrap();
    assert_eq!(workspace.folder, fixture.root.join("Team"));
}

#[cfg(unix)]
#[test]
fn a_root_replacement_during_creation_preserves_the_new_root_and_old_stage() {
    let fixture = Fixture::new();
    let moved = fixture.root.with_file_name("Old root");
    let error = fixture
        .store
        .create_named_workspace_with(
            "Team",
            &fixture.binding,
            |destination| {
                fs::rename(&fixture.root, &moved).unwrap();
                fs::create_dir(&fixture.root).unwrap();
                fs::write(destination, b"unrelated").unwrap();
            },
            |sync| sync(),
            publish_workspace,
        )
        .unwrap_err();
    assert_eq!(error.code(), "workspace_root_replaced");
    let stage = error.path().unwrap().file_name().unwrap();
    assert!(moved.join(stage).is_dir());
    assert!(!moved.join("Team").exists());
    assert_eq!(fs::read(fixture.root.join("Team")).unwrap(), b"unrelated");
    assert!(fixture.store.list_workspaces().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn root_drift_after_the_move_keeps_the_root_issue_and_destination_path() {
    let fixture = Fixture::new();
    let moved = fixture.root.with_file_name("Old root");
    let error = fixture
        .store
        .create_named_workspace_with(
            "Team",
            &fixture.binding,
            |_| {},
            |sync| sync(),
            |registry, data, folder| {
                fs::rename(&fixture.root, &moved).unwrap();
                fs::create_dir(&fixture.root).unwrap();
                fs::write(fixture.root.join("Team"), b"unrelated").unwrap();
                publish_workspace(registry, data, folder)
            },
        )
        .unwrap_err();
    assert_eq!(error.code(), "workspace_creation_unconfirmed");
    assert_eq!(error.path().unwrap(), fixture.root.join("Team"));
    let issue = error.issue().unwrap();
    assert_eq!(issue.kind, PathIssueKind::Replaced);
    assert_eq!(issue.path, fixture.root);
    assert!(moved.join("Team").is_dir());
    assert_eq!(fs::read(fixture.root.join("Team")).unwrap(), b"unrelated");
    assert!(fixture.store.list_workspaces().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn a_child_replacement_at_registry_publication_is_preserved() {
    let fixture = Fixture::new();
    let moved = fixture.root.join("Originally created");
    let error = fixture
        .store
        .create_named_workspace_with(
            "Team",
            &fixture.binding,
            |_| {},
            |sync| sync(),
            |registry, data, folder| {
                fs::rename(&folder.path, &moved).unwrap();
                fs::create_dir(&folder.path).unwrap();
                fs::write(folder.path.join("keep"), b"unrelated").unwrap();
                publish_workspace(registry, data, folder)
            },
        )
        .unwrap_err();
    assert_eq!(error.code(), "workspace_creation_unconfirmed");
    assert!(moved.is_dir());
    assert_eq!(
        fs::read(fixture.root.join("Team/keep")).unwrap(),
        b"unrelated"
    );
    assert!(fixture.store.list_workspaces().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn replacement_after_registry_publication_preserves_the_record_and_reports_uncertainty() {
    let fixture = Fixture::new();
    let moved = fixture.root.join("Originally created");
    let error = fixture
        .store
        .create_named_workspace_with(
            "Team",
            &fixture.binding,
            |_| {},
            |sync| sync(),
            |registry, data, folder| {
                publish_workspace(registry, data, folder)?;
                fs::rename(&folder.path, &moved).unwrap();
                fs::create_dir(&folder.path).unwrap();
                fs::write(folder.path.join("keep"), b"unrelated").unwrap();
                Ok(())
            },
        )
        .unwrap_err();
    assert_eq!(error.code(), "workspace_creation_unconfirmed");
    assert_eq!(
        fs::read(fixture.root.join("Team/keep")).unwrap(),
        b"unrelated"
    );
    assert!(moved.is_dir());
    let entries = fixture.store.list_workspaces().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].issue.as_ref().unwrap().kind,
        PathIssueKind::Replaced
    );
}

#[test]
fn creation_distinguishes_failed_and_visible_registry_publication() {
    let fixture = Fixture::new();
    let injected = || WorkspaceError::new("registry_io", "injected publication failure");
    let detached = fixture
        .store
        .create_named_workspace_with(
            "Detached",
            &fixture.binding,
            |_| {},
            |sync| sync(),
            |_, _, _| Err(injected()),
        )
        .unwrap_err();
    assert_eq!(detached.code(), "workspace_folder_created");
    assert_eq!(detached.path().unwrap(), fixture.root.join("Detached"));
    assert!(fixture.store.list_workspaces().unwrap().is_empty());
    let FolderInspection::Empty(review) = fixture
        .store
        .inspect_folder(detached.path().unwrap())
        .unwrap()
    else {
        panic!("expected detached folder to remain available in the picker");
    };
    assert_eq!(
        fixture.store.create_workspace(review).unwrap().name,
        "Detached"
    );

    let visible = fixture
        .store
        .create_named_workspace_with(
            "Visible",
            &fixture.binding,
            |_| {},
            |sync| sync(),
            |registry, data, folder| {
                publish_workspace(registry, data, folder)?;
                Err(injected())
            },
        )
        .unwrap_err();
    assert_eq!(visible.code(), "workspace_creation_unconfirmed");
    assert_eq!(visible.path().unwrap(), fixture.root.join("Visible"));
    let FolderInspection::Managed(registered) = fixture
        .store
        .inspect_folder(visible.path().unwrap())
        .unwrap()
    else {
        panic!("expected already-published workspace to remain registered");
    };
    assert_eq!(registered.name, "Visible");
    assert_eq!(fs::read_dir(registered.folder).unwrap().count(), 0);
    assert_eq!(fixture.store.list_workspaces().unwrap().len(), 2);
}

#[test]
fn concurrent_creates_publish_one_registration() {
    let fixture = Fixture::new();
    let together = Barrier::new(2);
    let (left, right) = std::thread::scope(|threads| {
        let create = || {
            let store = WorkspaceStore::new(fixture.store.data_dir().to_path_buf());
            together.wait();
            store.create_named_workspace("Team", &fixture.binding)
        };
        let left = threads.spawn(create);
        let right = threads.spawn(create);
        (left.join().unwrap(), right.join().unwrap())
    });
    assert_ne!(left.is_ok(), right.is_ok());
    let error = left.err().or_else(|| right.err()).unwrap();
    assert!(matches!(
        error.code(),
        "registry_busy" | "workspace_destination_exists"
    ));
    assert_eq!(fixture.store.list_workspaces().unwrap().len(), 1);
    assert_eq!(fs::read_dir(&fixture.root).unwrap().count(), 1);
}
