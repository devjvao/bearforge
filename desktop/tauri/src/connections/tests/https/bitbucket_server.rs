use super::*;

const USER: &str = "fixture-user";
const TOKEN: &str = "fixture-native-credential";
const ACCOUNT_HEADER: &str = "X-AUSERNAME: Fixture-User\r\n";
const EMPTY_PAGE: &str = r#"{"values":[],"isLastPage":true}"#;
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

fn assert_repository_request(request: &str, context: &str, username: &str) -> Uuid {
    assert_repository_request_with_token(request, context, username, TOKEN)
}

fn assert_repository_request_with_token(
    request: &str,
    context: &str,
    username: &str,
    token: &str,
) -> Uuid {
    let prefix = format!("GET {context}{REPOS}&bearforge_verify=");
    let nonce = request
        .lines()
        .next()
        .and_then(|line| line.strip_prefix(&prefix))
        .and_then(|line| line.strip_suffix(" HTTP/1.1"))
        .and_then(|value| Uuid::parse_str(value).ok())
        .expect("expected context-scoped repository verification with a UUID nonce");
    assert_eq!(nonce.get_version_num(), 4);
    let expected = GitCredential::basic(username, token);
    for (header, expected) in [
        ("authorization", expected.authorization()),
        ("cache-control", "no-cache, no-store"),
    ] {
        assert!(
            request
                .lines()
                .filter_map(|line| line.split_once(':'))
                .any(|(name, value)| name.eq_ignore_ascii_case(header) && value.trim() == expected)
        );
    }
    nonce
}

fn connection_for(server: &Server, context: &str, username: &str) -> Connection {
    let mut connection = github();
    connection.provider = Provider::BitbucketServer;
    connection.username = username.into();
    connection.installation =
        scope::installation(connection.provider, &installation(server, context)).unwrap();
    connection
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
        assert_repository_request(request, "/stash/forge", USER);
        reply("200 OK", ACCOUNT_HEADER, EMPTY_PAGE)
    });
    let connection = connection_for(&server, "stash/forge///", USER);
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
            assert_repository_request(request, &format!("/{context}"), USER);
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
fn rest_verification_keeps_the_permission_diagnostic_and_quota_cooldown() {
    let server = Server::new(|request| {
        assert_repository_request(request, "/stash", USER);
        reply(
            "403 Forbidden",
            "Retry-After: 60\r\nX-RateLimit-Remaining: 0\r\n",
            "private denial response",
        )
    });
    let client = server.client();
    let error = failed_save(bitbucket_input(&server, "stash"), client.clone());
    for fragment in ["HTTP 403", "repository read", "Retry in 60 seconds"] {
        assert!(error.contains(fragment), "{error}");
    }
    assert!(!error.contains("private denial response"));
    let during_cooldown = failed_save(bitbucket_input(&server, "stash"), client);
    assert!(during_cooldown.contains("cooldown"), "{during_cooldown}");
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
}

#[test]
fn rest_verification_rejects_unproven_identity_even_with_a_repository_page() {
    let cases = [
        "",
        "X-AUSERNAME: private-account\r\n",
        "X-AUSERNAME: Fixture-User, private-account\r\n",
        "X-AUSERNAME: Fixture-User\r\nX-AUSERNAME: Fixture-User\r\n",
        "X-AUSERNAME: Fixture-User\r\nX-AUSERNAME: fïxture-user\r\n",
    ];
    for headers in cases {
        let server = Server::new(move |request| {
            assert_repository_request(request, "/stash", USER);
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
fn rest_verification_rejects_reserved_names_that_match_the_input() {
    for username in ["anonymous", "-", "x-token-auth"] {
        let server = Server::new(move |request| {
            assert_repository_request(request, "/stash", username);
            reply(
                "200 OK",
                &format!("X-AUSERNAME: {username}\r\n"),
                EMPTY_PAGE,
            )
        });
        let mut input = bitbucket_input(&server, "stash");
        input.username = username.into();
        let error = failed_save(input, server.client());
        assert!(
            error.contains("did not return a verified account identity"),
            "{error}"
        );
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn rest_verification_accepts_utf8_and_latin1_wire_account_names() {
    let username = "josé";
    for wire_name in [b"jos\xc3\xa9".as_slice(), b"jos\xe9".as_slice()] {
        let server = Server::new(move |request| {
            assert_repository_request(request, "/stash", username);
            let mut response = b"HTTP/1.1 200 OK\r\nX-AUSERNAME: ".to_vec();
            response.extend_from_slice(wire_name);
            response.extend_from_slice(
                format!(
                    "\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{EMPTY_PAGE}",
                    EMPTY_PAGE.len()
                )
                .as_bytes(),
            );
            response
        });
        let connection = connection_for(&server, "stash", username);
        let identity =
            http::verify_identity(&connection, TOKEN, &TlsClient(server.client(), None)).unwrap();
        assert_eq!(identity.account, username);
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn rest_verification_rejects_cached_responses_and_uses_a_fresh_nonce() {
    let nonces = Arc::new(Mutex::new(Vec::new()));
    let observed = nonces.clone();
    let server = Server::new(move |request| {
        let nonce = assert_repository_request(request, "/stash", USER);
        observed.lock().unwrap().push(nonce);
        reply("200 OK", &format!("{ACCOUNT_HEADER}Age: 0\r\n"), EMPTY_PAGE)
    });
    let client = server.client();
    for _ in 0..2 {
        let error = failed_save(bitbucket_input(&server, "stash"), client.clone());
        assert!(error.contains("returned a cached response"), "{error}");
    }
    let nonces = nonces.lock().unwrap();
    assert_eq!(nonces.len(), 2);
    assert_ne!(nonces[0], nonces[1]);
}

#[test]
fn rest_verification_rejects_bad_repository_pages() {
    for body in [
        "<html>private proxy page</html>",
        r#"{"values":[]}"#,
        r#"{"values":{},"isLastPage":true}"#,
        r#"{"values":[],"isLastPage":"true"}"#,
        r#"{"values":[],"isLastPage":false}"#,
        r#"{"values":[],"isLastPage":false,"nextPageStart":0}"#,
        r#"{"values":[],"isLastPage":false,"nextPageStart":-1}"#,
        r#"{"values":[],"isLastPage":false,"nextPageStart":"1"}"#,
    ] {
        let server = Server::new(move |request| {
            assert_repository_request(request, "/stash", USER);
            reply("200 OK", ACCOUNT_HEADER, body)
        });
        let error = failed_save(bitbucket_input(&server, "stash"), server.client());
        assert!(
            error.contains("did not return a repository page"),
            "{error}"
        );
        assert!(!error.contains("private proxy page"));
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn a_timeout_after_http_headers_has_a_timeout_diagnostic_for_reads_and_bitbucket_verification() {
    for (verification, expected) in [
        (false, "The provider request timed out."),
        (true, "The Bitbucket repository API timed out."),
    ] {
        let (release, released) = std::sync::mpsc::channel();
        let headers_sent = Arc::new(AtomicBool::new(false));
        let sent = headers_sent.clone();
        let server = Server::with_stream(move |request, stream| {
            if verification {
                assert_repository_request(request, "/stash", USER);
            } else {
                assert!(request.starts_with("GET / HTTP/1.1\r\n"));
                assert!(!request.to_ascii_lowercase().contains("cache-control:"));
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n{ACCOUNT_HEADER}\r\n",
                EMPTY_PAGE.len()
            )
            .unwrap();
            stream.flush().unwrap();
            sent.store(true, Ordering::Release);
            let _ = released.recv_timeout(Duration::from_secs(4));
        });
        let client = server
            .client_builder()
            .timeout(Duration::from_millis(800))
            .build()
            .unwrap();
        let error = if verification {
            failed_save(bitbucket_input(&server, "stash"), client)
        } else {
            http::request(
                &client,
                &server.url,
                &github().api_credential(TOKEN),
                None,
                RequestPurpose::Read,
            )
            .err()
            .expect("an HTTP response body timeout")
            .to_string()
        };
        release.send(()).unwrap();
        assert!(headers_sent.load(Ordering::Acquire));
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains(TOKEN));
        assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    }
}

fn accept_before_deadline(listener: &TcpListener) -> TcpStream {
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    listener.set_nonblocking(true).unwrap();
    loop {
        match listener.accept() {
            Ok((socket, _)) => {
                socket.set_nonblocking(false).unwrap();
                return socket;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "client did not connect to the fixture"
                );
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("fixture accept: {error}"),
        }
    }
}

#[test]
fn rest_verification_distinguishes_a_timeout_from_a_connection_failure() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let installation = format!("https://{}/stash", listener.local_addr().unwrap());
    let (finished, until_finished) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        // Hold the connection open without responding to the TLS handshake.
        let _socket = accept_before_deadline(&listener);
        until_finished.recv_timeout(Duration::from_secs(4)).unwrap();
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
        let socket = accept_before_deadline(&listener);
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
        let mut socket = accept_before_deadline(&listener);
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
    const REPLACEMENT: &str = "fixture-rejected-replacement";
    let requests = AtomicUsize::new(0);
    let server = Server::new(move |request| {
        let (token, headers) = match requests.fetch_add(1, Ordering::Relaxed) {
            0 => (TOKEN, ACCOUNT_HEADER),
            1 => (REPLACEMENT, "X-AUSERNAME: Fixture-User\r\nAge: 0\r\n"),
            2 => (TOKEN, "X-AUSERNAME: fixture-user\r\n"),
            _ => panic!("unexpected Bitbucket verification request"),
        };
        assert_repository_request_with_token(request, "/stash", USER, token);
        reply("200 OK", headers, EMPTY_PAGE)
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
    let error = reopened
        .replace_token_with(&saved.id, Zeroizing::new(REPLACEMENT.into()), &transport)
        .unwrap_err();
    assert!(error.contains("returned a cached response"), "{error}");
    assert!(!error.contains(REPLACEMENT));
    assert!(ConnectionStore::credential(&saved).unwrap().token == TOKEN);
    assert_eq!(
        std::fs::read_to_string(store.dir.join("connections.json")).unwrap(),
        metadata
    );
    assert_eq!(reopened.verify_with(&saved.id, &transport).unwrap(), saved);
    assert_eq!(server.hits.load(Ordering::SeqCst), 3);
    reopened.remove(&saved.id).unwrap();
    assert!(reopened.list().unwrap().is_empty());
    assert!(secret::read(&saved.id).is_err());
}
