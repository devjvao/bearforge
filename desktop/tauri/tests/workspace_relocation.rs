use std::{
    fs,
    path::Path,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};

use bearforge_tauri::{
    FolderInspection, WorkspaceRelocationReview, WorkspaceStore, WorkspaceSummary,
};
use serde_json::Value;

fn workspace(store: &WorkspaceStore, folder: &Path) -> WorkspaceSummary {
    fs::create_dir(folder).unwrap();
    let FolderInspection::Empty(review) = store.inspect_folder(folder).unwrap() else {
        panic!("workspace test fixture must be empty");
    };
    store.create_workspace(review).unwrap()
}

fn git(folder: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}

fn commit(folder: &Path, message: &str) {
    git(
        folder,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            message,
        ],
    );
}

fn pause_relocation_at(store: &WorkspaceStore, review: WorkspaceRelocationReview, stop_at: &str) {
    let cancel = AtomicBool::new(false);
    let error = store
        .confirm_workspace_relocation(review, &cancel, |phase| {
            if phase == stop_at {
                cancel.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
    assert_eq!(error.code(), "workspace_recovery_canceled");
}

#[test]
fn relocation_pause_during_locked_review_creates_no_operation() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let data = root.join("data");
    let store = WorkspaceStore::new(data.clone());
    let saved = workspace(&store, &root.join("saved"));
    let observed = root.join("observed");
    fs::rename(&saved.folder, &observed).unwrap();
    let registry = fs::read(data.join("state.json")).unwrap();
    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();

    pause_relocation_at(&store, review, "Rechecking the reviewed workspace");

    assert_eq!(fs::read(data.join("state.json")).unwrap(), registry);
    assert!(store.list_workspace_relocations().unwrap().is_empty());
}

#[test]
fn review_keeps_the_saved_claim_and_proves_only_the_original_directory() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let data = root.join("data");
    let store = WorkspaceStore::new(data.clone());
    let saved = workspace(&store, &root.join("saved"));
    let observed = root.join("observed");
    fs::rename(&saved.folder, &observed).unwrap();
    fs::create_dir(&saved.folder).unwrap();
    fs::write(saved.folder.join("keep"), b"replacement").unwrap();
    let state = fs::read(data.join("state.json")).unwrap();

    let replacement = store
        .review_workspace_relocation(&saved.id, &saved.folder)
        .unwrap();
    let replacement = serde_json::to_value(replacement).unwrap();
    assert_eq!(replacement["identityMatch"], false);
    assert!(!replacement["blockers"].as_array().unwrap().is_empty());

    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    assert!(store.revalidate_workspace_relocation(&review).is_ok());
    let value = serde_json::to_value(&review).unwrap();
    assert_eq!(value["workspaceId"], saved.id);
    assert_eq!(value["savedPath"], saved.folder.to_str().unwrap());
    assert_eq!(value["observedPath"], observed.to_str().unwrap());
    assert_eq!(value["identityMatch"], true);
    assert!(value["savedIdentity"].is_string());
    assert_eq!(value["savedIdentity"], value["observedIdentity"]);
    assert_eq!(value["blockers"], Value::Array(Vec::new()));
    assert_eq!(fs::read(data.join("state.json")).unwrap(), state);
    assert_eq!(fs::read(saved.folder.join("keep")).unwrap(), b"replacement");
    assert!(!data.join("operations").exists());

    let pending = data.join("operations/pending");
    fs::create_dir_all(&pending).unwrap();
    let journal = pending.join("existing.json");
    fs::write(&journal, b"existing operation").unwrap();
    assert_eq!(
        store
            .revalidate_workspace_relocation(&review)
            .unwrap_err()
            .code(),
        "workspace_recovery_stale"
    );
    assert_eq!(fs::read(&journal).unwrap(), b"existing operation");
    fs::remove_file(journal).unwrap();

    workspace(&store, &root.join("other"));
    assert_eq!(
        store
            .revalidate_workspace_relocation(&review)
            .unwrap_err()
            .code(),
        "workspace_recovery_stale"
    );
    assert_eq!(
        store
            .confirm_workspace_relocation(review, &AtomicBool::new(false), |_| {})
            .unwrap_err()
            .code(),
        "workspace_recovery_stale"
    );
    assert!(store.list_workspace_relocations().unwrap().is_empty());
    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    fs::rename(&observed, root.join("aside")).unwrap();
    fs::create_dir(&observed).unwrap();
    assert_eq!(
        store
            .revalidate_workspace_relocation(&review)
            .unwrap_err()
            .code(),
        "workspace_recovery_stale"
    );
}

#[test]
fn original_workspace_cannot_be_rebound_over_another_saved_path() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let first = workspace(&store, &root.join("first"));
    let other = workspace(&store, &root.join("claimed"));
    fs::rename(&other.folder, root.join("claimed-aside")).unwrap();
    fs::rename(&first.folder, &other.folder).unwrap();
    let review = store
        .review_workspace_relocation(&first.id, &other.folder)
        .unwrap();
    let review = serde_json::to_value(review).unwrap();
    assert_eq!(review["identityMatch"], true);
    assert!(!review["blockers"].as_array().unwrap().is_empty());
    assert!(store.open_workspace(&other.id).is_err());
}

#[test]
fn relocation_resumes_before_or_after_publication_and_preserves_the_old_occupant() {
    for stop_at in [
        "Applying workspace location",
        "Finalizing workspace relocation",
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let data = root.join("data");
        let store = WorkspaceStore::new(data.clone());
        let saved = workspace(&store, &root.join("saved"));
        let observed = root.join("observed");
        fs::rename(&saved.folder, &observed).unwrap();
        fs::write(observed.join("keep"), b"original workspace").unwrap();

        let review = store
            .review_workspace_relocation(&saved.id, &observed)
            .unwrap();
        assert!(review.can_confirm());
        pause_relocation_at(&store, review, stop_at);

        // A separate folder appeared at the old location. The operation only
        // changes the registry and has no reason to touch this occupant.
        fs::create_dir(&saved.folder).unwrap();
        fs::write(saved.folder.join("keep"), b"external addition").unwrap();
        let restarted = WorkspaceStore::new(data.clone());
        let pending = restarted.list_workspace_relocations().unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].can_resume);
        let durable = fs::read(data.join("state.json")).unwrap();
        if stop_at == "Applying workspace location" {
            assert!(restarted.open_workspace(&saved.id).is_err());
        } else {
            assert_eq!(
                restarted.open_workspace(&saved.id).unwrap().folder,
                observed
            );
        }
        restarted
            .resume_workspace_relocation(&pending[0].id, &AtomicBool::new(false), |_| {})
            .unwrap();
        assert_eq!(
            restarted.open_workspace(&saved.id).unwrap().folder,
            observed
        );
        if stop_at == "Finalizing workspace relocation" {
            assert_eq!(fs::read(data.join("state.json")).unwrap(), durable);
        }
        assert_eq!(
            fs::read(saved.folder.join("keep")).unwrap(),
            b"external addition"
        );
        assert_eq!(
            fs::read(observed.join("keep")).unwrap(),
            b"original workspace"
        );
        assert!(restarted.list_workspace_relocations().unwrap().is_empty());
    }
}

#[test]
fn published_relocation_can_finalize_after_another_checkout_advances() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let data = root.join("data");
    let store = WorkspaceStore::new(data.clone());
    let saved = workspace(&store, &root.join("saved"));
    let storage = root.join("storage");
    fs::create_dir(&storage).unwrap();
    store
        .confirm_bare_storage(store.review_bare_storage(&storage).unwrap())
        .unwrap();
    let seed = root.join("seed");
    git(&root, &["init", "-q", "--initial-branch=main", "seed"]);
    fs::write(seed.join("tracked"), b"initial").unwrap();
    git(&seed, &["add", "tracked"]);
    commit(&seed, "initial");
    let cancel = AtomicBool::new(false);
    let clone = store.review_clone(&seed, "api").unwrap();
    store.confirm_clone(clone, &cancel, |_| {}).unwrap();
    let add = store.review_worktree_add(&saved.id, "api", "main").unwrap();
    store.confirm_worktree_add(add, &cancel, |_| {}).unwrap();
    let bare = storage.join("api.git");
    let other = root.join("other");
    git(
        &bare,
        &["worktree", "add", "-b", "other", "../../other", "main"],
    );
    let observed = root.join("observed");
    fs::rename(&saved.folder, &observed).unwrap();
    git(&bare, &["worktree", "repair", "../../observed/api"]);

    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    assert!(review.can_confirm(), "{review:?}");
    pause_relocation_at(&store, review, "Finalizing workspace relocation");
    let state_path = data.join("state.json");
    let published = fs::read(&state_path).unwrap();
    let other_tip = git(&other, &["rev-parse", "HEAD"]);
    fs::write(other.join("tracked"), b"external change").unwrap();
    git(&other, &["add", "tracked"]);
    commit(&other, "advance other checkout");
    let advanced_tip = git(&other, &["rev-parse", "HEAD"]);
    assert_ne!(other_tip, advanced_tip);

    let restarted = WorkspaceStore::new(data);
    let pending = restarted.list_workspace_relocations().unwrap();
    let id = &pending[0].id;
    let mut changed_revision = published.clone();
    changed_revision.push(b'\n');
    fs::write(&state_path, &changed_revision).unwrap();
    assert_eq!(
        restarted
            .resume_workspace_relocation(id, &cancel, |_| {})
            .unwrap_err()
            .code(),
        "workspace_recovery_stale"
    );
    assert_eq!(fs::read(&state_path).unwrap(), changed_revision);
    assert_eq!(restarted.list_workspace_relocations().unwrap().len(), 1);

    fs::write(&state_path, &published).unwrap();
    restarted
        .resume_workspace_relocation(id, &cancel, |_| {})
        .unwrap();
    assert_eq!(fs::read(state_path).unwrap(), published);
    assert_eq!(
        restarted.open_workspace(&saved.id).unwrap().folder,
        observed
    );
    assert_eq!(git(&other, &["rev-parse", "HEAD"]), advanced_tip);
    assert!(restarted.list_workspace_relocations().unwrap().is_empty());
}

#[test]
fn a_replaced_destination_after_confirmation_keeps_the_relocation_record() {
    for stop_at in [
        "Applying workspace location",
        "Finalizing workspace relocation",
    ] {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let data = root.join("data");
        let store = WorkspaceStore::new(data.clone());
        let saved = workspace(&store, &root.join("saved"));
        let observed = root.join("observed");
        fs::rename(&saved.folder, &observed).unwrap();
        let review = store
            .review_workspace_relocation(&saved.id, &observed)
            .unwrap();
        pause_relocation_at(&store, review, stop_at);
        let state = fs::read(data.join("state.json")).unwrap();

        fs::rename(&observed, root.join("original-aside")).unwrap();
        fs::create_dir(&observed).unwrap();
        fs::write(observed.join("keep"), b"unrelated replacement").unwrap();
        let store = WorkspaceStore::new(data.clone());
        let pending = store.list_workspace_relocations().unwrap();
        assert!(
            store
                .resume_workspace_relocation(&pending[0].id, &AtomicBool::new(false), |_| {})
                .is_err()
        );
        assert_eq!(fs::read(data.join("state.json")).unwrap(), state);
        assert_eq!(
            fs::read(observed.join("keep")).unwrap(),
            b"unrelated replacement"
        );
        assert_eq!(store.list_workspace_relocations().unwrap().len(), 1);
    }
}

#[test]
fn copied_app_data_cannot_authorize_confirmation_or_resume() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let data = root.join("data");
    let store = WorkspaceStore::new(data.clone());
    let saved = workspace(&store, &root.join("saved"));
    let observed = root.join("observed");
    fs::rename(&saved.folder, &observed).unwrap();
    let copy = root.join("copied-data");
    fs::create_dir(&copy).unwrap();
    fs::copy(data.join("state.json"), copy.join("state.json")).unwrap();
    let copied_store = WorkspaceStore::new(copy.clone());
    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    let cancel = AtomicBool::new(false);
    assert_eq!(
        copied_store
            .confirm_workspace_relocation(review, &cancel, |_| {})
            .unwrap_err()
            .code(),
        "workspace_recovery_stale"
    );
    assert!(!copy.join("mutation.lock").exists());

    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    pause_relocation_at(&store, review, "Applying workspace location");
    let id = &store.list_workspace_relocations().unwrap()[0].id;
    let copy_pending = copy.join("operations/pending");
    fs::create_dir_all(&copy_pending).unwrap();
    let filename = format!("relocate-{id}.json");
    fs::copy(
        data.join("operations/pending").join(&filename),
        copy_pending.join(&filename),
    )
    .unwrap();
    let copied_operations = copied_store.list_workspace_relocations().unwrap();
    assert_eq!(copied_operations.len(), 1);
    assert_eq!(&copied_operations[0].id, id);
    assert_eq!(copied_operations[0].destination.as_ref(), Some(&observed));
    assert!(!copied_operations[0].can_resume);
    assert!(
        copied_operations[0]
            .detail
            .contains("original application data")
    );
    assert_eq!(
        copied_store
            .resume_workspace_relocation(id, &cancel, |_| {})
            .unwrap_err()
            .code(),
        "workspace_recovery_stale"
    );
    assert!(!copy.join("mutation.lock").exists());
    assert!(copy_pending.join(filename).is_file());
}

#[test]
fn a_second_process_cannot_confirm_during_a_relocation() {
    use std::{
        cell::RefCell,
        io::Write,
        process::Stdio,
        time::{Duration, Instant},
    };
    use wait_timeout::ChildExt;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let data = root.join("data");
    let store = WorkspaceStore::new(data.clone());
    let saved = workspace(&store, &root.join("saved"));
    let observed = root.join("observed");
    fs::rename(&saved.folder, &observed).unwrap();
    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    let ready = root.join("child-ready");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "relocation_lock_fixture"])
        .env("BEARFORGE_RELOCATION_TEST_DATA", &data)
        .env("BEARFORGE_RELOCATION_TEST_WORKSPACE", &saved.id)
        .env("BEARFORGE_RELOCATION_TEST_OBSERVED", &observed)
        .env("BEARFORGE_RELOCATION_TEST_READY", &ready)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while !ready.exists() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "competing process exited before review"
        );
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "competing process did not finish review"
        );
        std::thread::sleep(Duration::from_millis(20));
    }

    let child = RefCell::new(child);
    store
        .confirm_workspace_relocation(review, &AtomicBool::new(false), |phase| {
            if phase == "Applying workspace location" {
                let mut child = child.borrow_mut();
                child.stdin.take().unwrap().write_all(b"x").unwrap();
                assert!(
                    child
                        .wait_timeout(Duration::from_secs(15))
                        .unwrap()
                        .is_some_and(|status| status.success())
                );
            }
        })
        .unwrap();
    assert_eq!(store.open_workspace(&saved.id).unwrap().folder, observed);
    assert!(store.list_workspace_relocations().unwrap().is_empty());
}

#[test]
#[ignore = "launched by the cross-process relocation test"]
fn relocation_lock_fixture() {
    use std::{io::Read, path::PathBuf};

    let Some(data) = std::env::var_os("BEARFORGE_RELOCATION_TEST_DATA") else {
        return;
    };
    let workspace = std::env::var("BEARFORGE_RELOCATION_TEST_WORKSPACE").unwrap();
    let observed = PathBuf::from(std::env::var_os("BEARFORGE_RELOCATION_TEST_OBSERVED").unwrap());
    let ready = PathBuf::from(std::env::var_os("BEARFORGE_RELOCATION_TEST_READY").unwrap());
    let store = WorkspaceStore::new(PathBuf::from(data));
    let review = store
        .review_workspace_relocation(&workspace, &observed)
        .unwrap();
    assert!(review.can_confirm());
    fs::write(ready, b"ready").unwrap();
    let mut signal = [0];
    std::io::stdin().read_exact(&mut signal).unwrap();
    assert_eq!(
        store
            .confirm_workspace_relocation(review, &AtomicBool::new(false), |_| {})
            .unwrap_err()
            .code(),
        "registry_busy"
    );
}

#[test]
fn original_workspace_flags_a_nested_registered_workspace_that_moved_with_it() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let first = workspace(&store, &root.join("first"));
    let child = workspace(&store, &first.folder.join("nested"));
    let observed = root.join("observed");
    fs::rename(&first.folder, &observed).unwrap();
    let review = store
        .review_workspace_relocation(&first.id, &observed)
        .unwrap();
    let review = serde_json::to_value(review).unwrap();
    assert_eq!(review["identityMatch"], true);
    assert!(
        review["blockers"][0]
            .as_str()
            .unwrap()
            .contains("nested saved workspace")
    );
    assert!(store.open_workspace(&child.id).is_err());
    assert!(observed.join("nested").is_dir());
}

#[test]
fn missing_nested_workspace_does_not_block_relocating_its_parent() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let saved = workspace(&store, &root.join("saved"));
    let child = workspace(&store, &saved.folder.join("nested"));
    fs::remove_dir(&child.folder).unwrap();
    let observed = root.join("observed");
    fs::rename(&saved.folder, &observed).unwrap();

    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    assert!(review.can_confirm(), "{review:?}");
    store
        .confirm_workspace_relocation(review, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(store.open_workspace(&saved.id).unwrap().folder, observed);
    assert_eq!(
        store.open_workspace(&child.id).unwrap_err().code(),
        "invalid_folder"
    );
}

#[test]
fn case_only_relocation_can_resume_when_the_original_spelling_is_absent() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let data = root.join("data");
    let store = WorkspaceStore::new(data.clone());
    let saved = workspace(&store, &root.join("saved"));
    let aside = root.join("aside");
    let observed = root.join("Saved");
    fs::rename(&saved.folder, &aside).unwrap();
    fs::rename(aside, &observed).unwrap();
    if saved.folder.is_dir() {
        return; // This fixture exercises a case-sensitive filesystem.
    }

    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    assert!(review.can_confirm(), "{review:?}");
    pause_relocation_at(&store, review, "Applying workspace location");
    let restarted = WorkspaceStore::new(data);
    let operations = restarted.list_workspace_relocations().unwrap();
    assert_eq!(operations.len(), 1);
    assert!(operations[0].can_resume);
    restarted
        .resume_workspace_relocation(&operations[0].id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(
        restarted.open_workspace(&saved.id).unwrap().folder,
        observed
    );
    assert!(restarted.list_workspace_relocations().unwrap().is_empty());
}

#[cfg(windows)]
#[test]
fn unicode_case_rename_can_be_rebound_to_its_canonical_spelling() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let saved = workspace(&store, &root.join("báré"));
    let aside = root.join("aside");
    let observed = root.join("BÁRÉ");
    fs::rename(&saved.folder, &aside).unwrap();
    fs::rename(aside, &observed).unwrap();
    if !saved.folder.is_dir() {
        return; // This fixture exercises a case-insensitive filesystem.
    }

    let child = workspace(&store, &observed.join("nested"));
    assert_eq!(
        store.open_workspace(&saved.id).unwrap_err().code(),
        "workspace_changed"
    );
    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    assert!(review.can_confirm(), "{review:?}");
    store
        .confirm_workspace_relocation(review, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(store.open_workspace(&saved.id).unwrap().folder, observed);
    assert_eq!(
        store.open_workspace(&child.id).unwrap().folder,
        child.folder
    );
}

#[test]
#[cfg(windows)]
fn original_workspace_cannot_be_located_beneath_case_aliased_bare_storage() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let store = WorkspaceStore::new(root.join("data"));
    let saved = workspace(&store, &root.join("saved"));
    let storage = root.join("báré");
    fs::create_dir(&storage).unwrap();
    store
        .confirm_bare_storage(store.review_bare_storage(&storage).unwrap())
        .unwrap();
    let aside = root.join("storage-aside");
    let case_alias = root.join("BÁRÉ");
    fs::rename(&storage, &aside).unwrap();
    fs::rename(aside, &case_alias).unwrap();
    let observed = case_alias.join("observed");
    fs::rename(&saved.folder, &observed).unwrap();
    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    let review = serde_json::to_value(review).unwrap();
    assert_eq!(review["identityMatch"], true);
    assert!(
        review["blockers"][0]
            .as_str()
            .is_some_and(|blocker| blocker.contains("bare repository storage"))
    );
}

#[test]
fn review_distinguishes_stale_registration_from_verified_repaired_checkout() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let data = root.join("data");
    let store = WorkspaceStore::new(data.clone());
    let saved = workspace(&store, &root.join("saved"));
    let storage = root.join("storage");
    fs::create_dir(&storage).unwrap();
    store
        .confirm_bare_storage(store.review_bare_storage(&storage).unwrap())
        .unwrap();
    let seed = root.join("seed");
    git(&root, &["init", "-q", "--initial-branch=main", "seed"]);
    fs::write(seed.join("tracked"), b"initial").unwrap();
    git(&seed, &["add", "tracked"]);
    commit(&seed, "initial");
    let cancel = AtomicBool::new(false);
    let clone = store.review_clone(&seed, "api").unwrap();
    store.confirm_clone(clone, &cancel, |_| {}).unwrap();
    let add = store.review_worktree_add(&saved.id, "api", "main").unwrap();
    store.confirm_worktree_add(add, &cancel, |_| {}).unwrap();
    let bare = storage.join("api.git");
    let head = git(&saved.folder.join("api"), &["rev-parse", "HEAD"]);
    let observed = root.join("observed");
    fs::rename(&saved.folder, &observed).unwrap();
    let checkout = observed.join("api");
    let state = fs::read(data.join("state.json")).unwrap();
    let records = git(&bare, &["worktree", "list", "--porcelain"]);
    fs::write(checkout.join("untracked"), b"private work").unwrap();

    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    let review = serde_json::to_value(review).unwrap();
    assert_eq!(review["identityMatch"], true);
    assert_eq!(review["members"][0]["repositoryId"], "api");
    assert_eq!(review["members"][0]["expectedBranch"], "main");
    assert_eq!(review["members"][0]["expectedHead"], head);
    assert_eq!(review["members"][0]["observedHead"], Value::Null);
    assert!(
        !review["members"][0]["blockers"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        review["members"][0]["registrations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|record| record["stale"] == true)
    );
    assert_eq!(git(&bare, &["worktree", "list", "--porcelain"]), records);

    git(&bare, &["worktree", "repair", "../../observed/api"]);
    let repaired = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    let reviewed = serde_json::to_value(&repaired).unwrap();
    assert_eq!(reviewed["members"][0]["observedBranch"], "main");
    assert_eq!(reviewed["members"][0]["observedHead"], head);
    assert_eq!(reviewed["members"][0]["blockers"], Value::Array(Vec::new()));
    assert!(store.revalidate_workspace_relocation(&repaired).is_ok());
    assert_eq!(fs::read(data.join("state.json")).unwrap(), state);
    assert!(store.list_worktree_add_operations().unwrap().is_empty());
    assert_eq!(
        fs::read(checkout.join("untracked")).unwrap(),
        b"private work"
    );

    let index = bare.join("worktrees/api/index");
    let index_aside = index.with_file_name("test-index-aside");
    fs::rename(&index, &index_aside).unwrap();
    let no_index = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    let no_index = serde_json::to_value(no_index).unwrap();
    assert!(
        no_index["members"][0]["blockers"][0]
            .as_str()
            .unwrap()
            .contains("index")
    );
    fs::rename(index_aside, &index).unwrap();

    let good_index = fs::read(&index).unwrap();
    let truncated_index = &good_index[..8];
    fs::write(&index, truncated_index).unwrap();
    let corrupt_index = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    assert_eq!(fs::read(&index).unwrap(), truncated_index);
    fs::write(&index, &good_index).unwrap();

    let redirected = root.join("redirected-checkout");
    fs::create_dir(&redirected).unwrap();
    let common_config = fs::read(bare.join("config")).unwrap();
    git(&bare, &["config", "extensions.worktreeConfig", "true"]);
    git(&checkout, &["config", "--worktree", "core.bare", "false"]);
    git(
        &checkout,
        &[
            "config",
            "--worktree",
            "core.worktree",
            redirected.to_str().unwrap(),
        ],
    );
    assert_eq!(
        fs::canonicalize(git(&checkout, &["rev-parse", "--show-toplevel"])).unwrap(),
        redirected
    );
    let redirected_checkout = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    fs::remove_file(bare.join("worktrees/api/config.worktree")).unwrap();
    fs::write(bare.join("config"), common_config).unwrap();

    let corrupt_index = serde_json::to_value(corrupt_index).unwrap();
    let redirected_checkout = serde_json::to_value(redirected_checkout).unwrap();
    assert!(
        corrupt_index["members"][0]["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason
                .as_str()
                .is_some_and(|reason| reason.contains("index")))
            && !redirected_checkout["members"][0]["blockers"]
                .as_array()
                .unwrap()
                .is_empty(),
        "corrupt index: {corrupt_index}, redirected checkout: {redirected_checkout}"
    );
    assert_eq!(fs::read(data.join("state.json")).unwrap(), state);
    assert!(store.list_workspace_relocations().unwrap().is_empty());

    git(&checkout, &["switch", "-c", "other"]);
    assert_eq!(
        store
            .revalidate_workspace_relocation(&repaired)
            .unwrap_err()
            .code(),
        "workspace_recovery_stale"
    );

    let mut legacy: Value = serde_json::from_slice(&state).unwrap();
    legacy["repositories"]["api"]
        .as_object_mut()
        .unwrap()
        .remove("identity");
    fs::write(
        data.join("state.json"),
        serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();
    let legacy = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    let legacy = serde_json::to_value(legacy).unwrap();
    assert_eq!(legacy["members"][0]["expectedHead"], Value::Null);
    assert!(
        legacy["members"][0]["blockers"][0]
            .as_str()
            .unwrap()
            .contains("no bare directory identity")
    );

    fs::write(data.join("state.json"), state).unwrap();
    git(&checkout, &["switch", "main"]);
    let private_ref = "refs/worktree/relocation-proof";
    git(
        &checkout,
        &["update-ref", "--create-reflog", private_ref, "HEAD"],
    );
    let private_history = git(&checkout, &["reflog", "show", "--format=%H", private_ref]);
    assert_eq!(private_history, head);
    fs::write(checkout.join("tracked"), b"staged change").unwrap();
    git(&checkout, &["add", "tracked"]);
    fs::write(checkout.join("tracked"), b"unstaged change").unwrap();
    let staged_index = fs::read(&index).unwrap();
    let refs = git(&bare, &["show-ref"]);
    let registrations = git(&bare, &["worktree", "list", "--porcelain"]);
    let review = store
        .review_workspace_relocation(&saved.id, &observed)
        .unwrap();
    assert!(review.can_confirm());
    store
        .confirm_workspace_relocation(review, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(store.open_workspace(&saved.id).unwrap().folder, observed);
    assert_eq!(git(&bare, &["show-ref"]), refs);
    assert_eq!(
        git(&checkout, &["reflog", "show", "--format=%H", private_ref]),
        private_history
    );
    assert_eq!(
        git(&bare, &["worktree", "list", "--porcelain"]),
        registrations
    );
    assert_eq!(
        fs::read(checkout.join("untracked")).unwrap(),
        b"private work"
    );
    assert_eq!(fs::read(&index).unwrap(), staged_index);
    assert_eq!(
        fs::read(checkout.join("tracked")).unwrap(),
        b"unstaged change"
    );
    assert!(store.list_workspace_relocations().unwrap().is_empty());
}
