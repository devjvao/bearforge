use super::*;
use rcgen::generate_simple_self_signed;
use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::{
        Arc, Barrier,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

struct Server {
    url: Url,
    ca: reqwest::Certificate,
    hits: Arc<AtomicUsize>,
    done: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Server {
    fn new(handler: impl Fn(&str) -> String + Send + 'static) -> Self {
        let cert = generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let ca = reqwest::Certificate::from_der(cert.cert.der()).unwrap();
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.cert.der().clone()],
                PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()).into(),
            )
            .unwrap();
        let config = Arc::new(config);
        let done = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicUsize::new(0));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = Url::parse(&format!("https://{}/", listener.local_addr().unwrap())).unwrap();
        let count = hits.clone();
        let stop = done.clone();
        let worker = thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let socket = match listener.accept() {
                    Ok((s, _)) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(e) => panic!("fixture accept: {e}"),
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let session = ServerConnection::new(config.clone()).unwrap();
                let mut stream = StreamOwned::new(session, socket);
                let mut request = String::new();
                let mut reader = BufReader::new(&mut stream);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    };
                    request.push_str(&line)
                }
                count.fetch_add(1, Ordering::SeqCst);
                stream.write_all(handler(&request).as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });
        Self {
            url,
            ca,
            hits,
            done,
            worker: Some(worker),
        }
    }
    fn client(&self) -> reqwest::blocking::Client {
        http::client_builder()
            .no_proxy()
            .tls_built_in_root_certs(false)
            .add_root_certificate(self.ca.clone())
            .build()
            .unwrap()
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let result = worker.join();
            if !thread::panicking() {
                result.unwrap();
            }
        }
    }
}
fn reply(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
        body.len()
    )
}
#[test]
fn redirect_is_reported_without_target_or_credential_and_never_followed() {
    let target = Server::new(|_| reply("200 OK", "", "[]"));
    let location = format!("Location: {}private-target\r\n", target.url);
    let redirect = Server::new(move |_| reply("302 Found", &location, "sensitive upstream body"));
    let client = http::client_builder()
        .no_proxy()
        .tls_built_in_root_certs(false)
        .add_root_certificate(redirect.ca.clone())
        .add_root_certificate(target.ca.clone())
        .build()
        .unwrap();
    let result = http::request(
        &client,
        &redirect.url,
        &github().api_credential("test-secret"),
        None,
    )
    .err()
    .unwrap();
    assert!(result.contains("redirect"));
    for sensitive in ["test-secret", "private-target", "sensitive upstream body"] {
        assert!(!result.contains(sensitive));
    }
    assert_eq!(redirect.hits.load(Ordering::SeqCst), 1);
    assert_eq!(target.hits.load(Ordering::SeqCst), 0);
}
#[test]
fn concurrent_authenticated_requests_share_secondary_rate_limit_cooldown() {
    let server = Server::new(|request| {
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer test-secret")
        );
        thread::sleep(Duration::from_millis(50));
        reply("403 Forbidden", "Retry-After: 60\r\n", "")
    });
    let client = server.client();
    let barrier = Barrier::new(5);
    thread::scope(|s| {
        let mut workers = Vec::new();
        for _ in 0..4 {
            workers.push(s.spawn(|| {
                barrier.wait();
                http::request(
                    &client,
                    &server.url,
                    &github().api_credential("test-secret"),
                    None,
                )
                .err()
                .unwrap()
            }));
        }
        barrier.wait();
        for worker in workers {
            assert!(worker.join().unwrap().contains("rate limit"));
        }
    });
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
}
struct TlsClient<'a>(reqwest::blocking::Client, Option<&'a AtomicBool>);
impl Transport for TlsClient<'_> {
    fn get(&self, u: &Url, auth: &GitCredential) -> Result<Response, String> {
        http::request(&self.0, u, auth, self.1)
    }
}
#[test]
fn dc_requires_authenticated_named_user_before_repository_access() {
    let server = Server::new(|request| {
        let expected = GitCredential::basic("fixture", "fake");
        assert!(request.to_ascii_lowercase().contains(
            &format!("authorization: {}", expected.authorization()).to_ascii_lowercase()
        ));
        if request.starts_with("GET /stash/plugins/servlet/applinks/whoami ") {
            return reply("200 OK", "", "fixture");
        }
        assert!(request.starts_with("GET /stash/rest/api/1.0/repos?"));
        reply("200 OK", "", r#"{"values":[]}"#)
    });
    let mut c = github();
    c.provider = Provider::BitbucketServer;
    c.username = "fixture".into();
    c.installation = server.url.join("stash").unwrap().to_string();
    assert_eq!(
        http::verify_identity(&c, "fake", &TlsClient(server.client(), None))
            .unwrap()
            .account,
        "fixture"
    );
    assert_eq!(server.hits.load(Ordering::SeqCst), 2);
    let io = Fixture::new(&[("anonymous", None)]);
    assert!(http::verify_identity(&c, "fake", &io).is_err());
    assert_eq!(io.seen.lock().unwrap().len(), 1);
}

#[test]
fn cancelled_pr_inspection_does_not_send_a_second_page() {
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let server = Server::new(move |request| {
        if request.lines().next().unwrap().contains("page=2") {
            return reply("200 OK", "", "[]");
        }
        flag.store(true, Ordering::Release);
        reply(
            "200 OK",
            "Link: <?head=team%3Atopic&state=open&per_page=100&page=2>; rel=\"next\"\r\n",
            "[]",
        )
    });
    let mut connection = github();
    connection.installation = server.url.origin().ascii_serialization();
    let result = pull_requests::lookup(
        &connection,
        &format!("{}/team/repo.git", connection.installation),
        "topic",
        &connection.api_credential("fixture"),
        &TlsClient(server.client(), Some(&cancelled)),
    );
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
    assert!(result.unwrap_err().contains("cancel"));
}

#[test]
fn http_date_retry_after_holds_future_requests() {
    let retry_at = std::time::SystemTime::now() + Duration::from_secs(600);
    let date = httpdate::fmt_http_date(retry_at);
    let server = Server::new(move |_| {
        reply(
            "429 Too Many Requests",
            &format!("Retry-After: {date}\r\n"),
            "",
        )
    });
    let client = server.client();
    let auth = github().api_credential("fixture");
    let error = http::request(&client, &server.url, &auth, None)
        .err()
        .unwrap();
    let delay: u64 = error
        .split("Retry in ")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    assert!((540..=600).contains(&delay), "{error}");
    assert!(http::request(&client, &server.url, &auth, None).is_err());
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
}

#[test]
fn successful_last_quota_request_returns_its_data_and_stops_the_next_request() {
    let reset = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 600;
    let server = Server::new(move |_| {
        reply(
            "200 OK",
            &format!("X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: {reset}\r\n"),
            "[]",
        )
    });
    let client = server.client();
    let auth = github().api_credential("fixture");
    assert_eq!(
        http::request(&client, &server.url, &auth, None)
            .unwrap()
            .body,
        b"[]"
    );
    let next = http::request(&client, &server.url.join("another").unwrap(), &auth, None);
    assert!(
        next.is_err(),
        "another request was sent after exhausting the quota"
    );
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
}

#[test]
fn cancelled_repository_discovery_stops_before_the_next_page() {
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let server = Server::new(move |_| {
        flag.store(true, Ordering::Release);
        reply(
            "200 OK",
            "Link: <?affiliation=owner%2Ccollaborator%2Corganization_member&per_page=100&page=2>; rel=\"next\"\r\n",
            "[]",
        )
    });
    let mut connection = github();
    connection.installation = server.url.origin().ascii_serialization();
    let result = discovery::discover(
        &connection,
        &connection.api_credential("fixture"),
        &TlsClient(server.client(), Some(&cancelled)),
    );
    assert!(result.unwrap_err().contains("cancel"));
    assert_eq!(server.hits.load(Ordering::SeqCst), 1);
}
