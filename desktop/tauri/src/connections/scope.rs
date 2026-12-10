use super::{Connection, Provider};
use url::Url;

pub(super) fn segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~'))
}

pub(super) fn clean_https(raw: &str) -> Result<Url, String> {
    if !raw.starts_with("https://")
        || raw.len() > 2048
        || raw.contains(['\\', '%', '#', '?', '@'])
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        || raw.split('/').any(|s| s == "." || s == "..")
    {
        return Err(
            "Enter an HTTPS installation or repository URL without credentials, query or fragment."
                .into(),
        );
    }
    let url = Url::parse(raw).map_err(|_| "Invalid HTTPS address.")?;
    if url.host_str().is_none() {
        return Err("Enter an HTTPS host.".into());
    }
    Ok(url)
}

pub(super) fn installation(provider: Provider, raw: &str) -> Result<String, String> {
    let default = match provider {
        Provider::Github => "https://github.com",
        Provider::BitbucketCloud => "https://bitbucket.org",
        Provider::BitbucketServer => "",
    };
    let raw = if raw.trim().is_empty() {
        default
    } else {
        raw.trim()
    };
    let u = clean_https(raw)?;
    let path = u.path().trim_end_matches('/').trim_start_matches('/');
    if !path.is_empty() && !path.split('/').all(segment) {
        return Err("Invalid installation context path.".into());
    }
    let canonical = u.as_str().trim_end_matches('/').to_owned();
    if provider == Provider::BitbucketCloud && canonical != "https://bitbucket.org" {
        return Err("Bitbucket Cloud connections use https://bitbucket.org.".into());
    }
    Ok(canonical)
}

impl Connection {
    pub(super) fn api(&self) -> String {
        match self.provider {
            Provider::Github if self.installation == "https://github.com" => {
                "https://api.github.com".into()
            }
            Provider::Github => format!("{}/api/v3", self.installation),
            Provider::BitbucketCloud => "https://api.bitbucket.org/2.0".into(),
            Provider::BitbucketServer => format!("{}/rest/api/1.0", self.installation),
        }
    }

    pub(super) fn repository(&self, raw: &str) -> Result<(String, String), String> {
        let scoped =
            "Repository URL does not belong to this connection's installation or workspace.";
        let u = clean_https(raw)?;
        let base = Url::parse(&self.installation).map_err(|_| scoped)?;
        if u.origin() != base.origin() {
            return Err(scoped.into());
        }
        let prefix = format!(
            "{}/{}",
            base.path().trim_end_matches('/'),
            if self.provider == Provider::BitbucketServer {
                "scm/"
            } else {
                ""
            }
        );
        let path = u
            .path()
            .strip_prefix(&prefix)
            .ok_or(scoped)?
            .trim_end_matches('/');
        let (owner, repo) = path.split_once('/').ok_or(scoped)?;
        let repo = repo.strip_suffix(".git").unwrap_or(repo);
        if !segment(owner)
            || !segment(repo)
            || (self.provider == Provider::BitbucketCloud
                && !owner.eq_ignore_ascii_case(&self.workspace))
        {
            return Err(scoped.into());
        }
        Ok((owner.to_owned(), repo.to_owned()))
    }
}

impl Connection {
    /// SSH remotes omit the HTTP installation context. The caller resolves ambiguity
    /// across matching saved installations before making an authenticated API request.
    pub fn repository_key(&self, raw: &str) -> Result<Option<String>, String> {
        if raw.starts_with("https://") {
            return Ok(self
                .repository(raw)
                .ok()
                .map(|(owner, name)| format!("{owner}/{name}")));
        }
        if raw.len() > 2048
            || raw.contains(['%', '#', '?', '\\'])
            || raw.chars().any(|c| c.is_control() || c.is_whitespace())
            || raw.split('/').any(|s| s == "." || s == "..")
        {
            return Ok(None);
        }
        let address = if raw.starts_with("ssh://") {
            raw.to_owned()
        } else if let Some((host, path)) = raw.strip_prefix("git@").and_then(|s| s.split_once(':'))
        {
            format!("ssh://git@{host}/{path}")
        } else {
            return Ok(None);
        };
        let Ok(url) = Url::parse(&address) else {
            return Ok(None);
        };
        let base = Url::parse(&self.installation).map_err(|_| "Invalid saved installation.")?;
        let public_cloud_ssh = self.provider == Provider::BitbucketCloud
            && self.installation == "https://bitbucket.org"
            && url
                .host_str()
                .is_some_and(|host| host.eq_ignore_ascii_case("ssh.bitbucket.org"))
            && url.username() == "git"
            && matches!(url.port(), None | Some(22));
        if (url.host_str() != base.host_str() && !public_cloud_ssh)
            || !matches!(url.username(), "" | "git")
            || url.password().is_some()
        {
            return Ok(None);
        }
        let mut path = url.path().trim_start_matches('/');
        if self.provider == Provider::Github
            && !base.path().trim_matches('/').is_empty()
            && let Some(rest) = path
                .strip_prefix(base.path().trim_matches('/'))
                .and_then(|p| p.strip_prefix('/'))
        {
            path = rest;
        }
        let Some((owner, repo)) = path.split_once('/') else {
            return Ok(None);
        };
        let name = repo.strip_suffix(".git").unwrap_or(repo);
        if !segment(owner)
            || !segment(name)
            || self.provider == Provider::BitbucketCloud
                && !owner.eq_ignore_ascii_case(&self.workspace)
        {
            return Ok(None);
        }
        Ok(Some(format!("{owner}/{name}")))
    }
}
impl super::ConnectionStore {
    pub fn matches_origin(&self, id: &str, origin: &str) -> Result<bool, String> {
        Ok(self.repository_key(id, origin)?.is_some())
    }
    pub fn repository_key(&self, id: &str, origin: &str) -> Result<Option<String>, String> {
        self.get(id)?.repository_key(origin)
    }
}
