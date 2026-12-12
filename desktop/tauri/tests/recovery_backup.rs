use bearforge_tauri::{FolderInspection, WorkspaceStore};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

fn git(path: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(name);
        }
    }
    let output = command
        .arg("-C")
        .arg(path)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    store: WorkspaceStore,
    workspace: String,
    storage: PathBuf,
    checkout: PathBuf,
    head: String,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        let storage = root.join("original-parent/storage");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir_all(&storage).unwrap();
        let store = WorkspaceStore::new(root.join("data"));
        let FolderInspection::Empty(review) = store.inspect_folder(&workspace).unwrap() else {
            panic!("fixture workspace should be empty");
        };
        let id = store.create_workspace(review).unwrap().id;
        store
            .confirm_bare_storage(store.review_bare_storage(&storage).unwrap())
            .unwrap();
        git(&root, &["init", "-q", "--initial-branch=main", "source"]);
        let source = root.join("source");
        fs::write(source.join("tracked.txt"), "versioned contents").unwrap();
        git(&source, &["add", "tracked.txt"]);
        git(
            &source,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-qm",
                "fixture",
            ],
        );
        let cancel = AtomicBool::new(false);
        store
            .confirm_clone(store.review_clone(&source, "api").unwrap(), &cancel, |_| {})
            .unwrap();
        store
            .confirm_worktree_add(
                store.review_worktree_add(&id, "api", "main").unwrap(),
                &cancel,
                |_| {},
            )
            .unwrap();
        let checkout = workspace.join("api");
        let head = git(&checkout, &["rev-parse", "HEAD"]);
        fs::write(checkout.join("keep.txt"), "private work").unwrap();
        fs::rename(source, root.join("offline-source")).unwrap();
        Self {
            _temp: temp,
            root,
            store,
            workspace: id,
            storage,
            checkout,
            head,
        }
    }
}

fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            assert!(entry.file_type().unwrap().is_file());
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn assert_member(review: &Value, fixture: &Fixture) {
    let member = &review["members"][0];
    assert_eq!(member["workspaceId"], fixture.workspace);
    assert_eq!(member["repositoryId"], "api");
    assert_eq!(member["path"], json!(fixture.checkout));
    assert_eq!(member["expectedBranch"], "main");
    assert_eq!(member["expectedHead"], fixture.head);
    assert_eq!(member["observedBranch"], "main");
    assert_eq!(member["observedHead"], fixture.head);
    assert_eq!(member["registrations"].as_array().unwrap().len(), 1);
}

#[test]
fn reviews_original_bare_and_storage_and_distinguishes_verified_backup_content_from_identity() {
    let f = Fixture::new();
    let active_file = f.store.data_dir().join("state.json");
    let state = fs::read(&active_file).unwrap();
    let checkout_link = fs::read(f.checkout.join(".git")).unwrap();
    let original_bare = f.storage.join("api.git");
    let moved_bare = f.root.join("moved-bare");
    fs::rename(&original_bare, &moved_bare).unwrap();
    let repo = serde_json::to_value(
        f.store
            .review_repository_backup("api", &moved_bare)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(repo["scope"], "repository");
    assert_eq!(repo["savedPath"], json!(original_bare));
    assert_eq!(repo["observedPath"], json!(moved_bare));
    assert_eq!(repo["identityMatch"], true);
    assert_member(&repo, &f);
    assert_eq!(repo["members"][0]["blockers"], json!([]));
    assert_eq!(repo["blockers"], json!([]));

    fs::rename(&moved_bare, &original_bare).unwrap();
    let copied = f.root.join("copied-storage");
    copy_tree(&f.storage, &copied);
    let moved = f.root.join("moved-storage");
    fs::rename(&f.storage, &moved).unwrap();
    let storage = serde_json::to_value(f.store.review_storage_backup(&moved).unwrap()).unwrap();
    assert_eq!(storage["scope"], "storage");
    assert_eq!(storage["identityMatch"], true);
    assert_eq!(storage["blockers"], json!([]));
    assert_member(&storage, &f);
    let backup = serde_json::to_value(f.store.review_storage_backup(&copied).unwrap()).unwrap();
    assert_eq!(backup["identityMatch"], false);
    assert!(
        !backup["blockers"].as_array().unwrap().is_empty(),
        "{backup:?}"
    );
    assert_member(&backup, &f);
    fs::write(
        copied.join("api.git/objects/info/alternates"),
        format!("{}\n", moved.join("api.git/objects").display()),
    )
    .unwrap();
    let alternate = serde_json::to_value(f.store.review_storage_backup(&copied).unwrap()).unwrap();
    assert!(
        alternate["repositories"][0]["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.as_str().unwrap().contains("alternate object store")),
        "{alternate:?}"
    );
    assert!(alternate["members"][0]["expectedHead"].is_null());
    fs::rename(f.storage.parent().unwrap(), f.root.join("moved-parent")).unwrap();
    let missing_parent =
        serde_json::to_value(f.store.review_storage_backup(&moved).unwrap()).unwrap();
    assert!(
        missing_parent["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.as_str().unwrap().contains("parent")),
        "{missing_parent:?}"
    );
    assert!(
        !missing_parent["guidance"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.as_str().unwrap().contains("vacant saved path")),
        "{missing_parent:?}"
    );
    assert!(!f.storage.exists());
    assert_eq!(fs::read(active_file).unwrap(), state);
    assert_eq!(fs::read(f.checkout.join(".git")).unwrap(), checkout_link);
    assert_eq!(
        fs::read_to_string(f.checkout.join("keep.txt")).unwrap(),
        "private work"
    );
}

#[test]
fn reviews_registry_backup_without_touching_invalid_registry_or_unresolved_journal() {
    let f = Fixture::new();
    let active = f.store.data_dir().join("state.json");
    let backup = f.root.join("registry-backup.json");
    fs::copy(&active, &backup).unwrap();
    let bad = b"{invalid active registry";
    fs::write(&active, bad).unwrap();
    let pending = f
        .store
        .data_dir()
        .join("operations/pending/review-test.json");
    fs::write(&pending, "keep pending recovery").unwrap();
    let review = serde_json::to_value(f.store.review_registry_backup(&backup).unwrap()).unwrap();
    assert_eq!(review["scope"], "registry");
    assert_eq!(review["savedPath"], json!(active));
    assert_eq!(review["observedPath"], json!(backup));
    assert!(review["identityMatch"].is_null());
    assert_member(&review, &f);
    assert!(
        review["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.as_str().unwrap().contains("pending"))
    );
    assert_eq!(fs::read(&active).unwrap(), bad);
    assert_eq!(
        fs::read_to_string(&pending).unwrap(),
        "keep pending recovery"
    );

    let malformed = f.root.join("malformed.json");
    fs::write(&malformed, b"{private-external-value").unwrap();
    let error = f.store.review_registry_backup(&malformed).unwrap_err();
    assert_eq!(error.code(), "invalid_registry");
    assert!(!error.to_string().contains("private-external-value"));
    fs::write(&malformed, vec![b' '; 2 * 1024 * 1024 + 1]).unwrap();
    assert_eq!(
        f.store
            .review_registry_backup(&malformed)
            .unwrap_err()
            .code(),
        "invalid_registry"
    );
    assert_eq!(fs::read(&active).unwrap(), bad);
    assert_eq!(
        fs::read_to_string(&pending).unwrap(),
        "keep pending recovery"
    );

    let preserved_journal = f.root.join("operation-preserved.json");
    fs::rename(&pending, &preserved_journal).unwrap();
    let compatible =
        serde_json::to_value(f.store.review_registry_backup(&backup).unwrap()).unwrap();
    assert_eq!(compatible["blockers"], json!([]), "{compatible:?}");
    assert_eq!(compatible["members"][0]["blockers"], json!([]));
    assert!(
        compatible["guidance"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item
                .as_str()
                .unwrap()
                .contains("preserve any existing registry"))
    );
    assert_eq!(fs::read(&active).unwrap(), bad);

    let preserved_state = f.root.join("state-preserved.json");
    fs::rename(&active, &preserved_state).unwrap();
    fs::copy(&backup, &active).unwrap();
    assert_eq!(
        f.store.open_workspace(&f.workspace).unwrap().id,
        f.workspace
    );
    assert_eq!(fs::read(preserved_state).unwrap(), bad);
    assert_eq!(
        fs::read_to_string(preserved_journal).unwrap(),
        "keep pending recovery"
    );
}
