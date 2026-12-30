use super::*;
use serde_json::Value;
use url::Url;

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPullRequest {
    pub number: u64,
    pub title: String,
    pub target_branch: String,
    pub state: String,
    pub url: String,
}
const INVALID: &str = "The provider returned invalid pull request metadata.";
fn verify_web_link(
    c: &Connection,
    owner: &str,
    repo: &str,
    n: u64,
    raw: &str,
) -> Result<String, String> {
    let u = scope::clean_https(raw).map_err(|_| INVALID)?;
    let base = Url::parse(&c.installation).map_err(|_| INVALID)?;
    if u.origin() != base.origin() {
        return Err(INVALID.into());
    }
    let path = u
        .path()
        .strip_prefix(&format!("{}/", base.path().trim_end_matches('/')))
        .ok_or(INVALID)?;
    let expected = match c.provider {
        Provider::Github => format!("{owner}/{repo}/pull/{n}"),
        Provider::BitbucketCloud => format!("{owner}/{repo}/pull-requests/{n}"),
        Provider::BitbucketServer => {
            if let Some(user) = owner.strip_prefix('~') {
                format!("users/{user}/repos/{repo}/pull-requests/{n}")
            } else {
                format!("projects/{owner}/repos/{repo}/pull-requests/{n}")
            }
        }
    };
    let path = path.trim_end_matches('/');
    let path = if c.provider == Provider::BitbucketServer {
        path.strip_suffix("/overview").unwrap_or(path)
    } else {
        path
    };
    if !path.eq_ignore_ascii_case(&expected) {
        return Err(INVALID.into());
    }
    Ok(u.to_string())
}
fn server_repo(value: &Value) -> Option<String> {
    Some(format!(
        "{}/{}",
        value["repository"]["project"]["key"].as_str()?,
        value["repository"]["slug"].as_str()?
    ))
}
fn valid_target_branch(branch: &str) -> bool {
    label(branch, 1024)
        && !branch.ends_with('.')
        && !branch.contains("..")
        && !branch.contains("@{")
        && !branch.contains([' ', '~', '^', ':', '?', '*', '[', '\\'])
        && branch
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}
fn read_row(
    c: &Connection,
    owner: &str,
    repo: &str,
    branch: &str,
    v: &Value,
) -> Result<Option<ProviderPullRequest>, String> {
    let full = format!("{owner}/{repo}");
    let matches = |part: Option<&str>| part.is_some_and(|name| name.eq_ignore_ascii_case(&full));
    let (number, url, target_branch) = match c.provider {
        Provider::Github => {
            let head = &v["head"];
            if head["ref"].as_str() != Some(branch)
                || !matches(head["repo"]["full_name"].as_str())
                || !matches(v["base"]["repo"]["full_name"].as_str())
            {
                return Ok(None);
            }
            (&v["number"], &v["html_url"], v["base"]["ref"].as_str())
        }
        Provider::BitbucketCloud => {
            if v["source"]["branch"]["name"].as_str() != Some(branch)
                || !matches(v["source"]["repository"]["full_name"].as_str())
                || !matches(v["destination"]["repository"]["full_name"].as_str())
            {
                return Ok(None);
            }
            (
                &v["id"],
                &v["links"]["html"]["href"],
                v["destination"]["branch"]["name"].as_str(),
            )
        }
        Provider::BitbucketServer => {
            let head = &v["fromRef"];
            if head["id"]
                .as_str()
                .and_then(|r| r.strip_prefix("refs/heads/"))
                != Some(branch)
                || !matches(server_repo(head).as_deref())
                || !matches(server_repo(&v["toRef"]).as_deref())
            {
                return Ok(None);
            }
            (
                &v["id"],
                &v["links"]["self"][0]["href"],
                v["toRef"]["id"]
                    .as_str()
                    .and_then(|r| r.strip_prefix("refs/heads/")),
            )
        }
    };
    let state = v["state"].as_str().ok_or(INVALID)?;
    if !state.eq_ignore_ascii_case("open") {
        if c.provider == Provider::Github && !state.eq_ignore_ascii_case("closed") {
            return Err(INVALID.into());
        }
        return Ok(None);
    }
    let number = number.as_u64().filter(|i| *i > 0).ok_or(INVALID)?;
    let title = v["title"]
        .as_str()
        .filter(|s| label(s, 4096))
        .ok_or(INVALID)?
        .to_owned();
    let target_branch = target_branch
        .filter(|s| valid_target_branch(s))
        .ok_or(INVALID)?;
    Ok(Some(ProviderPullRequest {
        number,
        title,
        target_branch: target_branch.to_owned(),
        state: "open".into(),
        url: verify_web_link(c, owner, repo, number, url.as_str().ok_or(INVALID)?)?,
    }))
}
pub(super) fn lookup(
    c: &Connection,
    origin: &str,
    branch: &str,
    auth: &GitCredential,
    io: &dyn http::Transport,
) -> Result<Vec<ProviderPullRequest>, String> {
    let full = c
        .repository_key(origin)?
        .ok_or("This origin does not match the selected connection.")?;
    let (owner, repo) = full.split_once('/').ok_or(INVALID)?;
    if !label(branch, 1024) {
        return Err("Invalid worktree branch.".into());
    }
    let mut endpoint = match c.provider {
        Provider::Github => http::api_endpoint(c, &["repos", owner, repo, "pulls"])?,
        Provider::BitbucketCloud => {
            http::api_endpoint(c, &["repositories", owner, repo, "pullrequests"])?
        }
        Provider::BitbucketServer => {
            http::api_endpoint(c, &["projects", owner, "repos", repo, "pull-requests"])?
        }
    };
    match c.provider {
        Provider::Github => {
            endpoint
                .query_pairs_mut()
                .append_pair("head", &format!("{owner}:{branch}"))
                .append_pair("state", "open")
                .append_pair("per_page", "100")
                .append_pair("page", "1");
        }
        Provider::BitbucketCloud => {
            let quoted = serde_json::to_string(branch).map_err(|_| "Invalid worktree branch.")?;
            endpoint
                .query_pairs_mut()
                .append_pair("q", &format!("source.branch.name = {quoted}"))
                .append_pair("state", "OPEN")
                .append_pair("pagelen", "100")
                .append_pair("page", "1");
        }
        Provider::BitbucketServer => {
            endpoint
                .query_pairs_mut()
                .append_pair("direction", "OUTGOING")
                .append_pair("at", &format!("refs/heads/{branch}"))
                .append_pair("state", "OPEN")
                .append_pair("limit", "100")
                .append_pair("start", "0");
        }
    }
    let mut results = BTreeMap::new();
    pages::collect_pages(c.provider, endpoint, auth, io, |v| {
        if let Some(pr) = read_row(c, owner, repo, branch, v)? {
            results.insert(pr.number, pr);
        }
        Ok(())
    })?;
    Ok(results.into_values().rev().collect())
}
impl ConnectionStore {
    pub fn pull_requests(
        &self,
        id: &str,
        origin: &str,
        branch: &str,
    ) -> Result<Vec<ProviderPullRequest>, String> {
        self.pull_requests_with_cancel(
            id,
            origin,
            branch,
            &std::sync::atomic::AtomicBool::new(false),
        )
    }

    pub(crate) fn pull_requests_with_cancel(
        &self,
        id: &str,
        origin: &str,
        branch: &str,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<ProviderPullRequest>, String> {
        let c = self.saved(id)?.connection;
        let e = Self::credential(&c)?;
        let result = lookup(
            &c,
            origin,
            branch,
            &c.api_credential(&e.token),
            &http::Https {
                cancelled: Some(cancelled),
            },
        )?;
        self.saved(id)?;
        Ok(result)
    }
}
