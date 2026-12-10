use super::*;
use std::{fs, sync::atomic::AtomicBool};

fn fixture_git(dir: &Path, args: &[&str]) {
    let result = Command::new(Git::find().unwrap().0)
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
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn clone_requires_the_root_of_an_explicit_local_repository() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let source = root.join("existing repository");
    let nested = source.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let git = Git::find().unwrap();
    assert!(git.validate_clone_source(&source).is_err());
    fixture_git(&source, &["init", "--initial-branch=main"]);
    assert!(git.validate_clone_source(&source).is_ok());
    assert!(git.validate_clone_source(&nested).is_err());
    assert!(
        git.validate_clone_source(Path::new("https://example.invalid/repo"))
            .is_err()
    );
}

#[test]
fn local_clone_has_independent_objects_and_the_exact_reviewed_origin() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let source = root.join("source with spaces");
    let bare = root.join("staged repository.git");
    fs::create_dir(&source).unwrap();
    fixture_git(&source, &["init", "--initial-branch=main"]);
    fixture_git(
        &source,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    );
    let git = Git::find().unwrap();
    git.clone_local_bare(&source, &bare, &AtomicBool::new(false))
        .unwrap();
    git.validate_clone_source(&bare).unwrap();
    git.verify_bare_clone(&bare, &source).unwrap();
    assert!(git.verify_bare_clone(&source, &source).is_err());
    assert!(git.verify_bare_clone(&bare, &root.join("other")).is_err());
    assert!(!bare.join("objects/info/alternates").exists());
    fs::rename(&source, root.join("moved-source")).unwrap();
    git.verify_bare_clone(&bare, &source).unwrap();
    fixture_git(&bare, &["cat-file", "-e", "refs/heads/main^{commit}"]);
    fixture_git(
        &bare,
        &[
            "config",
            "--add",
            "remote.origin.url",
            "https://example.invalid/other",
        ],
    );
    assert!(git.verify_bare_clone(&bare, &source).is_err());
}

#[test]
fn cancellation_before_git_starts_creates_no_destination() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().canonicalize().unwrap();
    fixture_git(&source, &["init", "--bare"]);
    let destination = source.join("never-created");
    let result =
        Git::find()
            .unwrap()
            .clone_local_bare(&source, &destination, &AtomicBool::new(true));
    assert!(result.unwrap_err().contains("cancel"));
    assert!(!destination.exists());
}

#[test]
fn clone_ignores_ambient_configuration_and_directory_overrides() {
    const FIXTURE: &str = "BEARFORGE_TEST_CLONE_CONFIG";
    if let Some(root) = std::env::var_os(FIXTURE) {
        let root = PathBuf::from(root);
        let git = Git::find().unwrap();
        let source = root.join("source");
        let bare = root.join("stage.git");
        git.validate_clone_source(&source).unwrap();
        git.clone_local_bare(&source, &bare, &AtomicBool::new(false))
            .unwrap();
        git.verify_bare_clone(&bare, &source).unwrap();
        let branch = fs::read(bare.join("HEAD")).unwrap();
        assert_eq!(branch.trim_ascii_end(), b"ref: refs/heads/expected");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let source = root.join("source");
    let ambient = root.join("ambient");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&ambient).unwrap();
    fixture_git(&source, &["init", "--initial-branch=expected"]);
    fixture_git(
        &source,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "expected",
        ],
    );
    fixture_git(&ambient, &["init", "--initial-branch=wrong"]);
    let wrong = root.join("does-not-exist");
    let key = format!("url.{}.insteadOf", wrong.display());
    let source_text = source
        .to_str()
        .unwrap()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");
    fixture_git(&ambient, &["config", &key, &source_text]);
    fs::copy(ambient.join(".git/config"), root.join(".gitconfig")).unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "git::clone_tests::clone_ignores_ambient_configuration_and_directory_overrides",
        ])
        .current_dir(&ambient)
        .env(FIXTURE, &root)
        .env("HOME", &root)
        .env("USERPROFILE", &root)
        .env("GIT_DIR", &wrong)
        .env("GIT_ALLOW_PROTOCOL", "ext")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", &key)
        .env("GIT_CONFIG_VALUE_0", &source_text)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
}

#[test]
fn invalid_repository_configuration_is_not_reported_as_an_unmanaged_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().canonicalize().unwrap();
    let git = Git::find().unwrap();
    assert!(
        git.validate_clone_source(&source)
            .unwrap_err()
            .contains("root folder")
    );
    fixture_git(&source, &["init", "--initial-branch=main"]);
    fs::write(source.join(".git/config"), b"[invalid config").unwrap();
    let error = git.validate_clone_source(&source).unwrap_err();
    assert!(error.contains("metadata or configuration"), "{error}");
}

#[test]
fn protected_trust_entries_match_only_the_selected_directory_after_resets() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().canonicalize().unwrap().join("trusted");
    let repo_text = local_clone::git_path(&repo).unwrap();
    let entries = |items: &[(&str, &str)]| {
        items
            .iter()
            .flat_map(|(scope, value)| [scope.as_bytes(), b"\0", value.as_bytes(), b"\0"])
            .flatten()
            .copied()
            .collect::<Vec<u8>>()
    };
    assert!(local_clone::trusted_directory(
        &entries(&[("global", &repo_text)]),
        &repo
    ));
    assert!(!local_clone::trusted_directory(
        &entries(&[("system", "*"), ("global", ""), ("local", &repo_text)]),
        &repo
    ));
    assert!(!local_clone::trusted_directory(
        &entries(&[("global", &repo_text)]),
        &repo.join("child")
    ));
    let dotted = format!("{repo_text}/./");
    assert!(local_clone::trusted_directory(
        &entries(&[("global", &dotted)]),
        &repo
    ));
    let tree = format!("{}/*", local_clone::git_path(root.path()).unwrap());
    assert!(local_clone::trusted_directory(
        &entries(&[("global", &tree)]),
        &repo
    ));
}

#[test]
fn local_upload_pack_trust_is_scoped_to_one_checkout() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let source = root.join("source");
    let peer = root.join("peer");
    for dir in [&source, &peer] {
        fs::create_dir(dir).unwrap();
        fixture_git(dir, &["init", "--initial-branch=main"]);
    }
    let git = Git::find().unwrap();
    let trusted = git
        .upload_trust_file(&source, b"global\0*\0")
        .unwrap()
        .unwrap();
    let upload = |path: &Path, trusted: &tempfile::TempPath| {
        let mut command = git.isolated_command();
        command
            .current_dir(&root)
            .env("GIT_CONFIG_GLOBAL", trusted.as_os_str())
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1")
            .args(["ls-remote", "--refs", "--"])
            .arg(local_clone::git_path(path).unwrap());
        Git::read_command(command, "ls-remote")
    };
    assert!(upload(&source, &trusted).is_ok());
    assert!(upload(&peer, &trusted).is_err());

    fixture_git(
        &source,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    );
    let linked = root.join("linked");
    fixture_git(
        &source,
        &[
            "worktree",
            "add",
            "--detach",
            &local_clone::git_path(&linked).unwrap(),
        ],
    );
    let linked_trust = git
        .upload_trust_file(&linked, b"global\0*\0")
        .unwrap()
        .unwrap();
    assert!(upload(&linked, &linked_trust).is_ok());
    let only_root = format!("global\0{}\0", local_clone::git_path(&linked).unwrap());
    let limited = git
        .upload_trust_file(&linked, only_root.as_bytes())
        .unwrap()
        .unwrap();
    let contents = fs::read_to_string(&limited).unwrap();
    assert!(!contents.contains(&local_clone::git_path(&source).unwrap()));
    assert!(upload(&linked, &limited).is_err());
}
