use super::*;
use std::fs;
use tempfile::TempDir;

fn fixture(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Git::find().unwrap().isolated_command();
    let out = cmd.arg("-C").arg(dir).args(args).output().unwrap();
    assert!(out.status.success(), "fixture command failed {args:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

struct Repos {
    _temp: TempDir,
    root: PathBuf,
    origin: PathBuf,
    bare: PathBuf,
    git: Git,
}
impl Repos {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let origin = root.join("source");
        fixture(&root, &["init", "-q", "-b", "main", "source"]);
        fs::write(origin.join("tracked.txt"), "initial").unwrap();
        fixture(&origin, &["add", "tracked.txt"]);
        Self::commit(&origin);
        let bare = root.join("api.git");
        let git = Git::find().unwrap();
        git.clone_local_bare(&origin, &bare, &AtomicBool::new(false))
            .unwrap();
        Self {
            _temp: tmp,
            root,
            origin,
            bare,
            git,
        }
    }
    fn commit(dir: &Path) {
        fixture(
            dir,
            &[
                "-c",
                "user.name=T",
                "-c",
                "user.email=t@invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "commit",
            ],
        );
    }
}

#[test]
fn advisory_probes_verify_git_metadata_without_discovering_another_root() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    assert!(
        f.git
            .is_standalone_repository(&f.bare, true, &cancel)
            .unwrap()
    );
    assert!(
        f.git
            .is_standalone_repository(&f.origin.join(".git"), false, &cancel)
            .unwrap()
    );
    assert!(
        !f.git
            .is_standalone_repository(&f.root, true, &cancel)
            .unwrap()
    );

    let checkout = f.root.join("checkout");
    f.git
        .add_linked_worktree(&f.bare, &checkout, "main", &cancel)
        .unwrap();
    let hint = Git::worktree_bare_hint(&checkout).unwrap().unwrap();
    assert!(equal_path(&hint, &f.bare).unwrap());
    assert_eq!(
        f.git
            .verified_linked_branch(&checkout, &f.bare, &cancel)
            .unwrap()
            .as_deref(),
        Some("main")
    );

    let other = f.root.join("other");
    fs::create_dir(&other).unwrap();
    fs::copy(checkout.join(".git"), other.join(".git")).unwrap();
    assert!(
        f.git
            .verified_linked_branch(&other, &f.bare, &cancel)
            .is_err()
    );
}

#[test]
fn advisory_origin_comparison_is_local_and_handles_equivalent_paths() {
    let f = Repos::new();
    let expected = git_path(&f.origin).unwrap();
    let equivalent = format!("{expected}/../source");
    let cancel = AtomicBool::new(false);
    fixture(&f.bare, &["config", "remote.origin.url", &equivalent]);
    assert!(
        f.git
            .managed_origin_matches(&f.bare, &expected, &cancel)
            .unwrap()
    );
    f.git.verify_managed_origin(&f.bare, &expected).unwrap();
    fixture(
        &f.bare,
        &[
            "config",
            "remote.origin.url",
            "https://account:fixture@example.invalid/other.git",
        ],
    );
    assert!(
        !f.git
            .managed_origin_matches(&f.bare, &expected, &cancel)
            .unwrap()
    );
}

#[test]
fn missing_checkout_probe_refuses_a_redirected_common_directory() {
    let f = Repos::new();
    let checkout = f.root.join("checkout");
    let absent = f.root.join("aside");
    let foreign = f.root.join("foreign.git");
    let cancel = AtomicBool::new(false);
    f.git
        .add_linked_worktree(&f.bare, &checkout, "main", &cancel)
        .unwrap();
    fs::rename(&checkout, absent).unwrap();
    assert!(
        f.git
            .missing_worktree_is_registered(&f.bare, &checkout, &cancel)
            .unwrap()
    );

    fs::rename(&f.bare, &foreign).unwrap();
    fs::create_dir(&f.bare).unwrap();
    fs::write(f.bare.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    fs::write(
        f.bare.join("commondir"),
        format!("{}\n", git_path(&foreign).unwrap()),
    )
    .unwrap();
    assert!(
        f.git
            .missing_worktree_is_registered(&f.bare, &checkout, &cancel)
            .is_err()
    );
}

#[test]
fn a_new_local_branch_is_created_from_the_reviewed_head_without_origin() {
    let f = Repos::new();
    let branch = "feature/local";
    let id = Uuid::new_v4().to_string();
    let oid = f.git.local_head_commit(&f.bare).unwrap();
    let cancel = AtomicBool::new(false);
    fs::rename(&f.origin, f.root.join("disconnected")).unwrap();
    let prepare = |operation: &str| {
        f.git
            .prepare_local_branch(&f.bare, &f.root, branch, &oid, operation, &cancel)
    };
    prepare(&id).unwrap();
    prepare(&id).unwrap();
    assert!(prepare(&Uuid::new_v4().to_string()).is_err());
    let (proof, fetched) = operation_refs(&id).unwrap();
    assert_eq!(fixture(&f.bare, &["rev-parse", &proof]), oid);
    assert_eq!(f.git.private_ref(&f.bare, &fetched).unwrap(), None);
    assert_eq!(
        fixture(&f.bare, &["rev-parse", "refs/heads/feature/local"]),
        oid
    );
    assert_eq!(
        fixture(
            &f.bare,
            &[
                "for-each-ref",
                "--format=%(upstream)",
                "refs/heads/feature/local"
            ]
        ),
        ""
    );
}

#[test]
fn creating_a_local_branch_preserves_an_existing_dangling_ref() {
    let f = Repos::new();
    let branch = "reserved";
    let id = Uuid::new_v4().to_string();
    let oid = f.git.local_head_commit(&f.bare).unwrap();
    fixture(
        &f.bare,
        &["symbolic-ref", "refs/heads/reserved", "refs/heads/unborn"],
    );
    let result =
        f.git
            .prepare_local_branch(&f.bare, &f.root, branch, &oid, &id, &AtomicBool::new(false));
    assert!(
        result.is_err(),
        "an indirect ref must not become the new branch"
    );
    assert_eq!(
        fixture(&f.bare, &["symbolic-ref", "refs/heads/reserved"]),
        "refs/heads/unborn"
    );
    assert!(fixture(&f.bare, &["for-each-ref", "refs/bearforge/"]).is_empty());
}

#[test]
fn a_new_branch_checks_the_reviewed_base_and_recovery_proof() {
    let f = Repos::new();
    let branch = "feature/pin";
    let id = Uuid::new_v4().to_string();
    let oid = f.git.local_head_commit(&f.bare).unwrap();
    let tree = fixture(&f.bare, &["rev-parse", "HEAD^{tree}"]);
    let other = fixture(
        &f.bare,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@invalid",
            "commit-tree",
            &tree,
            "-p",
            &oid,
            "-m",
            "another commit",
        ],
    );
    let prepare = || {
        f.git
            .prepare_local_branch(&f.bare, &f.root, branch, &oid, &id, &AtomicBool::new(false))
    };
    fixture(&f.bare, &["update-ref", "HEAD", &other, &oid]);
    assert!(prepare().is_err());
    assert_eq!(f.git.local_branch_tip(&f.bare, branch).unwrap(), None);
    fixture(&f.bare, &["update-ref", "HEAD", &oid, &other]);
    prepare().unwrap();
    fixture(&f.bare, &["update-ref", "HEAD", &other, &oid]);
    prepare().unwrap(); // Already created; HEAD can advance independently.
    assert_eq!(
        f.git.local_branch_tip(&f.bare, branch).unwrap().as_deref(),
        Some(oid.as_str())
    );
    f.git
        .finish_local_add_ref(&f.bare, &id, &oid, Some(branch))
        .unwrap();
    assert!(fixture(&f.bare, &["for-each-ref", "refs/bearforge/"]).is_empty());
}

#[test]
fn local_add_only_releases_the_proof_ref_it_owns() {
    let f = Repos::new();
    let id = Uuid::new_v4().to_string();
    let oid = f.git.local_head_commit(&f.bare).unwrap();
    let (proof, foreign) = operation_refs(&id).unwrap();
    fixture(&f.bare, &["update-ref", &foreign, &oid]);
    assert!(
        f.git
            .release_unapplied_local_add(&f.bare, &id, &oid)
            .unwrap()
    );
    assert_eq!(
        f.git.private_ref(&f.bare, &foreign).unwrap().as_deref(),
        Some(oid.as_str()),
        "a local add never owns a fetched ref"
    );
    f.git
        .prepare_local_branch(
            &f.bare,
            &f.root,
            "new-local",
            &oid,
            &id,
            &AtomicBool::new(false),
        )
        .unwrap();
    assert!(
        !f.git
            .release_unapplied_local_add(&f.bare, &id, &oid)
            .unwrap()
    );
    f.git
        .finish_local_add_ref(&f.bare, &id, &oid, Some("new-local"))
        .unwrap();
    assert_eq!(f.git.private_ref(&f.bare, &proof).unwrap(), None);
    assert_eq!(
        f.git.private_ref(&f.bare, &foreign).unwrap().as_deref(),
        Some(oid.as_str())
    );
}

#[test]
fn a_new_local_branch_preserves_prior_tracking_configuration() {
    let f = Repos::new();
    let oid = f.git.local_head_commit(&f.bare).unwrap();
    fixture(&f.bare, &["config", "branch.topic.remote", "."]);
    fixture(
        &f.bare,
        &["config", "branch.topic.merge", "refs/heads/main"],
    );
    let result = f.git.prepare_local_branch(
        &f.bare,
        &f.root,
        "topic",
        &oid,
        &Uuid::new_v4().to_string(),
        &AtomicBool::new(false),
    );
    assert!(
        result.is_err(),
        "creation would inherit a configured upstream"
    );
    assert_eq!(f.git.local_branch_tip(&f.bare, "topic").unwrap(), None);
    assert_eq!(
        fixture(&f.bare, &["config", "--get", "branch.topic.merge"]),
        "refs/heads/main"
    );
}

#[test]
fn exact_branch_review_and_ownership_of_an_origin_only_add() {
    let f = Repos::new();
    let g = &f.git;
    let origin = f.origin.to_str().unwrap();
    let branch = "feature/work";
    let dest = f.root.join("checkout");
    let id = uuid::Uuid::new_v4().to_string();
    let cancel = AtomicBool::new(false);
    fixture(&f.origin, &["switch", "-qc", branch]);
    Repos::commit(&f.origin);
    let oid = fixture(&f.origin, &["rev-parse", "HEAD"]);
    let before = fixture(&f.bare, &["show-ref"]);
    assert_eq!(
        g.origin_branch_tip(origin, branch).unwrap(),
        Some(oid.clone())
    );
    assert_eq!(g.origin_branch_tip(origin, "work").unwrap(), None);
    assert_eq!(g.local_branch_tip(&f.bare, branch).unwrap(), None);
    // Packed files refs may not reveal case sensitivity during a read-only review.
    assert_eq!(fixture(&f.bare, &["show-ref"]), before);
    assert!(g.require_branch_available(&f.bare, branch, &dest).is_ok());
    g.prepare_origin_branch(
        &f.bare,
        &f.root,
        ReviewedOriginBranch {
            origin,
            name: branch,
            commit: &oid,
        },
        &id,
        &cancel,
    )
    .unwrap();
    g.prepare_origin_branch(
        &f.bare,
        &f.root,
        ReviewedOriginBranch {
            origin,
            name: branch,
            commit: &oid,
        },
        &id,
        &cancel,
    )
    .unwrap();
    assert!(
        g.prepare_origin_branch(
            &f.bare,
            &f.root,
            ReviewedOriginBranch {
                origin,
                name: branch,
                commit: &oid
            },
            &uuid::Uuid::new_v4().to_string(),
            &cancel
        )
        .is_err()
    );
    g.add_linked_worktree(&f.bare, &dest, branch, &cancel)
        .unwrap();
    assert_eq!(
        fs::read_to_string(dest.join("tracked.txt")).unwrap(),
        "initial"
    );
    assert_eq!(
        g.verify_added_worktree(&f.bare, &dest, branch).unwrap(),
        oid
    );
    assert!(
        g.require_branch_available(&f.bare, branch, &f.root.join("second"))
            .is_err()
    );
    assert!(
        g.require_branch_available(&f.bare, "another", &dest)
            .is_err()
    );
    g.finish_add_ref(&f.bare, &id, &oid, None).unwrap();
    g.finish_add_ref(&f.bare, &id, &oid, None).unwrap();
    assert!(fixture(&f.bare, &["for-each-ref", "refs/bearforge/"]).is_empty());
}
#[test]
fn failed_checkout_keeps_its_private_refs_while_the_reviewed_branch_is_locked() {
    let f = Repos::new();
    let branch = "feature";
    let id = uuid::Uuid::new_v4().to_string();
    let (proof, fetched) = operation_refs(&id).unwrap();
    let oid = fixture(&f.bare, &["rev-parse", "main"]);
    fixture(&f.bare, &["update-ref", "refs/heads/feature", &oid]);
    fixture(&f.bare, &["update-ref", &proof, &oid]);
    fixture(&f.bare, &["update-ref", &fetched, &oid]);

    // The preflight can still read the expected tip while another Git
    // process holds the branch lock and is about to replace that tip.
    let lock = f.bare.join("refs/heads/feature.lock");
    fs::write(&lock, b"").unwrap();
    assert_eq!(
        f.git.local_branch_tip(&f.bare, branch).unwrap(),
        Some(oid.clone())
    );
    let release = || f.git.finish_add_ref(&f.bare, &id, &oid, Some(branch));
    assert!(
        release().is_err(),
        "released the final refs during a branch update"
    );
    assert_eq!(fixture(&f.bare, &["rev-parse", &proof]), oid);
    assert_eq!(fixture(&f.bare, &["rev-parse", &fetched]), oid);

    fs::remove_file(lock).unwrap();
    release().unwrap();
    assert!(fixture(&f.bare, &["for-each-ref", "refs/bearforge/"]).is_empty());
}

#[test]
fn a_moved_ref_or_a_conflicting_local_branch_is_never_used() {
    let f = Repos::new();
    let g = &f.git;
    let branch = "new";
    let id = uuid::Uuid::new_v4().to_string();
    let cancel = AtomicBool::new(false);
    fixture(&f.origin, &["switch", "-qc", branch]);
    let old = fixture(&f.origin, &["rev-parse", "HEAD"]);
    Repos::commit(&f.origin);
    assert!(
        g.prepare_origin_branch(
            &f.bare,
            &f.root,
            ReviewedOriginBranch {
                origin: f.origin.to_str().unwrap(),
                name: branch,
                commit: &old
            },
            &id,
            &cancel
        )
        .is_err()
    );
    assert_eq!(g.local_branch_tip(&f.bare, branch).unwrap(), None);
    assert!(
        g.origin_branch_tip(f.root.join("missing").to_str().unwrap(), branch)
            .is_err()
    );
    for name in [
        "-x",
        "HEAD",
        "@",
        "@{-1}",
        "a..b",
        "refs/heads/main",
        "a b",
        "review\nbranch",
    ] {
        assert!(g.validate_add_branch(name).is_err(), "{name}");
    }
    fixture(
        &f.bare,
        &[
            "config",
            "remote.origin.url",
            "https://example.invalid/other",
        ],
    );
    assert!(
        g.verify_managed_origin(&f.bare, f.origin.to_str().unwrap())
            .is_err()
    );
}

#[test]
fn worktree_review_refuses_configured_content_filters_before_creating_anything() {
    let f = Repos::new();
    let dest = f.root.join("checkout");
    fixture(&f.bare, &["config", "filter.large.smudge", "git version"]);
    assert!(
        f.git
            .validate_checkout_config(&f.bare)
            .unwrap_err()
            .contains("filter")
    );
    assert!(!dest.exists());
}

#[test]
fn reftable_keeps_case_distinct_branches_and_checks_the_exact_reservation() {
    let f = Repos::new();
    let status = f
        .git
        .isolated_command()
        .arg("-C")
        .arg(&f.bare)
        .args(["refs", "migrate", "--ref-format=reftable"])
        .status()
        .unwrap();
    if !status.success() {
        return;
    } // Git 2.40 does not support reftable.
    assert_eq!(f.git.local_branch_tip(&f.bare, "Main").unwrap(), None);
    let oid = fixture(&f.bare, &["rev-parse", "main"]);
    fixture(&f.bare, &["update-ref", "refs/heads/Main", &oid]);
    let dest = f.root.join("other");
    f.git
        .add_linked_worktree(&f.bare, &dest, "Main", &AtomicBool::new(false))
        .unwrap();
    assert_eq!(
        f.git.verify_added_worktree(&f.bare, &dest, "Main").unwrap(),
        oid
    );
    assert!(
        f.git
            .require_branch_available(&f.bare, "main", &f.root.join("second"))
            .is_ok()
    );
}

#[test]
fn a_partial_checkout_and_a_foreign_operation_ref_are_preserved() {
    let f = Repos::new();
    let dest = f.root.join("checkout");
    let g = &f.git;
    g.add_linked_worktree(&f.bare, &dest, "main", &AtomicBool::new(false))
        .unwrap();
    let admin = PathBuf::from(fixture(&dest, &["rev-parse", "--absolute-git-dir"]));
    let index = admin.join("index");
    fs::rename(&index, admin.join("kept-index")).unwrap();
    assert!(g.verify_added_worktree(&f.bare, &dest, "main").is_err());
    fs::rename(admin.join("kept-index"), index).unwrap();
    fs::write(admin.join("locked"), "initializing").unwrap();
    assert!(g.verify_added_worktree(&f.bare, &dest, "main").is_err());
    let id = uuid::Uuid::new_v4().to_string();
    let (proof, fetched) = operation_refs(&id).unwrap();
    let oid = fixture(&f.bare, &["rev-parse", "main"]);
    fixture(&f.bare, &["update-ref", &fetched, &oid]);
    assert!(
        !g.release_unapplied_add(&f.bare, &id, &"1".repeat(oid.len()))
            .unwrap()
    );
    assert!(g.release_unapplied_add(&f.bare, &id, &oid).unwrap());
    fixture(&f.bare, &["update-ref", &proof, &oid]);
    assert!(!g.release_unapplied_add(&f.bare, &id, &oid).unwrap());

    assert!(
        g.finish_add_ref(&f.bare, &id, &"1".repeat(oid.len()), None)
            .is_err()
    );
    assert_eq!(fixture(&f.bare, &["rev-parse", &proof]), oid);
}

#[test]
fn an_unborn_checkout_reserves_only_its_own_branch() {
    let f = Repos::new();
    let orphan = f.root.join("orphan");
    fixture(
        &f.bare,
        &[
            "worktree",
            "add",
            "--detach",
            &git_path(&orphan).unwrap(),
            "main",
        ],
    );
    fixture(&orphan, &["symbolic-ref", "HEAD", "refs/heads/fresh"]);
    let dest = f.root.join("new");
    assert!(
        f.git
            .require_branch_available(&f.bare, "main", &dest)
            .is_ok()
    );
    assert!(
        f.git
            .require_branch_available(&f.bare, "fresh", &dest)
            .is_err()
    );
}

#[test]
fn a_branch_being_rebased_in_another_checkout_remains_reserved() {
    let f = Repos::new();
    let existing = f.root.join("existing");
    fixture(
        &f.bare,
        &[
            "worktree",
            "add",
            "-b",
            "topic",
            &git_path(&existing).unwrap(),
            "main",
        ],
    );
    fs::write(existing.join("tracked.txt"), "topic").unwrap();
    fixture(
        &existing,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@invalid",
            "commit",
            "-qam",
            "topic",
        ],
    );
    let other = f.root.join("other");
    fixture(
        &f.bare,
        &[
            "worktree",
            "add",
            "-b",
            "other",
            &git_path(&other).unwrap(),
            "main",
        ],
    );
    fs::write(other.join("tracked.txt"), "other").unwrap();
    fixture(
        &other,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@invalid",
            "commit",
            "-qam",
            "other",
        ],
    );
    assert!(
        !f.git
            .isolated_command()
            .arg("-C")
            .arg(&existing)
            .args(["rebase", "other"])
            .status()
            .unwrap()
            .success()
    );
    assert!(fixture(&existing, &["branch", "--show-current"]).is_empty());
    let dest = f.root.join("new");
    assert!(
        f.git
            .require_branch_available(&f.bare, "main", &dest)
            .is_ok()
    );
    assert!(
        f.git
            .require_branch_available(&f.bare, "topic", &dest)
            .is_err()
    );
}
impl Git {
    fn prepare_origin_branch(
        &self,
        bare: &Path,
        workspace: &Path,
        target: ReviewedOriginBranch<'_>,
        operation_id: &str,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        self.pin_origin_branch(bare, target, operation_id, cancel)?;
        self.create_pinned_origin_branch(
            bare,
            workspace,
            target.name,
            target.commit,
            operation_id,
            cancel,
        )
    }
}
