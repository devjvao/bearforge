use super::*;
use crate::{FolderInspection, WorkspaceStore, state::Registry, storage};
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::{Component, Path},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

const ACTIVE_TOKEN: &str = "fixture-private-active";

fn git(folder: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args([
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "NUL")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "fixture Git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

// Git's static HTTP transport reads info/refs and objects produced by
// update-server-info. Every request, including object transfer, requires auth.
fn serve(socket: TcpStream, tls: Arc<ServerConfig>, bare: &Path, expected: &str) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut stream = StreamOwned::new(ServerConnection::new(tls).unwrap(), socket);
    let mut lines = BufReader::new(&mut stream).lines();
    let request = lines.next().transpose()?.unwrap_or_default();
    let mut authenticated = false;
    for line in lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':')
            && key.eq_ignore_ascii_case("Authorization")
        {
            authenticated = value.trim() == expected;
        }
    }
    let file = request
        .split_whitespace()
        .nth(1)
        .and_then(|url| url.strip_prefix("/team/api.git/"))
        .map(|url| url.split('?').next().unwrap())
        .map(Path::new)
        .filter(|path| path.components().all(|c| matches!(c, Component::Normal(_))));
    let (status, bytes) = if !authenticated {
        ("403 Forbidden", vec![])
    } else if let Some(bytes) = file.and_then(|path| fs::read(bare.join(path)).ok()) {
        ("200 OK", bytes)
    } else {
        ("404 Not Found", vec![])
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    )?;
    stream.write_all(&bytes)?;
    stream.flush()
}

pub(super) fn after_account_change(
    change: impl FnOnce(&WorkspaceStore, &ConnectionStore, &Connection, &str) -> Connection,
) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let seed = root.join("seed");
    git(&root, &["init", "-q", "--initial-branch=main", "seed"]);
    git(&seed, &["commit", "--allow-empty", "-qm", "seed"]);
    let store = WorkspaceStore::new(root.join("state"));
    let bare = root.join("bare");
    fs::create_dir(&bare).unwrap();
    store
        .confirm_bare_storage(store.review_bare_storage(&bare).unwrap())
        .unwrap();
    let cancel = AtomicBool::new(false);
    store
        .confirm_clone(store.review_clone(&seed, "api").unwrap(), &cancel, |_| {})
        .unwrap();
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    let FolderInspection::Empty(review) = store.inspect_folder(&work).unwrap() else {
        panic!()
    };
    let workspace = store.create_workspace(review).unwrap();
    git(&seed, &["switch", "-qc", "private-topic"]);
    fs::write(seed.join("private-work"), b"remote only").unwrap();
    git(&seed, &["add", "private-work"]);
    git(&seed, &["commit", "-qm", "private branch"]);
    git(&seed, &["update-server-info"]);
    let tip = git(&seed, &["rev-parse", "HEAD"]);

    with_private_origin(&root, &seed, &store, false, |accounts, old, url| {
        let managed = bare.join("api.git");
        git(&managed, &["remote", "set-url", "origin", url]);
        let mut registry = Registry::read(store.data_dir()).unwrap();
        registry.register_repository(
            "api".into(),
            url.to_owned(),
            storage::open_directory(&managed).unwrap().identity,
            Some(old.id.clone()),
        );
        registry.publish(store.data_dir(), || Ok(())).unwrap();
        assert!(
            store
                .review_worktree_add(&workspace.id, "api", "private-topic")
                .is_err()
        );
        let updated = change(&store, accounts, old, url);
        let _new_secret = TestCredential(updated.id);
        let review = store
            .review_worktree_add(&workspace.id, "api", "private-topic")
            .unwrap();
        store.confirm_worktree_add(review, &cancel, |_| {}).unwrap();
        let checkout = work.join("api");
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), tip);
        assert_eq!(
            fs::read(checkout.join("private-work")).unwrap(),
            b"remote only"
        );
    });
}

#[test]
fn provider_import_tracks_all_branches_but_checks_out_a_nondefault_only_on_request() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let seed = root.join("seed");
    git(&root, &["init", "-q", "--initial-branch=trunk", "seed"]);
    git(&seed, &["commit", "--allow-empty", "-qm", "default"]);
    git(&seed, &["branch", "main"]);
    git(&seed, &["switch", "-qc", "feature/report"]);
    fs::write(seed.join("report"), b"topic only").unwrap();
    git(&seed, &["add", "report"]);
    git(&seed, &["commit", "-qm", "feature"]);
    let tip = git(&seed, &["rev-parse", "HEAD"]);
    git(&seed, &["tag", "report-tag"]);
    git(&seed, &["switch", "trunk"]);
    git(&seed, &["update-server-info"]);
    let store = WorkspaceStore::new(root.join("state"));
    let bare = root.join("bare");
    fs::create_dir(&bare).unwrap();
    store
        .confirm_bare_storage(store.review_bare_storage(&bare).unwrap())
        .unwrap();
    let cancel = AtomicBool::new(false);
    with_private_origin(&root, &seed, &store, true, |_, account, url| {
        let discovered = crate::Discovery::from_provider(
            account,
            &Registry::read(store.data_dir()).unwrap(),
            vec![DiscoveredRepository {
                id: "123".into(),
                name: "api".into(),
                full_name: "team/api".into(),
                clone_url: url.into(),
            }],
        )
        .unwrap();
        let review = store
            .review_import(
                &discovered,
                &[crate::ImportSelection {
                    id: "123".to_owned(),
                    repository_id: "api".to_owned(),
                }],
            )
            .unwrap();
        let result = store.confirm_import(review, &cancel, |_| {}).unwrap();
        let rows = serde_json::to_value(result).unwrap();
        assert_eq!(rows["rows"][0]["status"], "completed", "{rows}");
        let managed = bare.join("api.git");
        let names = |namespace| {
            git(
                &managed,
                &["for-each-ref", "--format=%(refname)", namespace],
            )
        };
        assert_eq!(names("refs/heads"), "refs/heads/trunk");
        assert_eq!(
            names("refs/remotes"),
            "refs/remotes/origin/HEAD\nrefs/remotes/origin/feature/report\nrefs/remotes/origin/main\nrefs/remotes/origin/trunk"
        );
        assert_eq!(git(&managed, &["symbolic-ref", "HEAD"]), "refs/heads/trunk");
        assert_eq!(
            git(&managed, &["symbolic-ref", "refs/remotes/origin/HEAD"]),
            "refs/remotes/origin/trunk"
        );
        assert_eq!(git(&managed, &["rev-parse", "report-tag"]), tip);
        let work = root.join("work");
        fs::create_dir(&work).unwrap();
        let FolderInspection::Empty(review) = store.inspect_folder(&work).unwrap() else {
            panic!()
        };
        let workspace = store.create_workspace(review).unwrap();
        let review = store
            .review_worktree_add(&workspace.id, "api", "feature/report")
            .unwrap();
        assert_eq!(names("refs/heads"), "refs/heads/trunk");
        store.confirm_worktree_add(review, &cancel, |_| {}).unwrap();
        assert_eq!(git(&work.join("api"), &["rev-parse", "@{upstream}"]), tip);
        assert_eq!(fs::read(work.join("api/report")).unwrap(), b"topic only");
        assert_eq!(
            names("refs/heads"),
            "refs/heads/feature/report\nrefs/heads/trunk"
        );
    });
}

fn with_private_origin(
    root: &Path,
    seed: &Path,
    store: &WorkspaceStore,
    active: bool,
    test: impl FnOnce(&ConnectionStore, &Connection, &str),
) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let installation = format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    );
    let url = format!("{installation}/team/api.git");
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let ca = root.join("fixture-ca.pem");
    fs::write(&ca, cert.cert.pem()).unwrap();
    let tls = Arc::new(
        ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.cert.der().clone()],
                PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()).into(),
            )
            .unwrap(),
    );
    let accounts = ConnectionStore::new(store.data_dir());
    // The callback can create another native credential before an assertion fails.
    struct Cleanup<'a>(&'a ConnectionStore);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            for account in self.0.list().unwrap_or_default() {
                let _ = secret::delete(&account.id);
            }
        }
    }
    let _cleanup = Cleanup(&accounts);
    let mut connection = input(Provider::Github, &installation);
    if active {
        connection.token = ACTIVE_TOKEN.into();
    }
    let old = accounts
        .save_with(
            connection,
            &Fixture::new(&[(r#"{"id":12,"login":"fixture"}"#, None)]),
        )
        .unwrap();
    let _old_secret = TestCredential(old.id.clone());
    accounts
        .authorize_git_with(&old.id, &url, |_| Ok(()))
        .unwrap();
    let expected = old.git_credential(ACTIVE_TOKEN);
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((socket, _)) => {
                        socket.set_nonblocking(false).unwrap();
                        let _ = serve(
                            socket,
                            tls.clone(),
                            &seed.join(".git"),
                            expected.authorization(),
                        );
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(e) => panic!("fixture listener: {e}"),
                }
            }
        });
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _stop = Stop(&stop);
        crate::git::test_https_transport::with_fixture(&url, &ca, || {
            let probe = Command::new("git")
                .env("GIT_SSL_CAINFO", &ca)
                .args([
                    "-c",
                    "http.schannelUseSSLCAInfo=true",
                    "-c",
                    "http.proxy=",
                    "ls-remote",
                    "--",
                    &url,
                ])
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_CONFIG_GLOBAL", "NUL")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            assert!(
                String::from_utf8_lossy(&probe.stderr).contains("403"),
                "unauthenticated Git: {}",
                String::from_utf8_lossy(&probe.stderr)
            );
            test(&accounts, &old, &url);
        });
    });
}
