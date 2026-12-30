use super::*;
use crate::storage;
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
        Self::with_object_format("sha1")
    }

    fn with_object_format(format: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let origin = root.join("source");
        fixture(
            &root,
            &[
                "init",
                "-q",
                "-b",
                "main",
                &format!("--object-format={format}"),
                "source",
            ],
        );
        fs::write(origin.join("tracked.txt"), "initial").unwrap();
        fixture(&origin, &["add", "tracked.txt"]);
        Self::commit(&origin);
        let bare = root.join("api.git");
        fs::create_dir(&bare).unwrap();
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
fn removal_checks_ignored_files_after_workspace_validation() {
    let f = Repos::with_object_format("sha256");
    let cancel = AtomicBool::new(false);
    let path = f.root.join("checkout");
    f.git
        .add_linked_worktree(&f.bare, &path, "main", &cancel)
        .unwrap();
    fs::create_dir_all(f.bare.join("info")).unwrap();
    fs::write(f.bare.join("info/exclude"), b"*.cache\n").unwrap();
    let bare = storage::open_directory(&f.bare).unwrap();
    let checkout = storage::open_directory(&path).unwrap();
    let evidence = f
        .git
        .inspect_removal(&bare, &checkout, "main", &cancel)
        .unwrap();
    assert!(evidence.is_valid(), "{evidence:?}");
    drop(checkout);

    let late = path.join("work.cache");
    let error = f
        .git
        .remove_worktree(&bare, &path, "main", &evidence, &cancel, |at_spawn| {
            assert!(!at_spawn);
            fs::write(&late, b"late work").unwrap();
            Ok(())
        })
        .unwrap_err();
    assert!(
        error.contains("Ignored") && error.contains("work.cache"),
        "{error}"
    );
    assert_eq!(fs::read(late).unwrap(), b"late work");
    assert!(f.git.worktree_registered_at(&f.bare, &path).unwrap());
    assert_eq!(fixture(&path, &["rev-parse", "HEAD"]), evidence.head);
}

#[test]
fn removal_honors_pause_at_spawn_and_can_verify_the_completed_write() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    let path = f.root.join("checkout");
    f.git
        .add_linked_worktree(&f.bare, &path, "main", &cancel)
        .unwrap();
    let bare = storage::open_directory(&f.bare).unwrap();
    let checkout = storage::open_directory(&path).unwrap();
    let evidence = f
        .git
        .inspect_removal(&bare, &checkout, "main", &cancel)
        .unwrap();
    drop(checkout);
    let error = f
        .git
        .remove_worktree(&bare, &path, "main", &evidence, &cancel, |at_spawn| {
            if at_spawn {
                cancel.store(true, Ordering::Release);
            }
            Ok(())
        })
        .unwrap_err();
    assert!(error.contains("canceled"), "{error}");
    assert_eq!(fs::read(path.join("tracked.txt")).unwrap(), b"initial");
    assert!(f.git.worktree_registered_at(&f.bare, &path).unwrap());

    cancel.store(false, Ordering::Release);
    f.git
        .remove_worktree(&bare, &path, "main", &evidence, &cancel, |_| Ok(()))
        .unwrap();
    f.git
        .verify_removed(&bare, &path, "main", &evidence, &cancel)
        .unwrap();
    assert!(!path.try_exists().unwrap());
    assert_eq!(fixture(&f.bare, &["rev-parse", "main"]), evidence.head);
}

#[test]
fn removal_preserves_detached_history_even_after_returning_to_the_saved_branch() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    let path = f.root.join("checkout");
    f.git
        .add_linked_worktree(&f.bare, &path, "main", &cancel)
        .unwrap();
    fixture(&path, &["switch", "--detach"]);
    Repos::commit(&path);
    let tip = fixture(&path, &["rev-parse", "HEAD"]);
    fixture(&path, &["switch", "main"]);
    let bare = storage::open_directory(&f.bare).unwrap();
    let checkout = storage::open_directory(&path).unwrap();
    let error = f
        .git
        .inspect_removal(&bare, &checkout, "main", &cancel)
        .unwrap_err();
    assert!(error.contains("reflog"), "{error}");
    assert_eq!(fixture(&path, &["rev-parse", "HEAD@{1}"]), tip);
}

#[test]
fn removal_refuses_private_noncommit_objects_and_refs_in_message_files() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    let path = f.root.join("checkout");
    f.git
        .add_linked_worktree(&f.bare, &path, "main", &cancel)
        .unwrap();
    let private_file = f.root.join("private");
    fs::write(&private_file, b"unsaved work").unwrap();
    let blob = fixture(&f.bare, &["hash-object", "-w", "../private"]);
    let bare = storage::open_directory(&f.bare).unwrap();
    let checkout = storage::open_directory(&path).unwrap();
    for name in ["ORIG_HEAD", "COMMIT_EDITMSG"] {
        fixture(&path, &["update-ref", name, &blob]);
        let error = f
            .git
            .inspect_removal(&bare, &checkout, "main", &cancel)
            .unwrap_err();
        assert!(error.to_lowercase().contains("private"), "{error}");
        assert_eq!(fixture(&path, &["rev-parse", name]), blob);
        fixture(&path, &["update-ref", name, "HEAD"]);
    }
}

#[test]
fn removal_refuses_duplicate_worktree_branch_reservations() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    let path = f.root.join("checkout");
    f.git
        .add_linked_worktree(&f.bare, &path, "main", &cancel)
        .unwrap();
    let second = f.root.join("other");
    fixture(
        &f.bare,
        &["worktree", "add", "--detach", "../other", "main"],
    );
    fixture(&second, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let bare = storage::open_directory(&f.bare).unwrap();
    let checkout = storage::open_directory(&path).unwrap();
    let error = f
        .git
        .inspect_removal(&bare, &checkout, "main", &cancel)
        .unwrap_err();
    assert!(error.contains("reserves branch main"), "{error}");
    for location in [path, second] {
        assert_eq!(fs::read(location.join("tracked.txt")).unwrap(), b"initial");
        assert!(f.git.worktree_registered_at(&f.bare, &location).unwrap());
    }
}

#[cfg(unix)]
#[test]
fn recovery_branch_probe_stops_when_paused_during_git() {
    use std::{
        os::unix::fs::PermissionsExt,
        sync::atomic::Ordering,
        thread,
        time::{Duration, Instant},
    };

    let temp = tempfile::tempdir().unwrap();
    let program = temp.path().join("git");
    let ready = temp.path().join("branch-probe-ready");
    fs::write(
        &program,
        r#"#!/bin/sh
for arg in "$@"; do
    if [ "$arg" = "for-each-ref" ]; then
        : > "$(dirname "$0")/branch-probe-ready"
        sleep 10
        exit 1
    fi
done
exit 0
"#,
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let git = Git::for_test_program(program);
    let cancel = AtomicBool::new(false);
    thread::scope(|scope| {
        let probe = scope.spawn(|| git.recovery_local_branch_tip(temp.path(), "main", &cancel));
        let waiting_since = Instant::now();
        while !ready.exists() {
            assert!(
                !probe.is_finished() && waiting_since.elapsed() < Duration::from_secs(5),
                "Git did not reach branch-tip inspection"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let paused_at = Instant::now();
        cancel.store(true, Ordering::Release);
        let error = probe.join().unwrap().unwrap_err();
        assert!(error.contains("was canceled"), "{error}");
        assert!(paused_at.elapsed() < Duration::from_secs(3));
    });
}

#[cfg(unix)]
#[test]
fn add_review_stops_when_paused_during_local_and_origin_git_reads() {
    use std::{
        os::unix::fs::PermissionsExt,
        sync::atomic::Ordering,
        thread,
        time::{Duration, Instant},
    };

    for command in [
        "config",
        "rev-parse",
        "upload-pack",
        "ls-remote",
        "for-each-ref",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let program = root.join("git");
        let ready = root.join("probe-ready");
        fs::write(
            &program,
            format!(
                r#"#!/bin/sh
for arg in "$@"; do
    if [ "$arg" = "{command}" ]; then
        : > "$(dirname "$0")/probe-ready"
        sleep 10
        exit 1
    fi
    case "$arg" in
        config) exit 1 ;;
        --is-bare-repository) echo false; exit 0 ;;
        --show-toplevel|--git-common-dir) dirname "$0"; exit 0 ;;
    esac
done
exit 0
"#,
            ),
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        // The script intercepts ls-remote before it can make a connection.
        let git = Git::for_test_program(program);
        let cancel = AtomicBool::new(false);
        thread::scope(|scope| {
            let probe = scope.spawn(|| match command {
                "ls-remote" => {
                    git.origin_branch_tip("https://example.invalid/team/api.git", "main", &cancel)
                }
                "for-each-ref" => git.local_branch_tip_cancellable(&root, "main", &cancel),
                _ => git.origin_branch_tip(root.to_str().unwrap(), "main", &cancel),
            });
            let waiting_since = Instant::now();
            while !ready.exists() {
                assert!(
                    !probe.is_finished() && waiting_since.elapsed() < Duration::from_secs(5),
                    "Git did not reach {command}"
                );
                thread::sleep(Duration::from_millis(10));
            }
            let paused_at = Instant::now();
            cancel.store(true, Ordering::Release);
            let error = probe.join().unwrap().unwrap_err();
            assert!(error.contains("was canceled"), "{command}: {error}");
            assert!(paused_at.elapsed() < Duration::from_secs(3), "{command}");
        });
    }
}

#[test]
fn relocation_checkout_rejects_a_different_effective_worktree_root() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    let checkout = f.root.join("checkout");
    f.git
        .add_linked_worktree(&f.bare, &checkout, "main", &cancel)
        .unwrap();
    let checkout = storage::open_directory(&checkout).unwrap();
    let bare = storage::open_directory(&f.bare).unwrap();
    f.git
        .verify_relocated_worktree(&checkout, &bare, &cancel)
        .unwrap();
    assert_eq!(
        f.git
            .verified_recovery_branch_at(&checkout, &bare, &cancel)
            .unwrap()
            .as_deref(),
        Some("main"),
    );

    let redirected = f.root.join("redirected");
    fs::create_dir(&redirected).unwrap();
    fixture(&f.bare, &["config", "extensions.worktreeConfig", "true"]);
    fixture(
        &checkout.path,
        &["config", "--worktree", "core.bare", "false"],
    );
    fixture(
        &checkout.path,
        &[
            "config",
            "--worktree",
            "core.worktree",
            &git_path(&redirected).unwrap(),
        ],
    );
    assert!(
        equal_path(
            Path::new(&fixture(&checkout.path, &["rev-parse", "--show-toplevel"])),
            &redirected,
        )
        .unwrap()
    );
    assert!(
        f.git
            .verified_recovery_branch_at(&checkout, &bare, &cancel)
            .is_err()
    );
    let error = f
        .git
        .verify_relocated_worktree(&checkout, &bare, &cancel)
        .unwrap_err();
    assert!(error.contains("another working tree"), "{error}");
}

#[test]
fn recovery_checkout_verifies_index_and_flagged_working_files_without_rewriting() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    let checkout = f.root.join("recreated");
    f.git
        .add_linked_worktree(&f.bare, &checkout, "main", &cancel)
        .unwrap();
    let expected = fixture(&f.bare, &["rev-parse", "main"]);
    let tracked = checkout.join("tracked.txt");
    let before = fs::read(&tracked).unwrap();
    let index = f.bare.join("worktrees/recreated/index");
    let checkout = storage::open_directory(&checkout).unwrap();
    let bare = storage::open_directory(&f.bare).unwrap();
    let untracked = checkout.path.join("new-work.txt");
    fs::write(&untracked, b"keep this").unwrap();

    for flag in ["assume-unchanged", "skip-worktree"] {
        fixture(
            &checkout.path,
            &["update-index", &format!("--{flag}"), "tracked.txt"],
        );
        let known_index = fs::read(&index).unwrap();
        f.git
            .verify_and_sync_recovery_checkout(&checkout, &bare, &expected, &cancel)
            .unwrap();
        assert_eq!(fs::read(&index).unwrap(), known_index);

        fs::write(&tracked, b"unproven contents").unwrap();
        assert_eq!(f.git.status(&checkout.path, &cancel).unwrap().changes, 1);
        assert!(
            f.git
                .verify_and_sync_recovery_checkout(&checkout, &bare, &expected, &cancel)
                .is_err()
        );
        fs::remove_file(&tracked).unwrap();
        assert_eq!(f.git.status(&checkout.path, &cancel).unwrap().changes, 1);
        assert!(
            f.git
                .verify_and_sync_recovery_checkout(&checkout, &bare, &expected, &cancel)
                .is_err()
        );
        assert!(!tracked.exists());
        assert_eq!(fs::read(&index).unwrap(), known_index);

        fs::write(&tracked, &before).unwrap();
        fixture(
            &checkout.path,
            &["update-index", &format!("--no-{flag}"), "tracked.txt"],
        );
    }

    fs::write(&tracked, b"staged from a different tree").unwrap();
    fixture(&checkout.path, &["add", "tracked.txt"]);
    fs::write(&tracked, &before).unwrap();
    let staged = fs::read(&index).unwrap();
    let error = f
        .git
        .verify_and_sync_recovery_checkout(&checkout, &bare, &expected, &cancel)
        .unwrap_err();
    assert!(error.contains("index"), "{error}");
    assert_eq!(fs::read(&index).unwrap(), staged);
    assert_eq!(fs::read(&tracked).unwrap(), before);
    assert_eq!(fs::read(&untracked).unwrap(), b"keep this");
}

#[test]
fn backup_verifies_inflated_contents_of_reachable_objects() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    let checkout = f.root.join("checkout");
    f.git
        .add_linked_worktree(&f.bare, &checkout, "main", &cancel)
        .unwrap();
    fs::write(
        checkout.join("newly-written.txt"),
        b"A new loose object for integrity verification.",
    )
    .unwrap();
    fixture(&checkout, &["add", "newly-written.txt"]);
    Repos::commit(&checkout);
    let bare = storage::open_directory(&f.bare).unwrap();
    let head = fixture(&f.bare, &["rev-parse", "main"]);
    let blob = fixture(&f.bare, &["rev-parse", "main:newly-written.txt"]);
    let object = f.bare.join("objects").join(&blob[..2]).join(&blob[2..]);
    f.git
        .verify_backup_reachable_objects(&bare, &head, &cancel)
        .unwrap();

    let contents = fs::read(&object).unwrap();
    fs::rename(&object, f.root.join("original-loose-object")).unwrap();
    fs::write(&object, &contents[..contents.len() / 2]).unwrap();
    assert!(
        f.git
            .verify_backup_reachable_objects(&bare, &head, &cancel)
            .is_err()
    );
    fs::remove_file(object).unwrap();
    assert!(
        f.git
            .verify_backup_reachable_objects(&bare, &head, &cancel)
            .is_err()
    );
}

#[test]
fn relocation_does_not_freshen_the_shared_index() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    let checkout = f.root.join("checkout");
    f.git
        .add_linked_worktree(&f.bare, &checkout, "main", &cancel)
        .unwrap();
    fixture(&checkout, &["update-index", "--split-index"]);
    let admin = f.bare.join("worktrees/checkout");
    let shared = fs::read_dir(&admin)
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("sharedindex.")
        })
        .unwrap()
        .path();
    let file = fs::OpenOptions::new().write(true).open(&shared).unwrap();
    file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
        .unwrap();
    drop(file);
    let before = fs::metadata(&shared).unwrap().modified().unwrap();
    let bare = storage::open_directory(&f.bare).unwrap();
    let checkout = storage::open_directory(&checkout).unwrap();
    let result = f.git.verify_relocated_worktree(&checkout, &bare, &cancel);
    assert!(result.is_err());
    assert_eq!(fs::metadata(&shared).unwrap().modified().unwrap(), before);
}

#[test]
fn recovery_checkout_preserves_git_conversions_and_unprovisioned_gitlinks() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    let write_object = |args: &[&str], input: &[u8]| {
        let mut command = f.git.isolated_command();
        command.arg("-C").arg(&f.origin).args(args);
        let output = Git::read_command_input(command, args[0], Some(input)).unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let linked_commit = fixture(&f.origin, &["rev-parse", "HEAD"]);
    fs::write(f.origin.join(".gitattributes"), b"*.txt text eol=crlf\n").unwrap();
    fs::create_dir_all(f.origin.join("nested/subdir")).unwrap();
    fs::write(
        f.origin.join("nested/subdir/converted.txt"),
        b"first\nsecond\n",
    )
    .unwrap();
    fixture(&f.origin, &["add", ".gitattributes", "nested"]);
    fixture(
        &f.origin,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{linked_commit},dependency"),
        ],
    );
    let link_target = b"nested/subdir/converted.txt";
    let link_oid = write_object(&["hash-object", "-w", "--stdin"], link_target);
    fixture(
        &f.origin,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{link_oid},link"),
        ],
    );
    Repos::commit(&f.origin);
    let empty = write_object(&["mktree"], b"");
    let empty_parent = write_object(
        &["mktree"],
        format!("040000 tree {empty}\tchild\n").as_bytes(),
    );
    let committed = fixture(&f.origin, &["ls-tree", "HEAD"]);
    let tree = write_object(
        &["mktree"],
        format!("{committed}\n040000 tree {empty_parent}\tempty\n").as_bytes(),
    );
    let expected = fixture(
        &f.origin,
        &[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@invalid",
            "commit-tree",
            &tree,
            "-m",
            "commit with an explicit empty tree",
        ],
    );
    fixture(&f.origin, &["update-ref", "refs/heads/main", &expected]);
    let bare = f.root.join("converted.git");
    fs::create_dir(&bare).unwrap();
    f.git.clone_local_bare(&f.origin, &bare, &cancel).unwrap();
    #[cfg(windows)]
    fixture(&bare, &["config", "core.symlinks", "false"]);
    let checkout = f.root.join("converted");
    f.git
        .add_linked_worktree(&bare, &checkout, "main", &cancel)
        .unwrap();
    let converted = checkout.join("nested/subdir/converted.txt");
    assert_eq!(fs::read(&converted).unwrap(), b"first\r\nsecond\r\n");
    assert!(!checkout.join("empty").exists());
    #[cfg(unix)]
    assert_eq!(
        fs::read_link(checkout.join("link")).unwrap(),
        Path::new(std::str::from_utf8(link_target).unwrap())
    );
    #[cfg(windows)]
    assert_eq!(fs::read(checkout.join("link")).unwrap(), link_target);
    let dependency = checkout.join("dependency");
    let user_file = dependency.join("user.txt");
    fs::write(&user_file, b"keep this").unwrap();
    let checkout = storage::open_directory(&checkout).unwrap();
    let bare = storage::open_directory(&bare).unwrap();
    f.git
        .verify_and_sync_recovery_checkout(&checkout, &bare, &expected, &cancel)
        .unwrap();
    assert_eq!(fs::read(&converted).unwrap(), b"first\r\nsecond\r\n");
    assert_eq!(fs::read(&user_file).unwrap(), b"keep this");

    fs::rename(&dependency, f.root.join("moved-dependency")).unwrap();
    assert!(
        f.git
            .verify_and_sync_recovery_checkout(&checkout, &bare, &expected, &cancel)
            .is_err()
    );
}

#[test]
fn relocation_checkout_reads_a_dirty_index_and_rejects_a_corrupt_one() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    let checkout = f.root.join("checkout");
    f.git
        .add_linked_worktree(&f.bare, &checkout, "main", &cancel)
        .unwrap();
    fs::write(checkout.join("tracked.txt"), "staged").unwrap();
    fixture(&checkout, &["add", "tracked.txt"]);
    fs::write(checkout.join("tracked.txt"), "unstaged").unwrap();
    let index = f.bare.join("worktrees/checkout/index");
    let original_index = fs::read(&index).unwrap();
    let checkout = storage::open_directory(&checkout).unwrap();
    let bare = storage::open_directory(&f.bare).unwrap();

    f.git
        .verify_relocated_worktree(&checkout, &bare, &cancel)
        .unwrap();
    assert_eq!(fs::read(&index).unwrap(), original_index);
    assert_eq!(
        fs::read(checkout.path.join("tracked.txt")).unwrap(),
        b"unstaged"
    );
    assert!(!index.with_extension("lock").exists());

    fs::write(&index, b"DIRC").unwrap();
    assert_eq!(
        f.git
            .verified_recovery_branch_at(&checkout, &bare, &cancel)
            .unwrap()
            .as_deref(),
        Some("main"),
    );
    let error = f
        .git
        .verify_relocated_worktree(&checkout, &bare, &cancel)
        .unwrap_err();
    assert!(error.contains("index"), "{error}");
    assert_eq!(fs::read(&index).unwrap(), b"DIRC");
}

#[test]
fn advisory_rejects_invalid_linked_worktree_head_metadata() {
    for (format, wrong_length) in [("sha1", 64), ("sha256", 40)] {
        let f = Repos::with_object_format(format);
        let cancel = AtomicBool::new(false);
        let checkout = f.root.join("checkout");
        f.git
            .add_linked_worktree(&f.bare, &checkout, "main", &cancel)
            .unwrap();
        let checkout = storage::open_directory(&checkout).unwrap();
        let bare = storage::open_directory(&f.bare).unwrap();
        let admin_head = f.bare.join("worktrees/checkout/HEAD");

        for malformed in [
            "ref: refs/heads/invalid..branch\n",
            &"a".repeat(wrong_length),
        ] {
            fs::write(&admin_head, malformed).unwrap();
            assert!(
                f.git
                    .verified_linked_branch(&checkout, &bare, &cancel)
                    .is_err(),
                "accepted {malformed:?} in {format} repository"
            );
        }
        let oid = fixture(&f.bare, &["rev-parse", "main"]);
        fs::write(admin_head, format!("{oid}\n")).unwrap();
        assert_eq!(
            f.git
                .verified_linked_branch(&checkout, &bare, &cancel)
                .unwrap(),
            None
        );
    }
}

#[test]
fn recovery_branch_lookup_reports_broken_loose_ref_instead_of_absence() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    assert_eq!(
        f.git
            .recovery_local_branch_tip(&f.bare, "topic", &cancel)
            .unwrap(),
        None
    );
    fs::write(
        f.bare.join("refs/heads/topic"),
        "readable but not a valid ref\n",
    )
    .unwrap();
    let error = f
        .git
        .recovery_local_branch_tip(&f.bare, "topic", &cancel)
        .unwrap_err();
    assert!(error.contains("verify"), "{error}");
}

#[test]
fn advisory_probes_verify_git_metadata_without_discovering_another_root() {
    let f = Repos::new();
    let cancel = AtomicBool::new(false);
    assert!(
        f.git
            .is_standalone_repository_at(&storage::open_directory(&f.bare).unwrap(), true, &cancel)
            .unwrap()
    );
    assert!(
        f.git
            .is_standalone_repository_at(
                &storage::open_directory(&f.origin.join(".git")).unwrap(),
                false,
                &cancel
            )
            .unwrap()
    );
    assert!(
        !f.git
            .is_standalone_repository_at(&storage::open_directory(&f.root).unwrap(), true, &cancel)
            .unwrap()
    );

    let checkout = f.root.join("checkout");
    f.git
        .add_linked_worktree(&f.bare, &checkout, "main", &cancel)
        .unwrap();
    let checkout_dir = storage::open_directory(&checkout).unwrap();
    let bare_dir = storage::open_directory(&f.bare).unwrap();
    let hint = Git::worktree_bare_hint(&checkout_dir).unwrap().unwrap();
    assert!(equal_path(&hint, &f.bare).unwrap());
    assert_eq!(
        f.git
            .verified_linked_branch(&checkout_dir, &bare_dir, &cancel)
            .unwrap()
            .as_deref(),
        Some("main")
    );

    let other = f.root.join("other");
    fs::create_dir(&other).unwrap();
    fs::copy(checkout.join(".git"), other.join(".git")).unwrap();
    assert!(
        f.git
            .verified_linked_branch(
                &storage::open_directory(&other).unwrap(),
                &bare_dir,
                &cancel
            )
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
            .managed_origin_matches_at(
                &storage::open_directory(&f.bare).unwrap(),
                &expected,
                &cancel
            )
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
            .managed_origin_matches_at(
                &storage::open_directory(&f.bare).unwrap(),
                &expected,
                &cancel
            )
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
    let oid = f
        .git
        .local_head_commit(&f.bare, &AtomicBool::new(false))
        .unwrap();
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
    let oid = f
        .git
        .local_head_commit(&f.bare, &AtomicBool::new(false))
        .unwrap();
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
    let oid = f
        .git
        .local_head_commit(&f.bare, &AtomicBool::new(false))
        .unwrap();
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
    let oid = f
        .git
        .local_head_commit(&f.bare, &AtomicBool::new(false))
        .unwrap();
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
    let oid = f
        .git
        .local_head_commit(&f.bare, &AtomicBool::new(false))
        .unwrap();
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
        g.origin_branch_tip(origin, branch, &AtomicBool::new(false))
            .unwrap(),
        Some(oid.clone())
    );
    assert_eq!(
        g.origin_branch_tip(origin, "work", &AtomicBool::new(false))
            .unwrap(),
        None
    );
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
        g.origin_branch_tip(
            f.root.join("missing").to_str().unwrap(),
            branch,
            &AtomicBool::new(false)
        )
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
fn batch_b_bare_worktree_config_preserves_recovery_registration_reads() {
    let f = Repos::new();
    let checkout = f.root.join("checkout");
    let cancel = AtomicBool::new(false);
    f.git
        .add_linked_worktree(&f.bare, &checkout, "main", &cancel)
        .unwrap();
    fixture(&f.bare, &["config", "extensions.worktreeConfig", "true"]);
    fixture(&f.bare, &["config", "--worktree", "core.bare", "true"]);
    fixture(&f.bare, &["config", "--local", "--unset", "core.bare"]);
    assert_eq!(
        fixture(&f.bare, &["rev-parse", "--is-bare-repository"]),
        "true"
    );

    let bare = storage::open_directory(&f.bare).unwrap();
    assert!(
        f.git
            .is_standalone_repository_at(&bare, true, &cancel)
            .unwrap()
    );
    let registrations = f.git.recovery_registrations(&f.bare, &cancel).unwrap();
    assert!(registrations.iter().any(|record| {
        equal_path(&record.path, &checkout).unwrap() && record.branch.as_deref() == Some("main")
    }));
}

#[test]
fn batch_b_worktree_review_refuses_an_inactive_conditional_include() {
    let f = Repos::new();
    let dest = f.root.join("checkout");
    fixture(
        &f.bare,
        &[
            "config",
            "includeIf.gitdir:../other-checkout/.path",
            "unused.gitconfig",
        ],
    );
    assert!(
        f.git
            .validate_checkout_config(&f.bare)
            .unwrap_err()
            .contains("include")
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
    let bare = storage::open_directory(&f.bare).unwrap();
    assert!(
        f.git
            .recovery_branch_reservations(
                &bare,
                "main",
                ["Main"].into_iter(),
                &AtomicBool::new(false)
            )
            .unwrap()
            .is_empty()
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
        self.pin_origin_branch(bare, target, None, operation_id, cancel)?;
        self.create_pinned_origin_branch(
            bare,
            &workspace.join("checkout"),
            target,
            None,
            operation_id,
            cancel,
        )
    }
}
