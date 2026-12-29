use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};

use bearforge_tauri::{
    FolderInspection, WorkspaceError, WorkspaceRemovalReview, WorkspaceStore, WorkspaceSummary,
};
use serde_json::Value;

fn git(folder: &Path, args: &[&str]) -> String {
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
    let out = command
        .arg("-C")
        .arg(folder)
        .args([
            "-c",
            "user.name=Removal fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn register(store: &WorkspaceStore, folder: &Path) -> WorkspaceSummary {
    fs::create_dir(folder).unwrap();
    let FolderInspection::Empty(review) = store.inspect_folder(folder).unwrap() else {
        panic!("expected an empty workspace")
    };
    store.create_workspace(review).unwrap()
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    store: WorkspaceStore,
    workspace: WorkspaceSummary,
    checkout: PathBuf,
    bare: PathBuf,
}

impl Fixture {
    fn empty() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let store = WorkspaceStore::new(root.join("data"));
        let workspace = register(&store, &root.join("workspace"));
        let checkout = workspace.folder.join("api");
        let bare = root.join("storage/api.git");
        Self {
            _temp: temp,
            root,
            store,
            workspace,
            checkout,
            bare,
        }
    }

    fn linked() -> Self {
        let f = Self::empty();
        f.add_repository();
        f
    }

    fn add_repository(&self) {
        let storage = self.root.join("storage");
        fs::create_dir(&storage).unwrap();
        self.store
            .confirm_bare_storage(self.store.review_bare_storage(&storage).unwrap())
            .unwrap();
        git(&self.root, &["init", "-q", "--initial-branch=main", "seed"]);
        let seed = self.root.join("seed");
        fs::write(seed.join("tracked"), b"seed").unwrap();
        fs::write(seed.join(".gitignore"), b"*.ignored\n").unwrap();
        git(&seed, &["add", "tracked", ".gitignore"]);
        git(&seed, &["commit", "-qm", "initial"]);
        self.clone_and_add("api");
    }

    fn clone_and_add(&self, repository: &str) {
        let clone = self
            .store
            .review_clone(&self.root.join("seed"), repository)
            .unwrap();
        self.store
            .confirm_clone(clone, &AtomicBool::new(false), |_| {})
            .unwrap();
        self.add_checkout(&self.workspace, repository, "main");
    }

    fn add_checkout(&self, workspace: &WorkspaceSummary, repository: &str, branch: &str) {
        let review = self
            .store
            .review_worktree_add(&workspace.id, repository, branch)
            .unwrap();
        self.store
            .confirm_worktree_add(review, &AtomicBool::new(false), |_| {})
            .unwrap();
    }

    fn review(&self, delete: bool) -> WorkspaceRemovalReview {
        self.store
            .review_workspace_removal(&self.workspace.id, &self.workspace.folder, delete)
            .unwrap()
    }

    fn confirm(&self, review: WorkspaceRemovalReview) -> Result<(), WorkspaceError> {
        self.store
            .confirm_workspace_removal(review, &AtomicBool::new(false), |_| {})
    }

    fn registry(&self) -> Vec<u8> {
        fs::read(self.store.data_dir().join("state.json")).unwrap()
    }

    fn pause_deletion(&self, at: &str) -> String {
        let cancel = AtomicBool::new(false);
        let review = self.review(true);
        assert!(review.can_confirm(), "{review:?}");
        let error = self
            .store
            .confirm_workspace_removal(review, &cancel, |phase| {
                if phase == at {
                    cancel.store(true, Ordering::Release);
                }
            })
            .unwrap_err();
        assert_eq!(error.code(), "workspace_removal_canceled");
        let operations = self.store.list_workspace_removals().unwrap();
        assert_eq!(operations.len(), 1);
        assert!(operations[0].can_resume);
        assert_eq!(
            operations[0].destination.as_ref(),
            Some(&self.workspace.folder)
        );
        operations[0].id.clone()
    }

    fn registrations(&self) -> String {
        git(&self.bare, &["worktree", "list", "--porcelain"])
    }

    fn assert_blocked(&self) -> Value {
        let registry = self.registry();
        let registrations = self.registrations();
        let review = self.review(true);
        let result = serde_json::to_value(&review).unwrap();
        assert!(!review.can_confirm(), "{result}");
        assert_eq!(
            self.confirm(review).unwrap_err().code(),
            "workspace_removal_blocked"
        );
        assert_eq!(self.registry(), registry);
        assert_eq!(self.registrations(), registrations);
        assert!(self.store.list_workspace_removals().unwrap().is_empty());
        assert!(self.checkout.is_dir());
        result
    }
}

#[test]
fn deletion_rechecks_an_empty_folder_at_the_last_step_and_can_resume_after_a_refusal() {
    let f = Fixture::empty();
    let registry = f.registry();
    let late = f.workspace.folder.join("late");
    let review = f.review(true);
    let error = f
        .store
        .confirm_workspace_removal(review, &AtomicBool::new(false), |phase| {
            if phase == "Removing the empty workspace folder" {
                fs::write(&late, "keep").unwrap();
            }
        })
        .unwrap_err();
    assert!(error.to_string().contains("late"), "{error}");
    assert_eq!(fs::read(&late).unwrap(), b"keep");
    assert_eq!(f.registry(), registry);
    let restarted = WorkspaceStore::new(f.store.data_dir().into());
    let operation = &restarted.list_workspace_removals().unwrap()[0];
    assert!(!f.review(false).can_confirm());
    fs::rename(&late, f.root.join("kept")).unwrap();
    restarted
        .resume_workspace_removal(&operation.id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert!(!f.workspace.folder.try_exists().unwrap());
    assert!(restarted.list_workspaces().unwrap().is_empty());
    assert!(restarted.list_workspace_removals().unwrap().is_empty());
}

#[test]
fn recovery_never_deletes_a_replacement_even_if_it_is_empty() {
    let f = Fixture::empty();
    let registry = f.registry();
    let id = f.pause_deletion("Removing the empty workspace folder");
    let moved = f.root.join("original");
    fs::rename(&f.workspace.folder, &moved).unwrap();
    fs::create_dir(&f.workspace.folder).unwrap();
    let restarted = WorkspaceStore::new(f.store.data_dir().into());
    restarted
        .resume_workspace_removal(&id, &AtomicBool::new(false), |_| {})
        .unwrap_err();
    assert_eq!(f.registry(), registry);
    assert!(f.workspace.folder.is_dir());
    assert!(moved.is_dir());
    assert_eq!(restarted.list_workspace_removals().unwrap()[0].id, id);
}

#[test]
fn recovery_publishes_an_already_deleted_folder_only_if_the_path_is_still_vacant() {
    let f = Fixture::empty();
    let registry = f.registry();
    let id = f.pause_deletion("Removing the workspace from Bearforge");
    assert_eq!(f.registry(), registry);
    assert!(!f.workspace.folder.try_exists().unwrap());
    let restarted = WorkspaceStore::new(f.store.data_dir().into());
    let resume = || restarted.resume_workspace_removal(&id, &AtomicBool::new(false), |_| {});
    fs::create_dir(&f.workspace.folder).unwrap();
    fs::write(f.workspace.folder.join("notes"), "new owner").unwrap();
    resume().unwrap_err();
    assert_eq!(f.registry(), registry);
    assert_eq!(
        fs::read(f.workspace.folder.join("notes")).unwrap(),
        b"new owner"
    );
    fs::rename(&f.workspace.folder, f.root.join("kept")).unwrap();
    resume().unwrap();
    assert!(restarted.list_workspaces().unwrap().is_empty());
    assert!(restarted.list_workspace_removals().unwrap().is_empty());
    assert!(f.store.data_dir().join("registry-initialized").is_file());
}

#[test]
fn recovery_after_publication_only_retires_the_checkpoint() {
    let f = Fixture::empty();
    let id = f.pause_deletion("Finalizing workspace deletion");
    let published = f.registry();
    assert!(f.store.list_workspaces().unwrap().is_empty());
    fs::create_dir(&f.workspace.folder).unwrap();
    fs::write(f.workspace.folder.join("notes"), b"replacement").unwrap();
    let restarted = WorkspaceStore::new(f.store.data_dir().into());
    restarted
        .resume_workspace_removal(&id, &AtomicBool::new(false), |_| {})
        .unwrap();
    assert_eq!(
        fs::read(f.workspace.folder.join("notes")).unwrap(),
        b"replacement"
    );
    assert_eq!(f.registry(), published);
    assert!(restarted.list_workspace_removals().unwrap().is_empty());
}

#[test]
fn a_link_inside_a_checkout_never_exposes_its_target_to_deletion() {
    let f = Fixture::linked();
    let outside = f.root.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("notes"), "private").unwrap();
    let review = f.review(true);
    assert!(review.can_confirm(), "{review:?}");
    let registry = f.registry();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, f.checkout.join("link")).unwrap();
    #[cfg(windows)]
    assert!(
        Command::new("cmd.exe")
            .current_dir(&f.root)
            .args([
                "/D",
                "/C",
                "mklink",
                "/J",
                "workspace\\api\\link",
                "outside"
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    f.confirm(review).unwrap_err();
    let review = f.assert_blocked();
    assert!(
        review["members"][0]["blockers"]
            .to_string()
            .contains("link"),
        "{review}"
    );
    assert_eq!(fs::read(outside.join("notes")).unwrap(), b"private");
    assert_eq!(f.registry(), registry);
}

#[test]
fn a_redirected_object_store_cannot_prove_that_history_will_survive() {
    let f = Fixture::linked();
    let pack = f.bare.join("objects/pack");
    let outside = f.root.join("outside");
    fs::rename(&pack, &outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &pack).unwrap();
    #[cfg(windows)]
    assert!(
        Command::new("cmd.exe")
            .current_dir(&f.root)
            .args([
                "/D",
                "/C",
                "mklink",
                "/J",
                "storage\\api.git\\objects\\pack",
                "outside"
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    let review = f.assert_blocked();
    assert!(
        review["members"][0]["blockers"]
            .to_string()
            .contains("objects"),
        "{review}"
    );
    assert!(outside.is_dir());
    assert!(pack.is_dir());
}

#[test]
fn an_unmanaged_bare_repository_cannot_share_a_managed_checkout_claim() {
    let f = Fixture::linked();
    let storage = f.bare.parent().unwrap();
    // Use a same-stem sibling where the volume permits one, and exercise
    // the same conflicting registration with a distinct name elsewhere.
    let other = if storage.join("api.GIT").try_exists().unwrap() {
        "other.git"
    } else {
        "api.GIT"
    };
    git(storage, &["init", "--bare", "-q", other]);
    let extra = storage.join(other).join("worktrees/extra");
    fs::create_dir_all(&extra).unwrap();
    for name in ["HEAD", "gitdir", "commondir"] {
        fs::copy(f.bare.join("worktrees/api").join(name), extra.join(name)).unwrap();
    }
    let review = f.assert_blocked();
    assert!(review["blockers"].to_string().contains(other), "{review}");
    assert!(extra.join("gitdir").is_file());
}

#[test]
fn nested_workspace_and_a_missing_unmanaged_git_checkout_still_claim_their_paths() {
    let f = Fixture::empty();
    let nested = register(&f.store, &f.workspace.folder.join("nested"));
    fs::rename(&nested.folder, f.root.join("moved")).unwrap();
    let review = f.review(true);
    assert!(!review.can_confirm());
    assert!(
        serde_json::to_value(&review).unwrap()["blockers"]
            .to_string()
            .contains("nested")
    );
    assert!(f.workspace.folder.is_dir());

    let f = Fixture::linked();
    git(
        &f.bare,
        &[
            "worktree",
            "add",
            "--detach",
            "../../workspace/other",
            "main",
        ],
    );
    fs::rename(f.workspace.folder.join("other"), f.root.join("other")).unwrap();
    let result = f.assert_blocked();
    assert!(result["blockers"].to_string().contains("other"), "{result}");
    assert!(f.root.join("other/.git").is_file());
}

#[test]
fn unregister_only_preserves_working_files_index_refs_and_git_registration() {
    let f = Fixture::linked();
    fs::write(f.checkout.join("tracked"), b"staged").unwrap();
    git(&f.checkout, &["add", "tracked"]);
    fs::write(f.checkout.join("tracked"), b"unstaged").unwrap();
    fs::write(f.checkout.join("cache.ignored"), b"ignored").unwrap();
    fs::write(f.workspace.folder.join("notes"), b"keep").unwrap();
    let registry = f.registry();
    let registrations = f.registrations();
    let index = f.bare.join("worktrees/api/index");
    let original = fs::read(&index).unwrap();
    let head = git(&f.checkout, &["rev-parse", "HEAD"]);

    let review = f.review(false);
    let value = serde_json::to_value(&review).unwrap();
    assert_eq!(value["workspaceId"], f.workspace.id);
    assert_eq!(value["folder"], f.workspace.folder.to_str().unwrap());
    assert_eq!(value["deleteFolder"], false);
    assert_eq!(value["members"][0]["repositoryId"], "api");
    assert_eq!(value["members"][0]["branch"], "main");
    assert_eq!(value["members"][0]["path"], f.checkout.to_str().unwrap());
    assert_eq!(f.registry(), registry);
    assert!(review.can_confirm(), "{value}");
    f.confirm(review).unwrap();

    let reopened = WorkspaceStore::new(f.store.data_dir().into());
    assert!(reopened.list_workspaces().unwrap().is_empty());
    assert_eq!(
        reopened.open_workspace(&f.workspace.id).unwrap_err().code(),
        "not_registered"
    );
    let repositories = reopened.list_repository_catalog().unwrap();
    assert_eq!(repositories[0].id, "api");
    assert_eq!(repositories[0].workspace_count, 0);
    assert_eq!(f.registrations(), registrations);
    assert_eq!(fs::read(index).unwrap(), original);
    assert_eq!(git(&f.checkout, &["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(f.checkout.join("tracked")).unwrap(), b"unstaged");
    assert_eq!(
        fs::read(f.checkout.join("cache.ignored")).unwrap(),
        b"ignored"
    );
    assert_eq!(fs::read(f.workspace.folder.join("notes")).unwrap(), b"keep");
    assert!(reopened.list_workspace_removals().unwrap().is_empty());
}

#[test]
fn delete_removes_only_the_reviewed_worktree_and_preserves_local_history_and_shared_storage() {
    let f = Fixture::linked();
    let sibling = register(&f.store, &f.root.join("sibling"));
    git(&f.bare, &["branch", "second", "main"]);
    f.add_checkout(&sibling, "api", "second");
    let other = sibling.folder.join("api");
    let sibling_head = git(&other, &["rev-parse", "HEAD"]);
    git(
        &f.checkout,
        &["commit", "--allow-empty", "-qm", "local only"],
    );
    let head = git(&f.checkout, &["rev-parse", "HEAD"]);
    assert_ne!(head, sibling_head);
    let registry = f.registry();
    let registrations = f.registrations();

    let review = f.review(true);
    let value = serde_json::to_value(&review).unwrap();
    assert!(review.can_confirm(), "{value}");
    assert_eq!(value["deleteFolder"], true);
    assert_eq!(value["members"][0]["head"], head);
    assert_eq!(f.registry(), registry);
    assert_eq!(f.registrations(), registrations);
    f.confirm(review).unwrap();

    assert!(!f.workspace.folder.try_exists().unwrap());
    assert_eq!(git(&f.bare, &["rev-parse", "refs/heads/main"]), head);
    assert_eq!(git(&other, &["rev-parse", "HEAD"]), sibling_head);
    assert_eq!(fs::read(other.join("tracked")).unwrap(), b"seed");
    let registrations = f.registrations();
    assert!(!registrations.contains("branch refs/heads/main"));
    assert!(registrations.contains("branch refs/heads/second"));
    let workspaces = f.store.list_workspaces().unwrap();
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0].workspace.id, sibling.id);
    assert_eq!(
        f.store.list_repository_catalog().unwrap()[0].workspace_count,
        1
    );
    assert!(f.store.list_workspace_removals().unwrap().is_empty());
}

#[test]
fn resume_keeps_the_first_removal_and_rechecks_the_remaining_checkout() {
    let f = Fixture::linked();
    f.clone_and_add("beta");
    let beta = f.workspace.folder.join("beta");
    let beta_bare = f.root.join("storage/beta.git");
    let registration = git(&beta_bare, &["worktree", "list", "--porcelain"]);
    let head = git(&beta, &["rev-parse", "HEAD"]);
    let registry = f.registry();
    let review = f.review(true);
    assert!(review.can_confirm(), "{review:?}");
    let pause = AtomicBool::new(false);
    let error = f
        .store
        .confirm_workspace_removal(review, &pause, |phase| {
            if phase == "Removing checkout beta" {
                pause.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
    assert_eq!(error.code(), "workspace_removal_canceled");
    assert!(!f.checkout.try_exists().unwrap());
    assert!(!f.registrations().contains("branch refs/heads/main"));
    assert_eq!(fs::read(beta.join("tracked")).unwrap(), b"seed");
    assert_eq!(f.registry(), registry);

    let restarted = WorkspaceStore::new(f.store.data_dir().into());
    let pending = restarted.list_workspace_removals().unwrap();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].can_resume);
    let resume =
        || restarted.resume_workspace_removal(&pending[0].id, &AtomicBool::new(false), |_| {});
    fs::write(beta.join("tracked"), b"late edits").unwrap();
    resume().unwrap_err();
    assert_eq!(
        restarted.list_workspace_removals().unwrap()[0].id,
        pending[0].id
    );
    assert_eq!(f.registry(), registry);
    assert!(!f.checkout.try_exists().unwrap());
    assert_eq!(
        git(&beta_bare, &["worktree", "list", "--porcelain"]),
        registration
    );
    assert_eq!(fs::read(beta.join("tracked")).unwrap(), b"late edits");

    fs::write(beta.join("tracked"), b"seed").unwrap();
    resume().unwrap();
    assert!(!f.workspace.folder.try_exists().unwrap());
    for bare in [&f.bare, &beta_bare] {
        assert_eq!(git(bare, &["rev-parse", "refs/heads/main"]), head);
        assert!(
            !git(bare, &["worktree", "list", "--porcelain"]).contains("branch refs/heads/main")
        );
    }
    assert!(restarted.list_workspace_removals().unwrap().is_empty());
    assert!(restarted.list_workspaces().unwrap().is_empty());
    assert_eq!(restarted.list_repository_catalog().unwrap().len(), 2);
}

#[test]
fn dirty_checkout_reports_each_kind_of_change_and_leaves_index_unchanged() {
    let f = Fixture::linked();
    fs::write(f.checkout.join("tracked"), b"staged").unwrap();
    git(&f.checkout, &["add", "tracked"]);
    fs::write(f.checkout.join("tracked"), b"unstaged").unwrap();
    fs::write(f.checkout.join("untracked"), b"new").unwrap();
    fs::write(f.checkout.join("cache.ignored"), b"ignored").unwrap();
    let index = f.bare.join("worktrees/api/index");
    let original = fs::read(&index).unwrap();
    let value = f.assert_blocked();
    let member = &value["members"][0];
    assert_eq!(member["repositoryId"], "api");
    let blockers = member["blockers"].to_string().to_lowercase();
    for kind in ["staged", "unstaged", "untracked", "ignored"] {
        assert!(
            blockers
                .split(|c: char| !c.is_alphabetic())
                .any(|word| word == kind),
            "{value}"
        );
    }
    assert_eq!(fs::read(index).unwrap(), original);
    assert_eq!(fs::read(f.checkout.join("tracked")).unwrap(), b"unstaged");
    assert_eq!(fs::read(f.checkout.join("untracked")).unwrap(), b"new");
    assert_eq!(
        fs::read(f.checkout.join("cache.ignored")).unwrap(),
        b"ignored"
    );
}

#[test]
fn unmanaged_files_repositories_and_worktrees_are_named_and_preserved() {
    let f = Fixture::linked();
    fs::write(f.workspace.folder.join("notes.txt"), b"outside").unwrap();
    git(&f.workspace.folder, &["init", "-q", "unmanaged"]);
    git(
        &f.bare,
        &[
            "worktree",
            "add",
            "--detach",
            "../../workspace/external",
            "main",
        ],
    );
    let value = f.assert_blocked();
    let blockers = value["blockers"].to_string();
    for name in ["notes.txt", "unmanaged", "external"] {
        assert!(blockers.contains(name), "{value}");
    }
    assert_eq!(
        fs::read(f.workspace.folder.join("notes.txt")).unwrap(),
        b"outside"
    );
    assert!(f.workspace.folder.join("unmanaged/.git").is_dir());
    assert!(f.workspace.folder.join("external/.git").is_file());
}

#[test]
fn nested_git_and_hidden_tracked_edits_cannot_be_lost() {
    let f = Fixture::linked();
    git(
        &f.checkout,
        &["update-index", "--assume-unchanged", "tracked"],
    );
    fs::write(f.checkout.join("tracked"), b"hidden").unwrap();
    assert!(git(&f.checkout, &["status", "--porcelain"]).is_empty());
    f.assert_blocked();
    assert_eq!(fs::read(f.checkout.join("tracked")).unwrap(), b"hidden");
    git(
        &f.checkout,
        &["update-index", "--no-assume-unchanged", "tracked"],
    );
    fs::write(f.checkout.join("tracked"), b"seed").unwrap();
    git(&f.checkout, &["init", "-q", "nested"]);
    let value = f.assert_blocked();
    assert!(
        value["members"][0]["blockers"]
            .to_string()
            .to_lowercase()
            .contains("nested"),
        "{value}"
    );
    assert!(f.checkout.join("nested/.git").is_dir());
}

#[test]
fn unreadable_index_and_private_history_are_not_discarded() {
    let f = Fixture::linked();
    let index = f.bare.join("worktrees/api/index");
    let original = fs::read(&index).unwrap();
    fs::write(&index, b"corrupt").unwrap();
    let value = f.assert_blocked();
    assert!(
        !value["members"][0]["blockers"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(fs::read(&index).unwrap(), b"corrupt");
    fs::write(index, original).unwrap();
    let private = git(
        &f.checkout,
        &["commit-tree", "HEAD^{tree}", "-m", "private commit"],
    );
    let reference = "refs/worktree/keep";
    git(
        &f.checkout,
        &["update-ref", "--create-reflog", reference, &private],
    );
    let value = f.assert_blocked();
    assert!(
        value["members"][0]["blockers"]
            .to_string()
            .to_lowercase()
            .contains("private"),
        "{value}"
    );
    assert_eq!(git(&f.checkout, &["rev-parse", reference]), private);
    assert_eq!(
        git(&f.checkout, &["reflog", "show", "--format=%H", reference]),
        private
    );
}

#[test]
fn both_actions_reject_a_changed_workspace_claim_or_different_displayed_folder() {
    let f = Fixture::empty();
    let aside = f.root.join("aside");
    let reviews = [f.review(false), f.review(true)];
    let registry = f.registry();
    fs::rename(&f.workspace.folder, &aside).unwrap();
    fs::create_dir(&f.workspace.folder).unwrap();
    for review in reviews {
        assert!(review.can_confirm());
        f.confirm(review).unwrap_err();
    }
    assert!(f.workspace.folder.is_dir());
    assert!(aside.is_dir());
    fs::remove_dir(&f.workspace.folder).unwrap();
    fs::rename(&aside, &f.workspace.folder).unwrap();
    for delete in [false, true] {
        let wrong = f
            .store
            .review_workspace_removal(&f.workspace.id, &f.root, delete);
        assert_eq!(wrong.unwrap_err().code(), "workspace_removal_stale");
    }
    assert_eq!(f.registry(), registry);
    assert!(f.store.list_workspace_removals().unwrap().is_empty());
}

#[test]
fn both_actions_reject_members_added_after_review() {
    let f = Fixture::empty();
    let reviews = [f.review(false), f.review(true)];
    f.add_repository();
    let registry = f.registry();
    let registrations = f.registrations();
    for review in reviews {
        assert!(review.can_confirm());
        assert_eq!(
            f.confirm(review).unwrap_err().code(),
            "workspace_removal_stale"
        );
    }
    assert_eq!(f.registry(), registry);
    assert_eq!(f.registrations(), registrations);
    assert_eq!(fs::read(f.checkout.join("tracked")).unwrap(), b"seed");
    assert!(f.store.list_workspace_removals().unwrap().is_empty());
}

#[test]
fn a_new_pending_operation_prevents_both_confirmations() {
    let f = Fixture::empty();
    let reviews = [f.review(false), f.review(true)];
    let registry = f.registry();
    let pending = f.store.data_dir().join("operations/pending");
    fs::create_dir_all(&pending).unwrap();
    let operation = pending.join("unknown.json");
    fs::write(&operation, b"other operation").unwrap();
    for review in reviews {
        assert!(review.can_confirm());
        f.confirm(review).unwrap_err();
    }
    assert_eq!(f.registry(), registry);
    assert_eq!(fs::read(operation).unwrap(), b"other operation");
    assert!(f.workspace.folder.is_dir());
    assert!(f.store.list_workspace_removals().unwrap().is_empty());
}

#[test]
fn changed_registration_and_misdirected_git_metadata_are_preserved() {
    let f = Fixture::linked();
    let registry = f.registry();
    let review = f.review(true);
    assert!(review.can_confirm());
    git(&f.bare, &["worktree", "lock", "../../workspace/api"]);
    let registrations = f.registrations();
    f.confirm(review).unwrap_err();
    assert_eq!(f.registry(), registry);
    assert_eq!(f.registrations(), registrations);
    assert!(f.store.list_workspace_removals().unwrap().is_empty());

    git(&f.bare, &["worktree", "unlock", "../../workspace/api"]);
    let pointer = f.checkout.join(".git");
    let seed = f.root.join("seed");
    let head = git(&seed, &["rev-parse", "HEAD"]);
    let redirected = b"gitdir: ../../seed/.git\n";
    fs::write(&pointer, redirected).unwrap();
    let value = f.assert_blocked();
    assert!(
        !value["members"][0]["blockers"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(fs::read(pointer).unwrap(), redirected);
    assert_eq!(git(&seed, &["rev-parse", "HEAD"]), head);
    assert_eq!(fs::read(f.checkout.join("tracked")).unwrap(), b"seed");
}

#[test]
fn a_late_ignored_file_or_clean_commit_invalidates_deletion_before_any_effect() {
    let f = Fixture::linked();
    let registry = f.registry();
    let ignored = f.checkout.join("late.ignored");
    let review = f.review(true);
    assert!(review.can_confirm());
    let registrations = f.registrations();
    fs::write(&ignored, b"new content").unwrap();
    f.confirm(review).unwrap_err();
    assert_eq!(fs::read(&ignored).unwrap(), b"new content");
    assert_eq!(f.registrations(), registrations);
    fs::remove_file(ignored).unwrap();

    let review = f.review(true);
    assert!(review.can_confirm());
    git(
        &f.checkout,
        &["commit", "--allow-empty", "-qm", "changed since review"],
    );
    let registrations = f.registrations();
    f.confirm(review).unwrap_err();
    assert_eq!(f.registrations(), registrations);
    assert_eq!(fs::read(f.checkout.join("tracked")).unwrap(), b"seed");
    assert_eq!(f.registry(), registry);
    assert!(f.store.list_workspace_removals().unwrap().is_empty());
}
