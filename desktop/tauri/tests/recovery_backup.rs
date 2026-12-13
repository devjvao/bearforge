use bearforge_tauri::{FolderInspection, WorkspaceStore};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
};

fn git_command(path: &Path) -> Command {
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
    command
        .arg("-C")
        .arg(path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}

fn git(path: &Path, args: &[&str]) -> String {
    let output = git_command(path).args(args).output().unwrap();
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

fn assert_repository_blocked(f: &Fixture, bare: &Path, detail: &str) {
    let review =
        serde_json::to_value(f.store.review_repository_backup("api", bare).unwrap()).unwrap();
    assert_eq!(review["identityMatch"], true);
    assert!(
        review["repositories"][0]["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message.as_str().unwrap().contains(detail)),
        "{review:?}"
    );
    assert!(review["members"][0]["expectedHead"].is_null(), "{review:?}");
    assert_eq!(review["members"][0]["registrations"], json!([]));
}

#[test]
fn canceled_backup_reviews_skip_registry_and_candidate_inspection() {
    let folder = tempfile::tempdir().unwrap();
    let store = WorkspaceStore::new(folder.path().join("missing-data"));
    let candidate = folder.path().join("missing-candidate");
    let cancel = AtomicBool::new(true);

    for result in [
        store.review_repository_backup_with_cancel("api", &candidate, &cancel),
        store.review_storage_backup_with_cancel(&candidate, &cancel),
        store.review_registry_backup_with_cancel(&candidate, &cancel),
    ] {
        assert_eq!(result.unwrap_err().code(), "backup_review_canceled");
    }
}

#[cfg(unix)]
#[test]
fn refuses_backup_evidence_from_linked_object_paths() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    let bare = f.storage.join("api.git");
    git(&bare, &["gc", "--prune=now"]);
    let pack = bare.join("objects/pack");
    let external_pack = f.root.join("packed-objects");
    fs::rename(&pack, &external_pack).unwrap();
    symlink(&external_pack, &pack).unwrap();
    assert_repository_blocked(&f, &bare, "object store");

    fs::remove_file(&pack).unwrap();
    fs::rename(&external_pack, &pack).unwrap();
    let pack_file = fs::read_dir(&pack)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "pack"))
        .unwrap();
    let external_file = f.root.join("external.pack");
    fs::rename(&pack_file, &external_file).unwrap();
    symlink(&external_file, &pack_file).unwrap();
    assert_repository_blocked(&f, &bare, "object store");
}

#[cfg(unix)]
#[test]
fn refuses_backup_evidence_from_linked_ref_paths() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    let bare = f.storage.join("api.git");
    git(&bare, &["pack-refs", "--all"]);
    let packed_refs = bare.join("packed-refs");
    let external_refs = f.root.join("packed-refs");
    fs::rename(&packed_refs, &external_refs).unwrap();
    symlink(&external_refs, &packed_refs).unwrap();
    assert_repository_blocked(&f, &bare, "ref store");

    fs::remove_file(&packed_refs).unwrap();
    fs::rename(&external_refs, &packed_refs).unwrap();
    let review =
        serde_json::to_value(f.store.review_repository_backup("api", &bare).unwrap()).unwrap();
    assert_member(&review, &f);

    let loose_ref = bare.join("refs/heads/main");
    fs::create_dir_all(loose_ref.parent().unwrap()).unwrap();
    let outside_loose = f.root.join("loose-ref");
    fs::write(&outside_loose, format!("{}\n", f.head)).unwrap();
    symlink(&outside_loose, &loose_ref).unwrap();
    assert_repository_blocked(&f, &bare, "ref store");
}

#[test]
fn refuses_backup_evidence_when_repository_config_includes_another_file() {
    let f = Fixture::new();
    let bare = f.storage.join("api.git");
    let external = f.root.join("external-config");
    fs::write(&external, "[core]\n\tbare = true\n").unwrap();
    let original = fs::read(bare.join("config")).unwrap();
    for key in ["include.path", "includeIf.onbranch:main.path"] {
        git(&bare, &["config", key, external.to_str().unwrap()]);
        assert_repository_blocked(&f, &bare, "include");
        fs::write(bare.join("config"), &original).unwrap();
    }

    git(&bare, &["config", "extensions.worktreeConfig", "true"]);
    git(
        &bare,
        &[
            "config",
            "--file",
            "config.worktree",
            "include.path",
            external.to_str().unwrap(),
        ],
    );
    assert_repository_blocked(&f, &bare, "include");
}

#[test]
fn verifies_reftable_backup_refs_when_git_supports_them() {
    let f = Fixture::new();
    let init = git_command(&f.root)
        .args([
            "init",
            "-q",
            "--bare",
            "--ref-format=reftable",
            "reftable.git",
        ])
        .output()
        .unwrap();
    let diagnostic = String::from_utf8_lossy(&init.stderr);
    if !init.status.success() && diagnostic.contains("unknown option") {
        return;
    }
    assert!(init.status.success(), "{diagnostic}");
    let candidate = f.root.join("reftable.git");
    git(
        &candidate,
        &[
            "fetch",
            "--no-tags",
            "../offline-source",
            "refs/heads/main:refs/heads/main",
        ],
    );
    let origin = git(&f.storage.join("api.git"), &["remote", "get-url", "origin"]);
    git(&candidate, &["remote", "add", "origin", &origin]);
    let review =
        serde_json::to_value(f.store.review_repository_backup("api", &candidate).unwrap()).unwrap();
    assert_eq!(review["identityMatch"], false);
    assert_eq!(review["members"][0]["expectedHead"], f.head, "{review:?}");
    assert_eq!(
        review["repositories"][0]["blockers"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[cfg(unix)]
#[test]
fn storage_backup_requires_the_original_directory_to_be_writable() {
    use std::os::unix::fs::PermissionsExt;

    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let f = Fixture::new();
    let moved = f.root.join("read-only-storage");
    fs::rename(&f.storage, &moved).unwrap();
    let permissions = fs::metadata(&moved).unwrap().permissions();
    fs::set_permissions(&moved, fs::Permissions::from_mode(0o555)).unwrap();
    let review = f.store.review_storage_backup(&moved);
    fs::set_permissions(&moved, permissions).unwrap();
    let review = serde_json::to_value(review.unwrap()).unwrap();

    assert_eq!(review["identityMatch"], true);
    assert_member(&review, &f);
    assert!(
        review["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item.as_str().unwrap().contains("writable local directory") }),
        "{review:?}"
    );
}

#[test]
fn registry_backup_flags_an_existing_registration_without_membership() {
    let f = Fixture::new();
    let active = f.store.data_dir().join("state.json");
    let mut backup: Value = serde_json::from_slice(&fs::read(&active).unwrap()).unwrap();
    let members = backup["workspaces"][&f.workspace]["members"]
        .as_object_mut()
        .unwrap();
    assert!(members.remove("api").is_some());
    let path = f.root.join("before-checkout.json");
    fs::write(&path, serde_json::to_vec(&backup).unwrap()).unwrap();
    fs::write(&active, b"{invalid active registry").unwrap();

    let review = serde_json::to_value(f.store.review_registry_backup(&path).unwrap()).unwrap();
    assert!(
        review["repositories"][0]["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                let message = message.as_str().unwrap();
                message.contains("missing workspace membership") && message.contains(&f.workspace)
            }),
        "{review:?}"
    );
    assert_eq!(review["members"], json!([]));
    assert_eq!(fs::read(&active).unwrap(), b"{invalid active registry");

    // This backup predates registration of the repository as well as its membership.
    assert!(
        backup["repositories"]
            .as_object_mut()
            .unwrap()
            .remove("api")
            .is_some()
    );
    fs::write(&path, serde_json::to_vec(&backup).unwrap()).unwrap();
    let older = serde_json::to_value(f.store.review_registry_backup(&path).unwrap()).unwrap();
    assert!(
        older["blockers"].as_array().unwrap().iter().any(|message| {
            let message = message.as_str().unwrap();
            message.contains("missing workspace membership") && message.contains(&f.workspace)
        }),
        "{older:?}"
    );
    assert_eq!(older["repositories"], json!([]));
    assert_eq!(fs::read(&active).unwrap(), b"{invalid active registry");
}

#[test]
fn registry_backup_flags_registration_from_omitted_workspace() {
    let f = Fixture::new();
    let active = f.store.data_dir().join("state.json");
    let mut backup: Value = serde_json::from_slice(&fs::read(&active).unwrap()).unwrap();
    assert!(
        backup["workspaces"]
            .as_object_mut()
            .unwrap()
            .remove(&f.workspace)
            .is_some()
    );
    let path = f.root.join("old-registry.json");
    fs::write(&path, serde_json::to_vec(&backup).unwrap()).unwrap();
    fs::write(&active, b"{unreadable registry").unwrap();

    let review = serde_json::to_value(f.store.review_registry_backup(&path).unwrap()).unwrap();
    assert_eq!(review["members"], json!([]));
    let blockers = review["repositories"][0]["blockers"].as_array().unwrap();
    assert!(
        blockers.iter().any(|message| message
            .as_str()
            .unwrap()
            .contains("no saved workspace membership")),
        "{review:?}"
    );
    assert_eq!(fs::read(&active).unwrap(), b"{unreadable registry");
}

#[test]
fn moved_storage_requires_separate_review_for_nested_directories() {
    let f = Fixture::new();
    let archive = f.storage.join("archive");
    fs::create_dir(&archive).unwrap();
    git(
        &f.root,
        &[
            "clone",
            "--bare",
            "offline-source",
            "original-parent/storage/archive/team.git",
        ],
    );
    git(
        &archive.join("team.git"),
        &[
            "worktree",
            "add",
            "-q",
            "../../../../archive-checkout",
            "main",
        ],
    );
    let moved = f.root.join("moved-storage");
    fs::rename(&f.storage, &moved).unwrap();

    let review = serde_json::to_value(f.store.review_storage_backup(&moved).unwrap()).unwrap();
    let blockers = review["blockers"].as_array().unwrap();
    assert!(
        blockers
            .iter()
            .any(|message| message.as_str().unwrap().contains("archive")),
        "{review:?}"
    );
}

#[test]
fn backup_review_checks_an_active_linked_worktree_config() {
    let f = Fixture::new();
    let bare = f.storage.join("api.git");
    git(&bare, &["config", "extensions.worktreeConfig", "true"]);
    let admin = bare.join("worktrees/api");
    let before = b"[include]\npath = outside-config\n";
    fs::write(admin.join("config.worktree"), before).unwrap();
    let review =
        serde_json::to_value(f.store.review_repository_backup("api", &bare).unwrap()).unwrap();
    assert!(
        review["members"][0]["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message.as_str().unwrap().contains("config includes")),
        "{review:?}"
    );
    assert_eq!(fs::read(admin.join("config.worktree")).unwrap(), before);
}

#[test]
fn backup_review_checks_staged_only_objects() {
    let f = Fixture::new();
    let bare = f.storage.join("api.git");
    fs::write(f.checkout.join("staged.txt"), b"staged-only contents").unwrap();
    git(&f.checkout, &["add", "staged.txt"]);
    let oid = git(&f.checkout, &["rev-parse", ":staged.txt"]);
    let object = bare.join("objects").join(&oid[..2]).join(&oid[2..]);
    fs::rename(object, f.root.join("preserved-object")).unwrap();
    let index = bare.join("worktrees/api/index");
    let previous_index = fs::read(&index).unwrap();

    let review =
        serde_json::to_value(f.store.review_repository_backup("api", &bare).unwrap()).unwrap();
    assert!(
        review["members"][0]["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message
                .as_str()
                .unwrap()
                .contains("objects referenced by the index")),
        "{review:?}"
    );
    assert_eq!(fs::read(index).unwrap(), previous_index);
}

#[cfg(unix)]
#[test]
fn backup_review_does_not_recommend_moving_linked_reflogs() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    let bare = f.storage.join("api.git");
    let logs = bare.join("logs");
    let retained = bare.join("retained-logs");
    if logs.exists() {
        fs::rename(&logs, &retained).unwrap();
    } else {
        fs::create_dir(&retained).unwrap();
    }
    symlink(&retained, &logs).unwrap();
    assert_repository_blocked(&f, &bare, "reflog");
}

#[test]
fn moved_backup_reports_a_different_origin_without_showing_the_url() {
    let f = Fixture::new();
    let moved = f.root.join("moved-bare");
    fs::rename(f.storage.join("api.git"), &moved).unwrap();
    git(
        &moved,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/private-external-origin",
        ],
    );

    let review =
        serde_json::to_value(f.store.review_repository_backup("api", &moved).unwrap()).unwrap();
    assert_eq!(review["identityMatch"], true);
    assert_member(&review, &f);
    assert!(
        review["repositories"][0]["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message.as_str().unwrap().contains("origin does not match")),
        "{review:?}"
    );
    assert!(!review.to_string().contains("private-external-origin"));
}

#[test]
fn catalog_checks_invalid_bare_config_and_mode() {
    let f = Fixture::new();
    let bare = f.storage.join("api.git");
    let path = bare.join("config");
    let before = fs::read(&path).unwrap();
    for config in [
        b"unparseable config [".as_slice(),
        b"[core]\nbare = false\n",
    ] {
        fs::write(&path, config).unwrap();
        let rows = serde_json::to_value(f.store.list_repositories().unwrap()).unwrap();
        assert_eq!(rows[0]["issue"]["kind"], "invalid_git", "{rows:?}");
        assert_eq!(fs::read(&path).unwrap(), config);
    }
    fs::write(&path, before).unwrap();
    let rows = serde_json::to_value(f.store.list_repositories().unwrap()).unwrap();
    assert!(rows[0]["issue"].is_null(), "{rows:?}");
}

#[test]
fn managed_bare_advisory_infers_mode_and_checks_active_worktree_origins() {
    use bearforge_tauri::{AdvisoryKind, AdvisoryScope};

    let f = Fixture::new();
    let bare = f.storage.join("api.git");
    git(&bare, &["config", "--unset", "core.bare"]);
    let scan = || {
        f.store
            .scan_path_advisories(AdvisoryScope::Storage, &AtomicBool::new(false))
            .unwrap()
    };
    let matching = scan();
    assert!(!matching.inaccessible, "{matching:?}");
    assert!(matching.advisories.is_empty(), "{matching:?}");

    git(&bare, &["config", "extensions.worktreeConfig", "true"]);
    fs::write(
        bare.join("config.worktree"),
        b"[remote \"origin\"]\nurl = https://example.invalid/alternate\n",
    )
    .unwrap();
    let changed = scan();
    assert!(!changed.inaccessible, "{changed:?}");
    assert_eq!(changed.advisories.len(), 1, "{changed:?}");
    assert_eq!(changed.advisories[0].kind, AdvisoryKind::OriginChanged);

    fs::write(
        bare.join("config.worktree"),
        b"[include]\npath = unknown-origin.gitconfig\n",
    )
    .unwrap();
    let uncertain = scan();
    assert!(uncertain.inaccessible, "{uncertain:?}");
    assert!(uncertain.advisories.is_empty(), "{uncertain:?}");
}

#[test]
fn moved_backup_flags_an_unaccounted_linked_checkout() {
    let f = Fixture::new();
    let moved = f.root.join("moved-bare");
    fs::rename(f.storage.join("api.git"), &moved).unwrap();
    git(
        &moved,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "private-review",
            "../unmanaged-checkout",
            "main",
        ],
    );
    let pointer = f.root.join("unmanaged-checkout/.git");
    let original = fs::read(&pointer).unwrap();

    let review =
        serde_json::to_value(f.store.review_repository_backup("api", &moved).unwrap()).unwrap();
    assert_member(&review, &f);
    assert!(
        review["repositories"][0]["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                let message = message.as_str().unwrap();
                message.contains("unmanaged-checkout") && message.contains("registration")
            }),
        "{review:?}"
    );
    assert_eq!(fs::read(pointer).unwrap(), original);
}

#[test]
fn moved_storage_accounts_for_an_unregistered_bare_with_a_linked_checkout() {
    let f = Fixture::new();
    git(
        &f.root,
        &[
            "clone",
            "--bare",
            "offline-source",
            "original-parent/storage/other.git",
        ],
    );
    fs::write(f.storage.join("notes.git"), b"unrelated file").unwrap();
    let moved = f.root.join("moved-storage");
    fs::rename(&f.storage, &moved).unwrap();
    let initial = serde_json::to_value(f.store.review_storage_backup(&moved).unwrap()).unwrap();
    assert!(
        initial["guidance"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| { message.as_str().unwrap().contains("vacant saved path") })
    );

    git(
        &moved.join("other.git"),
        &["worktree", "add", "-q", "../../unmanaged-checkout", "main"],
    );
    let pointer = f.root.join("unmanaged-checkout/.git");
    let original = fs::read(&pointer).unwrap();
    let review = serde_json::to_value(f.store.review_storage_backup(&moved).unwrap()).unwrap();
    assert_member(&review, &f);
    assert!(
        review["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                let message = message.as_str().unwrap();
                message.contains("other.git") && message.contains("unmanaged-checkout")
            }),
        "{review:?}"
    );
    assert_eq!(fs::read(pointer).unwrap(), original);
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
    assert!(
        repo["guidance"].as_array().unwrap().iter().any(|item| {
            item.as_str()
                .unwrap()
                .contains(&format!("vacant saved path {}", original_bare.display()))
        }),
        "{repo:?}"
    );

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
    assert!(
        storage["guidance"].as_array().unwrap().iter().any(|item| {
            item.as_str()
                .unwrap()
                .contains(&format!("vacant saved path {}", f.storage.display()))
        }),
        "{storage:?}"
    );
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
    let guidance = compatible["guidance"].as_array().unwrap();
    assert!(guidance.iter().any(|message| {
        let message = message.as_str().unwrap();
        message.contains("Close all Bearforge instances")
            && message.contains("active registry is now readable")
            && message.contains("pending operation record has appeared")
    }));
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

#[test]
fn backup_review_checks_objects_behind_a_readable_branch_tip() {
    let f = Fixture::new();
    fs::write(f.checkout.join("new.txt"), "new loose object").unwrap();
    git(&f.checkout, &["add", "new.txt"]);
    git(
        &f.checkout,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "fixture adds a loose blob",
        ],
    );
    let bare = f.storage.join("api.git");
    let head = git(&bare, &["rev-parse", "refs/heads/main"]);
    let blob = git(&bare, &["rev-parse", "refs/heads/main:new.txt"]);
    let (prefix, suffix) = blob.split_at(2);
    fs::remove_file(bare.join("objects").join(prefix).join(suffix)).unwrap();

    let moved = f.root.join("moved-bare");
    fs::rename(&bare, &moved).unwrap();
    let review =
        serde_json::to_value(f.store.review_repository_backup("api", &moved).unwrap()).unwrap();
    let member = &review["members"][0];
    assert_eq!(member["expectedHead"], head, "{review:?}");
    assert!(
        member["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue.as_str().unwrap().contains("reachable Git objects")),
        "{review:?}"
    );
    assert!(
        !review["guidance"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message.as_str().unwrap().contains("vacant saved path")),
        "{review:?}"
    );
}

#[test]
fn backup_review_checks_the_candidate_admin_index() {
    let f = Fixture::new();
    let index = git(
        &f.checkout,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    );
    let index = Path::new(&index).canonicalize().unwrap();
    fs::write(&index, b"DIRC").unwrap();
    let bare = f.storage.join("api.git");
    let moved = f.root.join("moved-bare");
    let index_relative = index.strip_prefix(&bare).unwrap();
    fs::rename(&bare, &moved).unwrap();

    let review =
        serde_json::to_value(f.store.review_repository_backup("api", &moved).unwrap()).unwrap();
    let member = &review["members"][0];
    assert_eq!(member["expectedHead"], f.head, "{review:?}");
    assert!(
        member["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue.as_str().unwrap().contains("checkout index")),
        "{review:?}"
    );
    assert_eq!(fs::read(moved.join(index_relative)).unwrap(), b"DIRC");
}

#[test]
fn backup_review_projects_relative_registration_backlinks_to_saved_storage() {
    let f = Fixture::new();
    let bare = f.storage.join("api.git");
    let repair = git_command(&bare)
        .args(["worktree", "repair", "--relative-paths"])
        .arg(&f.checkout)
        .output()
        .unwrap();
    let diagnostic = String::from_utf8_lossy(&repair.stderr);
    if !repair.status.success() && diagnostic.contains("unknown option") {
        return;
    }
    assert!(repair.status.success(), "{diagnostic}");
    let gitdir = fs::read_to_string(bare.join("worktrees/api/gitdir")).unwrap();
    assert!(Path::new(gitdir.trim()).is_relative(), "{gitdir:?}");
    let moved = f.root.join("moved-storage");
    fs::rename(&f.storage, &moved).unwrap();

    let review = serde_json::to_value(f.store.review_storage_backup(&moved).unwrap()).unwrap();
    assert_member(&review, &f);
    assert_eq!(review["members"][0]["blockers"], json!([]));
    assert_eq!(review["blockers"], json!([]));
    assert!(
        review["guidance"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message.as_str().unwrap().contains("vacant saved path")),
        "{review:?}"
    );
    assert_eq!(
        fs::read_to_string(moved.join("api.git/worktrees/api/gitdir")).unwrap(),
        gitdir
    );
}
