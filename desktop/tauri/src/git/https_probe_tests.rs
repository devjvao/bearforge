use super::*;
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::{Arc, OnceLock, atomic::Ordering},
    thread,
    time::Duration,
};

fn tls() -> &'static (Arc<ServerConfig>, reqwest::Certificate) {
    static TLS: OnceLock<(Arc<ServerConfig>, reqwest::Certificate)> = OnceLock::new();
    TLS.get_or_init(|| {
        let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let ca = reqwest::Certificate::from_der(cert.cert.der()).unwrap();
        let server = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.cert.der().clone()],
                PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()).into(),
            )
            .unwrap();
        (Arc::new(server), ca)
    })
}

fn request(
    status: &str,
    headers: &str,
    body: &str,
    auth: Option<&str>,
    expected_auth: Option<&str>,
) -> Result<bool, String> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = RemoteUrl::parse(&format!(
        "https://{}/org/project.git/",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let (config, ca) = tls();
    let reply = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let expected = expected_auth.map(str::to_string);
    let client = client_builder()
        .no_proxy()
        .add_root_certificate(ca.clone())
        .build()
        .unwrap();
    let worker = thread::spawn(move || {
        let socket = listener.accept().unwrap().0;
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let session = ServerConnection::new(config.clone()).unwrap();
        let mut stream = StreamOwned::new(session, socket);
        let mut lines = BufReader::new(&mut stream).lines();
        assert_eq!(
            lines.next().unwrap().unwrap(),
            "GET /org/project.git/info/refs?service=git-upload-pack HTTP/1.1"
        );
        let headers: Vec<_> = lines
            .map(Result::unwrap)
            .take_while(|line| !line.is_empty())
            .collect();
        let auth_header = headers.iter().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("authorization")
                .then(|| value.trim())
        });
        assert_eq!(auth_header, expected.as_deref());
        assert!(
            !headers
                .iter()
                .any(|line| line.to_ascii_lowercase().starts_with("cookie:"))
        );
        stream.write_all(reply.as_bytes()).unwrap();
        stream.flush().unwrap();
    });
    let result = probe(&client, &url, auth, &AtomicBool::new(false));
    worker.join().unwrap();
    result
}

#[test]
fn anonymous_access_reads_smart_static_and_empty_git_advertisements() {
    for (mime, body) in [
        (
            "application/x-git-upload-pack-advertisement",
            "001e# service=git-upload-pack\n00000000",
        ),
        (
            "text/plain",
            "0123456789abcdef0123456789abcdef01234567\trefs/heads/main\n",
        ),
        ("text/plain", ""),
    ] {
        assert_eq!(
            request(
                "200 OK",
                &format!("Content-Type: {mime}\r\n"),
                body,
                None,
                None
            ),
            Ok(true)
        );
    }
    let invalid = request(
        "200 OK",
        "Content-Type: text/html\r\n",
        "<html>login</html>",
        None,
        None,
    );
    assert!(invalid.unwrap_err().contains("Git"));
}

#[test]
fn only_access_or_missing_responses_can_select_an_account() {
    for status in ["401 Unauthorized", "403 Forbidden", "404 Not Found"] {
        assert_eq!(
            request(status, "", "hidden", None, None),
            Ok(false),
            "{status}"
        );
    }
    for (status, headers, body, diagnostic) in [
        (
            "403 Forbidden",
            "X-RateLimit-Remaining: 0\r\n",
            "",
            "rate limit",
        ),
        ("403 Forbidden", "Retry-After: 60\r\n", "", "rate limit"),
        ("403 Forbidden", "", "secondary rate limit", "rate limit"),
        ("200 OK", "X-RateLimit-Remaining: 0\r\n", "", "rate limit"),
        ("429 Too Many Requests", "", "", "rate limit"),
        ("502 Bad Gateway", "", "sensitive-backend-detail", "502"),
        (
            "302 Found",
            "Location: https://127.0.0.1:1/private-target\r\n",
            "",
            "redirect",
        ),
    ] {
        let error = request(status, headers, body, None, None).unwrap_err();
        assert!(error.contains(diagnostic), "{status}: {error}");
        assert!(!error.contains("sensitive-backend-detail") && !error.contains("private-target"));
    }
}

#[test]
fn authorized_probe_checks_the_exact_git_endpoint_with_the_selected_header() {
    let header = Some("Basic Zml4dHVyZQ==");
    assert_eq!(
        request("200 OK", "Content-Type: text/plain\r\n", "", header, header),
        Ok(true)
    );
    assert_eq!(request("404 Not Found", "", "", header, header), Ok(false));
}

#[test]
fn stopped_probe_skips_even_the_first_request() {
    let flag = AtomicBool::new(false);
    flag.store(true, Ordering::Release);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url =
        RemoteUrl::parse(&format!("https://{}/repo", listener.local_addr().unwrap())).unwrap();
    assert!(
        probe(
            &client_builder().no_proxy().build().unwrap(),
            &url,
            None,
            &flag
        )
        .unwrap_err()
        .contains("pause")
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn a_late_permission_challenge_cannot_select_an_account_after_cancellation() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url =
        RemoteUrl::parse(&format!("https://{}/repo", listener.local_addr().unwrap())).unwrap();
    let flag = AtomicBool::new(false);
    let (config, ca) = tls();
    let client = client_builder()
        .no_proxy()
        .add_root_certificate(ca.clone())
        .build()
        .unwrap();
    thread::scope(|threads| {
        threads.spawn(|| {
            let socket = listener.accept().unwrap().0;
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let session = ServerConnection::new(config.clone()).unwrap();
            let mut stream = StreamOwned::new(session, socket);
            for line in BufReader::new(&mut stream).lines() {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            flag.store(true, Ordering::Release);
            stream
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            stream.flush().unwrap();
        });
        assert!(
            probe(&client, &url, None, &flag)
                .unwrap_err()
                .contains("pause")
        );
    });
}

#[test]
fn an_untrusted_certificate_reports_the_tls_failure_before_account_selection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = RemoteUrl::parse(&format!(
        "https://{}/private-url",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let (config, _) = tls();
    let client = client_builder()
        .no_proxy()
        .tls_built_in_root_certs(false)
        .build()
        .unwrap();
    thread::scope(|threads| {
        threads.spawn(|| {
            let mut socket = listener.accept().unwrap().0;
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut session = ServerConnection::new(config.clone()).unwrap();
            let _ = session.complete_io(&mut socket);
        });
        let error = probe(&client, &url, None, &AtomicBool::new(false)).unwrap_err();
        assert!(error.contains("certificate"), "{error}");
        assert!(!error.contains("private-url"));
    });
}
