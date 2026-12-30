use bearforge_tauri::{FolderInspection, WorkspaceStore};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};

struct Fixture {
    _temp: tempfile::TempDir,
    store: WorkspaceStore,
    bare: PathBuf,
    source: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let source = root.join("seed");
        git(&root, &["init", "-q", "--initial-branch=main", "seed"]);
        git(
            &source,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "seed",
            ],
        );
        let store = WorkspaceStore::new(root.join("state"));
        let bare = root.join("bare");
        fs::create_dir(&bare).unwrap();
        let review = store.review_bare_storage(&bare).unwrap();
        store.confirm_bare_storage(review).unwrap();
        Self {
            _temp: temp,
            store,
            bare,
            source,
        }
    }
    fn review(&self) -> bearforge_tauri::CloneReview {
        self.store.review_clone(&self.source, "api").unwrap()
    }
    fn pause(&self, phase: &str) -> String {
        let cancelled = AtomicBool::new(false);
        let err = self
            .store
            .confirm_clone(self.review(), &cancelled, |step| {
                if step == phase {
                    cancelled.store(true, Ordering::Release);
                }
            })
            .unwrap_err();
        assert_eq!(err.code(), "clone_cancelled");
        let ops = self.store.list_clone_operations().unwrap();
        assert_eq!(ops.len(), 1);
        assert!(ops[0].can_resume);
        ops[0].id.clone()
    }
    fn root(&self) -> &Path {
        self.bare.parent().unwrap()
    }
}
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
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
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[test]
fn fresh_clone_preserves_remote_head_namespace_and_an_empty_default() {
    for empty in [false, true] {
        let f = Fixture::new();
        let source = f.root().join("other");
        git(f.root(), &["init", "-q", "-b", "release", "other"]);
        if !empty {
            git(
                &source,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "tip",
                ],
            );
            git(&source, &["branch", "HEAD/review"]);
        }
        let review = f.store.review_clone(&source, "other").unwrap();
        f.store
            .confirm_clone(review, &AtomicBool::new(false), |_| {})
            .unwrap();
        let bare = f.bare.join("other.git");
        assert_eq!(git(&bare, &["symbolic-ref", "HEAD"]), "refs/heads/release");
        assert_eq!(
            git(
                &bare,
                &["for-each-ref", "--format=%(refname)", "refs/heads/"]
            ),
            if empty { "" } else { "refs/heads/release" }
        );
        assert_eq!(
            git(
                &bare,
                &["for-each-ref", "--format=%(refname)", "refs/remotes/"]
            ),
            if empty {
                ""
            } else {
                "refs/remotes/origin/HEAD/review\nrefs/remotes/origin/release"
            }
        );
        assert_eq!(
            git(&bare, &["config", "--get-all", "remote.origin.fetch"]),
            "+refs/heads/*:refs/remotes/origin/*"
        );
    }
}

#[test]
fn review_is_read_only_and_confirm_registers_a_real_bare_clone() {
    let f = Fixture::new();
    let registry = f.store.data_dir().join("state.json");
    let before = fs::read(&registry).unwrap();
    let review = f.review();
    assert_eq!(review.destination(), f.bare.join("api.git"));
    assert_eq!(before, fs::read(&registry).unwrap());
    assert!(!f.store.data_dir().join("operations").exists());
    assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 0);
    f.store
        .confirm_clone(review, &AtomicBool::new(false), |_| {})
        .unwrap();
    let dst = f.bare.join("api.git");
    assert_eq!(git(&dst, &["rev-parse", "--is-bare-repository"]), "true");
    assert_eq!(
        git(&f.source, &["rev-parse", "main"]),
        git(&dst, &["rev-parse", "main"])
    );
    assert_eq!(f.store.list_repositories().unwrap()[0].id, "api");
    assert!(f.store.list_clone_operations().unwrap().is_empty());
    assert!(f.store.review_clone(&f.source, "api").is_err());
    assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 1);
}

#[test]
fn advisories_recognize_the_published_clone_by_its_pending_identity() {
    use bearforge_tauri::{AdvisoryKind, AdvisoryScope};

    let f = Fixture::new();
    let cancel = AtomicBool::new(false);
    let scan = || {
        f.store
            .scan_path_advisories(AdvisoryScope::Storage, &cancel)
            .unwrap()
    };
    assert!(scan().advisories.is_empty());
    assert!(!f.store.data_dir().join("operations").exists());
    let id = f.pause("Registering bare repository");
    let journal = f
        .store
        .data_dir()
        .join(format!("operations/pending/{id}.json"));
    let checkpoint = fs::read(&journal).unwrap();
    let owned = scan();
    assert!(owned.advisories.is_empty(), "{owned:?}");
    assert!(!owned.inaccessible, "{owned:?}");

    let destination = f.bare.join("api.git");
    fs::rename(&destination, f.root().join("preserved.git")).unwrap();
    git(f.root(), &["clone", "--bare", "seed", "bare/api.git"]);
    let replacement = scan();
    assert_eq!(replacement.advisories.len(), 1, "{replacement:?}");
    assert_eq!(
        replacement.advisories[0].kind,
        AdvisoryKind::UnregisteredBare
    );
    assert_eq!(replacement.advisories[0].path, destination);
    assert_eq!(fs::read(journal).unwrap(), checkpoint);
}

#[test]
fn rebuild_missing_unused_repository_reuses_saved_origin_and_resumes_publication() {
    let f = Fixture::new();
    let cancel = AtomicBool::new(false);
    git(&f.source, &["branch", "feature"]);
    git(&f.source, &["branch", "-m", "trunk"]);
    f.store.confirm_clone(f.review(), &cancel, |_| {}).unwrap();
    let bare = f.bare.join("api.git");
    assert!(f.store.review_repository_rebuild("api").is_err());
    let saved = f.root().join("saved");
    fs::rename(&bare, &saved).unwrap();
    let catalog = f.store.data_dir().join("state.json");
    let before = fs::read(&catalog).unwrap();
    assert!(f.store.review_clone(&f.source, "api").is_err());
    let review = f.store.review_repository_rebuild("api").unwrap();
    assert_eq!(review.source().as_ref(), f.source.to_string_lossy());
    assert_eq!(review.destination(), bare);
    assert!(!bare.exists());
    assert_eq!(before, fs::read(&catalog).unwrap());
    let pause = AtomicBool::new(false);
    let error = f
        .store
        .confirm_clone(review, &pause, |phase| {
            if phase == "Registering bare repository" {
                pause.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
    assert_eq!(error.code(), "clone_cancelled");
    let pending = f.store.list_clone_operations().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(before, fs::read(&catalog).unwrap());
    let restarted = WorkspaceStore::new(f.store.data_dir().to_owned());
    restarted
        .resume_clone(&pending[0].id, &cancel, |_| {})
        .unwrap();
    assert_ne!(before, fs::read(&catalog).unwrap());
    assert!(restarted.list_clone_operations().unwrap().is_empty());
    let rows = restarted.list_repositories().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].issue.is_none());
    assert_eq!(
        git(
            &bare,
            &["for-each-ref", "--format=%(refname)", "refs/heads"]
        ),
        "refs/heads/trunk"
    );
    assert_eq!(git(&bare, &["symbolic-ref", "HEAD"]), "refs/heads/trunk");
    assert!(saved.join("HEAD").is_file());
}

#[test]
fn rebuild_missing_repository_refuses_a_returning_folder_or_a_linked_workspace() {
    let f = Fixture::new();
    let cancel = AtomicBool::new(false);
    f.store.confirm_clone(f.review(), &cancel, |_| {}).unwrap();
    let bare = f.bare.join("api.git");
    let retained = f.root().join("retained");
    let catalog = f.store.data_dir().join("state.json");
    let before = fs::read(&catalog).unwrap();
    fs::rename(&bare, &retained).unwrap();
    let review = f.store.review_repository_rebuild("api").unwrap();
    fs::rename(&retained, &bare).unwrap();
    assert!(
        f.store
            .confirm_clone(review, &cancel, |_| panic!("clone started"))
            .is_err()
    );
    assert_eq!(before, fs::read(&catalog).unwrap());
    let workspace = f.root().join("work");
    fs::create_dir(&workspace).unwrap();
    let FolderInspection::Empty(folder) = f.store.inspect_folder(&workspace).unwrap() else {
        panic!()
    };
    let id = f.store.create_workspace(folder).unwrap().id;
    let review = f.store.review_worktree_add(&id, "api", "main").unwrap();
    f.store
        .confirm_worktree_add(review, &cancel, |_| {})
        .unwrap();
    let before = fs::read(&catalog).unwrap();
    fs::rename(&bare, &retained).unwrap();
    assert!(f.store.review_repository_rebuild("api").is_err());
    assert_eq!(before, fs::read(&catalog).unwrap());
    assert!(workspace.join("api/.git").is_file() && !bare.exists());
    assert!(f.store.list_clone_operations().unwrap().is_empty());
}

#[test]
fn library_reports_missing_and_replaced_managed_bare_without_writes() {
    let f = Fixture::new();
    f.store
        .confirm_clone(f.review(), &AtomicBool::new(false), |_| {})
        .unwrap();
    let bare = f.bare.join("api.git");
    let retained = f.root().join("original");
    let state = f.store.data_dir().join("state.json");
    let catalog = fs::read(&state).unwrap();
    let original_tip = git(&bare, &["rev-parse", "main"]);
    let assert_issue = |asset: &str, kind: &str, path: &Path| {
        let rows = serde_json::to_value(f.store.list_repositories().unwrap()).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["id"], "api");
        assert_eq!(rows[0]["issue"]["asset"], asset);
        assert_eq!(rows[0]["issue"]["kind"], kind);
        assert_eq!(rows[0]["issue"]["path"], serde_json::json!(path));
    };

    fs::rename(&bare, &retained).unwrap();
    assert_issue("bare", "missing", &bare);
    git(f.root(), &["clone", "--bare", "seed", "bare/api.git"]);
    assert_issue("bare", "replaced", &bare);
    assert_eq!(git(&bare, &["rev-parse", "main"]), original_tip);
    fs::rename(&bare, f.root().join("replacement")).unwrap();
    fs::rename(&retained, &bare).unwrap();

    let moved_storage = f.root().join("storage-moved");
    fs::rename(&f.bare, &moved_storage).unwrap();
    assert_issue("storage", "missing", &f.bare);
    fs::rename(moved_storage, &f.bare).unwrap();
    let rows = serde_json::to_value(f.store.list_repositories().unwrap()).unwrap();
    assert!(rows[0].get("issue").is_none());
    assert_eq!(fs::read(state).unwrap(), catalog);
    assert_eq!(git(&bare, &["rev-parse", "main"]), original_tip);
    assert!(f.store.list_clone_operations().unwrap().is_empty());
}

#[test]
fn clone_review_explains_an_unregistered_bare_destination_without_writes() {
    let f = Fixture::new();
    let storage = f.bare.canonicalize().unwrap();
    let occupied = storage.join("api.git");
    git(f.root(), &["clone", "--bare", "seed", "bare/api.git"]);
    let tip = git(&occupied, &["rev-parse", "main"]);
    let config = fs::read(occupied.join("config")).unwrap();
    let state_path = f.store.data_dir().join("state.json");
    let state = fs::read(&state_path).unwrap();

    let error = f.store.review_clone(&f.source, "api").err().unwrap();
    let message = error.to_string();
    assert_eq!(error.code(), "clone_conflict");
    assert!(
        message.contains(occupied.to_string_lossy().as_ref()),
        "{message}"
    );
    assert!(
        message.contains("Unregistered bare repository"),
        "{message}"
    );
    assert!(message.contains("Local folder"), "{message}");

    let ordinary = storage.join("ordinary.git");
    fs::create_dir(&ordinary).unwrap();
    let error = f.store.review_clone(&f.source, "ordinary").err().unwrap();
    let message = error.to_string();
    assert_eq!(error.code(), "clone_conflict");
    assert!(
        message.contains(ordinary.to_string_lossy().as_ref()),
        "{message}"
    );
    assert!(
        !message.contains("Unregistered bare repository"),
        "{message}"
    );
    assert_eq!(git(&occupied, &["rev-parse", "main"]), tip);
    assert_eq!(fs::read(occupied.join("config")).unwrap(), config);
    assert_eq!(fs::read(state_path).unwrap(), state);
    assert!(f.store.list_repositories().unwrap().is_empty());
    assert!(f.store.list_clone_operations().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn clone_review_uses_the_generic_conflict_for_linked_refs() {
    let f = Fixture::new();
    let occupied = f.bare.join("api.git");
    git(f.root(), &["clone", "--bare", "seed", "bare/api.git"]);
    let external_refs = f.root().join("external-refs");
    let refs = occupied.join("refs");
    fs::rename(&refs, &external_refs).unwrap();
    std::os::unix::fs::symlink(&external_refs, &refs).unwrap();
    let state_path = f.store.data_dir().join("state.json");
    let state = fs::read(&state_path).unwrap();

    let error = f.store.review_clone(&f.source, "api").unwrap_err();
    assert_eq!(error.code(), "clone_conflict");
    let message = error.to_string();
    assert!(message.contains("occupied"), "{message}");
    assert!(
        !message.contains("Unregistered bare repository"),
        "{message}"
    );
    assert_eq!(fs::read_link(refs).unwrap(), external_refs);
    assert_eq!(fs::read(state_path).unwrap(), state);
    assert!(f.store.list_clone_operations().unwrap().is_empty());
}

#[test]
fn refuses_invalid_inputs_stale_reviews_and_an_occupied_destination() {
    let f = Fixture::new();
    assert!(f.store.review_clone(&f.source, "../escape").is_err());
    assert!(f.store.review_clone(f.root(), "api").is_err());
    let review = f.review();
    let other = f.root().join("workspace");
    fs::create_dir(&other).unwrap();
    let FolderInspection::Empty(create) = f.store.inspect_folder(&other).unwrap() else {
        panic!()
    };
    f.store.create_workspace(create).unwrap();
    assert!(
        f.store
            .confirm_clone(review, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    let review = f.review();
    let occupied = f.bare.join("api.git");
    fs::create_dir(&occupied).unwrap();
    fs::write(occupied.join("keep"), "user data").unwrap();
    let error = f
        .store
        .confirm_clone(review, &AtomicBool::new(false), |_| {})
        .unwrap_err();
    assert_eq!(error.code(), "clone_conflict");
    assert!(
        error
            .to_string()
            .contains(occupied.to_string_lossy().as_ref())
    );
    assert_eq!(fs::read(occupied.join("keep")).unwrap(), b"user data");
    assert!(f.store.list_clone_operations().unwrap().is_empty());
    assert!(f.store.list_repositories().unwrap().is_empty());
}

#[test]
fn resumes_an_interrupted_stage_and_handles_publication_idempotently() {
    for phase in [
        "Cloning into staging",
        "Verifying staged clone",
        "Registering bare repository",
        "Finishing operation",
    ] {
        let f = Fixture::new();
        let id = f.pause(phase);
        let fresh = WorkspaceStore::new(f.store.data_dir().to_owned());
        fresh
            .resume_clone(&id, &AtomicBool::new(false), |_| {})
            .unwrap();
        assert!(fresh.list_clone_operations().unwrap().is_empty());
        assert_eq!(fresh.list_repositories().unwrap().len(), 1);
        assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 1);
    }
}

#[test]
fn retry_retains_interrupted_staging_with_unverified_files() {
    let f = Fixture::new();
    let id = f.pause("Cloning into staging");
    let old = fs::read_dir(&f.bare)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(old.join("unverified"), b"keep").unwrap();
    let warned = AtomicBool::new(false);
    f.store
        .resume_clone(&id, &AtomicBool::new(false), |step| {
            if step.starts_with("Retaining interrupted staging")
                && step.contains(old.file_name().unwrap().to_str().unwrap())
            {
                warned.store(true, Ordering::Release);
            }
        })
        .unwrap();
    assert_eq!(fs::read(old.join("unverified")).unwrap(), b"keep");
    assert!(warned.load(Ordering::Acquire));
    assert!(!f.bare.join("api.git/unverified").exists());
    assert!(f.store.list_clone_operations().unwrap().is_empty());
}

#[test]
fn replaced_clone_source_still_offers_abandon_after_restart() {
    let f = Fixture::new();
    let id = f.pause("Cloning into staging");
    fs::rename(&f.source, f.root().join("original-source")).unwrap();
    git(f.root(), &["init", "--bare", "seed"]);
    let restarted = WorkspaceStore::new(f.store.data_dir().to_owned());
    assert!(
        restarted
            .resume_clone(&id, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    let pending = serde_json::to_value(restarted.list_clone_operations().unwrap()).unwrap();
    assert_eq!(pending[0]["canAbandon"], true);
    let stage = fs::read_dir(&f.bare)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let journal = f
        .store
        .data_dir()
        .join("operations/pending")
        .join(format!("{id}.json"));
    let before = fs::read(&journal).unwrap();
    let registry = f.store.data_dir().join("state.json");
    let catalog = fs::read(&registry).unwrap();
    fs::write(stage.join("partial"), b"keep").unwrap();
    let review = restarted.review_clone_abandon(&id).unwrap();
    assert_eq!(review.details().staging.as_ref(), Some(&stage));
    assert_eq!(review.details().destination, f.bare.join("api.git"));
    assert_eq!(review.details().source, f.source.to_str().unwrap());
    assert_eq!(fs::read(&journal).unwrap(), before);
    drop(review);
    assert!(restarted.review_clone(&f.source, "other").is_err());
    let retained = restarted
        .confirm_clone_abandon(restarted.review_clone_abandon(&id).unwrap())
        .unwrap();
    assert_eq!(retained.as_slice(), std::slice::from_ref(&stage));
    assert_eq!(fs::read(stage.join("partial")).unwrap(), b"keep");
    assert_eq!(fs::read(registry).unwrap(), catalog);
    assert!(!journal.exists());
    restarted
        .confirm_clone(
            restarted
                .review_clone(&f.root().join("original-source"), "other")
                .unwrap(),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
}

#[test]
fn abandon_observes_a_foreign_file_at_the_destination_and_preserves_it() {
    let f = Fixture::new();
    let id = f.pause("Cloning into staging");
    let dest = f.bare.join("api.git");
    fs::write(&dest, b"keep file").unwrap();
    let review = f.store.review_clone_abandon(&id).unwrap();
    assert!(review.details().destination_present);
    fs::rename(&dest, f.root().join("original-file")).unwrap();
    fs::write(&dest, b"keep file").unwrap();
    assert!(f.store.confirm_clone_abandon(review).is_err());
    let retained = f
        .store
        .confirm_clone_abandon(f.store.review_clone_abandon(&id).unwrap())
        .unwrap();
    assert!(retained.contains(&dest));
    assert_eq!(fs::read(dest).unwrap(), b"keep file");
}

#[test]
fn old_planned_clone_can_be_abandoned_without_staging_or_an_available_source() {
    let f = Fixture::new();
    let id = f.pause("Cloning into staging");
    let path = f
        .store
        .data_dir()
        .join("operations/pending")
        .join(format!("{id}.json"));
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["phase"] = serde_json::json!({"kind":"planned"});
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    fs::rename(&f.source, f.root().join("moved-source")).unwrap();
    let review = f.store.review_clone_abandon(&id).unwrap();
    assert!(review.details().staging.is_none());
    let paths = f.store.confirm_clone_abandon(review).unwrap();
    assert!(paths.is_empty());
    assert_eq!(
        fs::read_dir(&f.bare).unwrap().count(),
        1,
        "unrecorded folder preserved"
    );
    assert!(!path.exists());
}

#[test]
fn abandon_preserves_verified_staging_published_clone_and_registration() {
    for phase in [
        "Publishing bare repository",
        "Registering bare repository",
        "Finishing operation",
    ] {
        let f = Fixture::new();
        let id = f.pause(phase);
        let store = WorkspaceStore::new(f.store.data_dir().to_owned());
        let registry = store.data_dir().join("state.json");
        let before = fs::read(&registry).unwrap();
        let directory = fs::read_dir(&f.bare)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        git(&directory, &["branch", "keep-history"]);
        fs::write(directory.join("local-work"), b"preserve").unwrap();
        let review = store.review_clone_abandon(&id).unwrap();
        assert_eq!(review.details().registered, phase == "Finishing operation");
        let paths = store.confirm_clone_abandon(review).unwrap();
        assert_eq!(paths.as_slice(), std::slice::from_ref(&directory));
        assert_eq!(fs::read(registry).unwrap(), before);
        assert_eq!(fs::read(directory.join("local-work")).unwrap(), b"preserve");
        assert_eq!(
            git(&directory, &["rev-parse", "keep-history"]),
            git(&f.source, &["rev-parse", "HEAD"])
        );
        assert!(store.list_clone_operations().unwrap().is_empty());
    }
}

#[test]
fn confirming_abandon_refuses_active_and_stale_reviews_even_with_the_same_ready_journal() {
    let f = Fixture::new();
    let id = f.pause("Publishing bare repository");
    let mut stale = f.store.review_clone_abandon(&id).unwrap();
    let journal = f
        .store
        .data_dir()
        .join("operations/pending")
        .join(format!("{id}.json"));
    let before = fs::read(&journal).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(f.store.data_dir().join("mutation.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let error = f.store.confirm_clone_abandon(stale).unwrap_err();
    assert_eq!(error.code(), "registry_busy");
    assert_eq!(fs::read(&journal).unwrap(), before);
    drop(lock);
    for phase in ["Registering bare repository", "Finishing operation"] {
        stale = f.store.review_clone_abandon(&id).unwrap();
        let cancel = AtomicBool::new(false);
        f.store
            .resume_clone(&id, &cancel, |step| {
                if step == phase {
                    cancel.store(true, Ordering::Release);
                }
            })
            .unwrap_err();
        assert_eq!(fs::read(&journal).unwrap(), before);
        assert!(f.store.confirm_clone_abandon(stale).is_err());
        assert_eq!(fs::read(&journal).unwrap(), before);
    }
    stale = f.store.review_clone_abandon(&id).unwrap();
    f.store
        .resume_clone(&id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(f.store.confirm_clone_abandon(stale).is_err());
    assert_eq!(f.store.list_repositories().unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn abandon_refuses_a_journal_whose_interrupted_child_could_still_be_writing() {
    let f = Fixture::new();
    let id = f.pause("Cloning into staging");
    let stale = f.store.review_clone_abandon(&id).unwrap();
    let path = f
        .store
        .data_dir()
        .join("operations/pending")
        .join(format!("{id}.json"));
    let mut journal: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    journal["phase"]["child_running"] = true.into();
    let bytes = serde_json::to_vec(&journal).unwrap();
    fs::write(&path, &bytes).unwrap();
    assert!(f.store.review_clone_abandon(&id).is_err());
    assert!(f.store.confirm_clone_abandon(stale).is_err());
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn refuses_to_register_a_replacement_of_an_already_published_clone() {
    let f = Fixture::new();
    let id = f.pause("Registering bare repository");
    let dest = f.bare.join("api.git");
    fs::rename(&dest, f.root().join("original")).unwrap();
    git(f.root(), &["clone", "--bare", "seed", "bare/api.git"]);
    assert!(
        f.store
            .resume_clone(&id, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert!(f.store.list_repositories().unwrap().is_empty());
    assert!(dest.exists());
}

#[test]
fn unknown_journal_allows_inspection_and_blocks_new_workspace_and_clone() {
    let f = Fixture::new();
    let review = f.review();
    let pending = f.store.data_dir().join("operations/pending");
    fs::create_dir_all(&pending).unwrap();
    fs::write(pending.join("foreign.json"), b"unreadable").unwrap();
    let rows = f.store.list_clone_operations().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].can_resume);
    assert!(
        f.store
            .confirm_clone(review, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    let workspace = f.root().join("work");
    fs::create_dir(&workspace).unwrap();
    let FolderInspection::Empty(create) = f.store.inspect_folder(&workspace).unwrap() else {
        panic!()
    };
    assert!(f.store.create_workspace(create).is_err());
    assert_eq!(
        fs::read(pending.join("foreign.json")).unwrap(),
        b"unreadable"
    );
}

#[test]
fn confirmation_rejects_replaced_source_repository_metadata_or_storage() {
    for replaced in ["source", "metadata", "storage"] {
        let f = Fixture::new();
        let review = f.review();
        match replaced {
            "source" => {
                fs::rename(&f.source, f.root().join("keep")).unwrap();
                git(f.root(), &["init", "--bare", "seed"]);
            }
            "metadata" => {
                fs::rename(f.source.join(".git"), f.root().join("original.git")).unwrap();
                git(&f.source, &["init"]);
            }
            _ => {
                fs::rename(&f.bare, f.root().join("old-store")).unwrap();
                fs::create_dir(&f.bare).unwrap();
            }
        }
        assert!(
            f.store
                .confirm_clone(review, &AtomicBool::new(false), |_| {})
                .is_err()
        );
        assert!(f.store.list_clone_operations().unwrap().is_empty());
        assert!(f.store.list_repositories().unwrap().is_empty());
    }
}

#[test]
fn a_new_folder_at_publication_is_preserved_and_resume_can_retry() {
    let f = Fixture::new();
    let destination = f.bare.join("api.git");
    let err = f
        .store
        .confirm_clone(f.review(), &AtomicBool::new(false), |phase| {
            if phase == "Publishing bare repository" {
                fs::create_dir(&destination).unwrap();
                fs::write(destination.join("user-file"), b"keep").unwrap();
            }
        })
        .unwrap_err();
    assert!(!err.to_string().is_empty());
    assert_eq!(fs::read(destination.join("user-file")).unwrap(), b"keep");
    assert!(f.store.list_repositories().unwrap().is_empty());
    fs::rename(destination, f.root().join("foreign")).unwrap();
    let id = f.store.list_clone_operations().unwrap()[0].id.clone();
    f.store
        .resume_clone(&id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(f.store.list_repositories().unwrap().len(), 1);
}

#[test]
fn an_existing_bare_clone_can_source_a_second_clone_and_its_recovery() {
    let f = Fixture::new();
    f.store
        .confirm_clone(f.review(), &AtomicBool::new(false), |_| {})
        .unwrap();
    let review = f
        .store
        .review_clone(&f.bare.join("api.git"), "second")
        .unwrap();
    let flag = AtomicBool::new(false);
    f.store
        .confirm_clone(review, &flag, |phase| {
            if phase == "Publishing bare repository" {
                flag.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
    let ops = f.store.list_clone_operations().unwrap();
    assert!(ops[0].can_resume);
    f.store
        .resume_clone(&ops[0].id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(f.store.list_repositories().unwrap().len(), 2);
}

#[test]
fn publication_and_registration_recovery_finish_without_the_original_source() {
    for phase in ["Publishing bare repository", "Registering bare repository"] {
        let f = Fixture::new();
        let id = f.pause(phase);
        fs::rename(&f.source, f.root().join("source-moved")).unwrap();
        f.store
            .resume_clone(&id, &AtomicBool::new(false), |_| {})
            .unwrap();
        assert_eq!(f.store.list_repositories().unwrap().len(), 1);
    }
}

#[test]
fn a_failed_git_transfer_keeps_a_retryable_record_and_preserves_source() {
    let f = Fixture::new();
    let review = f.review();
    // Keep a valid Git root but let upload-pack encounter a missing referenced object.
    let reference = f.source.join(".git/refs/heads/main");
    let original = fs::read(&reference).unwrap();
    fs::write(&reference, b"1111111111111111111111111111111111111111\n").unwrap();
    assert!(
        f.store
            .confirm_clone(review, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert!(!f.bare.join("api.git").exists());
    assert!(f.store.list_repositories().unwrap().is_empty());
    assert_eq!(
        fs::read(&reference).unwrap(),
        b"1111111111111111111111111111111111111111\n"
    );
    fs::write(reference, original).unwrap();
    let id = f.store.list_clone_operations().unwrap()[0].id.clone();
    f.store
        .resume_clone(&id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(f.store.list_repositories().unwrap().len(), 1);
}

#[test]
fn missing_storage_and_preconfirmation_cancellation_have_no_effects() {
    let f = Fixture::new();
    assert!(
        WorkspaceStore::new(f.root().join("fresh"))
            .review_clone(&f.source, "api")
            .is_err()
    );
    assert!(!f.root().join("fresh").exists());
    assert!(
        f.store
            .confirm_clone(f.review(), &AtomicBool::new(true), |_| {})
            .is_err()
    );
    assert!(!f.store.data_dir().join("operations").exists());
    assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn an_interrupted_git_writer_cannot_modify_the_stage_used_for_recovery() {
    let f = Fixture::new();
    let id = f.pause("Cloning into staging");
    let path = f
        .store
        .data_dir()
        .join("operations/pending")
        .join(format!("{id}.json"));
    let mut journal: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    journal["phase"]["child_running"] = true.into();
    let old = f
        .bare
        .join(journal["phase"]["stage"]["name"].as_str().unwrap());
    fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();
    fs::write(old.join("unfinished"), "old writer").unwrap();
    f.store
        .resume_clone(&id, &AtomicBool::new(false), |phase| {
            if phase == "Publishing bare repository" {
                fs::write(old.join("late-write"), "still running").unwrap();
            }
        })
        .unwrap();
    assert_eq!(fs::read(old.join("unfinished")).unwrap(), b"old writer");
    assert!(!f.bare.join("api.git/late-write").exists());
    assert!(f.store.list_clone_operations().unwrap().is_empty());
}

#[test]
fn remote_review_and_pause_preserve_the_exact_url_without_contacting_the_host() {
    for url in [
        "https://example.invalid/team/api.git",
        "git@example.invalid:team/api.git",
        "ssh://git@example.invalid:2222/team/api.git",
    ] {
        let f = Fixture::new();
        let review = f.store.review_remote_clone(url, "api").unwrap();
        assert_eq!(review.source(), url);
        assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 0);
        assert!(f.store.list_clone_operations().unwrap().is_empty());
        let stop = AtomicBool::new(false);
        f.store
            .confirm_clone(review, &stop, |phase| {
                if phase == "Cloning into staging" {
                    stop.store(true, Ordering::Release);
                }
            })
            .unwrap_err();
        let restarted = WorkspaceStore::new(f.store.data_dir().to_owned());
        let pending = restarted.list_clone_operations().unwrap();
        let saved = serde_json::to_value(&pending[0]).unwrap();
        assert_eq!(saved["sourceKind"], "remote");
        assert_eq!(saved["source"], url);
        assert_eq!(saved["canResume"], true);
    }
}

#[test]
fn recovery_refuses_a_remote_record_with_an_unsafe_source_before_display_or_git() {
    let f = Fixture::new();
    let id = f.pause("Cloning into staging");
    let path = f
        .store
        .data_dir()
        .join("operations/pending")
        .join(format!("{id}.json"));
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["source"] =
        serde_json::json!({"url":"https://user:example-credential@example.invalid/team/api"});
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    let pending = f.store.list_clone_operations().unwrap();
    assert!(!pending[0].can_resume);
    assert!(!pending[0].can_abandon);
    assert!(f.store.review_clone_abandon(&id).is_err());
    assert!(
        !serde_json::to_string(&pending)
            .unwrap()
            .contains("example-credential")
    );
    assert!(
        f.store
            .resume_clone(&id, &AtomicBool::new(false), |_| {})
            .is_err()
    );
}

#[test]
fn an_unreachable_remote_can_be_corrected_after_a_clean_git_failure() {
    let f = Fixture::new();
    // Reserve the port without accepting connections. Close it before transfer.
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("https://127.0.0.1:{port}/team/missing.git");
    let review = f.store.review_remote_clone(&url, "api").unwrap();
    let error = f
        .store
        .confirm_clone(review, &AtomicBool::new(false), |_| {})
        .unwrap_err();
    assert_eq!(error.code(), "clone_git");
    assert!(f.store.list_clone_operations().unwrap().is_empty());
    assert!(f.store.list_repositories().unwrap().is_empty());
    assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 0);
    assert!(
        f.store
            .review_remote_clone("git@example.invalid:team/api.git", "api")
            .is_ok()
    );
}

#[test]
fn ready_clone_rechecks_reviewed_refs_and_tracking_before_registration() {
    for change in ["additional branch", "symbolic HEAD", "upstream"] {
        let f = Fixture::new();
        let id = f.pause("Publishing bare repository");
        let pending = f
            .store
            .data_dir()
            .join(format!("operations/pending/{id}.json"));
        let before = fs::read(&pending).unwrap();
        let record: serde_json::Value = serde_json::from_slice(&before).unwrap();
        let stage = f
            .bare
            .join(record["phase"]["stage"]["name"].as_str().unwrap());
        match change {
            "additional branch" => git(&stage, &["branch", "injected"]),
            "symbolic HEAD" => git(&stage, &["symbolic-ref", "HEAD", "refs/heads/other"]),
            _ => git(
                &stage,
                &["config", "--add", "branch.main.merge", "refs/heads/another"],
            ),
        };
        let result = f.store.resume_clone(&id, &AtomicBool::new(false), |_| {});
        assert!(result.is_err(), "{change}");
        assert!(stage.exists() && !f.bare.join("api.git").exists());
        assert_eq!(fs::read(&pending).unwrap(), before);
        assert!(f.store.list_repositories().unwrap().is_empty());
    }
}

#[test]
fn registration_rechecks_the_published_origin_after_the_last_progress_update() {
    let f = Fixture::new();
    let registry = fs::read(f.store.data_dir().join("state.json")).unwrap();
    let published = f.bare.join("api.git");
    let result = f
        .store
        .confirm_clone(f.review(), &AtomicBool::new(false), |step| {
            if step == "Registering bare repository" {
                git(
                    &published,
                    &[
                        "config",
                        "remote.origin.url",
                        "https://example.invalid/wrong.git",
                    ],
                );
            }
        });
    assert!(result.is_err());
    assert_eq!(
        git(&published, &["config", "remote.origin.url"]),
        "https://example.invalid/wrong.git"
    );
    assert_eq!(
        registry,
        fs::read(f.store.data_dir().join("state.json")).unwrap()
    );
    assert_eq!(f.store.list_clone_operations().unwrap().len(), 1);
}

#[test]
fn ready_remote_clone_can_be_registered_offline_after_restart() {
    for url in [
        "https://example.invalid/team/api.git",
        "git@example.invalid:team/api.git",
    ] {
        let f = Fixture::new();
        let id = f.pause("Publishing bare repository");
        let path = f
            .store
            .data_dir()
            .join("operations/pending")
            .join(format!("{id}.json"));
        let mut record: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let stage = f
            .bare
            .join(record["phase"]["stage"]["name"].as_str().unwrap());
        git(&stage, &["config", "remote.origin.url", url]);
        record["source"] = serde_json::json!({ "url": url });
        fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
        let restarted = WorkspaceStore::new(f.store.data_dir().to_owned());
        restarted
            .resume_clone(&id, &AtomicBool::new(false), |_| {})
            .unwrap();
        let destination = f.bare.join("api.git");
        assert_eq!(git(&destination, &["config", "remote.origin.url"]), url);
        assert_eq!(
            git(&destination, &["rev-parse", "main"]),
            git(&f.source, &["rev-parse", "main"])
        );
        assert!(restarted.list_clone_operations().unwrap().is_empty());
        let registry: serde_json::Value =
            serde_json::from_slice(&fs::read(f.store.data_dir().join("state.json")).unwrap())
                .unwrap();
        assert_eq!(registry["repositories"]["api"]["origin"], url);
    }
}

#[path = "support/catalog.rs"]
mod catalog_capacity;

#[test]
fn catalog_capacity_is_checked_at_clone_review_before_any_effects() {
    let f = Fixture::new();
    catalog_capacity::fill_catalog(f.store.data_dir(), 5);
    let before = fs::read(f.store.data_dir().join("state.json")).unwrap();
    let err = f.store.review_clone(&f.source, "api").unwrap_err();
    assert_eq!(err.code(), "registry_capacity");
    assert_eq!(
        fs::read(f.store.data_dir().join("state.json")).unwrap(),
        before
    );
    assert_eq!(fs::read_dir(&f.bare).unwrap().count(), 0);
    assert!(f.store.list_clone_operations().unwrap().is_empty());
}

#[test]
fn catalog_capacity_recovery_preserves_published_clone_and_unblocks_the_app() {
    let f = Fixture::new();
    let cancel = AtomicBool::new(false);
    f.store
        .confirm_clone(
            f.store.review_clone(&f.source, "other").unwrap(),
            &cancel,
            |_| {},
        )
        .unwrap();
    let path = f.root().join("workspace");
    fs::create_dir(&path).unwrap();
    let FolderInspection::Empty(create) = f.store.inspect_folder(&path).unwrap() else {
        panic!()
    };
    let workspace = f.store.create_workspace(create).unwrap();
    let id = f.pause("Registering bare repository");
    let destination = f.bare.join("api.git");
    git(&destination, &["branch", "keep-my-history"]);
    catalog_capacity::fill_catalog(f.store.data_dir(), 96);
    let err = f
        .store
        .resume_clone(&id, &AtomicBool::new(false), |_| {})
        .unwrap_err();
    assert_eq!(err.code(), "registry_capacity");
    assert!(err.to_string().contains("api.git"), "{err}");
    assert!(f.store.list_clone_operations().unwrap().is_empty());
    assert!(
        !f.store
            .list_repositories()
            .unwrap()
            .iter()
            .any(|r| r.id == "api")
    );
    assert_eq!(
        git(&destination, &["rev-parse", "keep-my-history"]),
        git(&f.source, &["rev-parse", "HEAD"])
    );
    let add = f
        .store
        .review_worktree_add(&workspace.id, "other", "main")
        .unwrap();
    f.store.confirm_worktree_add(add, &cancel, |_| {}).unwrap();
    assert_eq!(
        git(&path.join("other"), &["rev-parse", "HEAD"]),
        git(&f.source, &["rev-parse", "HEAD"])
    );
}

#[test]
fn catalog_capacity_is_checked_before_adding_a_worktree() {
    let f = Fixture::new();
    f.store
        .confirm_clone(f.review(), &AtomicBool::new(false), |_| {})
        .unwrap();
    let path = f.root().join("workspace");
    fs::create_dir(&path).unwrap();
    let FolderInspection::Empty(create) = f.store.inspect_folder(&path).unwrap() else {
        panic!()
    };
    let workspace = f.store.create_workspace(create).unwrap();
    catalog_capacity::fill_catalog(f.store.data_dir(), 5);
    let err = f
        .store
        .review_worktree_add(&workspace.id, "api", "main")
        .unwrap_err();
    assert_eq!(err.code(), "registry_capacity");
    assert!(f.store.list_worktree_add_operations().unwrap().is_empty());
    assert!(!path.join("api").exists());
}

#[test]
fn catalog_capacity_recovery_of_old_add_keeps_work_and_releases_the_journal() {
    let f = Fixture::new();
    f.store
        .confirm_clone(f.review(), &AtomicBool::new(false), |_| {})
        .unwrap();
    let workspace_path = f.root().join("workspace");
    fs::create_dir(&workspace_path).unwrap();
    let FolderInspection::Empty(create) = f.store.inspect_folder(&workspace_path).unwrap() else {
        panic!()
    };
    let workspace = f.store.create_workspace(create).unwrap();
    let add = f
        .store
        .review_worktree_add(&workspace.id, "api", "main")
        .unwrap();
    let pause = AtomicBool::new(false);
    f.store
        .confirm_worktree_add(add, &pause, |step| {
            if step == "Registering workspace member" {
                pause.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
    let id = f.store.list_worktree_add_operations().unwrap()[0]
        .id
        .clone();
    let checkout = workspace_path.join("api");
    fs::write(checkout.join("local-work"), b"retain").unwrap();
    catalog_capacity::fill_catalog(f.store.data_dir(), 5);
    let error = f
        .store
        .resume_worktree_add(&id, &AtomicBool::new(false), |_| {})
        .unwrap_err();
    assert_eq!(error.code(), "registry_capacity");
    assert!(error.to_string().contains("workspace"), "{error}");
    assert!(f.store.list_worktree_add_operations().unwrap().is_empty());
    assert!(
        f.store
            .workspace_with_members(&workspace.id)
            .unwrap()
            .1
            .is_empty()
    );
    assert_eq!(fs::read(checkout.join("local-work")).unwrap(), b"retain");
    assert_eq!(git(&checkout, &["branch", "--show-current"]), "main");
}

#[test]
fn catalog_capacity_stops_an_old_interrupted_stage_before_restarting_git() {
    let f = Fixture::new();
    let id = f.pause("Cloning into staging");
    let stage = fs::read_dir(&f.bare)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let marker = stage.join("partial-content");
    fs::write(&marker, b"preserved").unwrap();
    catalog_capacity::fill_catalog(f.store.data_dir(), 5);
    let err = f
        .store
        .resume_clone(&id, &AtomicBool::new(false), |_| {
            panic!("restarted Git despite a full catalog")
        })
        .unwrap_err();
    assert_eq!(err.code(), "registry_capacity");
    assert!(
        err.to_string()
            .contains(stage.file_name().unwrap().to_str().unwrap())
    );
    assert_eq!(fs::read(marker).unwrap(), b"preserved");
    assert!(!f.bare.join("api.git").exists());
    assert!(f.store.list_clone_operations().unwrap().is_empty());
}
