use super::*;
use bearforge_tauri::{WorktreeAddBatchReview, WorktreeAddBatchSelection, WorktreeAddOutcome};
use serde_json::{Value, json};

fn clone_managed(f: &Setup, id: &str) {
    let review = f.store.review_clone(&f.seed, id).unwrap();
    f.store
        .confirm_clone(review, &AtomicBool::new(false), |_| {})
        .unwrap();
}

fn batch_review(f: &Setup, entries: &[(&str, &str)]) -> WorktreeAddBatchReview {
    let selection: Vec<_> = entries
        .iter()
        .map(|(id, branch)| WorktreeAddBatchSelection {
            repository_id: (*id).into(),
            branch: (*branch).into(),
        })
        .collect();
    f.store
        .review_worktree_add_batch(&f.id, &selection)
        .unwrap()
}

fn confirm(
    f: &Setup,
    review: WorktreeAddBatchReview,
    cancel: &AtomicBool,
    progress: impl Fn(&str),
) -> Value {
    serde_json::to_value(
        f.store
            .confirm_worktree_add_batch(review, false, cancel, progress)
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn adds_reviewed_repositories_in_order_with_their_own_branches_and_paths() {
    let f = Setup::new();
    clone_managed(&f, "web");
    let registry = f.registry();
    let review = batch_review(&f, &[("web", "feature/web"), ("api", "main")]);
    assert_eq!(f.registry(), registry);
    assert!(f.pending().is_empty());
    let summaries: Vec<_> = review.summaries().collect();
    assert_eq!(summaries[0].destination, f.workspace.join("web"));
    assert_eq!(summaries[1].destination, f.workspace.join("api"));
    assert!(!summaries[0].destination.exists());
    assert!(!summaries[1].destination.exists());

    let result = confirm(&f, review, &AtomicBool::new(false), |_| {});
    assert_eq!(result["status"], "completed");
    assert_eq!(result["entries"][0]["repositoryId"], "web");
    assert_eq!(result["entries"][0]["status"], "completed");
    assert_eq!(result["entries"][1]["repositoryId"], "api");
    assert_eq!(result["entries"][1]["status"], "completed");
    for (id, branch) in [("web", "feature/web"), ("api", "main")] {
        let checkout = f.workspace.join(id);
        assert_eq!(git(&checkout, &["branch", "--show-current"]), branch);
        assert_eq!(fs::read(checkout.join("tracked.txt")).unwrap(), b"seed");
    }
    let restarted = WorkspaceStore::new(f.store.data_dir().into());
    assert_eq!(restarted.workspace_status(&f.id).unwrap().rows.len(), 2);
    assert!(f.pending().is_empty());
}

#[test]
fn capacity_review_checks_the_combined_membership_projection() {
    let f = Setup::new();
    clone_managed(&f, "web");
    let mut example: Value = serde_json::from_slice(&f.registry()).unwrap();
    let before = serde_json::to_vec_pretty(&example).unwrap().len();
    example["workspaces"][&f.id]["members"]["api"] = json!({"branch": "main"});
    let one_membership = serde_json::to_vec_pretty(&example).unwrap().len() - before;
    super::catalog_capacity::fill_catalog(f.store.data_dir(), one_membership);
    let before = f.registry();
    let selection = ["api", "web"].map(|id| WorktreeAddBatchSelection {
        repository_id: id.into(),
        branch: "main".into(),
    });
    for item in &selection {
        f.store
            .review_worktree_add(&f.id, &item.repository_id, &item.branch)
            .unwrap();
    }
    let error = f
        .store
        .review_worktree_add_batch(&f.id, &selection)
        .unwrap_err();
    assert_eq!(error.code(), "registry_capacity");
    assert_eq!(f.registry(), before);
    assert!(fs::read_dir(&f.workspace).unwrap().next().is_none());
    assert!(f.pending().is_empty());
}

#[test]
fn refuses_a_stale_registry_and_a_replaced_later_repository_before_any_add() {
    let f = Setup::new();
    clone_managed(&f, "web");
    let review = || batch_review(&f, &[("api", "main"), ("web", "main")]);
    let cancel = AtomicBool::new(false);
    let first = review();
    register_folder(&f.store, &f.root.join("Unrelated workspace"));
    let bytes = f.registry();
    let error = f
        .store
        .confirm_worktree_add_batch(first, false, &cancel, |_| {})
        .unwrap_err();
    assert_eq!(error.code(), "worktree_add_conflict");
    assert_eq!(f.registry(), bytes);
    assert!(!f.workspace.join("api").exists());
    assert!(f.pending().is_empty());

    let second = review();
    let bare = f.bare.with_file_name("web.git");
    fs::rename(&bare, f.root.join("preserved.git")).unwrap();
    git(
        &f.root,
        &["clone", "--quiet", "--bare", "seed", "Bare storage/web.git"],
    );
    let refs = git(&bare, &["show-ref"]);
    let error = f
        .store
        .confirm_worktree_add_batch(second, false, &cancel, |_| {})
        .unwrap_err();
    assert!(error.to_string().contains("web:"), "{error}");
    assert_eq!(f.registry(), bytes);
    assert!(!f.workspace.join("api").exists());
    assert!(!f.workspace.join("web").exists());
    assert!(f.pending().is_empty());
    assert_eq!(git(&bare, &["show-ref"]), refs);
    assert!(!bare.join("worktrees").exists());
}

#[test]
fn preflight_does_not_hold_the_mutation_lock_and_rechecks_the_revision() {
    let f = Setup::new();
    clone_managed(&f, "web");
    let review = batch_review(&f, &[("api", "main"), ("web", "main")]);
    let other = f.root.join("Workspace created during preflight");
    let error = f
        .store
        .confirm_worktree_add_batch(review, false, &AtomicBool::new(false), |phase| {
            if phase == "Checking reviewed repository api" {
                register_folder(&f.store, &other);
            }
        })
        .unwrap_err();
    assert_eq!(error.code(), "worktree_add_conflict");
    assert!(
        f.store
            .list_workspaces()
            .unwrap()
            .iter()
            .any(|entry| entry.workspace.folder == other)
    );
    assert!(fs::read_dir(&f.workspace).unwrap().next().is_none());
    assert!(f.pending().is_empty());
}

#[test]
fn review_checks_checkout_paths_for_a_cached_origin_commit() {
    let f = Setup::new();
    clone_managed(&f, "web");
    let case_probe = f.workspace.join("CASE-probe");
    fs::write(&case_probe, "").unwrap();
    if !f.workspace.join("case-probe").exists() {
        return;
    }
    super::inspection::case_collision_branch(&f.seed);
    let web = f.bare.with_file_name("web.git");
    git(
        &web,
        &["fetch", "origin", "refs/heads/case-pair:refs/heads/cached"],
    );
    let before = f.registry();
    let selection =
        [("api", "main"), ("web", "case-pair")].map(|(id, branch)| WorktreeAddBatchSelection {
            repository_id: id.into(),
            branch: branch.into(),
        });
    let error = f
        .store
        .review_worktree_add_batch(&f.id, &selection)
        .unwrap_err();
    assert_eq!(error.code(), "worktree_add_conflict");
    assert!(
        error.to_string().contains("web:") && error.to_string().contains("collide"),
        "{error}"
    );
    assert_eq!(f.registry(), before);
    assert!(!f.workspace.join("api").exists());
    assert!(!f.workspace.join("web").exists());
    assert!(f.pending().is_empty());
}

#[test]
fn membership_publication_preserves_a_registry_changed_during_checkout() {
    let f = Setup::new();
    clone_managed(&f, "web");
    let review = batch_review(&f, &[("api", "main"), ("web", "main")]);
    let mut replacement = f.registry();
    // Same catalog content with a different exact revision.
    replacement.push(b'\n');
    let result = confirm(&f, review, &AtomicBool::new(false), |phase| {
        if phase == "api (1/2) — Registering workspace member" {
            fs::write(f.store.data_dir().join("state.json"), &replacement).unwrap();
        }
    });
    let row = &result["entries"][0];
    assert_eq!(row["status"], "pending");
    assert_eq!(row["registered"], false);
    assert_eq!(row["error"]["code"], "worktree_add_conflict");
    assert_eq!(result["entries"][1]["status"], "notStarted");
    assert_eq!(f.registry(), replacement);
    assert_eq!(
        fs::read(f.workspace.join("api/tracked.txt")).unwrap(),
        b"seed"
    );
    assert!(!f.workspace.join("web").exists());

    let pending = f.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(row["id"], pending[0].id);
    f.store
        .resume_worktree_add(&pending[0].id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(f.pending().is_empty());
}

#[test]
fn a_missing_or_replaced_checkpoint_after_checkout_is_unverified() {
    for replace in [false, true] {
        let f = Setup::new();
        clone_managed(&f, "web");
        let review = batch_review(&f, &[("api", "main"), ("web", "main")]);
        let pending = f.store.data_dir().join("operations/pending");
        let registry = f.registry();
        let result = confirm(&f, review, &AtomicBool::new(false), |phase| {
            if phase == "api (1/2) — Verifying linked worktree" {
                let checkpoint = fs::read_dir(&pending)
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                if replace {
                    let mut record: Value =
                        serde_json::from_slice(&fs::read(&checkpoint).unwrap()).unwrap();
                    record["plan"]["summary"]["branch"] = json!("replacement");
                    fs::write(checkpoint, serde_json::to_vec(&record).unwrap()).unwrap();
                } else {
                    fs::remove_file(checkpoint).unwrap();
                }
            }
        });
        let row = &result["entries"][0];
        assert_eq!(row["status"], "unverified");
        assert_eq!(row["canResume"], false);
        assert_eq!(row["registered"], false);
        assert_eq!(result["entries"][1]["status"], "notStarted");
        assert_eq!(f.registry(), registry);
        assert_eq!(
            fs::read(f.workspace.join("api/tracked.txt")).unwrap(),
            b"seed"
        );
        assert!(!f.workspace.join("web").exists());
        if replace {
            let record = f.pending().remove(0);
            assert_eq!(record.branch, "replacement");
            assert_eq!(record.id, row["id"]);
        } else {
            assert!(f.pending().is_empty());
        }
    }
}

#[cfg(unix)]
#[test]
fn a_replaced_pending_directory_is_untouched_during_checkpoint_update() {
    let f = Setup::new();
    clone_managed(&f, "web");
    let review = batch_review(&f, &[("api", "main"), ("web", "main")]);
    let pending = f.store.data_dir().join("operations/pending");
    let original = f.root.join("original-pending");
    let replacement = f.root.join("replacement-pending");
    let registry = f.registry();
    let result = confirm(&f, review, &AtomicBool::new(false), |phase| {
        if phase == "api (1/2) — Verifying linked worktree" {
            let filename = fs::read_dir(&pending)
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .file_name();
            fs::rename(&pending, &original).unwrap();
            fs::create_dir(&pending).unwrap();
            fs::write(pending.join(filename), b"replacement sentinel").unwrap();
        }
    });
    let row = &result["entries"][0];
    assert_eq!(row["status"], "unverified");
    assert_eq!(result["entries"][1]["status"], "notStarted");
    assert_eq!(f.registry(), registry);
    assert_eq!(
        fs::read(f.workspace.join("api/tracked.txt")).unwrap(),
        b"seed"
    );
    assert!(!f.workspace.join("web").exists());
    let id = row["id"].as_str().unwrap();
    let filename = format!("add-{id}.json");
    assert_eq!(
        fs::read(pending.join(&filename)).unwrap(),
        b"replacement sentinel"
    );
    let checkpoint: Value =
        serde_json::from_slice(&fs::read(original.join(filename)).unwrap()).unwrap();
    assert_eq!(checkpoint["phase"]["kind"], "attaching");
    fs::rename(&pending, replacement).unwrap();
    fs::rename(original, pending).unwrap();
    f.store
        .resume_worktree_add(id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(f.pending().is_empty());
}

#[test]
fn reports_a_completed_add_a_late_refusal_and_an_unstarted_add() {
    let f = Setup::new();
    clone_managed(&f, "web");
    clone_managed(&f, "docs");
    let review = batch_review(&f, &[("api", "main"), ("web", "main"), ("docs", "main")]);
    let occupied = f.workspace.join("web");
    let result = confirm(&f, review, &AtomicBool::new(false), |phase| {
        if phase == "web (2/3) — Rechecking before Add worktree" {
            fs::create_dir(&occupied).unwrap();
            fs::write(occupied.join("keep.txt"), "keep").unwrap();
        }
    });
    assert_eq!(result["status"], "stopped");
    assert_eq!(result["entries"][0]["status"], "completed");
    assert_eq!(result["entries"][1]["status"], "failed");
    assert_eq!(
        result["entries"][1]["error"]["code"],
        "worktree_add_conflict"
    );
    assert_eq!(result["entries"][2]["status"], "notStarted");
    assert_eq!(fs::read(occupied.join("keep.txt")).unwrap(), b"keep");
    assert!(!f.workspace.join("docs").exists());
    assert_eq!(f.store.workspace_status(&f.id).unwrap().rows.len(), 1);
    assert!(f.pending().is_empty());
}

#[cfg(unix)]
#[test]
fn a_replaced_app_data_folder_is_untouched_during_membership_publication() {
    let f = Setup::new();
    clone_managed(&f, "web");
    let review = batch_review(&f, &[("api", "main"), ("web", "main")]);
    let app_data = f.store.data_dir();
    let original_data = f.root.join("original-app-data");
    let replacement = f.root.join("replacement-app-data");
    let before = f.registry();
    let result = confirm(&f, review, &AtomicBool::new(false), |phase| {
        if phase == "api (1/2) — Registering workspace member" {
            fs::rename(app_data, &original_data).unwrap();
            fs::create_dir(app_data).unwrap();
            fs::write(app_data.join("sentinel"), b"preserve replacement").unwrap();
        }
    });

    assert_eq!(result["status"], "stopped");
    let first = &result["entries"][0];
    assert_eq!(first["status"], "unverified");
    assert_eq!(first["error"]["code"], "registry_io");
    assert_eq!(result["entries"][1]["status"], "notStarted");
    assert_eq!(fs::read_dir(app_data).unwrap().count(), 1);
    assert_eq!(
        fs::read(app_data.join("sentinel")).unwrap(),
        b"preserve replacement"
    );
    assert_eq!(fs::read(original_data.join("state.json")).unwrap(), before);
    assert_eq!(
        fs::read(f.workspace.join("api/tracked.txt")).unwrap(),
        b"seed"
    );
    assert!(!f.workspace.join("web").exists());

    fs::rename(app_data, replacement).unwrap();
    fs::rename(original_data, app_data).unwrap();
    let pending = f.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(first["id"], pending[0].id);
    let resumed = f
        .store
        .resume_worktree_add(&pending[0].id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(matches!(resumed, WorktreeAddOutcome::Completed));
    assert_eq!(f.store.workspace_status(&f.id).unwrap().rows.len(), 1);
    assert!(f.pending().is_empty());
}

#[test]
fn pauses_after_safe_checkout_write_and_resumes_only_the_current_repository() {
    let f = Setup::new();
    clone_managed(&f, "web");
    clone_managed(&f, "docs");
    let review = batch_review(&f, &[("api", "main"), ("web", "main"), ("docs", "main")]);
    let stop = AtomicBool::new(false);
    let result = confirm(&f, review, &stop, |phase| {
        if phase == "web (2/3) — Checking out files" {
            stop.store(true, Ordering::Release);
        }
    });
    assert_eq!(result["status"], "stopped");
    assert_eq!(result["entries"][0]["status"], "completed");
    assert_eq!(result["entries"][1]["status"], "pending");
    assert_eq!(result["entries"][1]["registered"], false);
    assert_eq!(
        result["entries"][1]["error"]["code"],
        "worktree_add_cancelled"
    );
    assert_eq!(result["entries"][2]["status"], "notStarted");
    let pending = f.pending();
    assert_eq!(pending.len(), 1);
    assert_eq!(result["entries"][1]["id"], pending[0].id);
    assert_eq!(pending[0].repository_id, "web");
    let tracked = f.workspace.join("web/tracked.txt");
    assert_eq!(fs::read(&tracked).unwrap(), b"seed");
    fs::write(&tracked, "edited during pause").unwrap();
    let restarted = WorkspaceStore::new(f.store.data_dir().into());
    let resumed = restarted
        .resume_worktree_add(&pending[0].id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(matches!(resumed, WorktreeAddOutcome::Completed));
    assert_eq!(fs::read(tracked).unwrap(), b"edited during pause");
    assert!(!f.workspace.join("docs").exists());
    assert_eq!(restarted.workspace_status(&f.id).unwrap().rows.len(), 2);
    assert!(f.pending().is_empty());
}

#[test]
fn known_pointer_consent_and_a_later_deferred_decision_are_independent() {
    let f = Setup::new();
    clone_managed(&f, "web");
    clone_managed(&f, "docs");
    lfs_fixture(&f, true);
    let review = || {
        batch_review(
            &f,
            &[("api", "assets"), ("web", "assets"), ("docs", "main")],
        )
    };
    let cancel = AtomicBool::new(false);
    let bytes = f.registry();
    let first = review();
    let pointers: Vec<_> = first
        .summaries()
        .map(|summary| serde_json::to_value(&summary.pointer_checkout).unwrap())
        .collect();
    assert_eq!(pointers[0]["kind"], "pointers");
    assert_eq!(pointers[1], json!({"kind":"deferred"}));
    assert!(
        f.store
            .confirm_worktree_add_batch(first, false, &cancel, |_| {})
            .is_err()
    );
    assert_eq!(f.registry(), bytes);
    assert!(f.pending().is_empty());
    assert!(!f.workspace.join("api").exists());

    let result = serde_json::to_value(
        f.store
            .confirm_worktree_add_batch(review(), true, &cancel, |_| {})
            .unwrap(),
    )
    .unwrap();
    assert_eq!(result["status"], "stopped");
    assert_eq!(result["entries"][0]["status"], "completed");
    let waiting = &result["entries"][1];
    assert_eq!(waiting["status"], "awaitingConsent");
    assert_eq!(
        waiting["pointerCheckout"]["paths"],
        json!(["nested/cached file.bin"])
    );
    assert_eq!(result["entries"][2]["status"], "notStarted");
    assert!(!f.workspace.join("web").exists());
    assert!(!f.workspace.join("docs").exists());
    let result = f
        .store
        .decide_worktree_pointers(
            waiting["id"].as_str().unwrap(),
            waiting["token"].as_str().unwrap(),
            true,
            &cancel,
            |_| {},
        )
        .unwrap();
    assert!(matches!(result, WorktreeAddOutcome::Completed));
    assert_eq!(
        fs::read(f.workspace.join("api/nested/cached file.bin")).unwrap(),
        POINTER.as_bytes()
    );
    assert_eq!(
        fs::read(f.workspace.join("web/nested/cached file.bin")).unwrap(),
        POINTER.as_bytes()
    );
    assert!(!f.workspace.join("docs").exists());
    assert!(f.pending().is_empty());
}
