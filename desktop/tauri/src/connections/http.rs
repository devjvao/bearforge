use super::*;
use reqwest::{
    blocking::{Client, ClientBuilder},
    header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue, LINK, RETRY_AFTER},
    redirect::Policy,
};
use std::{
    collections::HashMap,
    io::Read,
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
}
pub(super) trait Transport: Send + Sync {
    fn get(&self, url: &Url, auth: &GitCredential) -> Result<Response, String>;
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
    fn get(&self, url: &Url, auth: &GitCredential) -> Result<Response, String> {
        static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
        let client = CLIENT
            .get_or_init(|| {
                client_builder()
                    .build()
                    .map_err(|_| "Could not initialize the TLS client.".into())
            })
            .as_ref()
            .map_err(Clone::clone)?;
        request(client, url, auth, self.cancelled)
    }
}
pub(super) fn request(
    client: &Client,
    url: &Url,
    auth: &GitCredential,
    cancelled: Option<&AtomicBool>,
) -> Result<Response, String> {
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
    let mut response=client.get(url.clone()).header(ACCEPT,"application/json")
            .header(AUTHORIZATION,credential).send()
            .map_err(|_|"The provider could not be reached over HTTPS. Check the installation and its TLS certificate.")?;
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
            return Err(format!(
                "The provider rate limit was reached. Retry in {retry} seconds."
            ));
        }
    }
    if status != 200 {
        return Err(match status {
            300..=399 => "The provider redirected the request. Check the installation URL.".into(),
            401 => "The provider rejected the saved token.".into(),
            403 => "The token has insufficient provider permissions.".into(),
            404 => "The provider resource is unavailable to this connection.".into(),
            _ => format!("The provider request failed (HTTP {status})."),
        });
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
    let mut body = Vec::new();
    response
        .by_ref()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|_| "Could not read the provider response.")?;
    if body.len() > LIMIT {
        return Err("The provider response exceeded the size limit.".into());
    }
    Ok(Response { body, link })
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

pub(super) fn verify_identity(
    c: &Connection,
    secret: &str,
    http: &dyn Transport,
) -> Result<VerifiedIdentity, String> {
    let auth = c.api_credential(secret);
    let invalid = "The provider did not return a verified account identity.";
    let (account, github_user_id) = if c.provider == Provider::BitbucketServer {
        let endpoint = Url::parse(&format!(
            "{}/plugins/servlet/applinks/whoami",
            c.installation
        ))
        .map_err(|_| invalid)?;
        let account = String::from_utf8(http.get(&endpoint, &auth)?.body).map_err(|_| invalid)?;
        let account = account.trim();
        if account.eq_ignore_ascii_case("anonymous") || !account.eq_ignore_ascii_case(&c.username) {
            return Err(invalid.into());
        }
        let mut api = api_endpoint(c, &["repos"])?;
        api.query_pairs_mut()
            .append_pair("limit", "1")
            .append_pair("permission", "REPO_READ");
        let accessible: serde_json::Value =
            serde_json::from_slice(&http.get(&api, &auth)?.body).map_err(|_| invalid)?;
        if !accessible["values"].is_array() {
            return Err(invalid.into());
        }
        (account.to_owned(), None)
    } else {
        let data: serde_json::Value =
            serde_json::from_slice(&http.get(&api_endpoint(c, &["user"])?, &auth)?.body)
                .map_err(|_| invalid)?;
        match c.provider {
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
            _ => return Err(invalid.into()),
        }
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
