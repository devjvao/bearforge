use bearforge_tauri::{FolderInspection, WorkspaceStore};
use std::sync::atomic::Ordering;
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
    workspace_id: String,
    checkout: PathBuf,
    bare: PathBuf,
    head: String,
}

#[cfg(windows)]
#[test]
fn recreation_pause_during_locked_review_creates_no_operation() {
    let f = Fixture::new();
    git(&f.bare, &["worktree", "remove", "../../workspace/api"]);
    let review = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    let cancel = AtomicBool::new(false);
    let error = f
        .store
        .confirm_checkout_recovery(review, &cancel, |phase| {
            if phase == "Rechecking the reviewed checkout" {
                cancel.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
    assert_eq!(error.code(), "checkout_recovery_cancelled");
    assert!(f.store.list_checkout_recoveries().unwrap().is_empty());
    assert!(!f.checkout.exists());
}

#[cfg(windows)]
#[test]
fn recreation_pause_after_the_checkout_checkpoint_keeps_the_empty_reservation() {
    let f = Fixture::new();
    git(&f.bare, &["worktree", "remove", "../../workspace/api"]);
    let reviewed_registrations = git(&f.bare, &["worktree", "list", "--porcelain"]);
    let review = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    let cancel = AtomicBool::new(false);
    let error = f
        .store
        .confirm_checkout_recovery(review, &cancel, |phase| {
            if phase == "Preparing the reviewed checkout" {
                let operation = f.store.list_checkout_recoveries().unwrap().remove(0);
                assert!(operation.detail.contains("verify the interrupted checkout"));
                cancel.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
    assert_eq!(error.code(), "checkout_recovery_cancelled");
    assert!(f.checkout.read_dir().unwrap().next().is_none());
    assert_eq!(
        git(&f.bare, &["worktree", "list", "--porcelain"]),
        reviewed_registrations
    );
    let operation = f.store.list_checkout_recoveries().unwrap().remove(0);
    assert!(operation.detail.contains("Resume to recreate the checkout"));
    f.store
        .resume_checkout_recovery(&operation.id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(git(&f.checkout, &["rev-parse", "HEAD"]), f.head);
    assert!(f.store.list_checkout_recoveries().unwrap().is_empty());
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
fn recreation_review_respects_loose_ref_case_aliases_on_the_repository_filesystem() {
    let f = Fixture::new();
    git(&f.bare, &["worktree", "remove", "../../workspace/api"]);
    let refs = f.bare.join("refs/heads");
    fs::write(refs.join("main"), format!("{}\n", f.head)).unwrap();
    let aliases = refs.join("MAIN").is_file();
    if !aliases {
        git(&f.bare, &["branch", "MAIN", "main"]);
    }
    git(
        &f.bare,
        &["worktree", "add", "--detach", "../../external", "main"],
    );
    fs::write(
        f.bare.join("worktrees/external/HEAD"),
        "ref: refs/heads/MAIN\n",
    )
    .unwrap();

    let review = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    let summary = review.summary();
    assert_eq!(summary.expected_head.as_deref(), Some(f.head.as_str()));
    assert!(
        summary
            .registrations
            .iter()
            .any(|row| row.registration.branch.as_deref() == Some("MAIN"))
    );
    assert_eq!(
        summary
            .blockers
            .iter()
            .any(|reason| reason.contains("existing registration")),
        aliases,
        "{:?}",
        summary.blockers
    );

    fs::write(
        f.bare.join("worktrees/external/HEAD"),
        format!("{}\n", f.head),
    )
    .unwrap();
    let rebase = f.bare.join("worktrees/external/rebase-merge");
    fs::create_dir(&rebase).unwrap();
    fs::write(rebase.join("head-name"), b"refs/heads/MAIN\n").unwrap();
    let review = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    assert!(
        review
            .summary()
            .registrations
            .iter()
            .any(|row| row.detached)
    );
    assert_eq!(
        review
            .summary()
            .blockers
            .iter()
            .any(|reason| reason.contains("in-progress Git operation")),
        aliases
    );

    let other = f.root.join("other-workspace");
    fs::create_dir(&other).unwrap();
    let FolderInspection::Empty(folder) = f.store.inspect_folder(&other).unwrap() else {
        panic!("expected an empty workspace candidate");
    };
    let other = f.store.create_workspace(folder).unwrap();
    let registry = f.store.data_dir().join("state.json");
    let mut contents: serde_json::Value =
        serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    contents["workspaces"][&other.id]["members"]["api"] = serde_json::json!({"branch":"MAIN"});
    fs::write(registry, serde_json::to_vec(&contents).unwrap()).unwrap();
    let review = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    assert_eq!(
        review
            .summary()
            .blockers
            .iter()
            .any(|reason| reason.contains("also reserves this branch")),
        aliases
    );
}

#[test]
fn recovery_does_not_recreate_ambiguous_packed_heads_even_when_tips_match() {
    let f = Fixture::new();
    git(&f.bare, &["worktree", "remove", "../../workspace/api"]);
    git(&f.bare, &["pack-refs", "--all"]);
    let refs = f.bare.join("refs/heads");
    fs::create_dir_all(&refs).unwrap();
    fs::write(refs.join("probe"), format!("{}\n", f.head)).unwrap();
    let aliases = refs.join("PROBE").exists();
    let packed = f.bare.join("packed-refs");
    let names = fs::read_to_string(&packed).unwrap().replace(
        &format!("{} refs/heads/main\n", f.head),
        &format!("{} refs/heads/MAIN\n{} refs/heads/main\n", f.head, f.head),
    );
    fs::write(&packed, &names).unwrap();
    let review = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    assert_eq!(review.summary().expected_head.is_none(), aliases);
    assert_eq!(fs::read_to_string(&packed).unwrap(), names);
    assert!(!f.checkout.exists());
}

#[test]
fn recreation_rejects_a_mismatched_direct_and_enumerated_branch_tip() {
    let f = Fixture::new();
    git(&f.bare, &["worktree", "remove", "../../workspace/api"]);
    git(&f.bare, &["pack-refs", "--all"]);
    let previous = git(&f.bare, &["rev-parse", "main^"]);
    let refs = f.bare.join("refs/heads");
    fs::create_dir_all(&refs).unwrap();
    fs::write(refs.join("MAIN"), format!("{previous}\n")).unwrap();

    let direct = git(&f.bare, &["rev-parse", "--verify", "refs/heads/main"]);
    let review = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    if direct == f.head {
        assert_eq!(review.summary().expected_head.as_ref(), Some(&f.head));
    } else {
        assert!(review.summary().expected_head.is_none());
        assert!(
            review
                .summary()
                .blockers
                .iter()
                .any(|reason| reason.contains("different commit"))
        );
    }
    assert!(!f.checkout.exists());
    assert!(f.store.list_checkout_recoveries().unwrap().is_empty());
}

#[cfg(windows)]
#[test]
fn recreation_retires_only_the_record_when_its_early_destination_or_stage_is_occupied() {
    for (phase, existing_stage) in [
        ("Reserving checkout directory", false),
        ("Creating the checkout reservation", true),
    ] {
        let f = Fixture::new();
        git(&f.bare, &["worktree", "remove", "../../workspace/api"]);
        let review = f
            .store
            .review_checkout_recovery(&f.workspace_id, "api")
            .unwrap();
        let cancel = AtomicBool::new(false);
        let error = f
            .store
            .confirm_checkout_recovery(review, &cancel, |progress| {
                if phase == progress {
                    cancel.store(true, Ordering::Release);
                }
            })
            .unwrap_err();
        assert_eq!(error.code(), "checkout_recovery_cancelled", "{error}");
        let operation = f.store.list_checkout_recoveries().unwrap().remove(0);
        let occupied = if existing_stage {
            f.checkout
                .parent()
                .unwrap()
                .join(format!(".bearforge-recreate-{}-stage", operation.id))
        } else {
            f.checkout.clone()
        };
        fs::create_dir(&occupied).unwrap();
        fs::write(occupied.join("keep"), b"preserve").unwrap();
        let error = f
            .store
            .resume_checkout_recovery(&operation.id, &AtomicBool::new(false), |_| {})
            .unwrap_err();
        assert!(
            error.to_string().contains("Recovery was released"),
            "{error}"
        );
        assert!(f.store.list_checkout_recoveries().unwrap().is_empty());
        assert_eq!(fs::read(occupied.join("keep")).unwrap(), b"preserve");
    }
}

#[cfg(windows)]
#[test]
fn recreation_pins_configuration_and_registrations_and_checks_out_the_full_tree() {
    let f = Fixture::new();
    git(&f.bare, &["worktree", "remove", "../../workspace/api"]);
    git(&f.bare, &["config", "core.sparseCheckout", "true"]);
    fs::create_dir_all(f.bare.join("info")).unwrap();
    fs::write(
        f.bare.join("info/sparse-checkout"),
        b"/not-the-tracked-file\n",
    )
    .unwrap();
    let config_path = f.bare.join("config");
    let original = fs::read(&config_path).unwrap();
    let review = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    let reached = std::cell::Cell::new(false);
    f.store
        .confirm_checkout_recovery(review, &AtomicBool::new(false), |progress| {
            if progress == "Protecting checkout configuration" {
                reached.set(true);
                assert!(
                    fs::OpenOptions::new()
                        .append(true)
                        .open(&config_path)
                        .is_err()
                );
                assert!(
                    fs::rename(f.bare.join("worktrees"), f.bare.join("replaced-worktrees"))
                        .is_err()
                );
            }
        })
        .unwrap();
    assert!(reached.get());
    assert_eq!(fs::read(&config_path).unwrap(), original);
    assert_eq!(fs::read(f.checkout.join("tracked")).unwrap(), b"seed");
    assert_eq!(
        git(&f.checkout, &["symbolic-ref", "HEAD"]),
        "refs/heads/main"
    );
}

#[cfg(windows)]
#[test]
fn recreation_keeps_a_file_created_during_checkout_and_does_not_attach_a_moved_branch() {
    for add_collision in [true, false] {
        let f = Fixture::new();
        git(&f.bare, &["worktree", "remove", "../../workspace/api"]);
        let previous = git(&f.bare, &["rev-parse", "main^"]);
        let review = f
            .store
            .review_checkout_recovery(&f.workspace_id, "api")
            .unwrap();
        let reached = std::cell::Cell::new(false);
        let error = f
            .store
            .confirm_checkout_recovery(review, &AtomicBool::new(false), |progress| {
                if progress == "Materializing the reviewed commit" {
                    reached.set(true);
                    if add_collision {
                        fs::write(f.checkout.join("tracked"), b"user work").unwrap();
                    } else {
                        git(&f.bare, &["update-ref", "refs/heads/main", &previous]);
                    }
                }
            })
            .unwrap_err();
        assert!(reached.get(), "{error}");
        assert_eq!(
            git(&f.checkout, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "HEAD"
        );
        assert_eq!(git(&f.checkout, &["rev-parse", "HEAD"]), f.head);
        assert_eq!(
            fs::read(f.checkout.join("tracked")).unwrap(),
            if add_collision {
                b"user work".as_slice()
            } else {
                b"seed"
            }
        );
        assert_eq!(
            git(&f.bare, &["rev-parse", "main"]),
            if add_collision { f.head } else { previous }
        );
        assert_eq!(f.store.list_checkout_recoveries().unwrap().len(), 1);
    }
}

#[test]
fn recreation_review_blocks_admin_metadata_without_a_gitdir_backlink() {
    let f = Fixture::new();
    git(
        &f.checkout,
        &[
            "update-ref",
            "--create-reflog",
            "refs/worktree/recovery-private",
            "HEAD",
        ],
    );
    let hold = f.root.join("original-checkout");
    fs::rename(&f.checkout, &hold).unwrap();
    let admin = f.bare.join("worktrees/api");
    let private_ref = admin.join("refs/worktree/recovery-private");
    let private_log = admin.join("logs/refs/worktree/recovery-private");
    let saved_ref = fs::read(&private_ref).unwrap();
    let saved_log = fs::read(&private_log).unwrap();
    fs::remove_file(admin.join("gitdir")).unwrap();

    let error = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap_err();
    assert!(error.to_string().contains("incomplete"), "{error}");
    assert_eq!(fs::read(private_ref).unwrap(), saved_ref);
    assert_eq!(fs::read(private_log).unwrap(), saved_log);
    assert_eq!(fs::read_to_string(hold.join("tracked")).unwrap(), "seed");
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
    #[cfg(windows)]
    assert!(reviewed.can_confirm());
    #[cfg(not(windows))]
    {
        assert!(!reviewed.can_confirm());
        assert!(
            summary["confirmationUnavailable"]
                .as_str()
                .unwrap()
                .contains("original checkout")
        );
        let before = git(&f.bare, &["worktree", "list", "--porcelain"]);
        let confirmation = f
            .store
            .review_checkout_recovery(&f.workspace_id, "api")
            .unwrap();
        let error = f
            .store
            .confirm_checkout_recovery(confirmation, &AtomicBool::new(false), |_| {
                panic!("blocked confirmation reached a repair phase")
            })
            .unwrap_err();
        assert_eq!(error.code(), "checkout_recovery_blocked");
        assert!(error.to_string().contains("original checkout"));
        assert!(f.store.list_checkout_recoveries().unwrap().is_empty());
        assert!(
            fs::read_dir(f.checkout.parent().unwrap())
                .unwrap()
                .next()
                .is_none()
        );
        assert_eq!(git(&f.bare, &["worktree", "list", "--porcelain"]), before);
    }
    assert!(
        summary["cannotRecover"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry.as_str().unwrap().contains("untracked"))
    );
    assert!(!f.checkout.exists());
    assert!(f.store.list_checkout_recoveries().unwrap().is_empty());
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
fn release_missing_checkout_retains_metadata_and_allows_an_explicit_new_add() {
    let f = Fixture::new();
    let cancel = AtomicBool::new(false);
    let moved = f.root.join("moved");
    fs::rename(&f.checkout, &moved).unwrap();
    let admin = f.bare.join("worktrees/api");
    let index = fs::read(admin.join("index")).unwrap();
    let preview = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    assert!(!preview.can_confirm());
    assert!(preview.summary().can_review_release, "{preview:?}");
    let review = f
        .store
        .review_checkout_release(&f.workspace_id, "api", &cancel)
        .unwrap();
    let retained = review.retained_path.clone();
    assert!(!retained.exists());
    assert!(admin.is_dir() && !f.checkout.exists());
    let pause = AtomicBool::new(false);
    assert!(
        f.store
            .confirm_checkout_release(review, &pause, |phase| {
                if phase == "Saving workspace membership" {
                    pause.store(true, Ordering::Release);
                }
            })
            .is_err()
    );
    assert!(pause.load(Ordering::Acquire));
    let pending = f.store.list_checkout_releases().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(fs::read(retained.join("index")).unwrap(), index);
    assert!(!admin.exists());
    let restarted = WorkspaceStore::new(f.store.data_dir().to_owned());
    restarted
        .resume_checkout_release(&pending[0].id, &cancel, |_| {})
        .unwrap();
    assert!(restarted.list_checkout_releases().unwrap().is_empty());
    assert!(
        restarted
            .workspace_status(&f.workspace_id)
            .unwrap()
            .rows
            .is_empty()
    );
    assert_eq!(fs::read(moved.join("tracked")).unwrap(), b"seed");
    assert_eq!(git(&f.bare, &["rev-parse", "refs/heads/main"]), f.head);
    let add = restarted
        .review_worktree_add(&f.workspace_id, "api", "main")
        .unwrap();
    restarted
        .confirm_worktree_add(add, &cancel, |_| {})
        .unwrap();
    assert_eq!(git(&f.checkout, &["rev-parse", "HEAD"]), f.head);
}

#[test]
fn release_before_rename_preserves_a_restored_checkout_and_retires_the_unstarted_record() {
    let f = Fixture::new();
    let cancel = AtomicBool::new(false);
    let moved = f.root.join("moved");
    fs::rename(&f.checkout, &moved).unwrap();
    let review = f
        .store
        .review_checkout_release(&f.workspace_id, "api", &cancel)
        .unwrap();
    let retained = review.retained_path.clone();
    let registry = fs::read(f.store.data_dir().join("state.json")).unwrap();
    f.store
        .confirm_checkout_release(review, &cancel, |phase| {
            if phase == "Retaining the private Git registration" {
                fs::rename(&moved, &f.checkout).unwrap();
            }
        })
        .unwrap_err();
    assert_eq!(
        fs::read(f.store.data_dir().join("state.json")).unwrap(),
        registry
    );
    assert_eq!(git(&f.checkout, &["rev-parse", "HEAD"]), f.head);
    assert!(f.bare.join("worktrees/api").is_dir() && !retained.exists());
    assert!(f.store.list_checkout_releases().unwrap().is_empty());
}

#[test]
fn release_rechecks_the_branch_before_publication_and_resumes_after_publication() {
    let f = Fixture::new();
    let cancel = AtomicBool::new(false);
    fs::rename(&f.checkout, f.root.join("moved")).unwrap();
    let review = f
        .store
        .review_checkout_release(&f.workspace_id, "api", &cancel)
        .unwrap();
    let retained = review.retained_path.clone();
    let registry = fs::read(f.store.data_dir().join("state.json")).unwrap();
    let changed = git(
        &f.bare,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.invalid",
            "commit-tree",
            "HEAD^{tree}",
            "-p",
            "HEAD",
            "-m",
            "changed",
        ],
    );
    f.store
        .confirm_checkout_release(review, &cancel, |phase| {
            if phase == "Saving workspace membership" {
                git(
                    &f.bare,
                    &["update-ref", "refs/heads/main", &changed, &f.head],
                );
            }
        })
        .unwrap_err();
    assert!(retained.is_dir());
    assert_eq!(
        fs::read(f.store.data_dir().join("state.json")).unwrap(),
        registry
    );
    assert_eq!(git(&f.bare, &["rev-parse", "refs/heads/main"]), changed);
    let id = f.store.list_checkout_releases().unwrap().remove(0).id;
    git(
        &f.bare,
        &["update-ref", "refs/heads/main", &f.head, &changed],
    );
    let pause = AtomicBool::new(false);
    f.store
        .resume_checkout_release(&id, &pause, |phase| {
            if phase == "Verifying checkout release" {
                pause.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
    assert!(pause.load(Ordering::Acquire));
    let saved = fs::read(f.store.data_dir().join("state.json")).unwrap();
    assert_ne!(registry, saved);
    let restarted = WorkspaceStore::new(f.store.data_dir().to_owned());
    restarted
        .resume_checkout_release(&id, &cancel, |phase| {
            assert_eq!(phase, "Verifying checkout release");
        })
        .unwrap();
    assert_eq!(
        fs::read(f.store.data_dir().join("state.json")).unwrap(),
        saved
    );
    assert!(
        retained.join("index").is_file() && restarted.list_checkout_releases().unwrap().is_empty()
    );
}

#[test]
fn release_missing_link_keeps_residual_files_and_rechecks_directory_identity() {
    let f = Fixture::new();
    let cancel = AtomicBool::new(false);
    fs::rename(f.checkout.join(".git"), f.root.join("saved-link")).unwrap();
    fs::write(f.checkout.join("tracked"), b"private edits").unwrap();
    fs::write(f.checkout.join("notes"), b"draft").unwrap();
    let review = || {
        f.store
            .review_checkout_release(&f.workspace_id, "api", &cancel)
            .unwrap()
    };
    let stale = review();
    let saved = f.root.join("original");
    fs::rename(&f.checkout, &saved).unwrap();
    fs::create_dir(&f.checkout).unwrap();
    assert!(
        f.store
            .confirm_checkout_release(stale, &cancel, |_| {})
            .is_err()
    );
    assert!(f.store.list_checkout_releases().unwrap().is_empty());
    assert!(f.bare.join("worktrees/api").is_dir());
    fs::remove_dir(&f.checkout).unwrap();
    fs::rename(&saved, &f.checkout).unwrap();
    f.store
        .confirm_checkout_release(review(), &cancel, |_| {})
        .unwrap();
    assert_eq!(
        fs::read(f.checkout.join("tracked")).unwrap(),
        b"private edits"
    );
    assert_eq!(fs::read(f.checkout.join("notes")).unwrap(), b"draft");
    assert!(
        f.store
            .review_worktree_add(&f.workspace_id, "api", "main")
            .is_err()
    );
    assert!(!git(&f.bare, &["worktree", "list", "--porcelain"]).contains("branch refs/heads/main"));
}

#[test]
fn release_missing_checkout_refuses_live_locked_staged_and_private_registrations() {
    let f = Fixture::new();
    let cancel = AtomicBool::new(false);
    let review = || {
        f.store
            .review_checkout_release(&f.workspace_id, "api", &cancel)
    };
    let admin = f.bare.join("worktrees/api");
    let moved = f.root.join("moved");
    let registry = fs::read(f.store.data_dir().join("state.json")).unwrap();
    assert!(review().is_err());
    git(&f.checkout, &["worktree", "lock", "."]);
    fs::rename(&f.checkout, &moved).unwrap();
    assert!(review().is_err());
    fs::rename(&moved, &f.checkout).unwrap();
    git(&f.checkout, &["worktree", "unlock", "."]);
    git(
        &f.checkout,
        &["update-ref", "refs/worktree/private", "HEAD"],
    );
    fs::rename(&f.checkout, &moved).unwrap();
    assert!(review().is_err());
    fs::rename(&moved, &f.checkout).unwrap();
    git(&f.checkout, &["update-ref", "-d", "refs/worktree/private"]);
    fs::write(f.checkout.join("tracked"), b"staged").unwrap();
    git(&f.checkout, &["add", "tracked"]);
    fs::rename(&f.checkout, &moved).unwrap();
    let index = fs::read(admin.join("index")).unwrap();
    let error = review().unwrap_err();
    assert!(error.to_string().contains("staged"), "{error}");
    assert_eq!(index, fs::read(admin.join("index")).unwrap());
    assert_eq!(
        registry,
        fs::read(f.store.data_dir().join("state.json")).unwrap()
    );
    assert!(f.store.list_checkout_releases().unwrap().is_empty());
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

#[cfg(not(windows))]
#[test]
fn unix_keeps_early_checkout_recovery_records_inspectable_without_resuming_writes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let data = root.join("data");
    let workspace = root.join("workspace");
    let checkout = workspace.join("api");
    let pending = data.join("operations/pending");
    fs::create_dir_all(&checkout).unwrap();
    fs::create_dir_all(&pending).unwrap();
    let id = "00000000-0000-4000-8000-0000000000a1";
    let stage_name = format!(".bearforge-recreate-{id}-fixture");
    let stage = workspace.join(&stage_name);
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join("keep"), b"reserved").unwrap();
    fs::write(checkout.join("keep"), b"existing").unwrap();
    let journal = pending.join(format!("recreate-{id}.json"));
    let identity = serde_json::json!({"volume": 1, "file": 2, "created": 0});
    let store = WorkspaceStore::new(data);
    let cancel = AtomicBool::new(false);

    for phase in [
        serde_json::json!({"kind": "planned"}),
        serde_json::json!({"kind": "reserved", "reservation": {"name": stage_name, "identity": identity}}),
        serde_json::json!({"kind": "attaching", "identity": identity}),
    ] {
        let record = serde_json::to_vec(&serde_json::json!({
            "version": 1, "id": id, "workspace_id": "workspace", "repository_id": "api",
            "registry_digest": "1".repeat(64), "data_identity": identity,
            "workspace_path": workspace, "workspace_identity": identity,
            "storage_identity": identity, "bare_identity": identity,
            "branch": "main", "head": "1".repeat(40), "registrations": [], "phase": phase,
        }))
        .unwrap();
        fs::write(&journal, &record).unwrap();
        let operations = store.list_checkout_recoveries().unwrap();
        assert_eq!(operations.len(), 1);
        let operation = &operations[0];
        assert!(!operation.can_resume);
        assert!(operation.detail.contains("original app-data"));
        assert_eq!(operation.destination.as_deref(), Some(checkout.as_path()));
        let error = store
            .resume_checkout_recovery(id, &cancel, |_| panic!("blocked record advanced"))
            .unwrap_err();
        assert_eq!(error.code(), "checkout_recovery_blocked");
        assert!(error.to_string().contains("original checkout"));
        assert_eq!(fs::read(&journal).unwrap(), record);
        assert_eq!(fs::read(stage.join("keep")).unwrap(), b"reserved");
        assert_eq!(fs::read(checkout.join("keep")).unwrap(), b"existing");
    }
}

#[cfg(windows)]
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
    git(
        &f.bare,
        &[
            "worktree",
            "add",
            "-b",
            "independent",
            "../../independent",
            "main",
        ],
    );
    let independent = f.root.join("independent");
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
        if label == "Verifying the recreated checkout" {
            git(
                &independent,
                &[
                    "-c",
                    "user.name=Recovery fixture",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "independent work during verification",
                ],
            );
            fs::write(f.checkout.join("new-work"), "preserve").unwrap();
        }
    }
    for worktree in [&f.checkout, &independent] {
        git(
            worktree,
            &[
                "-c",
                "user.name=Recovery fixture",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "work after verification",
            ],
        );
    }
    let updated_checkout = git(&f.checkout, &["rev-parse", "HEAD"]);
    let updated_independent = git(&independent, &["rev-parse", "HEAD"]);
    fs::write(f.checkout.join("new-work"), "preserve").unwrap();
    cancel.store(false, Ordering::Release);
    fresh()
        .resume_checkout_recovery(&operation.id, &cancel, |_| {})
        .unwrap();
    assert!(fresh().list_checkout_recoveries().unwrap().is_empty());
    assert_eq!(fs::read(&registry_file).unwrap(), registry);
    assert_eq!(fs::read(reflog).unwrap(), original_reflog);
    assert_eq!(git(&f.bare, &["rev-parse", tmp_ref]), f.head);
    assert_eq!(git(&f.checkout, &["rev-parse", "HEAD"]), updated_checkout);
    assert_eq!(
        git(&independent, &["rev-parse", "HEAD"]),
        updated_independent
    );
    assert_eq!(
        fs::read_to_string(f.checkout.join("new-work")).unwrap(),
        "preserve"
    );
}

#[cfg(windows)]
#[test]
fn recreation_resolves_case_collisions_before_publishing_its_reservation() {
    let f = Fixture::new();
    git(&f.bare, &["worktree", "remove", "../../workspace/api"]);
    let review = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    let cancel = AtomicBool::new(false);
    let error = f
        .store
        .confirm_checkout_recovery(review, &cancel, |phase| {
            if phase == "Publishing the checkout reservation" {
                cancel.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
    assert_eq!(error.code(), "checkout_recovery_cancelled");
    let operation = f.store.list_checkout_recoveries().unwrap().remove(0);
    let journal = f
        .store
        .data_dir()
        .join("operations/pending")
        .join(format!("recreate-{}.json", operation.id));
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    let reservation = f
        .checkout
        .parent()
        .unwrap()
        .join(record["phase"]["reservation"]["name"].as_str().unwrap());
    let case_probe = reservation.join("CASE-probe");
    fs::write(&case_probe, b"").unwrap();
    let case_sensitive = !reservation.join("case-probe").exists();
    fs::remove_file(case_probe).unwrap();
    if case_sensitive {
        return;
    }

    // Model a pending reservation whose reviewed tree turns out to collide
    // on the checkout filesystem. Git can store this tree without first
    // having to materialize both paths on Windows.
    let blob = git(&f.bare, &["rev-parse", "main:tracked"]);
    let mut tree_bytes = Vec::new();
    for name in ["Report.txt", "report.txt"] {
        tree_bytes.extend_from_slice(format!("100644 {name}\0").as_bytes());
        for offset in (0..blob.len()).step_by(2) {
            tree_bytes.push(u8::from_str_radix(&blob[offset..offset + 2], 16).unwrap());
        }
    }
    let tree_file = tempfile::NamedTempFile::new_in(&f.bare).unwrap();
    fs::write(tree_file.path(), tree_bytes).unwrap();
    let tree = git(
        &f.bare,
        &[
            "hash-object",
            "-w",
            "-t",
            "tree",
            tree_file.path().file_name().unwrap().to_str().unwrap(),
        ],
    );
    let head = git(
        &f.bare,
        &[
            "-c",
            "user.name=Recovery fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit-tree",
            &tree,
            "-p",
            &f.head,
            "-m",
            "case collision",
        ],
    );
    git(&f.bare, &["update-ref", "refs/heads/main", &head]);
    record["head"] = serde_json::json!(head);
    fs::write(&journal, serde_json::to_vec(&record).unwrap()).unwrap();

    cancel.store(false, Ordering::Release);
    let error = f
        .store
        .resume_checkout_recovery(&operation.id, &cancel, |_| {})
        .unwrap_err();
    assert!(error.to_string().contains("collide"), "{error}");
    assert!(!f.checkout.exists());
    assert!(reservation.is_dir());
    assert!(fs::read_dir(&reservation).unwrap().next().is_none());
    assert!(!journal.exists());
}

#[cfg(windows)]
#[test]
fn recreation_rejects_reserved_windows_device_paths_before_reserving() {
    let f = Fixture::new();
    git(&f.bare, &["worktree", "remove", "../../workspace/api"]);
    let blob = git(&f.bare, &["rev-parse", "main:tracked"]);
    let mut raw_tree = b"100644 aux.txt\0".to_vec();
    for offset in (0..blob.len()).step_by(2) {
        raw_tree.push(u8::from_str_radix(&blob[offset..offset + 2], 16).unwrap());
    }
    let source = tempfile::NamedTempFile::new_in(&f.bare).unwrap();
    fs::write(source.path(), raw_tree).unwrap();
    let tree = git(
        &f.bare,
        &[
            "hash-object",
            "--literally",
            "-w",
            "-t",
            "tree",
            source.path().file_name().unwrap().to_str().unwrap(),
        ],
    );
    let head = git(
        &f.bare,
        &[
            "-c",
            "user.name=Recovery fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit-tree",
            &tree,
            "-p",
            &f.head,
            "-m",
            "contains a Windows device name",
        ],
    );
    git(&f.bare, &["update-ref", "refs/heads/main", &head]);
    let review = f
        .store
        .review_checkout_recovery(&f.workspace_id, "api")
        .unwrap();
    assert!(
        review
            .summary()
            .blockers
            .iter()
            .any(|reason| reason.contains("aux.txt") && reason.contains("Windows"))
    );
    assert!(!review.can_confirm());
    assert!(!f.checkout.exists());
    assert!(f.store.list_checkout_recoveries().unwrap().is_empty());
}
