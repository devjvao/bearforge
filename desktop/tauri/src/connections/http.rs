use super::*;
use reqwest::{
    blocking::{Client, ClientBuilder},
    header::{
        ACCEPT, AGE, AUTHORIZATION, CACHE_CONTROL, HeaderMap, HeaderValue, LINK, RETRY_AFTER,
    },
    redirect::Policy,
};
use std::{
    borrow::Cow,
    collections::HashMap,
    error::Error,
    fmt,
    io::{self, Read},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use url::Url;

pub(super) struct Response {
    pub body: Vec<u8>,
    pub link: Option<String>,
    pub account_headers: Vec<HeaderValue>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum RequestPurpose {
    Read,
    BitbucketVerification,
}

pub(super) trait Transport: Send + Sync {
    fn get(
        &self,
        url: &Url,
        auth: &GitCredential,
        purpose: RequestPurpose,
    ) -> Result<Response, RequestError>;
}

#[derive(Debug)]
pub(super) enum RequestError {
    Message(String),
    Status(u16),
    RateLimited { status: u16, retry: u64 },
    Timeout,
    Certificate,
    Unreachable,
}

impl RequestError {
    fn from_send(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            return Self::Timeout;
        }
        let mut cause = error.source();
        while let Some(err) = cause {
            if matches!(
                err.downcast_ref::<rustls::Error>(),
                Some(rustls::Error::InvalidCertificate(_))
            ) {
                return Self::Certificate;
            }
            // Hyper and Rustls can each wrap an IO error. Traversing source()
            // alone can skip the concrete error carried by the IO wrapper.
            cause = err
                .downcast_ref::<io::Error>()
                .and_then(io::Error::get_ref)
                .map(|inner| inner as &(dyn Error + 'static))
                .or_else(|| err.source());
        }
        Self::Unreachable
    }

    fn bitbucket_verification(self) -> String {
        const FORBIDDEN: &str = "The Bitbucket repository API returned HTTP 403. Check repository read permissions for the account and token, and the server's access policy.";
        match self {
            Self::Status(401) => "The Bitbucket repository API returned HTTP 401. Check your Bitbucket username, user HTTP access token, expiry, and the server's sign-in policy.".into(),
            Self::Status(403) => FORBIDDEN.into(),
            Self::RateLimited { status: 403, retry } => format!(
                "{FORBIDDEN} The response also signalled a rate limit. Retry in {retry} seconds."
            ),
            Self::RateLimited { status, retry } => format!(
                "The Bitbucket repository API reached its rate limit (HTTP {status}). Retry in {retry} seconds."
            ),
            Self::Status(404) => "The Bitbucket repository API returned HTTP 404. Check the HTTPS installation URL and its context path.".into(),
            Self::Status(status @ 300..=399) => format!(
                "The Bitbucket repository API redirected the request (HTTP {status}). Check the final installation URL and any sign-in or reverse proxy settings."
            ),
            Self::Status(status) => format!("The Bitbucket repository API returned HTTP {status}."),
            Self::Timeout => "The Bitbucket repository API timed out. Check your network and try again.".into(),
            Self::Certificate => "The Bitbucket TLS certificate could not be verified. Check the installation URL and the certificate trusted by this computer.".into(),
            _ => format!("Bitbucket repository verification failed. {self}"),
        }
    }
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Message(message) => message,
            Self::Status(300..=399) => "The provider redirected the request. Check the installation URL.",
            Self::Status(401) => "The provider rejected the saved token.",
            Self::Status(403) => "The token has insufficient provider permissions.",
            Self::Status(404) => "The provider resource is unavailable to this connection.",
            Self::Status(status) => return write!(f, "The provider request failed (HTTP {status})."),
            Self::RateLimited { retry, .. } => return write!(f, "The provider rate limit was reached. Retry in {retry} seconds."),
            Self::Timeout => "The provider request timed out.",
            Self::Certificate | Self::Unreachable => "The provider could not be reached over HTTPS. Check the installation and its TLS certificate.",
        })
    }
}

impl From<&str> for RequestError {
    fn from(message: &str) -> Self {
        Self::Message(message.into())
    }
}

impl From<RequestError> for String {
    fn from(error: RequestError) -> Self {
        error.to_string()
    }
}

#[derive(Default)]
pub(super) struct Https<'a> {
    pub(super) cancelled: Option<&'a AtomicBool>,
}
const LIMIT: usize = 4 * 1024 * 1024;
struct Cooldown {
    started: Instant,
    delay: Duration,
}

type GateMap = Mutex<HashMap<String, Arc<Mutex<Option<Cooldown>>>>>;

fn cooldown_seconds(headers: &HeaderMap, exhausted: bool, now: SystemTime) -> u64 {
    let now = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let advertised = headers
        .get(RETRY_AFTER)
        .and_then(|h| h.to_str().ok())
        .and_then(|text| {
            text.parse::<u64>().ok().or_else(|| {
                let date = httpdate::parse_http_date(text)
                    .ok()?
                    .duration_since(UNIX_EPOCH)
                    .ok()?;
                Some(date.as_secs().saturating_sub(now))
            })
        });
    let reset = headers
        .get("x-ratelimit-reset")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
        .map(|t| t.saturating_sub(now));
    let seconds = if exhausted {
        advertised.max(reset)
    } else {
        advertised.or(reset)
    };
    seconds.unwrap_or(60).max(1)
}

pub(super) fn client_builder() -> ClientBuilder {
    Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(18))
        .user_agent("Bearforge-Desktop")
}
impl Transport for Https<'_> {
    fn get(
        &self,
        url: &Url,
        auth: &GitCredential,
        purpose: RequestPurpose,
    ) -> Result<Response, RequestError> {
        static CLIENT: OnceLock<Result<Client, &'static str>> = OnceLock::new();
        let client = CLIENT
            .get_or_init(|| {
                client_builder()
                    .build()
                    .map_err(|_| "Could not initialize the TLS client.")
            })
            .as_ref()
            .map_err(Clone::clone)?;
        request(client, url, auth, self.cancelled, purpose)
    }
}
pub(super) fn request(
    client: &Client,
    url: &Url,
    auth: &GitCredential,
    cancelled: Option<&AtomicBool>,
    purpose: RequestPurpose,
) -> Result<Response, RequestError> {
    static GATES: OnceLock<GateMap> = OnceLock::new();
    let gate = GATES
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| "Provider access is unavailable.")?
        .entry(url.origin().ascii_serialization())
        .or_default()
        .clone();
    let mut gate = gate.lock().map_err(|_| "Provider access is unavailable.")?;
    if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err("Provider request was canceled.".into());
    }
    if gate.as_ref().is_some_and(|c| c.started.elapsed() < c.delay) {
        return Err("The provider is rate limiting requests. Try again after the cooldown.".into());
    }
    let mut credential =
        HeaderValue::from_str(auth.authorization()).map_err(|_| "Invalid provider credential.")?;
    credential.set_sensitive(true);
    let verification = purpose == RequestPurpose::BitbucketVerification;
    let mut request = client
        .get(url.clone())
        .header(ACCEPT, "application/json")
        .header(AUTHORIZATION, credential);
    if verification {
        request = request.header(CACHE_CONTROL, "no-cache, no-store");
    }
    let mut response = request.send().map_err(RequestError::from_send)?;
    let status = response.status().as_u16();
    let headers = response.headers();
    let exhausted = headers
        .get("x-ratelimit-remaining")
        .is_some_and(|remaining| remaining == "0");
    let quota_signal = exhausted || headers.contains_key(RETRY_AFTER);
    let refused = status == 429 || status == 403 && quota_signal;
    if refused || status == 200 && quota_signal {
        let retry = cooldown_seconds(headers, exhausted, SystemTime::now());
        *gate = Some(Cooldown {
            started: Instant::now(),
            delay: Duration::from_secs(retry),
        });
        if refused {
            return Err(RequestError::RateLimited { status, retry });
        }
    }
    if status != 200 {
        return Err(RequestError::Status(status));
    }
    // Age indicates the origin did not generate or validate this response for
    // this request (RFC 9111, section 5.1), even if the reported age is zero.
    if verification && headers.contains_key(AGE) {
        return Err("The repository API returned a cached response. Check the reverse proxy cache settings.".into());
    }
    let link_headers = response
        .headers()
        .get_all(LINK)
        .iter()
        .map(|link| {
            link.to_str()
                .map_err(|_| "Invalid provider pagination header.")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let link = (!link_headers.is_empty()).then(|| link_headers.join(", "));
    // A second field makes the identity ambiguous. Two values are enough to detect it.
    let account_headers = if verification {
        headers
            .get_all("x-ausername")
            .iter()
            .take(2)
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let mut body = Vec::new();
    response
        .by_ref()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::TimedOut
                || error
                    .get_ref()
                    .and_then(|inner| inner.downcast_ref::<reqwest::Error>())
                    .is_some_and(reqwest::Error::is_timeout)
            {
                RequestError::Timeout
            } else {
                RequestError::from("Could not read the provider response.")
            }
        })?;
    if body.len() > LIMIT {
        return Err("The provider response exceeded the size limit.".into());
    }
    Ok(Response {
        body,
        link,
        account_headers,
    })
}

pub(super) fn api_endpoint(c: &Connection, segments: &[&str]) -> Result<Url, String> {
    let mut u = Url::parse(&c.api()).map_err(|_| "Invalid saved installation.")?;
    if !segments.iter().all(|s| scope::segment(s)) {
        return Err("Invalid provider API path.".into());
    }
    u.path_segments_mut()
        .map_err(|_| "Invalid provider API.")?
        .pop_if_empty()
        .extend(segments);
    Ok(u)
}

pub(super) struct VerifiedIdentity {
    pub account: String,
    pub github_user_id: Option<NonZeroU64>,
}

fn verify_bitbucket_server(
    c: &Connection,
    auth: &GitCredential,
    http: &dyn Transport,
) -> Result<VerifiedIdentity, String> {
    const NO_PAGE: &str = "The Bitbucket API did not return a repository page. Check the installation URL and any sign-in or reverse proxy settings.";
    const NO_IDENTITY: &str = "The Bitbucket repository API did not return a verified account identity. Check your username and whether the reverse proxy preserves the X-AUSERNAME response header.";
    let mut api = api_endpoint(c, &["repos"])?;
    // Give every credential check a distinct cache key, including token replacement.
    api.query_pairs_mut()
        .append_pair("limit", "1")
        .append_pair("permission", "REPO_READ")
        .append_pair("bearforge_verify", &Uuid::new_v4().to_string());
    let response = http
        .get(&api, auth, RequestPurpose::BitbucketVerification)
        .map_err(RequestError::bitbucket_verification)?;
    let page: serde_json::Value = serde_json::from_slice(&response.body).map_err(|_| NO_PAGE)?;
    pages::bitbucket_page(&page, 0).map_err(|_| NO_PAGE)?;
    // The repository page is also available anonymously. Require the server's
    // authenticated identity even when the page contains visible repositories.
    let [account] = response.account_headers.as_slice() else {
        return Err(NO_IDENTITY.into());
    };
    let bytes = account.as_bytes();
    // Servlet connectors may send Latin-1. Do not reinterpret valid UTF-8 as a
    // second candidate identity when it differs from the submitted username.
    let account: Cow<'_, str> = match std::str::from_utf8(bytes) {
        Ok(value) => Cow::Borrowed(value),
        Err(_) => Cow::Owned(bytes.iter().copied().map(char::from).collect()),
    };
    if !super::label(&account, 250)
        || !account.eq_ignore_ascii_case(&c.username)
        || account.contains([',', ':'])
        || account.contains(char::is_whitespace)
        || ["anonymous", "-", "x-token-auth"]
            .iter()
            .any(|reserved| account.eq_ignore_ascii_case(reserved))
    {
        return Err(NO_IDENTITY.into());
    }
    Ok(VerifiedIdentity {
        account: account.into_owned(),
        github_user_id: None,
    })
}

pub(super) fn verify_identity(
    c: &Connection,
    secret: &str,
    http: &dyn Transport,
) -> Result<VerifiedIdentity, String> {
    let auth = c.api_credential(secret);
    let invalid = "The provider did not return a verified account identity.";
    if c.provider == Provider::BitbucketServer {
        return verify_bitbucket_server(c, &auth, http);
    }
    let response = http.get(&api_endpoint(c, &["user"])?, &auth, RequestPurpose::Read)?;
    let data: serde_json::Value = serde_json::from_slice(&response.body).map_err(|_| invalid)?;
    let (account, github_user_id) = match c.provider {
        Provider::Github => {
            let id = data["id"]
                .as_u64()
                .and_then(NonZeroU64::new)
                .ok_or(invalid)?;
            (data["login"].as_str().ok_or(invalid)?.to_owned(), Some(id))
        }
        Provider::BitbucketCloud => (
            data["uuid"]
                .as_str()
                .filter(|id| uuid::Uuid::parse_str(id.trim_matches(['{', '}'])).is_ok())
                .ok_or(invalid)?
                .to_owned(),
            None,
        ),
        Provider::BitbucketServer => unreachable!(),
    };
    if !super::label(&account, 255) {
        return Err(invalid.into());
    }
    Ok(VerifiedIdentity {
        account,
        github_user_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cooldown_uses_the_later_advertised_deadline_for_an_exhausted_quota() {
        // All of these standard HTTP date spellings denote 784111777.
        let now = UNIX_EPOCH + Duration::from_secs(784111177);
        for date in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(RETRY_AFTER, HeaderValue::from_static(date));
            assert_eq!(cooldown_seconds(&headers, false, now), 600);
            headers.insert("x-ratelimit-reset", HeaderValue::from_static("784112077"));
            assert_eq!(cooldown_seconds(&headers, true, now), 900);
        }
    }
}
