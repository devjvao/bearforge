mod pull_requests;
pub use pull_requests::ProviderPullRequest;
mod clone_access;
mod reassignment;
pub use reassignment::ReassignmentOptions;
mod discovery;
pub use clone_access::CloneAccount;
mod pages;
pub use discovery::DiscoveredRepository;
mod http;
mod registry;
mod rotation;
mod scope;
mod secret;
use base64::{Engine, engine::general_purpose::STANDARD};
use registry::Saved;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    num::NonZeroU64,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Provider {
    Github,
    BitbucketCloud,
    BitbucketServer,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewConnection {
    pub name: String,
    pub provider: Provider,
    #[serde(default)]
    pub installation: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub workspace: String,
    pub token: String,
}
impl Drop for NewConnection {
    fn drop(&mut self) {
        self.token.zeroize()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub provider: Provider,
    pub installation: String,
    pub username: String,
    pub workspace: String,
    pub account: String,
    #[serde(default)]
    pub git_repositories: Vec<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitGrantBinding {
    pub connection_id: String,
    pub grant_id: String,
}
pub struct GitCredential(Zeroizing<String>);
impl GitCredential {
    pub fn authorization(&self) -> &str {
        &self.0
    }
    fn basic(user: &str, token: &str) -> Self {
        let value = Zeroizing::new(format!("{user}:{token}"));
        let mut header = Zeroizing::new("Basic ".to_string());
        STANDARD.encode_string(value.as_bytes(), &mut header);
        Self(header)
    }
}
fn label(s: &str, max: usize) -> bool {
    !s.trim().is_empty() && s.len() <= max && s == s.trim() && !s.chars().any(char::is_control)
}
impl Connection {
    fn api_credential(&self, secret: &str) -> GitCredential {
        match self.provider {
            Provider::Github => GitCredential(Zeroizing::new(format!("Bearer {secret}"))),
            _ => GitCredential::basic(&self.username, secret),
        }
    }
    fn git_credential(&self, secret: &str) -> GitCredential {
        GitCredential::basic(
            match self.provider {
                Provider::Github => "x-access-token",
                Provider::BitbucketCloud => "x-bitbucket-api-token-auth",
                Provider::BitbucketServer => &self.username,
            },
            secret,
        )
    }
    fn validate(&self) -> Result<(), String> {
        if !label(&self.name, 80)
            || !self.git_repositories.is_empty()
            || self.installation != scope::installation(self.provider, &self.installation)?
        {
            return Err("Invalid connection name or installation.".into());
        }
        let user_ok = label(&self.username, 250)
            && !self.username.contains(':')
            && !self.username.contains(char::is_whitespace);
        match self.provider {
            Provider::Github if self.workspace.is_empty() && self.username.is_empty() => Ok(()),
            Provider::BitbucketCloud
                if user_ok
                    && self
                        .username
                        .split_once('@')
                        .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty())
                    && scope::segment(&self.workspace) =>
            {
                Ok(())
            }
            Provider::BitbucketServer if user_ok && self.workspace.is_empty() => Ok(()),
            _ => Err("Check the account and workspace fields for this provider.".into()),
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    connection: Connection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    github_user_id: Option<NonZeroU64>,
    token: String,
}
impl Envelope {
    fn persist(&self) -> Result<(), String> {
        let bytes = Zeroizing::new(
            serde_json::to_vec(self).map_err(|_| "Could not prepare the credential.")?,
        );
        secret::write(&self.connection.id, &bytes)
    }
}

impl Drop for Envelope {
    fn drop(&mut self) {
        self.token.zeroize()
    }
}
#[derive(Clone)]
pub struct ConnectionStore {
    dir: PathBuf,
}
impl ConnectionStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            dir: data_dir.join("provider-connections"),
        }
    }
    pub fn list(&self) -> Result<Vec<Connection>, String> {
        let mut v: Vec<_> = self.read()?.saved.into_values().map(|s| s.view()).collect();
        v.sort_by_key(|c| c.name.to_lowercase());
        Ok(v)
    }
    pub fn get(&self, id: &str) -> Result<Connection, String> {
        Ok(self.saved(id)?.view())
    }
    pub(crate) fn saved(&self, id: &str) -> Result<Saved, String> {
        self.read()?
            .saved
            .remove(id)
            .ok_or_else(|| "This connection is no longer available.".into())
    }
    fn credential(c: &Connection) -> Result<Envelope, String> {
        Self::credential_cancellable(c, &AtomicBool::new(false))
    }
    fn credential_cancellable(c: &Connection, cancel: &AtomicBool) -> Result<Envelope, String> {
        let bytes = secret::read_cancellable(&c.id, cancel)?;
        let e: Envelope =
            serde_json::from_slice(&bytes).map_err(|_| "Invalid native credential.")?;
        // GitHub's login is presentation data once the vault contains its stable user ID.
        // Keep every other connection field, including the installation, bound to the credential.
        let mut expected = c.clone();
        if c.provider == Provider::Github && e.github_user_id.is_some() {
            expected.account.clone_from(&e.connection.account);
        }
        if e.connection != expected {
            return Err("The saved credential does not match this connection.".into());
        }
        Ok(e)
    }
    pub fn credential_storage_limitation() -> Option<&'static str> {
        secret::storage_limitation()
    }
    pub fn save(&self, input: NewConnection) -> Result<Connection, String> {
        self.save_with(input, &http::Https::default())
    }
    fn save_with(
        &self,
        input: NewConnection,
        http: &dyn http::Transport,
    ) -> Result<Connection, String> {
        self.save_with_storage(input, http, Self::credential_storage_limitation())
    }
    fn save_with_storage(
        &self,
        input: NewConnection,
        http: &dyn http::Transport,
        storage_limitation: Option<&str>,
    ) -> Result<Connection, String> {
        if let Some(message) = storage_limitation {
            return Err(message.into());
        }
        if !rotation::valid_token(&input.token) {
            return Err("Enter a valid provider access token.".into());
        }
        let mut c = Connection {
            id: Uuid::new_v4().to_string(),
            name: input.name.trim().into(),
            provider: input.provider,
            installation: scope::installation(input.provider, &input.installation)?,
            username: input.username.trim().into(),
            workspace: input.workspace.trim().into(),
            account: String::new(),
            git_repositories: vec![],
        };
        c.validate()?;
        let identity = http::verify_identity(&c, &input.token, http)?;
        c.account = identity.account;
        let envelope = Envelope {
            connection: c.clone(),
            github_user_id: identity.github_user_id,
            token: input.token.clone(),
        };
        let (_lock, mut db) = self.lock()?;
        if db
            .saved
            .values()
            .any(|v| v.connection.name.to_lowercase() == c.name.to_lowercase())
        {
            return Err("A connection with this name already exists.".into());
        }
        db.cleanup.insert(c.id.clone());
        self.publish(&db)?;
        envelope.persist()?;
        db.cleanup.remove(&c.id);
        db.saved.insert(
            c.id.clone(),
            Saved {
                connection: c.clone(),
                grants: BTreeMap::new(),
                revocations: BTreeMap::new(),
            },
        );
        self.publish(&db)?;
        Ok(c)
    }
    pub fn verify(&self, id: &str) -> Result<Connection, String> {
        self.verify_with(id, &http::Https::default())
    }

    fn verify_with(&self, id: &str, http: &dyn http::Transport) -> Result<Connection, String> {
        let s = self.saved(id)?;
        let e = Self::credential(&s.connection)?;
        let identity = http::verify_identity(&s.connection, &e.token, http)?;
        let Some(github_id) = identity.github_user_id else {
            e.require_identity(&identity)?;
            return Ok(self.saved(id)?.view());
        };

        let (_lock, mut db) = self.lock()?;
        let saved = db
            .saved
            .get_mut(id)
            .ok_or("This connection is no longer available.")?;
        let mut envelope = Self::credential(&saved.connection)?;
        envelope.require_identity(&identity)?;
        if envelope.github_user_id.is_none() {
            // Pin the verified ID first so both registry names match after an interruption.
            envelope.github_user_id = Some(github_id);
            envelope.persist()?;
        }
        if saved.connection.account == identity.account {
            return Ok(saved.view());
        }
        saved.connection.account = identity.account;
        let updated = saved.view();
        self.publish(&db)?;
        Ok(updated)
    }
    pub fn remove(&self, id: &str) -> Result<(), String> {
        let (_lock, mut db) = self.lock()?;
        if db.saved.remove(id).is_none() {
            return Err("This connection is no longer available.".into());
        }
        db.cleanup.insert(id.to_string());
        self.publish(&db)?;
        secret::delete(id)?;
        db.cleanup.remove(id);
        self.publish(&db)
    }
    pub fn authorize_git(&self, id: &str, url: &str) -> Result<Connection, String> {
        self.authorize_git_with(id, url, |connection| {
            Self::verify_git_access(connection, url)
        })
    }

    fn verify_git_access(connection: &Connection, url: &str) -> Result<(), String> {
        let envelope = Self::credential(connection)?;
        crate::git::verify_https_access(
            url,
            connection.git_credential(&envelope.token).authorization(),
        )
    }

    fn authorize_git_with(
        &self,
        id: &str,
        url: &str,
        verify: impl FnOnce(&Connection) -> Result<(), String>,
    ) -> Result<Connection, String> {
        let s = self.saved(id)?;
        s.connection.repository(url)?;
        if s.grants.contains_key(url) {
            return Ok(s.view());
        }
        let reviewed_revocation = s.revocation(url);
        verify(&s.connection)?;
        let (_lock, mut db) = self.lock()?;
        let saved = db
            .saved
            .get_mut(id)
            .ok_or("This connection is no longer available.")?;
        if saved.revocation(url) != reviewed_revocation {
            return Err(
                "Git access was revoked during verification. Review the repository again.".into(),
            );
        }
        if saved.grants.contains_key(url) {
            return Ok(saved.view());
        }
        saved.grants.insert(url.into(), Uuid::new_v4().to_string());
        let view = saved.view();
        self.publish(&db)?;
        Ok(view)
    }
    pub(crate) fn authorize_import_grant(
        &self,
        id: &str,
        url: &str,
        grant_id: &str,
        reviewed_revocation: u64,
    ) -> Result<GitGrantBinding, String> {
        self.authorize_import_grant_with(id, url, grant_id, reviewed_revocation, |connection| {
            Self::verify_git_access(connection, url)
        })
    }

    fn authorize_import_grant_with(
        &self,
        id: &str,
        url: &str,
        grant_id: &str,
        reviewed_revocation: u64,
        verify_access: impl FnOnce(&Connection) -> Result<(), String>,
    ) -> Result<GitGrantBinding, String> {
        const CHANGED: &str = "The reviewed Git grant changed. Review the import again.";
        if !crate::state::valid_uuid(grant_id) {
            return Err(CHANGED.into());
        }
        let binding = GitGrantBinding {
            connection_id: id.into(),
            grant_id: grant_id.into(),
        };
        let saved = self.saved(id)?;
        saved.connection.repository(url)?;
        let check = |saved: &Saved| -> Result<bool, String> {
            if saved.revocation(url) != reviewed_revocation {
                return Err(CHANGED.into());
            }
            match saved.grants.get(url) {
                Some(current) if current != grant_id => Err(CHANGED.into()),
                existing => Ok(existing.is_some()),
            }
        };
        if check(&saved)? {
            return Ok(binding);
        }
        verify_access(&saved.connection)?;
        let (_lock, mut db) = self.lock()?;
        let saved = db.saved.get_mut(id).ok_or(CHANGED)?;
        if !check(saved)? {
            saved.grants.insert(url.into(), grant_id.into());
            self.publish(&db)?;
        }
        Ok(binding)
    }
    pub fn revoke_git(&self, id: &str, url: &str) -> Result<Connection, String> {
        let (_lock, mut db) = self.lock()?;
        let s = db
            .saved
            .get_mut(id)
            .ok_or("This connection is no longer available.")?;
        s.connection.repository(url)?;
        let next = s
            .revocation(url)
            .checked_add(1)
            .ok_or("Git grant revision is exhausted.")?;
        s.grants.remove(url);
        s.revocations.insert(url.into(), next);
        let v = s.view();
        self.publish(&db)?;
        Ok(v)
    }
    pub fn binding_for(&self, id: &str, url: &str) -> Result<GitGrantBinding, String> {
        let s = self.saved(id)?;
        s.connection.repository(url)?;
        Ok(GitGrantBinding {
            connection_id: id.into(),
            grant_id: s
                .grants
                .get(url)
                .ok_or("Authorize Git access for this exact repository first.")?
                .clone(),
        })
    }
    pub fn git_credentials(
        &self,
        binding: &GitGrantBinding,
        url: &str,
    ) -> Result<GitCredential, String> {
        self.git_credentials_cancellable(binding, url, &AtomicBool::new(false))
    }

    pub(crate) fn git_credentials_cancellable(
        &self,
        binding: &GitGrantBinding,
        url: &str,
        cancel: &AtomicBool,
    ) -> Result<GitCredential, String> {
        if cancel.load(Ordering::Acquire) {
            return Err("Reading the saved credential was canceled.".into());
        }
        let s = self.saved(&binding.connection_id)?;
        s.connection.repository(url)?;
        if s.grants.get(url) != Some(&binding.grant_id) {
            return Err("Git authorization changed. Review the repository again.".into());
        }
        let e = Self::credential_cancellable(&s.connection, cancel)?;
        Ok(s.connection.git_credential(&e.token))
    }
}

#[cfg(test)]
mod tests;
