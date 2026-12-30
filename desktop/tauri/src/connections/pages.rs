use super::{
    GitCredential, Provider,
    http::{RequestPurpose, Response, Transport},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    time::{Duration, Instant},
};
use url::Url;
const INVALID: &str = "The provider returned invalid pagination.";
const LIMIT: &str = "The provider listing exceeded the page or record limit.";
fn link_next(header: &str) -> Result<Option<&str>, String> {
    let mut next = None;
    let mut remainder = header.trim();
    while !remainder.is_empty() {
        let (href, params) = remainder
            .strip_prefix('<')
            .and_then(|s| s.split_once('>'))
            .ok_or(INVALID)?;
        // A Link target can contain literal commas in its URL query.
        let (attrs, tail) = params.split_once(',').unwrap_or((params, ""));
        let attrs = attrs.trim().strip_prefix(';').ok_or(INVALID)?;
        remainder = tail.trim_start();
        if attrs
            .split(';')
            .filter_map(|v| v.trim().strip_prefix("rel="))
            .any(|v| v.trim_matches('"').split_whitespace().any(|r| r == "next"))
            && next.replace(href).is_some()
        {
            return Err(INVALID.into());
        }
    }
    Ok(next)
}
fn query(url: &Url) -> Result<BTreeMap<String, String>, String> {
    let mut values = BTreeMap::new();
    for (k, v) in url.query_pairs() {
        if values.insert(k.to_string(), v.to_string()).is_some() {
            return Err(INVALID.into());
        }
    }
    Ok(values)
}
fn github_numbered_pull_path(first: &Url, next: &Url) -> bool {
    let Some((context, resource)) = first.path().rsplit_once("/repos/") else {
        return false;
    };
    let Some((_, resource)) = resource.split_once('/') else {
        return false;
    };
    if resource.split_once('/').map(|(_, endpoint)| endpoint) != Some("pulls") {
        return false;
    }
    let prefix = format!("{context}/repositories/");
    next.path()
        .strip_prefix(&prefix)
        .and_then(|p| p.strip_suffix("/pulls"))
        .is_some_and(|s| s.parse::<u64>().is_ok_and(|id| id > 0))
}
fn validate_next(provider: Provider, first: &Url, current: &Url, raw: &str) -> Result<Url, String> {
    if raw.len() > 8192
        || raw.bytes().any(|b| b.is_ascii_control() || b == b'\\')
        || raw
            .split('?')
            .next()
            .unwrap_or("")
            .split('/')
            .any(|x| x == "." || x == ".." || x.contains('%'))
    {
        return Err(INVALID.into());
    }
    let next = current.join(raw).map_err(|_| INVALID)?;
    if next.origin() != first.origin()
        || (next.path() != first.path()
            && !(provider == Provider::Github && github_numbered_pull_path(first, &next)))
        || !next.username().is_empty()
        || next.password().is_some()
        || next.fragment().is_some()
    {
        return Err(INVALID.into());
    }
    let mut fixed = query(first)?;
    fixed.remove("page");
    let mut actual = query(&next)?;
    let page = actual.remove("page").ok_or(INVALID)?;
    let previous = query(current)?.remove("page");
    // Cloud can omit unchanged query fields in its cursor link.
    if actual
        .iter()
        .any(|(key, value)| fixed.get(key) != Some(value))
        || (provider != Provider::BitbucketCloud && actual != fixed)
        || page.is_empty()
        || page.len() > 512
        || previous.as_ref() == Some(&page)
        || previous
            .and_then(|v| v.parse::<u64>().ok())
            .zip(page.parse::<u64>().ok())
            .is_some_and(|(a, b)| b <= a)
    {
        return Err(INVALID.into());
    }
    // Only the page comes from the link. Keep the original named endpoint,
    // page size and branch filters on every authenticated request.
    let mut approved = first.clone();
    approved
        .query_pairs_mut()
        .clear()
        .extend_pairs(first.query_pairs().filter(|(key, _)| key != "page"))
        .append_pair("page", &page);
    Ok(approved)
}
fn cloud_number(page: &Value, key: &str, minimum: u64) -> Result<Option<u64>, String> {
    match page.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .filter(|n| *n >= minimum)
            .map(Some)
            .ok_or_else(|| INVALID.into()),
    }
}

pub(super) fn bitbucket_page(
    page: &Value,
    current_start: u64,
) -> Result<(&[Value], Option<u64>), String> {
    let values = page["values"]
        .as_array()
        .ok_or("Invalid provider collection.")?;
    let next_start = if page["isLastPage"].as_bool().ok_or(INVALID)? {
        None
    } else {
        Some(
            page["nextPageStart"]
                .as_u64()
                .filter(|start| *start > current_start)
                .ok_or(INVALID)?,
        )
    };
    Ok((values, next_start))
}

pub(super) fn collect_pages(
    provider: Provider,
    first: Url,
    auth: &GitCredential,
    io: &dyn Transport,
    mut row: impl FnMut(&Value) -> Result<(), String>,
) -> Result<(), String> {
    let mut url = first.clone();
    let mut seen = HashSet::new();
    let mut total = 0usize;
    let mut cloud_size = None;
    let deadline = Instant::now() + Duration::from_secs(60);
    for _ in 0..100 {
        if Instant::now() >= deadline {
            return Err("Provider lookup timed out.".into());
        }
        if !seen.insert(url.to_string()) {
            return Err(INVALID.into());
        }
        let Response { body, link, .. } = io.get(&url, auth, RequestPurpose::Read)?;
        let v: Value = serde_json::from_slice(&body).map_err(|_| "Invalid provider response.")?;
        let (entries, bitbucket_next) = match provider {
            Provider::BitbucketServer => {
                let start = query(&url)?
                    .get("start")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                bitbucket_page(&v, start)?
            }
            Provider::Github | Provider::BitbucketCloud => {
                let collection = if provider == Provider::Github {
                    &v
                } else {
                    &v["values"]
                };
                let entries = collection
                    .as_array()
                    .ok_or("Invalid provider collection.")?;
                (entries.as_slice(), None)
            }
        };
        total += entries.len();
        if total > 10000 {
            return Err(LIMIT.into());
        }
        for entry in entries {
            row(entry)?;
        }
        let next = match provider {
            Provider::Github => link
                .as_deref()
                .map(link_next)
                .transpose()?
                .flatten()
                .map(|s| validate_next(provider, &first, &url, s))
                .transpose()?,
            Provider::BitbucketCloud => {
                let page = cloud_number(&v, "page", 1)?;
                let length = cloud_number(&v, "pagelen", 1)?;
                if let Some(size) = cloud_number(&v, "size", 0)? {
                    cloud_size = Some(size);
                }
                match v.get("next") {
                    None | Some(Value::Null) => {
                        // Iterator pages can omit positional fields, including on the final
                        // page. An earlier size may be outgrown as the collection changes.
                        if cloud_size.is_some_and(|size| size > total as u64) {
                            return Err(INVALID.into());
                        }
                        // Repeated raw rows can satisfy the total while the last
                        // page's own position proves that more rows are due.
                        if let (Some(size), Some(page), Some(length)) = (cloud_size, page, length) {
                            let offset = (page - 1).checked_mul(length).ok_or(INVALID)?;
                            if size.saturating_sub(offset) > entries.len() as u64 {
                                return Err(INVALID.into());
                            }
                        }
                        None
                    }
                    Some(n) => Some(validate_next(
                        provider,
                        &first,
                        &url,
                        n.as_str().ok_or(INVALID)?,
                    )?),
                }
            }
            Provider::BitbucketServer => bitbucket_next
                .map(|start| {
                    let mut n = first.clone();
                    let mut q = query(&first)?;
                    q.insert("start".into(), start.to_string());
                    n.set_query(None);
                    n.query_pairs_mut().extend_pairs(q);
                    Ok::<_, String>(n)
                })
                .transpose()?,
        };
        match next {
            Some(n) => url = n,
            None => return Ok(()),
        }
    }
    Err(LIMIT.into())
}
