use super::*;
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredRepository {
    pub id: String,
    pub full_name: String,
    pub name: String,
    pub clone_url: String,
}
const INVALID: &str = "The provider returned an invalid repository identity or clone URL.";
fn bitbucket_clone(v: &Value, c: &Connection) -> Result<String, String> {
    let links = v["links"]["clone"].as_array().ok_or(INVALID)?;
    let mut url: Option<String> = None;
    for link in links {
        if !matches!(link["name"].as_str(), Some("http" | "https")) {
            continue;
        }
        let raw = link["href"].as_str().ok_or(INVALID)?;
        // Cloud sometimes advertises the account name as the HTTPS user. Discard it.
        let cleaned = if c.provider == Provider::BitbucketCloud && raw.contains('@') {
            let (account, path) = raw
                .strip_prefix("https://")
                .and_then(|value| value.split_once('@'))
                .ok_or(INVALID)?;
            if !scope::segment(account) {
                return Err(INVALID.into());
            }
            format!("https://{path}")
        } else {
            raw.into()
        };
        if url.as_ref().is_some_and(|existing| existing != &cleaned) {
            return Err(INVALID.into());
        }
        url = Some(cleaned);
    }
    url.ok_or_else(|| INVALID.into())
}
fn parse_repository(c: &Connection, v: &Value) -> Result<DiscoveredRepository, String> {
    let number = || {
        v["id"]
            .as_u64()
            .filter(|i| *i > 0)
            .map(|i| i.to_string())
            .ok_or(INVALID)
    };
    let (id, full_name, clone_url) = match c.provider {
        Provider::Github => (
            number()?,
            v["full_name"].as_str().ok_or(INVALID)?.to_owned(),
            v["clone_url"].as_str().ok_or(INVALID)?.to_owned(),
        ),
        Provider::BitbucketCloud => {
            let id = v["uuid"].as_str().ok_or(INVALID)?;
            Uuid::parse_str(id.trim_matches(['{', '}'])).map_err(|_| INVALID)?;
            (
                id.into(),
                v["full_name"].as_str().ok_or(INVALID)?.into(),
                bitbucket_clone(v, c)?,
            )
        }
        Provider::BitbucketServer => (
            number()?,
            format!(
                "{}/{}",
                v["project"]["key"].as_str().ok_or(INVALID)?,
                v["slug"].as_str().ok_or(INVALID)?
            ),
            bitbucket_clone(v, c)?,
        ),
    };
    let (owner, name) = c.repository(&clone_url)?;
    if !format!("{owner}/{name}").eq_ignore_ascii_case(&full_name) {
        return Err(INVALID.into());
    }
    Ok(DiscoveredRepository {
        id,
        full_name,
        name,
        clone_url,
    })
}
pub(super) fn discover(
    c: &Connection,
    auth: &GitCredential,
    io: &dyn http::Transport,
) -> Result<Vec<DiscoveredRepository>, String> {
    let mut endpoint = match c.provider {
        Provider::Github => http::api_endpoint(c, &["user", "repos"])?,
        Provider::BitbucketCloud => http::api_endpoint(c, &["repositories", &c.workspace])?,
        Provider::BitbucketServer => http::api_endpoint(c, &["repos"])?,
    };
    match c.provider {
        Provider::Github => {
            endpoint
                .query_pairs_mut()
                .append_pair("affiliation", "owner,collaborator,organization_member")
                .append_pair("per_page", "100")
                .append_pair("page", "1");
        }
        Provider::BitbucketCloud => {
            endpoint
                .query_pairs_mut()
                .append_pair("pagelen", "100")
                .append_pair("page", "1");
        }
        Provider::BitbucketServer => {
            endpoint
                .query_pairs_mut()
                .append_pair("permission", "REPO_READ")
                .append_pair("limit", "100")
                .append_pair("start", "0");
        }
    }
    let mut by_id = BTreeMap::new();
    let mut names = BTreeMap::new();
    pages::collect_pages(c.provider, endpoint, auth, io, |v| {
        let row = parse_repository(c, v)?;
        if names
            .insert(row.full_name.to_ascii_lowercase(), row.id.clone())
            .is_some_and(|id| id != row.id)
        {
            return Err(INVALID.into());
        }
        if by_id.get(&row.id).is_some_and(|old| old != &row) {
            return Err(INVALID.into());
        }
        by_id.insert(row.id.clone(), row);
        Ok(())
    })?;
    let mut rows: Vec<_> = by_id.into_values().collect();
    rows.sort_by_key(|r| r.full_name.to_ascii_lowercase());
    Ok(rows)
}
impl ConnectionStore {
    pub fn discover(&self, id: &str) -> Result<Vec<DiscoveredRepository>, String> {
        self.discover_with_cancel(id, &std::sync::atomic::AtomicBool::new(false))
    }

    pub(crate) fn discover_with_cancel(
        &self,
        id: &str,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<DiscoveredRepository>, String> {
        let c = self.saved(id)?.connection;
        let e = Self::credential(&c)?;
        let rows = discover(
            &c,
            &c.api_credential(&e.token),
            &http::Https {
                cancelled: Some(cancelled),
            },
        )?;
        self.saved(id)?;
        Ok(rows)
    }
}
