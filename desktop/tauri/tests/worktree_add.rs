use bearforge_tauri::{FolderInspection, RowStatus, WorkspaceStore};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicBool, Ordering},
};

fn command(folder: &Path, args: &[&str]) -> Output {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    command
        .arg("-C")
        .arg(folder)
        .args([
            "-c",
            "user.name=M5 Test",
            "-c",
            "user.email=m5@example.invalid",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap()
}

fn git(folder: &Path, args: &[&str]) -> String {
    let out = command(folder, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn register_folder(store: &WorkspaceStore, path: &Path) -> String {
    fs::create_dir(path).unwrap();
    let FolderInspection::Empty(review) = store.inspect_folder(path).unwrap() else {
        panic!("expected an empty workspace")
    };
    store.create_workspace(review).unwrap().id
}

struct Setup {
    _temp: tempfile::TempDir,
    root: PathBuf,
    seed: PathBuf,
    bare: PathBuf,
    workspace: PathBuf,
    id: String,
    store: WorkspaceStore,
}

impl Setup {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        git(&root, &["init", "-q", "--initial-branch=main", "seed"]);
        let seed = root.join("seed");
        fs::write(seed.join("tracked.txt"), "seed").unwrap();
        git(&seed, &["add", "tracked.txt"]);
        git(&seed, &["commit", "-qm", "seed"]);
        let store = WorkspaceStore::new(root.join("app-data"));
        let workspace = root.join("Example workspace");
        let id = register_folder(&store, &workspace);
        let storage = root.join("Bare storage");
        fs::create_dir(&storage).unwrap();
        store
            .confirm_bare_storage(store.review_bare_storage(&storage).unwrap())
            .unwrap();
        let clone = store.review_clone(&seed, "api").unwrap();
        store
            .confirm_clone(clone, &AtomicBool::new(false), |_| {})
            .unwrap();
        Self {
            _temp: temp,
            root,
            seed,
            bare: storage.join("api.git"),
            workspace,
            id,
            store,
        }
    }

    fn origin_branch(&self, branch: &str) -> String {
        git(&self.seed, &["checkout", "-qb", branch]);
        fs::write(self.seed.join("origin.txt"), "origin only").unwrap();
        git(&self.seed, &["add", "origin.txt"]);
        git(&self.seed, &["commit", "-qm", "new origin tip"]);
        git(&self.seed, &["rev-parse", "HEAD"])
    }

    fn review(&self, branch: &str) -> bearforge_tauri::WorktreeAddReview {
        self.store
            .review_worktree_add(&self.id, "api", branch)
            .unwrap()
    }

    fn confirm(&self, review: bearforge_tauri::WorktreeAddReview) {
        self.store
            .confirm_worktree_add(review, &AtomicBool::new(false), |_| {})
            .unwrap();
    }

    fn registry(&self) -> Vec<u8> {
        fs::read(self.store.data_dir().join("state.json")).unwrap()
    }

    fn pending(&self) -> Vec<bearforge_tauri::WorktreeAddOperation> {
        self.store.list_worktree_add_operations().unwrap()
    }

    fn pause(&self, branch: &str, when: &str) -> String {
        let stop = AtomicBool::new(false);
        let result = self
            .store
            .confirm_worktree_add(self.review(branch), &stop, |phase| {
                if phase == when {
                    stop.store(true, Ordering::Release);
                }
            });
        assert!(stop.load(Ordering::Acquire), "phase {when} never reported");
        assert!(result.is_err());
        let ops = self.pending();
        assert_eq!(ops.len(), 1);
        assert!(ops[0].can_resume);
        assert!(self.store.list_clone_operations().unwrap().is_empty());
        ops[0].id.clone()
    }
}

#[test]
fn archive_blocked_add_keeps_worktree_and_edits_and_rejects_replaced_checkpoint() {
    let f = Setup::new();
    let id = f.pause("main", "Registering workspace member");
    let checkout = f.workspace.join("api");
    fs::write(checkout.join("notes.txt"), b"keep me").unwrap();
    let refs = git(&f.bare, &["show-ref"]);
    let worktrees = git(&f.bare, &["worktree", "list", "--porcelain"]);
    let registry = f.registry();
    let review = || {
        f.store
            .review_operation_archive(bearforge_tauri::ArchiveKind::Add, &id)
            .unwrap()
    };
    let stale = review();
    assert_eq!(stale.summary().entries[0].destination, checkout);
    let pending = f
        .store
        .data_dir()
        .join(format!("operations/pending/add-{id}.json"));
    let bytes = fs::read(&pending).unwrap();
    fs::rename(&pending, f.root.join("prior")).unwrap();
    fs::write(&pending, &bytes).unwrap();
    assert!(f.store.confirm_operation_archive(stale).is_err());
    assert_eq!(fs::read(&pending).unwrap(), bytes);
    assert!(f.store.review_clone(&f.seed, "another").is_err());
    let path = f.store.confirm_operation_archive(review()).unwrap();
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(fs::read(checkout.join("notes.txt")).unwrap(), b"keep me");
    assert_eq!(git(&f.bare, &["show-ref"]), refs);
    assert_eq!(
        git(&f.bare, &["worktree", "list", "--porcelain"]),
        worktrees
    );
    assert_eq!(f.registry(), registry);
    assert!(f.pending().is_empty());
    f.store.review_clone(&f.seed, "another").unwrap();
}

#[test]
fn local_branch_attaches_offline_and_a_restart_reads_the_registered_worktree() {
    let f = Setup::new();
    fs::rename(&f.seed, f.root.join("offline")).unwrap();
    assert!(f.store.review_worktree_add(&f.id, "api", "main").is_err());
    let review = f
        .store
        .review_worktree_add_with_mode(&f.id, "api", "main", true, &AtomicBool::new(false))
        .unwrap();
    assert!(review.summary().offline);
    assert_eq!(
        serde_json::to_value(review.summary()).unwrap()["branchSource"],
        "local"
    );
    assert_eq!(review.summary().destination, f.workspace.join("api"));
    let oid = git(&f.bare, &["rev-parse", "refs/heads/main"]);
    assert_eq!(review.summary().commit, oid);
    f.confirm(review);
    let fresh = WorkspaceStore::new(f.store.data_dir().into());
    let rows = fresh.workspace_status(&f.id).unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, RowStatus::Clean);
    assert_eq!(rows[0].branch, "main");
    assert_eq!(git(&f.workspace.join("api"), &["rev-parse", "HEAD"]), oid);
    assert_eq!(
        fs::read(f.workspace.join("api/tracked.txt")).unwrap(),
        b"seed"
    );
    assert_eq!(fresh.list_repositories().unwrap()[0].workspace_count, 1);
    assert!(fresh.review_worktree_add(&f.id, "api", "main").is_err());
}

#[test]
fn catalog_and_picker_read_saved_state_without_requiring_healthy_git_metadata() {
    use bearforge_tauri::PathIssueKind;
    use serde_json::{json, to_value};

    let f = Setup::new();
    let observer = WorkspaceStore::new(f.store.data_dir().into());
    let reviewed = f.review("main");
    let original_registry = f.registry();
    let config = f.bare.join("config");
    let preserved_config = f.root.join("preserved-config");
    fs::rename(&config, &preserved_config).unwrap();

    let candidates = || to_value(observer.list_worktree_add_candidates(&f.id).unwrap()).unwrap();
    assert_eq!(
        candidates(),
        json!({"repositoryIds":["api"], "catalogEmpty":false})
    );
    assert_eq!(
        to_value(observer.list_repository_catalog().unwrap()).unwrap(),
        json!([{"id":"api", "workspaceCount":0, "workspaces":[]}])
    );
    let mut verified = observer.list_repositories().unwrap();
    assert_eq!(
        verified.remove(0).issue.unwrap().kind,
        PathIssueKind::InvalidGit
    );
    assert!(observer.review_worktree_add(&f.id, "api", "main").is_err());
    assert!(
        observer
            .confirm_worktree_add(reviewed, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert_eq!(f.registry(), original_registry);
    assert!(!config.exists());
    assert!(!f.workspace.join("api").exists());
    assert!(f.pending().is_empty());

    fs::rename(preserved_config, config).unwrap();
    f.confirm(f.review("main"));
    assert_eq!(
        candidates(),
        json!({"repositoryIds":[], "catalogEmpty":false})
    );
    let mut catalog = observer.list_repository_catalog().unwrap();
    let row = catalog.remove(0);
    assert_eq!(row.workspace_count, 1);
    assert_eq!(row.workspaces[0].id, f.id);
    assert!(row.issue.is_none());
}

#[test]
fn advisories_recognize_the_added_checkout_by_its_pending_identity() {
    use bearforge_tauri::{AdvisoryKind, AdvisoryScope};

    let f = Setup::new();
    let id = f.pause("main", "Registering workspace member");
    let journal = f
        .store
        .data_dir()
        .join(format!("operations/pending/add-{id}.json"));
    let checkpoint = fs::read(&journal).unwrap();
    let cancel = AtomicBool::new(false);
    let scan = || {
        f.store
            .scan_path_advisories(AdvisoryScope::Workspace(&f.id), &cancel)
            .unwrap()
    };
    let owned = scan();
    assert!(owned.advisories.is_empty(), "{owned:?}");
    assert!(!owned.inaccessible, "{owned:?}");

    let destination = f.workspace.join("api");
    fs::rename(&destination, f.root.join("preserved-checkout")).unwrap();
    git(&f.workspace, &["init", "-q", "api"]);
    let replacement = scan();
    assert_eq!(replacement.advisories.len(), 1, "{replacement:?}");
    assert_eq!(replacement.advisories[0].kind, AdvisoryKind::UnmanagedClone);
    assert_eq!(replacement.advisories[0].path, destination);
    assert_eq!(fs::read(journal).unwrap(), checkpoint);
}

const POINTER: &str = "version https://git-lfs.github.com/spec/v1\noid sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\nsize 3\n";

fn track_assets(f: &Setup) {
    git(&f.bare, &["fetch", "origin"]);
    git(&f.bare, &["branch", "--track", "assets", "origin/assets"]);
}

fn lfs_fixture(f: &Setup, local: bool) -> String {
    git(&f.seed, &["checkout", "-qb", "assets"]);
    fs::create_dir(f.seed.join("nested")).unwrap();
    fs::write(
        f.seed.join("nested/.gitattributes"),
        "*.bin filter=lfs -text\n",
    )
    .unwrap();
    fs::write(f.seed.join("nested/cached file.bin"), POINTER).unwrap();
    fs::write(
        f.seed.join("nested/ordinary.bin"),
        POINTER.replace("sha256:", "binary:"),
    )
    .unwrap();
    fs::write(f.seed.join("unattributed.txt"), POINTER).unwrap();
    git(&f.seed, &["add", "."]);
    git(&f.seed, &["commit", "-qm", "tracked LFS pointer"]);
    if local {
        track_assets(f);
    }
    // The cached LFS payload exists even though Add checks out the pointer.
    let cache = f.bare.join("lfs/objects/ba/78");
    fs::create_dir_all(&cache).unwrap();
    fs::write(
        cache.join("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
        b"abc",
    )
    .unwrap();
    git(&f.bare, &["config", "filter.lfs.process", "must-never-run"]);
    git(&f.bare, &["config", "filter.lfs.required", "true"]);
    git(&f.seed, &["rev-parse", "HEAD"])
}

#[test]
fn pointer_review_reports_only_tracked_pointer_blobs_even_when_the_asset_is_cached() {
    let f = Setup::new();
    lfs_fixture(&f, true);
    let warning = |branch| {
        serde_json::to_value(f.review(branch).summary()).unwrap()["pointerCheckout"].clone()
    };
    assert_eq!(warning("main"), serde_json::json!({"kind":"none"}));
    let warning = warning("assets");
    assert_eq!(warning["kind"], "pointers");
    assert_eq!(warning["count"], 1);
    assert_eq!(
        warning["paths"],
        serde_json::json!(["nested/cached file.bin"])
    );
    assert!(f.pending().is_empty());
    assert!(!f.workspace.join("api").exists());
    let cancel = AtomicBool::new(false);
    assert!(
        f.store
            .confirm_worktree_add(f.review("assets"), &cancel, |_| {})
            .is_err()
    );
    assert!(f.pending().is_empty());
    f.store
        .confirm_worktree_add_with_consent(f.review("assets"), true, &cancel, |_| {})
        .unwrap();
    assert_eq!(
        fs::read(f.workspace.join("api/nested/cached file.bin")).unwrap(),
        POINTER.as_bytes()
    );
}

#[test]
fn user_lfs_configuration_alone_only_warns_about_attributed_pointers() {
    // Keep the process-global Git home private to this test.
    let name = "user_lfs_configuration_alone_only_warns_about_attributed_pointers";
    if std::env::var_os("BEARFORGE_TEST_LFS_HOME").is_none() {
        let home = tempfile::tempdir().unwrap();
        fs::write(
            home.path().join(".gitconfig"),
            "[filter \"lfs\"]\nprocess = must-never-run\nrequired = true\n",
        )
        .unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env("BEARFORGE_TEST_LFS_HOME", home.path())
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("XDG_CONFIG_HOME", home.path())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let f = Setup::new();
    lfs_fixture(&f, true);
    git(&f.bare, &["config", "--remove-section", "filter.lfs"]);
    let review = f.review("assets");
    assert!(matches!(
        review.summary().pointer_checkout,
        bearforge_tauri::PointerCheckout::Pointers { count: 1, .. }
    ));
    assert_eq!(
        f.review("main").summary().pointer_checkout,
        bearforge_tauri::PointerCheckout::None
    );
}

#[test]
fn remote_pointer_review_defers_inspection_until_the_journaled_fetch() {
    let f = Setup::new();
    let oid = lfs_fixture(&f, false);
    let before = f.registry();
    let refs = git(&f.bare, &["show-ref"]);
    let review = f.review("assets");
    assert_eq!(
        serde_json::to_value(review.summary()).unwrap()["pointerCheckout"]["kind"],
        "deferred"
    );
    assert!(!command(&f.bare, &["cat-file", "-e", &oid]).status.success());
    f.confirm(review);
    let pending = f.pending();
    assert_eq!(pending.len(), 1);
    let fresh = WorkspaceStore::new(f.store.data_dir().into());
    let cancel = AtomicBool::new(false);
    let bearforge_tauri::WorktreeAddOutcome::AwaitingConsent { id, token, summary } = fresh
        .resume_worktree_add(&pending[0].id, &cancel, |_| {})
        .unwrap()
    else {
        panic!("resume skipped the warning")
    };
    assert_eq!(
        serde_json::to_value(summary).unwrap()["pointerCheckout"]["paths"],
        serde_json::json!(["nested/cached file.bin"])
    );
    assert!(command(&f.bare, &["cat-file", "-e", &oid]).status.success());
    assert!(
        !command(&f.bare, &["show-ref", "--verify", "refs/heads/assets"])
            .status
            .success()
    );
    assert!(!f.workspace.join("api").exists());
    assert_eq!(f.registry(), before);
    fs::write(f.workspace.join("prior work"), b"keep").unwrap();
    assert_ne!(git(&f.bare, &["show-ref"]), refs);
    fresh
        .decide_worktree_pointers(&id, &token, false, &cancel, |_| {})
        .unwrap();
    assert!(f.pending().is_empty());
    assert_eq!(f.registry(), before);
    assert_eq!(git(&f.bare, &["show-ref"]), refs);
    assert_eq!(fs::read(f.workspace.join("prior work")).unwrap(), b"keep");
}

#[test]
fn attribute_changes_outside_the_display_sample_invalidate_pointer_consent() {
    let f = Setup::new();
    git(&f.seed, &["checkout", "-qb", "assets"]);
    fs::write(f.seed.join(".gitattributes"), "*.bin filter=lfs -text\n").unwrap();
    for n in 0..12 {
        fs::write(f.seed.join(format!("{n:02}.bin")), POINTER).unwrap();
    }
    git(&f.seed, &["add", "."]);
    git(&f.seed, &["commit", "-qm", "asset pointers"]);
    track_assets(&f);
    let attributes = f.bare.join("info/attributes");
    fs::create_dir_all(attributes.parent().unwrap()).unwrap();
    fs::write(&attributes, "11.bin -filter\n").unwrap();
    let reviewed = f.review("assets");
    fs::write(&attributes, "10.bin -filter\n").unwrap();
    let result =
        f.store
            .confirm_worktree_add_with_consent(reviewed, true, &AtomicBool::new(false), |_| {});
    assert!(
        result.is_err(),
        "an earlier sample silently authorized different pointer files"
    );
    assert!(!f.workspace.join("api").exists());
}

#[test]
fn legacy_add_with_a_ready_branch_still_requires_consent_before_checkout() {
    let f = Setup::new();
    lfs_fixture(&f, true);
    let stop = AtomicBool::new(false);
    let result =
        f.store
            .confirm_worktree_add_with_consent(f.review("assets"), true, &stop, |phase| {
                if phase == "Creating linked worktree" {
                    stop.store(true, Ordering::Release);
                }
            });
    assert!(result.is_err());
    let id = f.pending()[0].id.clone();
    let path = f
        .store
        .data_dir()
        .join("operations/pending")
        .join(format!("add-{id}.json"));
    let mut legacy: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let fields = legacy.as_object_mut().unwrap();
    fields.remove("pointer_decision");
    fields.remove("pointers_accepted");
    fields["plan"]["summary"]
        .as_object_mut()
        .unwrap()
        .remove("pointerCheckout");
    fs::write(path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let fresh = WorkspaceStore::new(f.store.data_dir().into());
    let cancel = AtomicBool::new(false);
    let bearforge_tauri::WorktreeAddOutcome::AwaitingConsent { token, .. } =
        fresh.resume_worktree_add(&id, &cancel, |_| {}).unwrap()
    else {
        panic!("legacy resume skipped consent")
    };
    assert!(!f.workspace.join("api").exists());
    fresh
        .decide_worktree_pointers(&id, &token, true, &cancel, |_| {})
        .unwrap();
    assert_eq!(
        fs::read(f.workspace.join("api/nested/cached file.bin")).unwrap(),
        POINTER.as_bytes()
    );
    assert!(f.pending().is_empty());
}

#[test]
fn origin_preview_pins_without_fetching_and_confirmation_creates_just_the_named_branch() {
    let f = Setup::new();
    let expected = f.origin_branch("feature/exact");
    git(&f.seed, &["branch", "feature/exact-more"]);
    let before = f.registry();
    let refs = git(&f.bare, &["show-ref"]);
    let review = f.review("feature/exact");
    assert_eq!(
        serde_json::to_value(review.summary()).unwrap()["branchSource"],
        "origin"
    );
    assert_eq!(review.summary().commit, expected);
    assert_eq!(f.registry(), before);
    assert_eq!(git(&f.bare, &["show-ref"]), refs);
    assert!(
        !command(&f.bare, &["cat-file", "-e", &expected])
            .status
            .success()
    );
    assert_eq!(fs::read_dir(&f.workspace).unwrap().count(), 0);
    assert!(f.pending().is_empty());
    f.confirm(review);
    assert_eq!(
        git(&f.workspace.join("api"), &["symbolic-ref", "HEAD"]),
        "refs/heads/feature/exact"
    );
    assert_eq!(
        git(&f.workspace.join("api"), &["rev-parse", "HEAD"]),
        expected
    );
    assert_eq!(
        fs::read(f.workspace.join("api/origin.txt")).unwrap(),
        b"origin only"
    );
    assert_eq!(
        git(
            &f.bare,
            &["for-each-ref", "--format=%(refname)", "refs/heads/"]
        )
        .lines()
        .count(),
        2
    );
    assert!(f.pending().is_empty());
}

#[test]
fn unreachable_origin_and_invalid_inputs_never_start_an_operation() {
    let f = Setup::new();
    let initial_refs = git(&f.bare, &["show-ref"]);
    f.origin_branch("release-more");
    let before = f.registry();
    for branch in ["", "HEAD", "-f", "bad..ref", "main~1", "@{-1}"] {
        assert!(
            f.store.review_worktree_add(&f.id, "api", branch).is_err(),
            "{branch}"
        );
    }
    assert!(
        f.store
            .review_worktree_add(&f.id, "../api", "main")
            .is_err()
    );
    assert!(
        f.store
            .review_worktree_add(&f.id, "unknown", "main")
            .is_err()
    );
    fs::rename(&f.seed, f.root.join("offline")).unwrap();
    assert!(
        f.store
            .review_worktree_add(&f.id, "api", "release")
            .is_err()
    );
    assert_eq!(f.registry(), before);
    assert!(f.pending().is_empty());
    assert!(!f.workspace.join("api").exists());
    assert_eq!(git(&f.bare, &["show-ref"]), initial_refs);
}

#[test]
fn changed_remote_tip_and_stale_registry_require_fresh_review() {
    let f = Setup::new();
    f.origin_branch("release");
    let review = f.review("release");
    git(&f.seed, &["commit", "--allow-empty", "-qm", "newer"]);
    assert!(
        f.store
            .confirm_worktree_add(review, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert!(f.pending().is_empty());
    assert!(
        !command(&f.bare, &["show-ref", "--verify", "refs/heads/release"])
            .status
            .success()
    );
    let local = f.review("main");
    register_folder(&f.store, &f.root.join("another"));
    assert!(
        f.store
            .confirm_worktree_add(local, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert!(f.pending().is_empty());
    assert!(!f.workspace.join("api").exists());
}

#[test]
fn refuses_replaced_bare_repository_foreign_origin_and_newly_occupied_destination() {
    let f = Setup::new();
    let review = f.review("main");
    let original = f.root.join("original.git");
    fs::rename(&f.bare, &original).unwrap();
    git(
        &f.root,
        &["clone", "--bare", "seed", "Bare storage/api.git"],
    );
    assert!(
        f.store
            .confirm_worktree_add(review, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    fs::rename(&f.bare, f.root.join("replacement.git")).unwrap();
    fs::rename(original, &f.bare).unwrap();
    let review = f.review("main");
    let origin = git(&f.bare, &["config", "--get", "remote.origin.url"]);
    git(
        &f.bare,
        &[
            "config",
            "remote.origin.url",
            "https://example.invalid/foreign.git",
        ],
    );
    assert!(
        f.store
            .confirm_worktree_add(review, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert!(f.pending().is_empty());
    git(&f.bare, &["config", "remote.origin.url", &origin]);
    let review = f.review("main");
    let occupied = f.workspace.join("api");
    fs::create_dir(&occupied).unwrap();
    fs::write(occupied.join("keep"), "user data").unwrap();
    let error = f
        .store
        .confirm_worktree_add(review, &AtomicBool::new(false), |_| {})
        .err()
        .unwrap();
    assert_eq!(error.code(), "worktree_add_conflict");
    assert!(
        error
            .to_string()
            .contains(occupied.to_string_lossy().as_ref())
    );
    assert_eq!(fs::read(occupied.join("keep")).unwrap(), b"user data");
    assert!(f.pending().is_empty());
}

#[test]
fn add_review_explains_an_ordinary_clone_and_preserves_user_files() {
    let f = Setup::new();
    git(&f.root, &["clone", "seed", "Example workspace/api"]);
    let checkout = f.workspace.join("api");
    fs::write(checkout.join("tracked.txt"), "staged change").unwrap();
    git(&checkout, &["add", "tracked.txt"]);
    fs::write(checkout.join("tracked.txt"), "working copy").unwrap();
    fs::write(checkout.join("untracked.txt"), "untracked data").unwrap();
    fs::write(checkout.join(".git/info/exclude"), "ignored.txt\n").unwrap();
    fs::write(checkout.join("ignored.txt"), "ignored data").unwrap();
    let index = fs::read(checkout.join(".git/index")).unwrap();
    let state = f.registry();

    let error = f
        .store
        .review_worktree_add(&f.id, "api", "main")
        .err()
        .unwrap();
    let message = error.to_string();
    assert_eq!(error.code(), "worktree_add_conflict");
    assert!(message.contains("Unmanaged Git clone"), "{message}");
    assert!(
        message.contains(checkout.to_string_lossy().as_ref()),
        "{message}"
    );
    assert!(message.contains("another workspace"), "{message}");
    assert_eq!(fs::read(checkout.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read(checkout.join("tracked.txt")).unwrap(),
        b"working copy"
    );
    assert_eq!(
        fs::read(checkout.join("untracked.txt")).unwrap(),
        b"untracked data"
    );
    assert_eq!(
        fs::read(checkout.join("ignored.txt")).unwrap(),
        b"ignored data"
    );
    assert_eq!(f.registry(), state);
    assert!(f.pending().is_empty());
}

#[test]
fn add_review_explains_a_verified_linked_worktree_at_the_destination() {
    let f = Setup::new();
    git(
        &f.bare,
        &[
            "worktree",
            "add",
            "--",
            "../../Example workspace/api",
            "main",
        ],
    );
    let checkout = f.workspace.join("api");
    let state = f.registry();
    let error = f
        .store
        .review_worktree_add(&f.id, "api", "main")
        .err()
        .unwrap();
    let message = error.to_string();
    assert_eq!(error.code(), "worktree_add_conflict");
    assert!(message.contains("Unmanaged linked worktree"), "{message}");
    assert!(
        message.contains(checkout.to_string_lossy().as_ref()),
        "{message}"
    );
    assert!(message.contains("main"), "{message}");
    assert_eq!(f.registry(), state);
    assert!(f.pending().is_empty());
}

#[test]
fn add_review_keeps_foreign_linked_checkouts_occupied() {
    let f = Setup::new();
    git(
        &f.seed,
        &[
            "worktree",
            "add",
            "-b",
            "foreign",
            "../Example workspace/api",
        ],
    );
    let checkout = f.workspace.join("api");
    let original_link = fs::read(checkout.join(".git")).unwrap();
    let state = f.registry();

    let error = f
        .store
        .review_worktree_add(&f.id, "api", "main")
        .err()
        .unwrap();
    let message = error.to_string();
    assert_eq!(error.code(), "worktree_add_conflict");
    assert!(
        message.contains("Managed checkout path occupied"),
        "{message}"
    );
    assert!(
        message.contains(checkout.to_string_lossy().as_ref()),
        "{message}"
    );
    assert!(!message.contains("Unmanaged linked worktree"), "{message}");
    assert_eq!(fs::read(checkout.join(".git")).unwrap(), original_link);
    assert_eq!(f.registry(), state);
    assert!(f.pending().is_empty());
}

#[test]
fn add_review_explains_a_changed_origin_without_disclosing_its_url() {
    let f = Setup::new();
    let state = f.registry();
    git(
        &f.bare,
        &[
            "config",
            "remote.origin.url",
            "https://user:secret-token@foreign.invalid/team/api.git\t",
        ],
    );
    let config = fs::read(f.bare.join("config")).unwrap();
    let error = f
        .store
        .review_worktree_add(&f.id, "api", "main")
        .err()
        .unwrap();
    let message = error.to_string();
    assert_eq!(error.code(), "worktree_add_git");
    assert!(message.contains("Origin changed"), "{message}");
    assert!(
        !message.contains("secret-token") && !message.contains("foreign.invalid"),
        "{message}"
    );
    assert_eq!(fs::read(f.bare.join("config")).unwrap(), config);
    assert_eq!(f.registry(), state);
    assert!(f.pending().is_empty());
}

#[test]
fn add_review_accepts_an_equivalent_local_origin() {
    let f = Setup::new();
    let state = f.registry();
    let original = git(&f.bare, &["config", "--get", "remote.origin.url"]);
    let equivalent = format!("{original}/../seed");
    git(&f.bare, &["config", "remote.origin.url", &equivalent]);
    assert!(f.store.review_worktree_add(&f.id, "api", "main").is_ok());
    assert_eq!(
        git(&f.bare, &["config", "--get", "remote.origin.url"]),
        equivalent
    );
    assert_eq!(f.registry(), state);
    assert!(f.pending().is_empty());
}

#[test]
fn a_branch_registered_to_an_unmanaged_worktree_is_refused_even_if_folder_is_missing() {
    let f = Setup::new();
    let review = f.review("main");
    let other = f.root.join("external-checkout");
    git(
        &f.bare,
        &["worktree", "add", "--", "../../external-checkout", "main"],
    );
    let error = f
        .store
        .review_worktree_add(&f.id, "api", "main")
        .err()
        .unwrap();
    let message = error.to_string();
    assert!(
        message.contains("already checked out") && message.contains("external-checkout"),
        "{message}"
    );
    assert!(
        f.store
            .confirm_worktree_add(review, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    git(&f.bare, &["worktree", "lock", "../../external-checkout"]);
    let error = f
        .store
        .review_worktree_add(&f.id, "api", "main")
        .err()
        .unwrap();
    let message = error.to_string();
    assert!(
        message.contains("locked registration") && message.contains("external-checkout"),
        "{message}"
    );
    git(&f.bare, &["worktree", "unlock", "../../external-checkout"]);
    fs::rename(other, f.root.join("manual-moved")).unwrap();
    let error = f
        .store
        .review_worktree_add(&f.id, "api", "main")
        .err()
        .unwrap();
    let message = error.to_string();
    assert!(
        message.contains("stale registration") && message.contains("external-checkout"),
        "{message}"
    );
    assert!(!f.workspace.join("api").exists());
    assert!(f.pending().is_empty());
}

#[test]
fn resuming_an_add_verifies_each_effect_and_preserves_post_publication_commits() {
    for phase in [
        "Creating linked worktree",
        "Registering workspace member",
        "Finishing operation",
    ] {
        let f = Setup::new();
        let expected = f.origin_branch("release");
        let id = f.pause("release", phase);
        let checkout = f.workspace.join("api");
        let mut head = expected;
        if phase == "Finishing operation" {
            git(
                &checkout,
                &["commit", "--allow-empty", "-qm", "my subsequent commit"],
            );
            head = git(&checkout, &["rev-parse", "HEAD"]);
            fs::write(checkout.join("mine.txt"), "keep").unwrap();
        }
        let fresh = WorkspaceStore::new(f.store.data_dir().into());
        assert!(fresh.review_clone(&f.seed, "second").is_err());
        assert_eq!(
            fresh.list_worktree_add_operations().unwrap()[0].registered,
            Some(phase == "Finishing operation")
        );
        fresh
            .resume_worktree_add(&id, &AtomicBool::new(false), |_| {})
            .unwrap();
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), head);
        if phase == "Finishing operation" {
            assert_eq!(fs::read(checkout.join("mine.txt")).unwrap(), b"keep");
        }
        assert_eq!(fresh.workspace_status(&f.id).unwrap().rows.len(), 1);
        assert!(fresh.list_worktree_add_operations().unwrap().is_empty());
        assert_eq!(
            git(
                &f.bare,
                &["for-each-ref", "--format=%(refname)", "refs/heads/"]
            )
            .lines()
            .count(),
            2
        );
        assert!(git(&f.bare, &["for-each-ref", "refs/bearforge/"]).is_empty());
    }
}

#[test]
fn resuming_a_verified_checkout_preserves_commits_and_edits_before_publication() {
    let f = Setup::new();
    let reviewed = f.origin_branch("release");
    let id = f.pause("release", "Registering workspace member");
    let checkout = f.workspace.join("api");
    assert!(f.store.workspace_with_members(&f.id).unwrap().1.is_empty());
    let tracked = checkout.join("tracked.txt");
    fs::write(&tracked, b"committed change").unwrap();
    git(&checkout, &["commit", "-qam", "user commit"]);
    let committed = git(&checkout, &["rev-parse", "HEAD"]);
    assert_eq!(git(&checkout, &["rev-parse", "HEAD^"]), reviewed);
    fs::write(&tracked, b"uncommitted change").unwrap();
    let offline = f.root.join("offline");
    fs::rename(&f.seed, &offline).unwrap();

    let fresh = WorkspaceStore::new(f.store.data_dir().into());
    fresh
        .resume_worktree_add(&id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), committed);
    assert_eq!(fs::read(&tracked).unwrap(), b"uncommitted change");
    let (_, members) = fresh.workspace_with_members(&f.id).unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].repository, "api");
    assert_eq!(members[0].branch, "release");
    assert!(fresh.list_worktree_add_operations().unwrap().is_empty());
    assert!(
        git(
            &f.bare,
            &["for-each-ref", "--format=%(refname)", "refs/bearforge/"]
        )
        .is_empty()
    );
    fresh
        .confirm_clone(
            fresh.review_clone(&offline, "another").unwrap(),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap();
}

#[test]
fn initial_confirmation_requires_the_reviewed_tip_at_publication() {
    let f = Setup::new();
    let checkout = f.workspace.join("api");
    let reviewed = f.review("main");
    let pinned = reviewed.summary().commit.clone();
    let result = f
        .store
        .confirm_worktree_add(reviewed, &AtomicBool::new(false), |phase| {
            if phase == "Registering workspace member" {
                git(
                    &checkout,
                    &["commit", "--allow-empty", "-qm", "user commit"],
                );
            }
        });
    assert!(result.is_err());
    assert_eq!(git(&checkout, &["rev-parse", "HEAD^"]), pinned);
    assert!(f.store.workspace_with_members(&f.id).unwrap().1.is_empty());
    assert_eq!(f.pending().len(), 1);
}

#[test]
fn resuming_a_verified_checkout_refuses_a_switched_branch() {
    let f = Setup::new();
    let id = f.pause("main", "Registering workspace member");
    let checkout = f.workspace.join("api");
    git(&checkout, &["switch", "-c", "user-branch"]);
    git(
        &checkout,
        &["commit", "--allow-empty", "-qm", "user commit"],
    );
    let head = git(&checkout, &["rev-parse", "HEAD"]);
    let fresh = WorkspaceStore::new(f.store.data_dir().into());
    assert!(
        fresh
            .resume_worktree_add(&id, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert_eq!(
        git(&checkout, &["symbolic-ref", "--short", "HEAD"]),
        "user-branch"
    );
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), head);
    assert!(fresh.workspace_with_members(&f.id).unwrap().1.is_empty());
    assert_eq!(fresh.list_worktree_add_operations().unwrap()[0].id, id);
}

#[test]
fn resuming_a_verified_checkout_requires_locally_proven_history() {
    let f = Setup::new();
    let id = f.pause("main", "Registering workspace member");
    let checkout = f.workspace.join("api");
    let reviewed = git(&checkout, &["rev-parse", "HEAD"]);
    let fresh = WorkspaceStore::new(f.store.data_dir().into());
    fs::write(checkout.join("tracked.txt"), b"keep user edits").unwrap();
    let assert_refused = |history, head| {
        assert!(
            fresh
                .resume_worktree_add(&id, &AtomicBool::new(false), |_| {})
                .is_err(),
            "{history}"
        );
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), head);
        assert_eq!(
            fs::read(checkout.join("tracked.txt")).unwrap(),
            b"keep user edits"
        );
        assert!(fresh.workspace_with_members(&f.id).unwrap().1.is_empty());
        assert_eq!(fresh.list_worktree_add_operations().unwrap()[0].id, id);
    };

    git(
        &checkout,
        &["commit", "--allow-empty", "-qm", "user commit"],
    );
    let descendant = git(&checkout, &["rev-parse", "HEAD"]);
    let shallow = f.bare.join("shallow");
    fs::write(&shallow, format!("{descendant}\n")).unwrap();
    assert_refused("shallow", descendant.as_str());
    fs::remove_file(shallow).unwrap();

    let tree = git(&checkout, &["rev-parse", "HEAD^{tree}"]);
    let divergent = git(&checkout, &["commit-tree", &tree, "-m", "unrelated commit"]);
    git(&checkout, &["update-ref", "HEAD", &divergent, &descendant]);
    assert_refused("divergent", divergent.as_str());

    fs::create_dir_all(f.bare.join("info")).unwrap();
    fs::write(
        f.bare.join("info/grafts"),
        format!("{divergent} {reviewed}\n"),
    )
    .unwrap();
    assert_refused("grafted", divergent.as_str());
}

#[test]
fn catalog_capacity_cannot_retire_a_verified_add_with_divergent_history() {
    let f = Setup::new();
    let id = f.pause("main", "Registering workspace member");
    let checkout = f.workspace.join("api");
    let reviewed = git(&checkout, &["rev-parse", "HEAD"]);
    let tree = git(&checkout, &["rev-parse", "HEAD^{tree}"]);
    let divergent = git(&checkout, &["commit-tree", &tree, "-m", "unrelated commit"]);
    git(&checkout, &["update-ref", "HEAD", &divergent, &reviewed]);
    fs::write(checkout.join("tracked.txt"), b"keep user edits").unwrap();
    catalog_capacity::fill_catalog(f.store.data_dir(), 5);

    let fresh = WorkspaceStore::new(f.store.data_dir().into());
    let resume = || fresh.resume_worktree_add(&id, &AtomicBool::new(false), |_| {});
    assert_eq!(resume().unwrap_err().code(), "worktree_add_conflict");
    let pending = fresh.list_worktree_add_operations().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, id);
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), divergent);

    git(&checkout, &["update-ref", "HEAD", &reviewed, &divergent]);
    git(
        &checkout,
        &["commit", "--allow-empty", "-qm", "user commit"],
    );
    let descendant = git(&checkout, &["rev-parse", "HEAD"]);
    assert_eq!(resume().unwrap_err().code(), "registry_capacity");
    assert!(fresh.list_worktree_add_operations().unwrap().is_empty());
    assert!(fresh.workspace_with_members(&f.id).unwrap().1.is_empty());
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), descendant);
    assert_eq!(
        fs::read(checkout.join("tracked.txt")).unwrap(),
        b"keep user edits"
    );
}

#[test]
fn a_branch_that_moves_during_confirmation_can_be_reviewed_again_without_losing_its_new_tip() {
    for at_origin in [false, true] {
        let f = Setup::new();
        let branch = if at_origin {
            f.origin_branch("remote-branch");
            "remote-branch"
        } else {
            "main"
        };
        let review = f.review(branch);
        let previous = review.summary().commit.clone();
        let result = f
            .store
            .confirm_worktree_add(review, &AtomicBool::new(false), |phase| {
                if phase == "Preparing branch" {
                    git(
                        &f.seed,
                        &["commit", "--allow-empty", "-qm", "concurrent change"],
                    );
                    if !at_origin {
                        git(
                            &f.bare,
                            &["fetch", "../../seed", "refs/heads/main:refs/heads/main"],
                        );
                    }
                }
            });
        assert!(result.is_err());
        assert!(
            f.pending().is_empty(),
            "A rejected, effect-free review blocked another review"
        );
        assert!(!f.workspace.join("api").exists());
        let current = f.review(branch);
        assert_ne!(previous, current.summary().commit);
        f.confirm(current);
    }
}

#[test]
fn a_pruned_worktree_keeps_its_registered_workspace_branch_reservation() {
    let f = Setup::new();
    f.confirm(f.review("main"));
    let second = register_folder(&f.store, &f.root.join("second"));
    fs::rename(f.workspace.join("api"), f.root.join("saved-checkout")).unwrap();
    git(&f.bare, &["worktree", "prune", "--expire", "now"]);
    assert!(f.store.review_worktree_add(&second, "api", "main").is_err());
    assert!(!f.root.join("second/api").exists());
}

#[test]
fn cancel_before_confirmation_writes_nothing_and_recovery_refuses_a_replaced_checkout() {
    let f = Setup::new();
    let before = f.registry();
    let review = f.review("main");
    assert!(
        f.store
            .confirm_worktree_add(review, &AtomicBool::new(true), |_| {})
            .is_err()
    );
    assert!(f.pending().is_empty());
    assert_eq!(before, f.registry());
    let id = f.pause("main", "Registering workspace member");
    let registered = f.workspace.join("api");
    let saved = f.root.join("user-checkout");
    fs::rename(&registered, &saved).unwrap();
    fs::create_dir(&registered).unwrap();
    fs::write(registered.join("mine"), "keep").unwrap();
    let fresh = WorkspaceStore::new(f.store.data_dir().into());
    assert!(
        fresh
            .resume_worktree_add(&id, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert_eq!(fs::read(registered.join("mine")).unwrap(), b"keep");
    assert_eq!(before, f.registry());
    assert_eq!(fresh.list_worktree_add_operations().unwrap()[0].id, id);
    fs::rename(&registered, f.root.join("foreign")).unwrap();
    fs::rename(saved, &registered).unwrap();
    f.store
        .resume_worktree_add(&id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(f.pending().is_empty());
}

#[test]
fn legacy_catalog_pins_the_verified_bare_directory_only_when_add_succeeds() {
    let f = Setup::new();
    let registry_path = f.store.data_dir().join("state.json");
    let mut state: serde_json::Value = serde_json::from_slice(&f.registry()).unwrap();
    let old_identity = state["repositories"]["api"]
        .as_object_mut()
        .unwrap()
        .remove("identity")
        .unwrap();
    fs::write(&registry_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
    let before = f.registry();
    let row = f.store.list_repositories().unwrap().remove(0);
    let issue = serde_json::to_value(row).unwrap()["issue"].clone();
    assert_eq!(issue["asset"], "bare");
    assert_eq!(issue["kind"], "identity_unverified");
    let review = f.review("main");
    assert_eq!(f.registry(), before);
    f.confirm(review);
    assert!(f.store.list_repositories().unwrap()[0].issue.is_none());
    let after: serde_json::Value = serde_json::from_slice(&f.registry()).unwrap();
    assert_eq!(after["repositories"]["api"]["identity"], old_identity);
    assert_eq!(
        after["workspaces"][&f.id]["members"]["api"]["branch"],
        "main"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn managed_bare_without_search_access_is_inaccessible() {
    use std::os::unix::fs::PermissionsExt;

    let f = Setup::new();
    f.confirm(f.review("main"));
    let before = f.registry();
    let original = fs::metadata(&f.bare).unwrap().permissions();
    fs::set_permissions(
        &f.bare,
        fs::Permissions::from_mode(original.mode() & !0o111),
    )
    .unwrap();
    let denied = fs::metadata(f.bare.join("HEAD"))
        .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied);
    let library = f.store.list_repositories();
    let status = f.store.workspace_status(&f.id);
    fs::set_permissions(&f.bare, original).unwrap();

    if denied {
        let entry = library.unwrap().remove(0);
        let issue = entry
            .issue
            .expect("Git cannot access a child of the bare directory");
        assert_eq!(issue.asset, bearforge_tauri::PathAsset::Bare);
        assert_eq!(issue.kind, bearforge_tauri::PathIssueKind::Inaccessible);
        assert_eq!(status.unwrap().rows[0].issue.as_ref(), Some(&issue));
    }
    assert_eq!(f.registry(), before);
}

#[test]
fn newly_registered_clone_cannot_be_replaced_with_another_copy_of_the_same_origin() {
    let f = Setup::new();
    let old_path = f.root.join("retained.git");
    let origin = git(&f.bare, &["config", "--get", "remote.origin.url"]);
    fs::rename(&f.bare, &old_path).unwrap();
    git(
        f.bare.parent().unwrap(),
        &["clone", "--bare", "--no-local", &origin, "api.git"],
    );
    assert_eq!(
        git(&f.bare, &["config", "--get", "remote.origin.url"]),
        origin
    );
    let before = f.registry();
    let failure = f
        .store
        .review_worktree_add(&f.id, "api", "main")
        .unwrap_err();
    assert_eq!(failure.code(), "repository_changed");
    assert_eq!(f.registry(), before);
    assert!(f.pending().is_empty());
    assert_eq!(fs::read_dir(&f.workspace).unwrap().count(), 0);
}

#[test]
fn unsupported_checkout_configuration_is_reported_during_read_only_review() {
    let f = Setup::new();
    git(&f.bare, &["config", "filter.example.process", "unused"]);
    let before = f.registry();
    let error = f
        .store
        .review_worktree_add(&f.id, "api", "main")
        .unwrap_err();
    assert!(error.to_string().to_lowercase().contains("filter"));
    assert_eq!(f.registry(), before);
    assert!(f.pending().is_empty());
    assert_eq!(fs::read_dir(&f.workspace).unwrap().count(), 0);
}

#[test]
fn pause_during_checkout_finishes_writing_files_and_resumes_without_rechecking_out() {
    let f = Setup::new();
    let id = f.pause("main", "Checking out files");
    let tracked = f.workspace.join("api/tracked.txt");
    assert_eq!(fs::read(&tracked).unwrap(), b"seed");
    assert_eq!(f.store.workspace_with_members(&f.id).unwrap().1.len(), 0);
    fs::write(&tracked, "edits made while paused").unwrap();
    f.store
        .resume_worktree_add(&id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(fs::read(&tracked).unwrap(), b"edits made while paused");
    assert_eq!(
        f.store.workspace_status(&f.id).unwrap().rows[0].status,
        RowStatus::Dirty
    );
}

#[test]
fn pull_request_inspection_uses_the_attached_branch_and_refuses_detached_or_foreign_checkouts() {
    let setup = Setup::new();
    setup.confirm(setup.review("main"));
    let checkout = setup.workspace.join("api");
    git(&checkout, &["switch", "-c", "feature/changed"]);
    let inspect = || {
        setup
            .store
            .inspect_workspace_pull_requests(&setup.id, None)
            .unwrap()
            .rows
            .remove(0)
    };
    let observed = inspect();
    assert_eq!(observed.branch.as_deref(), Some("feature/changed"));
    assert!(observed.error.unwrap().contains("connection"));
    assert!(observed.observed_at > 0);
    git(&checkout, &["checkout", "--detach"]);
    assert!(inspect().error.unwrap().contains("attached branch"));
    git(&checkout, &["switch", "main"]);
    git(
        &setup.bare,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/foreign/repo.git",
        ],
    );
    let foreign = inspect();
    assert!(foreign.branch.is_none());
    assert!(foreign.pull_requests.is_empty());
    assert!(foreign.error.is_some());
}

#[cfg(windows)]
#[test]
fn failed_windows_checkout_releases_the_reservation_and_another_add_succeeds() {
    for interrupted in [false, true] {
        let f = Setup::new();
        // This tree is valid on Unix, but Windows cannot create its device filename.
        let repo = if interrupted { &f.seed } else { &f.bare };
        let blob = git(repo, &["rev-parse", "main:tracked.txt"]);
        let mut tree = b"100644 CON.txt\0".to_vec();
        for i in (0..blob.len()).step_by(2) {
            tree.push(u8::from_str_radix(&blob[i..i + 2], 16).unwrap());
        }
        let tree_file = repo.join("test-tree");
        fs::write(&tree_file, tree).unwrap();
        let tree_oid = git(
            repo,
            &[
                "hash-object",
                "-w",
                "-t",
                "tree",
                "--literally",
                "test-tree",
            ],
        );
        let commit = git(
            repo,
            &["commit-tree", &tree_oid, "-m", "uncheckoutable tree"],
        );
        git(repo, &["update-ref", "refs/heads/nonportable", &commit]);

        let error = if interrupted {
            // The attaching journal can outlive the window, including builds
            // that left this same record behind after a failed checkout.
            let id = f.pause("nonportable", "Checking out files");
            let fresh = WorkspaceStore::new(f.store.data_dir().into());
            fresh
                .resume_worktree_add(&id, &AtomicBool::new(false), |_| {})
                .unwrap_err()
        } else {
            f.store
                .confirm_worktree_add(f.review("nonportable"), &AtomicBool::new(false), |_| {})
                .unwrap_err()
        };
        assert!(error.to_string().contains("attach"), "{error}");
        assert!(
            f.pending().is_empty(),
            "An ordinary Git checkout failure blocked future work"
        );
        assert!(!f.workspace.join("api").exists());
        assert_eq!(
            git(&f.bare, &["rev-parse", "refs/heads/nonportable"]),
            commit
        );
        assert!(
            git(
                &f.bare,
                &["for-each-ref", "--format=%(refname)", "refs/bearforge/"]
            )
            .is_empty()
        );
        f.confirm(f.review("main"));
        assert_eq!(
            fs::read(f.workspace.join("api/tracked.txt")).unwrap(),
            b"seed"
        );
    }
}

#[cfg(unix)]
#[test]
fn failed_checkout_leaves_an_empty_unix_reservation_for_manual_recovery() {
    let f = Setup::new();
    let checkout = f.workspace.join("api");
    let error = f
        .store
        .confirm_worktree_add(f.review("main"), &AtomicBool::new(false), |phase| {
            if phase == "Checking out files" {
                git(&f.bare, &["config", "filter.test.clean", "unused"]);
            }
        })
        .unwrap_err();
    assert!(error.to_string().contains("move the empty"), "{error}");
    assert!(checkout.is_dir());
    let operation = &f.pending()[0].id;
    fs::rename(&checkout, f.root.join("saved reservation")).unwrap();
    git(&f.bare, &["config", "--unset", "filter.test.clean"]);
    assert!(
        f.store
            .resume_worktree_add(operation, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert!(f.pending().is_empty());
    f.confirm(f.review("main"));
}

#[test]
fn failed_checkout_preserves_a_nonempty_reservation_and_its_operation() {
    let f = Setup::new();
    let checkout = f.workspace.join("api");
    let note = checkout.join("user-note.txt");
    assert!(
        f.store
            .confirm_worktree_add(f.review("main"), &AtomicBool::new(false), |phase| {
                if phase == "Checking out files" {
                    fs::write(&note, b"keep").unwrap();
                }
            })
            .is_err()
    );
    let operation = &f.pending()[0].id;
    assert!(
        f.store
            .resume_worktree_add(operation, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert_eq!(fs::read(&note).unwrap(), b"keep");
    assert_eq!(f.pending().len(), 1);
}

#[test]
fn release_checks_git_for_a_surviving_registration_even_if_the_destination_is_missing() {
    let f = Setup::new();
    let cancel = AtomicBool::new(false);
    let result = f
        .store
        .confirm_worktree_add(f.review("main"), &cancel, |phase| {
            if phase == "Checking out files" {
                // Interrupt after the reservation is journaled but before Git can attach.
                git(&f.bare, &["config", "filter.test.clean", "unused"]);
                cancel.store(true, Ordering::Release);
            }
        });
    assert!(result.is_err());
    git(&f.bare, &["config", "--unset", "filter.test.clean"]);
    let operation = &f.pending()[0].id;
    let checkout = f.workspace.join("api");
    fs::remove_dir(&checkout).unwrap();
    git(
        &f.bare,
        &[
            "worktree",
            "add",
            "-b",
            "manual",
            "--",
            "../../Example workspace/api",
            "main",
        ],
    );
    let moved = f.root.join("moved checkout");
    fs::rename(&checkout, &moved).unwrap();

    let resume = || {
        f.store
            .resume_worktree_add(operation, &AtomicBool::new(false), |_| {})
    };
    assert!(resume().is_err());
    assert_eq!(f.pending().len(), 1);
    assert_eq!(fs::read(moved.join("tracked.txt")).unwrap(), b"seed");

    fs::rename(moved, &checkout).unwrap();
    git(
        &f.bare,
        &["worktree", "remove", "../../Example workspace/api"],
    );
    assert!(resume().is_err());
    assert!(f.pending().is_empty());
    f.confirm(f.review("main"));
}

#[path = "support/catalog.rs"]
mod catalog_capacity;

#[path = "worktree_add/batch.rs"]
mod batch;

#[path = "worktree_add/inspection.rs"]
mod inspection;

#[path = "worktree_add/local_creation.rs"]
mod local_creation;

#[test]
fn cli_parity_fresh_clone_keeps_only_the_advertised_default_local() {
    let f = Setup::new();
    git(&f.seed, &["branch", "-m", "trunk"]);
    git(&f.seed, &["branch", "main"]);
    let default = git(&f.seed, &["rev-parse", "HEAD"]);
    let topic = f.origin_branch("feature/report");
    git(&f.seed, &["tag", "topic-only"]);
    git(&f.seed, &["checkout", "-q", "trunk"]);
    let clone = f.store.review_clone(&f.seed, "multi").unwrap();
    f.store
        .confirm_clone(clone, &AtomicBool::new(false), |_| {})
        .unwrap();
    let bare = f.bare.with_file_name("multi.git");
    assert_eq!(git(&bare, &["symbolic-ref", "HEAD"]), "refs/heads/trunk");
    assert_eq!(
        git(
            &bare,
            &["for-each-ref", "--format=%(refname)", "refs/heads/"]
        ),
        "refs/heads/trunk"
    );
    assert_eq!(
        git(&bare, &["symbolic-ref", "refs/remotes/origin/HEAD"]),
        "refs/remotes/origin/trunk"
    );
    for (name, expected) in [
        ("trunk", &default),
        ("main", &default),
        ("feature/report", &topic),
    ] {
        assert_eq!(
            &git(
                &bare,
                &[
                    "rev-parse",
                    "--verify",
                    &format!("refs/remotes/origin/{name}")
                ]
            ),
            expected
        );
    }
    assert_eq!(git(&bare, &["rev-parse", "refs/tags/topic-only"]), topic);
    assert_eq!(
        git(
            &bare,
            &["for-each-ref", "--format=%(upstream)", "refs/heads/trunk"]
        ),
        "refs/remotes/origin/trunk"
    );
}

#[test]
fn resume_before_membership_checks_the_upstream_without_losing_user_edits() {
    let f = Setup::new();
    f.origin_branch("release");
    let id = f.pause("release", "Registering workspace member");
    let checkout = f.workspace.join("api");
    fs::write(checkout.join("notes"), b"keep").unwrap();
    git(
        &f.bare,
        &[
            "config",
            "--add",
            "branch.release.merge",
            "refs/heads/other",
        ],
    );
    let catalog = f.registry();
    let cancel = AtomicBool::new(false);
    assert!(f.store.resume_worktree_add(&id, &cancel, |_| {}).is_err());
    assert_eq!(catalog, f.registry());
    assert_eq!(f.pending().len(), 1);
    git(
        &f.bare,
        &[
            "config",
            "--unset",
            "branch.release.merge",
            "refs/heads/other",
        ],
    );
    let include = "includeIf.onbranch:release.path";
    git(&f.bare, &["config", include, "release.config"]);
    assert!(f.store.resume_worktree_add(&id, &cancel, |_| {}).is_err());
    assert_eq!(catalog, f.registry());
    assert_eq!(f.pending().len(), 1);
    git(&f.bare, &["config", "--unset", include]);
    f.store.resume_worktree_add(&id, &cancel, |_| {}).unwrap();
    assert!(f.pending().is_empty());
    assert_eq!(fs::read(checkout.join("notes")).unwrap(), b"keep");
}

#[test]
fn add_refuses_a_divergent_uncached_origin_without_advancing_any_public_ref() {
    let f = Setup::new();
    let local = git(
        &f.bare,
        &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "local"],
    );
    git(&f.bare, &["update-ref", "refs/heads/main", &local]);
    git(&f.seed, &["commit", "--allow-empty", "-qm", "independent"]);
    let refs = git(&f.bare, &["show-ref"]);
    let catalog = f.registry();
    let review = f.review("main");
    let result = f
        .store
        .confirm_worktree_add(review, &AtomicBool::new(false), |_| {});
    assert!(result.unwrap_err().to_string().contains("diverged"));
    assert_eq!(refs, git(&f.bare, &["show-ref"]));
    assert_eq!(catalog, f.registry());
    assert!(!f.workspace.join("api").exists() && f.pending().is_empty());
}

#[test]
fn add_advances_only_the_reviewed_matching_tracking_branch() {
    for cached in [true, false] {
        let f = Setup::new();
        let old = git(&f.bare, &["rev-parse", "HEAD"]);
        fs::write(f.seed.join("tracked.txt"), b"advanced").unwrap();
        git(&f.seed, &["commit", "-qam", "advanced"]);
        let latest = git(&f.seed, &["rev-parse", "HEAD"]);
        if cached {
            git(&f.bare, &["fetch", "origin"]);
        }
        let refs = git(&f.bare, &["show-ref"]);
        let review = f.review("main");
        assert_eq!(review.summary().commit, latest);
        assert_eq!(git(&f.bare, &["show-ref"]), refs);
        assert_eq!(git(&f.bare, &["rev-parse", "HEAD"]), old);
        assert_eq!(
            command(&f.bare, &["cat-file", "-e", &latest])
                .status
                .success(),
            cached
        );
        f.confirm(review);
        let checkout = f.workspace.join("api");
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), latest);
        assert_eq!(git(&checkout, &["rev-parse", "@{upstream}"]), latest);
        assert_eq!(fs::read(checkout.join("tracked.txt")).unwrap(), b"advanced");
        assert!(git(&f.bare, &["for-each-ref", "refs/bearforge/"]).is_empty());
    }
}

#[test]
fn a_local_branch_without_an_upstream_needs_explicit_preservation_when_origin_matches() {
    let f = Setup::new();
    git(&f.bare, &["branch", "--unset-upstream", "main"]);
    let old = git(&f.bare, &["rev-parse", "main"]);
    let config = fs::read(f.bare.join("config")).unwrap();
    let before = f.registry();
    // Equal tips are not evidence of tracking either.
    assert!(f.store.review_worktree_add(&f.id, "api", "main").is_err());
    git(&f.seed, &["commit", "--allow-empty", "-qm", "remote only"]);
    git(&f.bare, &["fetch", "origin"]);
    assert!(f.store.review_worktree_add(&f.id, "api", "main").is_err());
    assert_eq!(f.registry(), before);
    assert!(f.pending().is_empty());
    let local = f
        .store
        .review_worktree_add_with_mode(&f.id, "api", "main", true, &AtomicBool::new(false))
        .unwrap();
    f.confirm(local);
    assert_eq!(git(&f.workspace.join("api"), &["rev-parse", "HEAD"]), old);
    assert_eq!(fs::read(f.bare.join("config")).unwrap(), config);
}

#[test]
fn add_does_not_infer_a_fast_forward_from_shallow_or_promisor_history() {
    let f = Setup::new();
    let old = git(&f.bare, &["rev-parse", "HEAD"]);
    git(&f.seed, &["commit", "--allow-empty", "-qm", "new"]);
    git(&f.bare, &["fetch", "origin"]);
    let refs = git(&f.bare, &["show-ref"]);
    let prior = f.registry();
    let refused = || {
        assert!(f.store.review_worktree_add(&f.id, "api", "main").is_err());
        assert_eq!(git(&f.bare, &["show-ref"]), refs);
        assert_eq!(f.registry(), prior);
        assert!(!f.workspace.join("api").exists() && f.pending().is_empty());
    };
    fs::write(f.bare.join("shallow"), format!("{old}\n")).unwrap();
    refused();
    fs::remove_file(f.bare.join("shallow")).unwrap();
    git(&f.bare, &["config", "remote.origin.promisor", "true"]);
    refused();
    git(&f.bare, &["config", "--unset", "remote.origin.promisor"]);
    git(&f.bare, &["config", "extensions.partialClone", "origin"]);
    refused();
}

#[test]
fn add_keeps_local_commits_and_stops_on_divergence_or_a_moved_remote() {
    let f = Setup::new();
    let local = git(
        &f.bare,
        &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "local"],
    );
    git(&f.bare, &["update-ref", "refs/heads/main", &local]);
    let ahead = f.review("main");
    assert_eq!(ahead.summary().commit, local);
    git(&f.seed, &["commit", "--allow-empty", "-qm", "unrelated"]);
    assert!(
        f.store
            .confirm_worktree_add(ahead, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    git(&f.bare, &["fetch", "origin"]);
    let refs = git(&f.bare, &["show-ref"]);
    assert!(f.store.review_worktree_add(&f.id, "api", "main").is_err());
    assert_eq!(git(&f.bare, &["show-ref"]), refs);
    assert!(!f.workspace.join("api").exists());
    assert!(f.pending().is_empty());
}

#[test]
fn cli_parity_origin_branch_created_after_import_tracks_its_own_tip() {
    let f = Setup::new();
    let tip = f.origin_branch("feature/late");
    let refs = git(&f.bare, &["show-ref"]);
    let review = f.review("feature/late");
    assert_eq!(review.summary().commit, tip);
    assert_eq!(git(&f.bare, &["show-ref"]), refs);
    f.confirm(review);
    let checkout = f.workspace.join("api");
    assert_eq!(
        git(&checkout, &["symbolic-ref", "HEAD"]),
        "refs/heads/feature/late"
    );
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), tip);
    assert_eq!(
        git(
            &checkout,
            &[
                "for-each-ref",
                "--format=%(upstream)",
                "refs/heads/feature/late"
            ]
        ),
        "refs/remotes/origin/feature/late"
    );
    assert_eq!(git(&checkout, &["rev-parse", "@{upstream}"]), tip);
}

#[test]
fn cli_parity_origin_add_rechecks_tracking_before_creating_a_branch() {
    let f = Setup::new();
    f.origin_branch("review");
    git(
        &f.bare,
        &[
            "config",
            "--replace-all",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );
    git(&f.bare, &["fetch", "origin"]);
    let review = f.review("review");
    let prior = f.registry();
    git(&f.bare, &["config", "branch.review.remote", "origin"]);
    git(
        &f.bare,
        &["config", "branch.review.merge", "refs/heads/main"],
    );
    let result = f
        .store
        .confirm_worktree_add(review, &AtomicBool::new(false), |_| {});
    assert!(
        result.is_err(),
        "attached a branch tracking origin/main after review"
    );
    assert_eq!(f.registry(), prior);
    assert!(!f.workspace.join("api").exists());
    assert!(
        !command(&f.bare, &["show-ref", "--verify", "refs/heads/review"])
            .status
            .success()
    );
    assert_eq!(
        git(&f.bare, &["config", "--get-all", "branch.review.merge"]),
        "refs/heads/main"
    );
}

#[test]
fn add_refuses_a_conditional_include_introduced_during_branch_preparation() {
    let f = Setup::new();
    f.origin_branch("review");
    let branch = f.review("review");
    let before = f.registry();
    let refs = git(&f.bare, &["show-ref"]);
    let result = f
        .store
        .confirm_worktree_add(branch, &AtomicBool::new(false), |phase| {
            if phase == "Preparing branch" {
                // Inactive on the bare HEAD, active in the proposed checkout.
                git(
                    &f.bare,
                    &[
                        "config",
                        "includeIf.onbranch:review.path",
                        "worktree.config",
                    ],
                );
            }
        });
    assert!(result.is_err());
    assert_eq!(git(&f.bare, &["show-ref"]), refs);
    assert!(
        !command(&f.bare, &["config", "--get", "branch.review.remote"])
            .status
            .success()
    );
    assert!(!f.workspace.join("api").exists());
    assert_eq!(f.registry(), before);
}

#[test]
fn cli_parity_local_add_rejects_multiple_merge_targets() {
    let f = Setup::new();
    f.origin_branch("other");
    git(
        &f.bare,
        &[
            "config",
            "--replace-all",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );
    git(&f.bare, &["fetch", "origin"]);
    git(
        &f.bare,
        &["config", "--replace-all", "branch.main.remote", "origin"],
    );
    git(
        &f.bare,
        &[
            "config",
            "--replace-all",
            "branch.main.merge",
            "refs/heads/other",
        ],
    );
    git(
        &f.bare,
        &["config", "--add", "branch.main.merge", "refs/heads/main"],
    );
    let prior = f.registry();
    assert!(
        f.store.review_worktree_add(&f.id, "api", "main").is_err(),
        "review accepted two upstream merge targets"
    );
    assert_eq!(f.registry(), prior);
    assert!(f.pending().is_empty());
    assert!(!f.workspace.join("api").exists());
}

#[test]
fn add_rechecks_case_aliases_even_when_packed_heads_have_the_same_tip() {
    let f = Setup::new();
    let review = f.review("main");
    let prior = f.registry();
    git(&f.bare, &["pack-refs", "--all"]);
    let packed = f.bare.join("packed-refs");
    let tip = git(&f.bare, &["rev-parse", "HEAD"]);
    let refs = fs::read_to_string(&packed).unwrap().replace(
        &format!("{tip} refs/heads/main\n"),
        &format!("{tip} refs/heads/Main\n{tip} refs/heads/main\n"),
    );
    fs::write(&packed, &refs).unwrap();
    let heads = f.bare.join("refs/heads");
    fs::create_dir_all(&heads).unwrap();
    // A real loose ref permits a read-only volume check on overlay filesystems.
    fs::write(heads.join("alias-probe"), format!("{tip}\n")).unwrap();
    let aliases = heads.join("Alias-probe").is_file();
    if aliases {
        for name in ["Main", "main"] {
            assert!(
                f.store.review_worktree_add(&f.id, "api", name).is_err(),
                "{name}"
            );
        }
        assert!(
            f.store
                .confirm_worktree_add(review, &AtomicBool::new(false), |_| {})
                .is_err()
        );
        assert_eq!(f.registry(), prior);
        assert!(f.pending().is_empty());
        assert!(!f.workspace.join("api").exists());
        assert_eq!(fs::read_to_string(&packed).unwrap(), refs);
    } else {
        f.confirm(review);
    }
}

#[test]
fn case_distinct_tags_alone_require_safe_ref_storage() {
    let f = Setup::new();
    let old = git(&f.seed, &["rev-parse", "HEAD"]);
    git(&f.seed, &["commit", "--allow-empty", "-qm", "new release"]);
    let new = git(&f.seed, &["rev-parse", "HEAD"]);
    fs::write(
        f.seed.join(".git/packed-refs"),
        format!(
            "# pack-refs with: peeled fully-peeled sorted\n{old} refs/tags/V1\n{new} refs/tags/v1\n"
        ),
    )
    .unwrap();
    let insensitive = f.bare.with_file_name("API.git").is_dir();
    let review = f.store.review_clone(&f.seed, "tagged").unwrap();
    let bare = f.bare.with_file_name("tagged.git");
    let clone = f
        .store
        .confirm_clone(review, &AtomicBool::new(false), |_| {});
    if insensitive
        && !command(
            &f.root,
            &["init", "--bare", "--ref-format=reftable", "probe.git"],
        )
        .status
        .success()
    {
        assert!(clone.unwrap_err().to_string().contains("reftable"));
        assert!(!bare.exists());
        return;
    }
    clone.unwrap();
    if insensitive {
        assert_eq!(git(&bare, &["rev-parse", "--show-ref-format"]), "reftable");
    }
    assert_eq!(git(&bare, &["rev-parse", "refs/tags/V1"]), old);
    assert_eq!(git(&bare, &["rev-parse", "refs/tags/v1"]), new);
}

#[test]
fn cli_parity_case_distinct_branches_cannot_change_another_checkouts_head() {
    let f = Setup::new();
    let a = git(&f.seed, &["rev-parse", "HEAD"]);
    fs::write(f.seed.join("tracked.txt"), "lowercase content").unwrap();
    git(&f.seed, &["commit", "-qam", "lowercase"]);
    let b = git(&f.seed, &["rev-parse", "HEAD"]);
    // Model a case-sensitive server on a case-insensitive test volume, like
    // TestClonePreservesCaseDistinctRefs in internal/gitcli/ref_storage_test.go.
    fs::write(f.seed.join(".git/packed-refs"), format!(
        "# pack-refs with: peeled fully-peeled sorted\n{a} refs/heads/Feature\n{b} refs/heads/feature\n"
    )).unwrap();
    let lower_root = f.root.join("another");
    let other = register_folder(&f.store, &lower_root);
    let insensitive = f.bare.with_file_name("API.git").is_dir();
    let supports_reftable = command(
        &f.root,
        &["init", "--bare", "--ref-format=reftable", "probe.git"],
    )
    .status
    .success();
    let refused = |reason: String| {
        let reason = reason.to_lowercase();
        assert!(
            ["case", "ref format", "collision", "spelling", "reftable"]
                .iter()
                .any(|word| reason.contains(word)),
            "unrelated refusal: {reason}"
        );
    };
    let clone = f.store.review_clone(&f.seed, "pair").and_then(|review| {
        f.store
            .confirm_clone(review, &AtomicBool::new(false), |_| {})
    });
    if let Err(e) = clone {
        assert!(
            insensitive && !supports_reftable,
            "unexpected clone refusal: {e}"
        );
        refused(e.to_string());
        assert!(!f.bare.with_file_name("pair.git").exists());
        return;
    }
    let bare = f.bare.with_file_name("pair.git");
    let remote_names = git(
        &bare,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/remotes/origin/",
        ],
    );
    if insensitive {
        assert_eq!(git(&bare, &["rev-parse", "--show-ref-format"]), "reftable");
    }
    // Git's files backend can report success while keeping only one of the pair.
    for (branch, tip) in [("Feature", &a), ("feature", &b)] {
        let name = format!("refs/remotes/origin/{branch}");
        assert!(
            remote_names.lines().any(|r| r == name),
            "lost exact tracking ref {name}"
        );
        assert_eq!(&git(&bare, &["rev-parse", "--verify", &name]), tip);
    }
    for (id, branch, expected) in [(&f.id, "Feature", &a), (&other, "feature", &b)] {
        let review = f.store.review_worktree_add(id, "pair", branch).unwrap();
        assert_eq!(&review.summary().commit, expected);
        f.store
            .confirm_worktree_add(review, &AtomicBool::new(false), |_| {})
            .unwrap();
    }
    let upper = f.workspace.join("pair");
    let lower = lower_root.join("pair");
    assert_eq!(git(&lower, &["rev-parse", "HEAD"]), b);
    fs::write(upper.join("tracked.txt"), "change only Feature").unwrap();
    git(&upper, &["commit", "-qam", "upper only"]);
    assert_eq!(git(&lower, &["symbolic-ref", "HEAD"]), "refs/heads/feature");
    assert_eq!(
        git(&lower, &["rev-parse", "HEAD"]),
        b,
        "committing to Feature moved feature"
    );
    assert!(git(&lower, &["status", "--porcelain"]).is_empty());
}
