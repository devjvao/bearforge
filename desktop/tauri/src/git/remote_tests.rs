use super::*;

#[test]
fn approved_remote_forms_round_trip_without_changing_the_origin() {
    for value in [
        "https://github.com/example/repo.git",
        "https://git.example:8443/engineering/my%20project/_git/api",
        "https://[::1]:9443/org/repo",
        "ssh://git@bitbucket.example:7999/PROJ/repo.git",
        "git@github.com:example/repo.git",
        "git@[::1]:org/repo.git",
        "work-git:team/repo.git",
        "work-git:team/repo@release.git",
        "ssh://git.internal/~/repos/api.git",
    ] {
        let url = RemoteUrl::parse(value).unwrap_or_else(|e| panic!("{value}: {e}"));
        assert_eq!(url.as_str(), value);
        let saved = serde_json::to_string(&url).unwrap();
        assert_eq!(url, serde_json::from_str(&saved).unwrap());
    }
}

#[test]
fn malformed_or_sensitive_sources_are_never_forwarded_or_restored() {
    for value in [
        "http://host/org/repo",
        "file:///tmp/repo",
        "git://host/repo",
        "ssh:/host/repo",
        "https:/host/repo",
        "git@host:--help",
        "ext::value",
        "ssh://-oHostName=other/repo",
        "ssh://-user@host/team/repo",
        "https://user@host/repo",
        "https://user:secret@host/repo",
        "ssh://git:secret@host/repo",
        "https://host/repo?token=secret",
        "https://host/repo#ref",
        "https://host",
        "git@example:",
        "https://host:99999/repo",
        "https://host:0/repo",
        "https://host/a/../b",
        "https://host/%2e%2e/repo",
        "ssh://git@host/%0Acommand",
        "git@host:x;command",
        "git@host:x%3Bcommand",
        "git@host:space in source",
        "https://user%40host/repo",
        "https://host\\other/repo",
        "git@host::other",
        "D:/local/repo",
        r"D:\local\repo",
        "/local/repo",
        " ssh://git@host/team/repo",
    ] {
        let error = RemoteUrl::parse(value).unwrap_err();
        assert!(!error.contains(value), "error echoed rejected input");
        assert!(!error.contains("secret"));
        assert!(serde_json::from_str::<RemoteUrl>(&serde_json::to_string(value).unwrap()).is_err());
    }
}

#[test]
fn exact_remote_origin_is_required_after_clone() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let git = Git::find().unwrap();
    let url = RemoteUrl::parse("git@example.test:org/repo.git").unwrap();
    for args in [
        vec!["init", "--bare", "--quiet"],
        vec!["config", "remote.origin.url", url.as_str()],
    ] {
        assert!(
            Command::new(&git.0)
                .arg("-C")
                .arg(&root)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    git.verify_remote_bare(&root, &url).unwrap();
    assert!(
        git.verify_remote_bare(
            &root,
            &RemoteUrl::parse("git@example.test:Org/repo.git").unwrap()
        )
        .is_err()
    );
    assert!(
        Command::new(&git.0)
            .arg("-C")
            .arg(&root)
            .args(["config", "--add", "remote.origin.url", url.as_str()])
            .status()
            .unwrap()
            .success()
    );
    assert!(git.verify_remote_bare(&root, &url).is_err());
}

#[test]
fn https_is_anonymous_and_ssh_requires_a_trusted_host_and_key() {
    use std::{collections::HashMap, ffi::OsStr};

    let git = Git::find().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let command = |value| {
        git.remote_command(
            &RemoteUrl::parse(value).unwrap(),
            scratch.path(),
            &AtomicBool::new(false),
        )
        .unwrap()
    };
    let https = command("https://example.test/team/repo");
    let config: Vec<_> = https.get_args().collect();
    for setting in [
        "http.followRedirects=false",
        "http.sslVerify=true",
        "http.emptyAuth=false",
        "credential.helper=",
    ] {
        assert!(config.contains(&OsStr::new(setting)), "missing {setting}");
    }
    let env: HashMap<_, _> = https.get_envs().collect();
    assert_eq!(
        env.get(OsStr::new("GIT_ALLOW_PROTOCOL")),
        Some(&Some(OsStr::new("https")))
    );
    assert_eq!(
        env.get(OsStr::new("HOME")),
        Some(&Some(scratch.path().as_os_str()))
    );
    let ssh = command("git@example.test:team/repo.git");
    let env: HashMap<_, _> = ssh.get_envs().collect();
    assert_eq!(
        env.get(OsStr::new("GIT_ALLOW_PROTOCOL")),
        Some(&Some(OsStr::new("ssh")))
    );
    let options = env[OsStr::new("GIT_SSH_COMMAND")]
        .unwrap()
        .to_str()
        .unwrap();
    for option in [
        "-oStrictHostKeyChecking=yes",
        "-oBatchMode=yes",
        "-oPreferredAuthentications=publickey",
        "-oForwardAgent=no",
    ] {
        assert!(options.split_whitespace().any(|arg| arg == option));
    }
}

#[test]
fn git_matches_the_ephemeral_header_only_to_the_reviewed_https_repository() {
    let git = Git::find().unwrap();
    let url = RemoteUrl::parse("https://example.test/org/api.git").unwrap();
    let header = "Basic Zml4dHVyZQ==";
    let home = tempfile::tempdir().unwrap();
    for (query, matches) in [
        ("https://example.test/org/api.git/info/refs", true),
        ("https://example.test/org/api.git-archive", false),
        ("https://example.test/org/other.git", false),
        ("https://example.test:8443/org/api.git", false),
        ("https://another.test/org/api.git", false),
    ] {
        let mut cmd = git
            .remote_command(&url, home.path(), &AtomicBool::new(false))
            .unwrap();
        set_authorization(&mut cmd, &url, header).unwrap();
        assert!(
            cmd.get_args()
                .all(|arg| !arg.to_string_lossy().contains(header))
        );
        cmd.args(["config", "--get-urlmatch", "http.extraHeader", query]);
        let result = Git::read_command_output(cmd, "config").unwrap();
        assert_eq!(result.status.success(), matches, "{query}");
        if matches {
            assert_eq!(
                result.stdout.trim_ascii_end(),
                format!("Authorization: {header}").as_bytes()
            );
        } else {
            assert!(result.stdout.is_empty());
        }
    }
    let mut cmd = git.command();
    assert!(set_authorization(&mut cmd, &url, "Basic a\nother").is_err());
    assert!(
        set_authorization(
            &mut cmd,
            &RemoteUrl::parse("git@example.test:org/api.git").unwrap(),
            header
        )
        .is_err()
    );
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}
