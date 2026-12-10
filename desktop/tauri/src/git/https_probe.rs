use super::RemoteUrl;
use reqwest::{
    blocking::{Client, ClientBuilder, Response},
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, RETRY_AFTER},
    redirect::Policy,
};
use std::{
    error::Error,
    io::Read,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

const RATE_LIMIT: &str = "The Git server is rate limiting requests. Try again after its cooldown.";
const INVALID_SERVICE: &str = "The HTTPS URL did not return a Git repository. Check its clone URL.";

fn client_builder() -> ClientBuilder {
    Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(18))
        .user_agent("Bearforge-Desktop")
}

pub(crate) fn probe_anonymous_https(url: &str, cancel: &AtomicBool) -> Result<bool, String> {
    probe_https(url, None, cancel)
}

pub(crate) fn probe_authenticated_https(
    url: &str,
    authorization: &str,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    probe_https(url, Some(authorization), cancel)
}

fn probe_https(
    url: &str,
    authorization: Option<&str>,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    let url = RemoteUrl::parse(url)?;
    if !url.is_https() {
        return Err("Git access checks require an HTTPS clone URL.".into());
    }
    let client = CLIENT
        .get_or_init(|| {
            client_builder()
                .build()
                .map_err(|_| "Could not initialize the HTTPS Git client.".to_owned())
        })
        .as_ref()
        .map_err(Clone::clone)?;
    probe(client, &url, authorization, cancel)
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("The clone access check was paused.".into());
    }
    Ok(())
}

fn probe(
    client: &Client,
    url: &RemoteUrl,
    authorization: Option<&str>,
    cancel: &AtomicBool,
) -> Result<bool, String> {
    check_cancel(cancel)?;
    // Git's read-service discovery advertises refs without transferring a pack.
    // A response from this endpoint carries the same repository scope as the clone.
    let endpoint = format!(
        "{}/info/refs?service=git-upload-pack",
        url.as_str().trim_end_matches('/')
    );
    let mut request = client.get(endpoint);
    if let Some(auth) = authorization {
        let mut header =
            HeaderValue::from_str(auth).map_err(|_| "Invalid HTTPS Git credential.")?;
        header.set_sensitive(true);
        request = request.header(AUTHORIZATION, header);
    }
    let response = request.send().map_err(request_error);
    check_cancel(cancel)?;
    let result = access_result(response?);
    check_cancel(cancel)?;
    result
}

fn request_error(error: reqwest::Error) -> String {
    if error.is_timeout() {
        return "The Git server timed out during the HTTPS access check.".into();
    }
    let mut cause = error.source();
    while let Some(err) = cause {
        if err.to_string().to_ascii_lowercase().contains("certificate") {
            return "The Git server's TLS certificate could not be verified.".into();
        }
        cause = err.source();
    }
    "Could not reach the Git server over HTTPS. Check the network and server address.".into()
}

fn access_result(response: Response) -> Result<bool, String> {
    let status = response.status().as_u16();
    let headers = response.headers();
    let cooldown = headers.contains_key(RETRY_AFTER)
        || headers
            .get("x-ratelimit-remaining")
            .is_some_and(|value| value == "0");
    if status == 429 || matches!(status, 200 | 401 | 403 | 404) && cooldown {
        return Err(RATE_LIMIT.into());
    }
    match status {
        200 => readable_advertisement(response),
        401 | 404 => Ok(false),
        403 => {
            // Some installations return their throttling reason only in the body.
            let mut bytes = Vec::new();
            response
                .take(4096)
                .read_to_end(&mut bytes)
                .map_err(|_| "Could not read the Git server's access response.")?;
            let body = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
            if [
                "rate limit",
                "rate-limit",
                "too many requests",
                "quota exceeded",
                "throttl",
                "abuse detection",
            ]
            .iter()
            .any(|hint| body.contains(hint))
            {
                return Err(RATE_LIMIT.into());
            }
            Ok(false)
        }
        300..=399 => {
            Err("The Git server redirected the access check. Use the final HTTPS clone URL.".into())
        }
        _ => Err(format!(
            "The Git server returned HTTP {status} during the access check."
        )),
    }
}

fn readable_advertisement(response: Response) -> Result<bool, String> {
    let media_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim();
    let smart = media_type.eq_ignore_ascii_case("application/x-git-upload-pack-advertisement");
    if media_type.eq_ignore_ascii_case("text/html")
        || media_type.eq_ignore_ascii_case("application/xhtml+xml")
    {
        return Err(INVALID_SERVICE.into());
    }
    // The initial pkt-line or first static ref identifies a Git endpoint, even
    // when the repository has no branches. Never buffer the full listing.
    let mut bytes = Vec::new();
    response
        .take(80)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read the Git repository advertisement.")?;
    let valid = if smart {
        bytes.starts_with(b"001e# service=git-upload-pack\n")
            || bytes.starts_with(b"001d# service=git-upload-pack")
            || bytes.starts_with(b"000eversion 2\n")
    } else {
        bytes.is_empty()
            || bytes.iter().position(|b| *b == b'\t').is_some_and(|tab| {
                let oid = &bytes[..tab];
                let reference = &bytes[tab + 1..];
                matches!(oid.len(), 40 | 64)
                    && oid.iter().all(u8::is_ascii_hexdigit)
                    && reference.starts_with(b"refs/")
            })
    };
    if valid {
        Ok(true)
    } else {
        Err(INVALID_SERVICE.into())
    }
}

#[cfg(test)]
#[path = "https_probe_tests.rs"]
mod tests;
