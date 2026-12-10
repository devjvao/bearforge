use super::{ConnectionStore, GitGrantBinding, Saved};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

/// Only the display name and connection ID leave the backend in an account prompt.
#[derive(Clone, Debug, Serialize)]
pub struct CloneAccount {
    pub id: String,
    pub name: String,
    #[serde(skip)]
    revocation: u64,
    #[serde(skip)]
    grant: Option<GitGrantBinding>,
}

impl CloneAccount {
    pub(crate) fn was_revoked(&self) -> bool {
        self.revocation > 0 && self.grant.is_none()
    }

    pub(crate) fn same_access(&self, other: &Self) -> bool {
        self.id == other.id && self.revocation == other.revocation && self.grant == other.grant
    }

    fn check(&self, saved: &Saved, url: &str) -> Result<(), String> {
        saved.connection.repository(url)?;
        if saved.revocation(url) != self.revocation || saved.binding(url) != self.grant {
            return Err("Git access changed. Review the clone again.".into());
        }
        Ok(())
    }
}

impl ConnectionStore {
    pub(crate) fn clone_accounts(&self, url: &str) -> Result<Vec<CloneAccount>, String> {
        let mut accounts: Vec<_> = self
            .read()?
            .saved
            .into_values()
            .filter(|saved| saved.connection.repository(url).is_ok())
            .map(|saved| CloneAccount {
                revocation: saved.revocation(url),
                grant: saved.binding(url),
                id: saved.connection.id,
                name: saved.connection.name,
            })
            .collect();
        accounts.sort_by_key(|account| account.name.to_lowercase());
        Ok(accounts)
    }

    pub(crate) fn probe_clone_account(
        &self,
        account: &CloneAccount,
        url: &str,
        cancel: &AtomicBool,
    ) -> Result<bool, String> {
        let saved = self.saved(&account.id)?;
        account.check(&saved, url)?;
        let envelope = Self::credential(&saved.connection)?;
        let credential = saved.connection.git_credential(&envelope.token);
        crate::git::probe_authenticated_https(url, credential.authorization(), cancel)
    }

    /// Save a verified read for later worktree fetches. A competing authorization
    /// or revocation invalidates this request, even for the same account and URL.
    pub(crate) fn bind_clone_account(
        &self,
        account: &CloneAccount,
        url: &str,
        cancel: &AtomicBool,
    ) -> Result<GitGrantBinding, String> {
        let (_lock, mut db) = self.lock()?;
        let saved = db
            .saved
            .get_mut(&account.id)
            .ok_or("This connection is no longer available.")?;
        account.check(saved, url)?;
        if cancel.load(Ordering::Acquire) {
            return Err("The clone was canceled.".into());
        }
        if let Some(binding) = &account.grant {
            return Ok(binding.clone());
        }
        let binding = GitGrantBinding {
            connection_id: account.id.clone(),
            grant_id: Uuid::new_v4().to_string(),
        };
        saved.grants.insert(url.into(), binding.grant_id.clone());
        self.publish(&db)?;
        Ok(binding)
    }
}
