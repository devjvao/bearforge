use super::*;

#[test]
fn missing_remote_branch_creates_a_writable_local_worktree_at_the_bare_head() {
    let f = Setup::new();
    // The base may already be checked out in a different workspace.
    let primary = register_folder(&f.store, &f.root.join("Primary"));
    f.confirm(
        f.store
            .review_worktree_add(&primary, "api", "main")
            .unwrap(),
    );
    // A similar remote branch with a different tip must not become our base.
    let remote = f.origin_branch("topic/next-release");
    let base = git(&f.bare, &["rev-parse", "HEAD"]);
    assert_ne!(base, remote);
    let refs = git(&f.bare, &["show-ref"]);
    let registry = f.registry();
    let review = f.review("topic/next");
    assert_eq!(
        serde_json::to_value(review.summary()).unwrap()["branchSource"],
        "newLocal"
    );
    assert_eq!(review.summary().commit, base);
    assert_eq!(git(&f.bare, &["show-ref"]), refs);
    assert_eq!(f.registry(), registry);
    let checkout = f.workspace.join("api");
    assert!(!checkout.exists());
    assert!(f.pending().is_empty());

    f.confirm(review);
    assert_eq!(
        git(&checkout, &["symbolic-ref", "HEAD"]),
        "refs/heads/topic/next"
    );
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), base);
    assert!(
        git(
            &checkout,
            &[
                "for-each-ref",
                "--format=%(upstream)",
                "refs/heads/topic/next"
            ]
        )
        .is_empty()
    );
    git(
        &checkout,
        &["commit", "--allow-empty", "-qm", "first local change"],
    );
    assert_ne!(git(&checkout, &["rev-parse", "HEAD"]), base);
    assert_eq!(git(&f.bare, &["rev-parse", "main"]), base);
    assert!(
        !command(&f.seed, &["show-ref", "--verify", "refs/heads/topic/next"])
            .status
            .success()
    );
    assert!(f.pending().is_empty());
    let reopened = WorkspaceStore::new(f.store.data_dir().into());
    let rows = reopened.workspace_status(&f.id).unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].branch, "topic/next");
    assert_eq!(rows[0].status, RowStatus::Clean);
}

#[test]
fn losing_origin_after_review_requires_a_fresh_check_before_local_creation() {
    let f = Setup::new();
    let branch = "feature/reconnect";
    let review = f.review(branch);
    let before = f.registry();
    let refs = git(&f.bare, &["show-ref"]);
    let disconnected = f.root.join("disconnected");
    fs::rename(&f.seed, &disconnected).unwrap();
    assert!(
        f.store
            .confirm_worktree_add(review, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert_eq!(git(&f.bare, &["show-ref"]), refs);
    assert_eq!(f.registry(), before);
    assert!(f.pending().is_empty());
    assert!(!f.workspace.join("api").exists());

    fs::rename(&disconnected, &f.seed).unwrap();
    f.confirm(f.review(branch));
    assert_eq!(
        git(
            &f.workspace.join("api"),
            &["symbolic-ref", "--short", "HEAD"]
        ),
        branch
    );
}

#[test]
fn confirmation_preserves_a_branch_that_appears_after_review() {
    let f = Setup::new();
    let name = "feature/independent";
    let review = f.review(name);
    let remote = f.origin_branch(name);
    let result = f
        .store
        .confirm_worktree_add(review, &AtomicBool::new(false), |_| {});
    assert!(result.is_err());
    assert!(
        !command(
            &f.bare,
            &["show-ref", "--verify", &format!("refs/heads/{name}")]
        )
        .status
        .success()
    );
    assert_eq!(git(&f.seed, &["rev-parse", name]), remote);
    assert!(!f.workspace.join("api").exists());
    assert!(f.pending().is_empty());

    let other_name = "feature/local-appeared";
    let local_review = f.review(other_name);
    git(&f.bare, &["branch", other_name, "HEAD"]);
    let refs = git(&f.bare, &["show-ref"]);
    assert!(
        f.store
            .confirm_worktree_add(local_review, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert_eq!(git(&f.bare, &["show-ref"]), refs);
    assert!(f.pending().is_empty());
    assert!(!f.workspace.join("api").exists());
}

#[test]
fn moved_local_head_requires_a_fresh_review_before_creating_the_branch() {
    let f = Setup::new();
    let review = f.review("feature/start");
    let other = git(
        &f.bare,
        &[
            "commit-tree",
            "HEAD^{tree}",
            "-p",
            "HEAD",
            "-m",
            "changed base",
        ],
    );
    git(&f.bare, &["update-ref", "HEAD", &other]);
    let refs = git(&f.bare, &["show-ref"]);
    assert!(
        f.store
            .confirm_worktree_add(review, &AtomicBool::new(false), |_| {})
            .is_err()
    );
    assert_eq!(git(&f.bare, &["show-ref"]), refs);
    assert!(!f.workspace.join("api").exists());
    assert!(f.pending().is_empty());
    let updated = f.review("feature/start");
    assert_eq!(updated.summary().commit, other);
}

#[test]
fn resuming_a_new_local_branch_uses_its_created_tip_with_origin_offline() {
    let f = Setup::new();
    let branch = "feature/resume";
    let base = git(&f.bare, &["rev-parse", "HEAD"]);
    let id = f.pause(branch, "Creating linked worktree");
    assert_eq!(git(&f.bare, &["rev-parse", branch]), base);
    let other = git(
        &f.bare,
        &[
            "commit-tree",
            "HEAD^{tree}",
            "-p",
            "HEAD",
            "-m",
            "advance main",
        ],
    );
    git(&f.bare, &["update-ref", "HEAD", &other]);
    fs::rename(&f.seed, f.root.join("offline")).unwrap();
    let reopened = WorkspaceStore::new(f.store.data_dir().into());
    reopened
        .resume_worktree_add(&id, &AtomicBool::new(false), |_| {})
        .unwrap();
    let checkout = f.workspace.join("api");
    assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), base);
    assert_eq!(git(&f.bare, &["rev-parse", "main"]), other);
    assert!(
        git(
            &f.bare,
            &["for-each-ref", "--format=%(refname)", "refs/bearforge"]
        )
        .is_empty()
    );
    assert!(f.pending().is_empty());
}

#[test]
fn an_unborn_local_head_refuses_creation_without_writing_refs_or_a_worktree() {
    let f = Setup::new();
    git(&f.bare, &["update-ref", "-d", "refs/heads/main"]);
    let before = git(&f.bare, &["show-ref"]);
    let registry = f.registry();
    assert!(
        f.store
            .review_worktree_add(&f.id, "api", "initial")
            .is_err()
    );
    assert_eq!(f.registry(), registry);
    assert_eq!(git(&f.bare, &["show-ref"]), before);
    assert!(f.pending().is_empty());
    assert!(!f.workspace.join("api").exists());
}
