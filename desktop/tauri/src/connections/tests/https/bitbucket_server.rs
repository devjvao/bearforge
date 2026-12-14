use super::*;

const USER: &str = "fixture-user";
const TOKEN: &str = "fixture-native-credential";
const ACCOUNT_HEADER: &str = "X-AUSERNAME: Fixture-User\r\n";
const EMPTY_PAGE: &str = r#"{"values":[]}"#;
const REPOS: &str = "/rest/api/1.0/repos?limit=1&permission=REPO_READ";

fn installation(server: &Server, context: &str) -> String {
    server.url.join(context).unwrap().to_string()
}

fn bitbucket_input(server: &Server, context: &str) -> NewConnection {
    input_at(&installation(server, context))
}

fn input_at(installation: &str) -> NewConnection {
    let mut new = input(Provider::BitbucketServer, installation);
    new.username = USER.into();
    new
}

fn failed_save(new: NewConnection, client: reqwest::blocking::Client) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(tmp.path());
    let error = store
        .save_with_storage(new, &TlsClient(client, None), None)
        .unwrap_err();
    assert!(!store.dir.exists());
    error
}

fn assert_repository_request(request: &str, context: &str, token: &str) {
    assert_eq!(
        request.lines().next().unwrap(),
        format!("GET {context}{REPOS} HTTP/1.1")
    );
    let expected = GitCredential::basic(USER, token);
    assert!(
        request
            .lines()
            .filter_map(|line| line.split_once(':'))
            .any(|(name, value)| name.eq_ignore_ascii_case("authorization")
                && value.trim() == expected.authorization())
    );
}

#[test]
fn rest_verification_accepts_a_named_account_and_an_empty_repository_page() {
    let server = Server::new(|request| {
        if request.starts_with("GET /stash/forge/plugins/") {
            return reply(
                "401 Unauthorized",
                "",
                "PATs are restricted to REST and SCM",
            );
        }
        assert_repository_request(request, "/stash/forge", TOKEN);
        reply("200 OK", ACCOUNT_HEADER, EMPTY_PAGE)
    });
    let mut connection = github();
    connection.provider = Provider::BitbucketServer;
    connection.username = USER.into();
    connection.installation = scope::installation(
        connection.provider,
        &installation(&server, "stash/forge///"),
    )
    .unwrap();
    let identity =
        http::verify_identity(&connection, TOKEN, &TlsClient(server.client(), None)).unwrap();
    assert_eq!(identity.account, "Fixture-User");
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
}

#[test]
fn rest_verification_sanitizes_and_distinguishes_http_failures() {
    let cases = [
        (
            "401 Unauthorized",
            "stash",
            "",
            ["HTTP 401", "user HTTP access token"],
        ),
        (
            "403 Forbidden",
            "stash",
            "",
            ["HTTP 403", "repository read"],
        ),
        ("404 Not Found", "wrong", "", ["HTTP 404", "context path"]),
        (
            "302 Found",
            "stash",
            "Location: /private-redirect\r\n",
            ["redirected", "proxy"],
        ),
    ];
    for (status, context, headers, expected) in cases {
        let server = Server::new(move |request| {
            assert_repository_request(request, &format!("/{context}"), TOKEN);
            reply(
                status,
                headers,
                "provider-private-body fixture-native-credential",
            )
        });
        let error = failed_save(bitbucket_input(&server, context), server.client());
        for fragment in expected {
            assert!(error.contains(fragment), "{status}: {error}");
        }
        for private in [TOKEN, "provider-private-body", "private-redirect"] {
            assert!(!error.contains(private));
        }
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn rest_verification_rejects_unproven_identity_even_with_a_repository_page() {
    let cases = [
        "",
        "X-AUSERNAME: anonymous\r\n",
        "X-AUSERNAME: private-account\r\n",
        "X-AUSERNAME: Fixture-User, private-account\r\n",
        "X-AUSERNAME: Fixture-User\r\nX-AUSERNAME: Fixture-User\r\n",
        "X-AUSERNAME: Fixture-User\r\nX-AUSERNAME: fïxture-user\r\n",
    ];
    for headers in cases {
        let server = Server::new(move |request| {
            assert_repository_request(request, "/stash", TOKEN);
            reply("200 OK", headers, EMPTY_PAGE)
        });
        let error = failed_save(bitbucket_input(&server, "stash"), server.client());
        assert!(
            error.contains("did not return a verified account identity"),
            "{error}"
        );
        assert!(!error.contains("private-account"));
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn rest_verification_rejects_a_non_repository_response_from_a_proxy() {
    let server = Server::new(|request| {
        assert_repository_request(request, "/stash", TOKEN);
        reply("200 OK", ACCOUNT_HEADER, "<html>private proxy page</html>")
    });
    let error = failed_save(bitbucket_input(&server, "stash"), server.client());
    assert!(
        error.contains("did not return a repository page"),
        "{error}"
    );
    assert!(!error.contains("private proxy page"));
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
}

#[test]
fn rest_verification_distinguishes_a_timeout_from_a_connection_failure() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let installation = format!("https://{}/stash", listener.local_addr().unwrap());
    let (finished, until_finished) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        // Hold the connection open without responding to the TLS handshake.
        let (_socket, _) = listener.accept().unwrap();
        until_finished.recv().unwrap();
    });
    let client = http::client_builder()
        .no_proxy()
        .timeout(Duration::from_millis(300))
        .build()
        .unwrap();
    let timeout = failed_save(input_at(&installation), client);
    finished.send(()).unwrap();
    worker.join().unwrap();
    assert!(timeout.contains("timed out"), "{timeout}");

    assert!(!timeout.contains(TOKEN));
    assert!(!timeout.contains(&installation));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let installation = format!("https://{}/stash", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket.shutdown(std::net::Shutdown::Both).unwrap();
    });
    let client = http::client_builder().no_proxy().build().unwrap();
    let reset = failed_save(input_at(&installation), client);
    worker.join().unwrap();
    assert!(reset.contains("could not be reached over HTTPS"), "{reset}");
    assert!(!reset.contains(TOKEN));
    assert!(!reset.contains(&installation));
}

#[test]
fn rest_verification_reports_an_untrusted_tls_certificate() {
    let cert = generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()).into(),
        )
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let installation = format!("https://{}/stash", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut session = ServerConnection::new(Arc::new(config)).unwrap();
        assert!(session.complete_io(&mut socket).is_err());
    });
    let client = http::client_builder()
        .no_proxy()
        .tls_built_in_root_certs(false)
        .build()
        .unwrap();
    let error = failed_save(input_at(&installation), client);
    worker.join().unwrap();
    assert!(
        error.contains("TLS certificate could not be verified"),
        "{error}"
    );
    assert!(!error.contains(TOKEN));
    assert!(!error.contains(&installation));
}

#[cfg(windows)]
#[test]
fn rest_verification_saves_reopens_and_removes_a_disposable_native_credential() {
    let requests = AtomicUsize::new(0);
    let server = Server::new(move |request| {
        assert_repository_request(request, "/stash", TOKEN);
        let header = if requests.fetch_add(1, Ordering::Relaxed) == 0 {
            ACCOUNT_HEADER
        } else {
            "X-AUSERNAME: fixture-user\r\n"
        };
        reply("200 OK", header, EMPTY_PAGE)
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = ConnectionStore::new(tmp.path());
    let transport = TlsClient(server.client(), None);
    let saved = store
        .save_with(bitbucket_input(&server, "stash"), &transport)
        .unwrap();
    let _cleanup = TestCredential(saved.id.clone());
    assert_eq!(saved.account, "Fixture-User");
    let metadata = std::fs::read_to_string(store.dir.join("connections.json")).unwrap();
    assert!(!metadata.contains(TOKEN));
    assert!(ConnectionStore::credential(&saved).unwrap().token == TOKEN);
    let reopened = ConnectionStore::new(tmp.path());
    assert_eq!(reopened.verify_with(&saved.id, &transport).unwrap(), saved);
    assert_eq!(server.hits.load(Ordering::SeqCst), 2);
    reopened.remove(&saved.id).unwrap();
    assert!(reopened.list().unwrap().is_empty());
    assert!(secret::read(&saved.id).is_err());
}
