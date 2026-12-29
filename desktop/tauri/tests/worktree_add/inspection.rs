use super::*;

#[test]
fn workspace_status_observes_the_folder_before_streaming_worktree_rows() {
    let f = Setup::new();
    f.confirm(f.review("main"));
    let mut listed_after_status_check = None;
    let status = f
        .store
        .workspace_status_with_cancel(&f.id, &AtomicBool::new(false), |_| {
            listed_after_status_check = f.store.list_workspaces().unwrap()[0]
                .workspace
                .folder_observation();
        })
        .unwrap();

    let workspace = status.workspace.unwrap();
    assert_eq!(workspace.folder, f.workspace);
    assert!(workspace.folder_observation().unwrap() < listed_after_status_check.unwrap());
}

#[test]
fn worktree_status_checks_both_the_registration_and_its_backlink() {
    let f = Setup::new();
    f.confirm(f.review("main"));
    let checkout = f.workspace.join("api");
    let moved = f.root.join("moved");
    git(
        &f.bare,
        &[
            "worktree",
            "move",
            checkout.to_str().unwrap(),
            moved.to_str().unwrap(),
        ],
    );
    fs::create_dir(&checkout).unwrap();
    for name in [".git", "tracked.txt"] {
        fs::copy(moved.join(name), checkout.join(name)).unwrap();
    }
    let row = f.store.workspace_status(&f.id).unwrap().rows.remove(0);
    assert_eq!(row.status, RowStatus::Error, "{}", row.detail);
}

#[test]
fn worktree_status_checks_the_registered_bare_directory_identity() {
    let f = Setup::new();
    f.confirm(f.review("main"));
    let original = f.root.join("old-bare");
    fs::rename(&f.bare, &original).unwrap();
    fs::create_dir(&f.bare).unwrap();
    // A filesystem restore can put identical objects and admin data in a new directory.
    for entry in fs::read_dir(&original).unwrap() {
        let entry = entry.unwrap();
        fs::rename(entry.path(), f.bare.join(entry.file_name())).unwrap();
    }
    let row = f.store.workspace_status(&f.id).unwrap().rows.remove(0);
    assert_eq!(row.status, RowStatus::Error, "{}", row.detail);
    assert!(row.detail.contains("replaced"), "{}", row.detail);
}

#[test]
fn worktree_status_counts_a_staged_submodule_revision_without_fetching_or_initializing_it() {
    let f = Setup::new();
    f.confirm(f.review("main"));
    let checkout = f.workspace.join("api");
    let commit = git(&checkout, &["rev-parse", "HEAD"]);
    fs::write(
        checkout.join(".gitmodules"),
        "[submodule \"vendor\"]\n\tpath = vendor\n\turl = https://example.invalid/vendor.git\n",
    )
    .unwrap();
    git(&checkout, &["add", ".gitmodules"]);
    git(
        &checkout,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{commit},vendor"),
        ],
    );
    git(&checkout, &["commit", "-qm", "record submodule"]);
    fs::create_dir(checkout.join("vendor")).unwrap();
    assert_eq!(
        f.store.workspace_status(&f.id).unwrap().rows[0].status,
        RowStatus::Clean
    );
    let next = git(&checkout, &["rev-parse", "HEAD"]);
    git(
        &checkout,
        &[
            "update-index",
            "--cacheinfo",
            &format!("160000,{next},vendor"),
        ],
    );
    let index = f.bare.join("worktrees/api/index");
    let before = fs::read(&index).unwrap();
    let row = f.store.workspace_status(&f.id).unwrap().rows.remove(0);
    assert_eq!(row.status, RowStatus::Dirty, "{}", row.detail);
    assert_eq!(row.detail, "1 local change.");
    assert_eq!(before, fs::read(&index).unwrap());
    assert!(
        fs::read_dir(checkout.join("vendor"))
            .unwrap()
            .next()
            .is_none()
    );
}

pub(super) fn case_collision_branch(repo: &Path) {
    let blob = git(repo, &["rev-parse", "main:tracked.txt"]);
    let second = tempfile::NamedTempFile::new_in(repo).unwrap();
    fs::write(second.path(), b"second report").unwrap();
    let different = git(
        repo,
        &[
            "hash-object",
            "-w",
            second.path().file_name().unwrap().to_str().unwrap(),
        ],
    );
    let mut entries = Vec::new();
    for (name, blob) in [("Report.txt", blob), ("report.txt", different)] {
        entries.extend_from_slice(format!("100644 {name}\0").as_bytes());
        for i in (0..blob.len()).step_by(2) {
            entries.push(u8::from_str_radix(&blob[i..i + 2], 16).unwrap());
        }
    }
    let tree = tempfile::NamedTempFile::new_in(repo).unwrap();
    fs::write(tree.path(), entries).unwrap();
    let oid = git(
        repo,
        &[
            "hash-object",
            "-w",
            "-t",
            "tree",
            tree.path().file_name().unwrap().to_str().unwrap(),
        ],
    );
    let commit = git(repo, &["commit-tree", &oid, "-m", "case-distinct paths"]);
    git(repo, &["update-ref", "refs/heads/case-pair", &commit]);
}

#[test]
fn case_colliding_paths_are_checked_on_the_workspace_filesystem_including_fetched_trees() {
    for remote_only in [false, true] {
        let f = Setup::new();
        let probe = f.workspace.join("CASE-probe");
        fs::write(&probe, "").unwrap();
        let sensitive = !f.workspace.join("case-probe").exists();
        fs::remove_file(probe).unwrap();
        case_collision_branch(if remote_only { &f.seed } else { &f.bare });
        let before = f.registry();
        let reviewed = f.store.review_worktree_add(&f.id, "api", "case-pair");
        if sensitive {
            f.confirm(reviewed.unwrap());
            let checkout = f.workspace.join("api");
            assert_eq!(fs::read(checkout.join("Report.txt")).unwrap(), b"seed");
            assert_eq!(
                fs::read(checkout.join("report.txt")).unwrap(),
                b"second report"
            );
            assert_eq!(
                f.store.workspace_status(&f.id).unwrap().rows[0].status,
                RowStatus::Clean
            );
        } else {
            let err = if remote_only {
                f.store
                    .confirm_worktree_add(reviewed.unwrap(), &AtomicBool::new(false), |_| {})
                    .unwrap_err()
            } else {
                reviewed.unwrap_err()
            };
            assert!(err.to_string().contains("collid"), "{err}");
            assert_eq!(before, f.registry());
            assert!(!f.workspace.join("api").exists());
            assert!(f.pending().is_empty());
            if remote_only {
                assert!(
                    git(
                        &f.bare,
                        &["for-each-ref", "--format=%(refname)", "refs/bearforge/"]
                    )
                    .is_empty()
                );
                assert!(
                    !command(
                        &f.bare,
                        &["show-ref", "--verify", "--quiet", "refs/heads/case-pair"]
                    )
                    .status
                    .success()
                );
            }
            f.confirm(f.review("main"));
        }
    }
}

#[test]
fn registered_checkout_cannot_use_another_registrations_gitfile() {
    let f = Setup::new();
    f.confirm(f.review("main"));
    let checkout = f.workspace.join("api");
    let other = f.root.join("other");
    git(
        &f.bare,
        &["worktree", "add", "--detach", "../../other", "main"],
    );
    fs::copy(other.join(".git"), checkout.join(".git")).unwrap();
    let row = f.store.workspace_status(&f.id).unwrap().rows.remove(0);
    assert_eq!(row.status, RowStatus::Error, "{}", row.detail);
    assert!(row.detail.contains("another checkout"), "{}", row.detail);
}

#[test]
fn legacy_colliding_checkout_preserves_user_edits_and_can_release_the_pending_add() {
    let f = Setup::new();
    fs::write(f.workspace.join("CASE-probe"), "").unwrap();
    if !f.workspace.join("case-probe").exists() {
        return;
    }
    let before = f.registry();
    let operation = f.pause("main", "Registering workspace member");
    let checkout = f.workspace.join("api");
    case_collision_branch(&f.bare);
    git(&checkout, &["switch", "case-pair"]);
    fs::write(checkout.join("user-note.txt"), b"keep").unwrap();

    // Recreate the on-disk journal of a previous version interrupted just
    // after Git attached the case-distinct tree and before membership publication.
    let file = f
        .store
        .data_dir()
        .join(format!("operations/pending/add-{operation}.json"));
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    record["phase"]["kind"] = "attaching".into();
    record["plan"]["summary"]["branch"] = "case-pair".into();
    record["plan"]["summary"]["commit"] = git(&checkout, &["rev-parse", "HEAD"]).into();
    fs::write(&file, serde_json::to_vec(&record).unwrap()).unwrap();
    let resume = || {
        f.store
            .resume_worktree_add(&operation, &AtomicBool::new(false), |_| {})
    };
    let error = resume().unwrap_err().to_string();
    assert!(error.contains("git worktree move"), "{error}");
    assert_eq!(f.pending().len(), 1);
    assert_eq!(f.registry(), before);
    assert_eq!(fs::read(checkout.join("user-note.txt")).unwrap(), b"keep");

    let saved = f.root.join("saved-checkout");
    git(
        &f.bare,
        &[
            "worktree",
            "move",
            checkout.to_str().unwrap(),
            saved.to_str().unwrap(),
        ],
    );
    assert!(resume().is_err());
    assert!(f.pending().is_empty());
    assert_eq!(fs::read(saved.join("user-note.txt")).unwrap(), b"keep");
    assert_eq!(f.registry(), before);
    f.confirm(f.review("main"));
}
