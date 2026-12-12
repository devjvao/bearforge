use bearforge_tauri::{FolderInspection, WorkspaceStore};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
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
    workspace_id: String,
    checkout: PathBuf,
    bare: PathBuf,
    head: String,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let workspace = root.join("workspace");
        let storage = root.join("storage");
        let seed = root.join("seed");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&storage).unwrap();
        let store = WorkspaceStore::new(root.join("data"));
        let FolderInspection::Empty(review) = store.inspect_folder(&workspace).unwrap() else {
            panic!("fixture workspace should be empty");
        };
        let workspace_id = store.create_workspace(review).unwrap().id;
        store
            .confirm_bare_storage(store.review_bare_storage(&storage).unwrap())
            .unwrap();
        git(&root, &["init", "-q", "--initial-branch=main", "seed"]);
        fs::write(seed.join("tracked"), "seed").unwrap();
        git(&seed, &["add", "tracked"]);
        for message in ["initial", "tip"] {
            git(
                &seed,
                &[
                    "-c",
                    "user.name=Recovery fixture",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    message,
                ],
            );
        }
        let cancel = AtomicBool::new(false);
        store
            .confirm_clone(store.review_clone(&seed, "api").unwrap(), &cancel, |_| {})
            .unwrap();
        store
            .confirm_worktree_add(
                store
                    .review_worktree_add(&workspace_id, "api", "main")
                    .unwrap(),
                &cancel,
                |_| {},
            )
            .unwrap();
        let bare = storage.join("api.git");
        let head = git(&bare, &["rev-parse", "refs/heads/main"]);
        Self {
            _temp: temp,
            root,
            store,
            workspace_id,
            bare,
            checkout: workspace.join("api"),
            head,
        }
    }
}

#[test]
fn recreation_review_is_offline_read_only_and_rejects_changed_facts() {
    let f = Fixture::new();
    git(&f.bare, &["worktree", "remove", "../../workspace/api"]);
    fs::rename(f.root.join("seed"), f.root.join("offline-origin")).unwrap();
    let registry = f.store.data_dir().join("state.json");
    let original_registry = fs::read(&registry).unwrap();
    let reviewed = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    let summary = serde_json::to_value(reviewed.summary()).unwrap();
    assert_eq!(summary["savedPath"], serde_json::json!(f.checkout));
    assert_eq!(summary["expectedBranch"], "main");
    assert_eq!(summary["expectedHead"], f.head);
    assert!(
        summary["blockers"].as_array().unwrap().is_empty(),
        "{summary:?}"
    );
    assert!(summary["registrations"].as_array().unwrap().is_empty());
    assert!(
        summary["cannotRecover"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry.as_str().unwrap().contains("untracked"))
    );
    assert!(!f.checkout.exists());
    assert!(f.store.list_worktree_add_operations().unwrap().is_empty());
    assert_eq!(fs::read(&registry).unwrap(), original_registry);
    assert_eq!(git(&f.bare, &["rev-parse", "refs/heads/main"]), f.head);
    f.store.recheck_checkout_recovery(&reviewed).unwrap();

    let copied_data = f.root.join("copied-data");
    fs::create_dir(&copied_data).unwrap();
    fs::write(copied_data.join("state.json"), &original_registry).unwrap();
    let copied_store = WorkspaceStore::new(copied_data);
    assert_eq!(
        copied_store
            .recheck_checkout_recovery(&reviewed)
            .unwrap_err()
            .code(),
        "checkout_recovery_stale"
    );

    git(&f.root, &["init", "-q", "--initial-branch=main", "nested"]);
    let nested = f.root.join("nested/.git");
    fs::rename(&nested, f.bare.join(".git")).unwrap();
    let guarded = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    assert_eq!(
        guarded.summary().expected_head.as_deref(),
        Some(f.head.as_str())
    );
    assert!(
        guarded
            .summary()
            .blockers
            .iter()
            .any(|message| message.contains("nested Git metadata"))
    );
    fs::rename(f.bare.join(".git"), nested).unwrap();

    fs::create_dir(&f.checkout).unwrap();
    fs::write(f.checkout.join("valuable.txt"), "keep me").unwrap();
    assert_eq!(
        f.store
            .recheck_checkout_recovery(&reviewed)
            .unwrap_err()
            .code(),
        "checkout_recovery_stale"
    );
    assert_eq!(
        fs::read_to_string(f.checkout.join("valuable.txt")).unwrap(),
        "keep me"
    );
    fs::rename(&f.checkout, f.root.join("foreign-checkout")).unwrap();

    git(&f.bare, &["worktree", "add", "../../external", "main"]);
    let live = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    assert!(
        live.summary()
            .blockers
            .iter()
            .any(|message| message.contains("existing registration"))
    );
    assert!(!live.summary().registrations[0].at_saved_path);
    git(&f.bare, &["worktree", "remove", "../../external"]);

    let other_workspace = f.root.join("other");
    fs::create_dir(&other_workspace).unwrap();
    let FolderInspection::Empty(other) = f.store.inspect_folder(&other_workspace).unwrap() else {
        panic!("fixture workspace should be empty");
    };
    let other = f.store.create_workspace(other).unwrap().id;
    let mut reserved: serde_json::Value =
        serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    reserved["workspaces"][other]["members"]["api"] = serde_json::json!({"branch": "main"});
    fs::write(&registry, serde_json::to_vec(&reserved).unwrap()).unwrap();
    let reserved = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    assert!(
        reserved
            .summary()
            .blockers
            .iter()
            .any(|message| message.contains("reserves this branch"))
    );
    assert!(f.store.recheck_checkout_recovery(&reviewed).is_err());
    fs::write(&registry, &original_registry).unwrap();

    let pending = f.store.data_dir().join("operations/pending");
    fs::create_dir_all(&pending).unwrap();
    let journal = pending.join("fixture-pending.json");
    fs::write(&journal, "keep this pending record").unwrap();
    let pending_review = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    assert!(
        pending_review
            .summary()
            .blockers
            .iter()
            .any(|message| message.contains("pending operation"))
    );
    assert_eq!(
        fs::read_to_string(&journal).unwrap(),
        "keep this pending record"
    );
    assert!(f.store.recheck_checkout_recovery(&reviewed).is_err());
    fs::remove_file(journal).unwrap();

    let previous = git(&f.bare, &["rev-parse", "refs/heads/main^"]);
    git(&f.bare, &["update-ref", "refs/heads/main", &previous]);
    assert_eq!(
        f.store
            .recheck_checkout_recovery(&reviewed)
            .unwrap_err()
            .code(),
        "checkout_recovery_stale"
    );
    assert_eq!(fs::read(registry).unwrap(), original_registry);
}

#[test]
fn recreation_review_preserves_locked_and_ambiguous_registrations() {
    let f = Fixture::new();
    git(&f.checkout, &["switch", "-c", "different"]);
    let switched = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    assert_eq!(
        switched.summary().observed_branch.as_deref(),
        Some("different")
    );
    assert_eq!(
        switched.summary().observed_head.as_deref(),
        Some(f.head.as_str())
    );
    assert!(
        switched
            .summary()
            .blockers
            .iter()
            .any(|message| message.contains("different branch"))
    );
    git(&f.checkout, &["switch", "main"]);
    let private_ref = "refs/worktree/private-recovery-proof";
    git(&f.checkout, &["update-ref", private_ref, "HEAD"]);
    fs::write(f.checkout.join("private-work.txt"), "keep me").unwrap();
    git(&f.bare, &["worktree", "lock", "../../workspace/api"]);
    let moved = f.root.join("moved");
    fs::rename(&f.checkout, &moved).unwrap();
    let admin = f.bare.join("worktrees/api");
    let before_head = fs::read(admin.join("HEAD")).unwrap();
    let before_private = git(&moved, &["rev-parse", private_ref]);

    let reviewed = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    let summary = serde_json::to_value(reviewed.summary()).unwrap();
    let registration = &summary["registrations"][0];
    assert_eq!(registration["atSavedPath"], true);
    assert_eq!(registration["locked"], true);
    assert_eq!(registration["stale"], true);
    assert_eq!(registration["branch"], "main");
    assert!(
        reviewed
            .summary()
            .blockers
            .iter()
            .any(|message| message.contains("locked"))
    );

    let duplicate = f.bare.join("worktrees/duplicate");
    fs::create_dir(&duplicate).unwrap();
    for name in ["HEAD", "commondir", "gitdir"] {
        fs::copy(admin.join(name), duplicate.join(name)).unwrap();
    }
    let ambiguous = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    assert!(
        ambiguous
            .summary()
            .blockers
            .iter()
            .any(|message| message.contains("ambiguous"))
    );
    assert_eq!(fs::read(admin.join("HEAD")).unwrap(), before_head);
    assert_eq!(git(&moved, &["rev-parse", private_ref]), before_private);
    assert_eq!(
        fs::read_to_string(moved.join("private-work.txt")).unwrap(),
        "keep me"
    );
    assert!(!f.checkout.exists());
    assert!(f.store.list_worktree_add_operations().unwrap().is_empty());

    let cancel = AtomicBool::new(false);
    assert_eq!(
        f.store
            .confirm_checkout_recovery(ambiguous, &cancel, |_| {})
            .unwrap_err()
            .code(),
        "checkout_recovery_blocked"
    );
    assert!(f.store.list_checkout_recoveries().unwrap().is_empty());
    assert_eq!(git(&moved, &["rev-parse", private_ref]), before_private);
}

#[test]
fn recreation_keeps_its_reservation_and_resumes_without_replacing_user_files() {
    let f = Fixture::new();
    git(&f.bare, &["worktree", "remove", "../../workspace/api"]);
    fs::rename(f.root.join("seed"), f.root.join("offline-origin")).unwrap();
    let registry_file = f.store.data_dir().join("state.json");
    let registry = fs::read(&registry_file).unwrap();
    let tmp_ref = "refs/heads/private-history";
    git(
        &f.bare,
        &["update-ref", "--create-reflog", tmp_ref, &f.head],
    );
    let reflog = f.bare.join("logs/refs/heads/private-history");
    let original_reflog = fs::read(&reflog).unwrap();
    let cancel = AtomicBool::new(false);
    let review = || {
        f.store
            .review_checkout_recovery(&f.workspace_id, "api")
            .unwrap()
    };

    let stale_review = review();
    fs::create_dir(&f.checkout).unwrap();
    fs::write(f.checkout.join("valuable"), "unrelated").unwrap();
    assert_eq!(
        f.store
            .confirm_checkout_recovery(stale_review, &cancel, |_| {})
            .unwrap_err()
            .code(),
        "checkout_recovery_stale"
    );
    assert!(f.store.list_checkout_recoveries().unwrap().is_empty());
    fs::rename(&f.checkout, f.root.join("foreign-before-confirm")).unwrap();

    let pause_at = |phase: &str, label: &str| {
        if phase == label {
            cancel.store(true, Ordering::Release);
        }
    };
    let second_review = std::cell::RefCell::new(Some(review()));
    let err = f
        .store
        .confirm_checkout_recovery(review(), &cancel, |phase| {
            if phase == "Reserving checkout directory" {
                let second = WorkspaceStore::new(f.store.data_dir().to_owned());
                let rejected = second
                    .confirm_checkout_recovery(
                        second_review.borrow_mut().take().unwrap(),
                        &cancel,
                        |_| {},
                    )
                    .unwrap_err();
                assert_eq!(rejected.code(), "registry_busy");
            }
            pause_at(phase, "Reserving checkout directory");
        })
        .unwrap_err();
    assert_eq!(err.code(), "checkout_recovery_cancelled");
    let fresh = || WorkspaceStore::new(f.store.data_dir().to_owned());
    let operation = fresh().list_checkout_recoveries().unwrap().remove(0);
    assert!(operation.can_resume);
    assert!(!f.checkout.exists());

    let journal = f
        .store
        .data_dir()
        .join("operations/pending")
        .join(format!("recreate-{}.json", operation.id));
    let mut old_reservation_checkpoint = None;
    for label in [
        "Publishing the checkout reservation",
        "Checking out the saved branch",
    ] {
        cancel.store(false, Ordering::Release);
        let err = fresh()
            .resume_checkout_recovery(&operation.id, &cancel, |phase| {
                pause_at(phase, label);
            })
            .unwrap_err();
        assert_eq!(err.code(), "checkout_recovery_cancelled", "{label}: {err}");
        if label == "Publishing the checkout reservation" {
            old_reservation_checkpoint = Some(fs::read(&journal).unwrap());
        }
    }
    // A crash immediately after the exclusive rename can leave the old
    // reservation checkpoint. The saved identity still proves its ownership.
    fs::write(&journal, old_reservation_checkpoint.unwrap()).unwrap();
    cancel.store(false, Ordering::Release);
    assert_eq!(
        fresh()
            .resume_checkout_recovery(&operation.id, &cancel, |phase| {
                pause_at(phase, "Checking out the saved branch");
            })
            .unwrap_err()
            .code(),
        "checkout_recovery_cancelled"
    );
    let reservation = f.root.join("old-reservation");
    fs::rename(&f.checkout, &reservation).unwrap();
    fs::create_dir(&f.checkout).unwrap();
    fs::write(f.checkout.join("valuable"), "keep me").unwrap();
    cancel.store(false, Ordering::Release);
    assert!(
        fresh()
            .resume_checkout_recovery(&operation.id, &cancel, |_| {})
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(f.checkout.join("valuable")).unwrap(),
        "keep me"
    );
    fs::rename(&f.checkout, f.root.join("foreign-during-recovery")).unwrap();
    fs::rename(&reservation, &f.checkout).unwrap();

    let previous = git(&f.bare, &["rev-parse", "refs/heads/main^"]);
    git(&f.bare, &["update-ref", "refs/heads/main", &previous]);
    assert!(
        fresh()
            .resume_checkout_recovery(&operation.id, &cancel, |_| {})
            .is_err()
    );
    assert!(fs::read_dir(&f.checkout).unwrap().next().is_none());
    git(&f.bare, &["update-ref", "refs/heads/main", &f.head]);

    // A crash just before or during Git can leave this checkpoint with no
    // transition proof. The app must not assume that the old Git is gone.
    let ready = fs::read(&journal).unwrap();
    let mut started: serde_json::Value = serde_json::from_slice(&ready).unwrap();
    started["phase"]["kind"] = serde_json::json!("checking_out");
    let started = serde_json::to_vec(&started).unwrap();
    fs::write(&journal, &started).unwrap();
    assert_eq!(
        fresh()
            .resume_checkout_recovery(&operation.id, &cancel, |_| {})
            .unwrap_err()
            .code(),
        "checkout_recovery_blocked"
    );
    assert_eq!(fs::read(&journal).unwrap(), started);
    assert!(fs::read_dir(&f.checkout).unwrap().next().is_none());
    fs::write(&journal, ready).unwrap();

    for label in [
        "Verifying the recreated checkout",
        "Finishing checkout recovery",
    ] {
        cancel.store(false, Ordering::Release);
        let err = fresh()
            .resume_checkout_recovery(&operation.id, &cancel, |phase| {
                pause_at(phase, label);
            })
            .unwrap_err();
        assert_eq!(err.code(), "checkout_recovery_cancelled", "{label}: {err}");
        assert_eq!(git(&f.checkout, &["rev-parse", "HEAD"]), f.head);
    }
    fs::write(f.checkout.join("new-work"), "preserve").unwrap();
    cancel.store(false, Ordering::Release);
    fresh()
        .resume_checkout_recovery(&operation.id, &cancel, |_| {})
        .unwrap();
    assert!(fresh().list_checkout_recoveries().unwrap().is_empty());
    assert_eq!(fs::read(&registry_file).unwrap(), registry);
    assert_eq!(fs::read(reflog).unwrap(), original_reflog);
    assert_eq!(git(&f.bare, &["rev-parse", tmp_ref]), f.head);
    assert_eq!(
        fs::read_to_string(f.checkout.join("new-work")).unwrap(),
        "preserve"
    );
}
