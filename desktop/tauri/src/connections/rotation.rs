use super::{Connection, ConnectionStore, Envelope, Provider, http};
use zeroize::{Zeroize, Zeroizing};

pub(super) fn valid_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 2048 && token.bytes().all(|byte| byte.is_ascii_graphic())
}

impl Envelope {
    pub(super) fn require_identity(&self, identity: &http::VerifiedIdentity) -> Result<(), String> {
        const CHANGED: &str = "The provider account identity changed.";
        if let Some(verified) = identity.github_user_id {
            return match self.github_user_id {
                Some(saved) if saved != verified => Err(CHANGED.into()),
                None if !self.connection.account.eq_ignore_ascii_case(&identity.account) => {
                    Err("This older GitHub connection has a different login and no saved account ID. Reconnect the account to verify its identity.".into())
                }
                _ => Ok(()),
            };
        }
        let matches = match self.connection.provider {
            Provider::BitbucketServer => self
                .connection
                .account
                .eq_ignore_ascii_case(&identity.account),
            _ => self.connection.account == identity.account,
        };
        if !matches {
            return Err(CHANGED.into());
        }
        Ok(())
    }
}

impl ConnectionStore {
    pub fn replace_token(&self, id: &str, token: String) -> Result<Connection, String> {
        self.replace_token_with(id, Zeroizing::new(token), &http::Https::default())
    }

    pub(super) fn replace_token_with(
        &self,
        id: &str,
        mut token: Zeroizing<String>,
        http: &dyn http::Transport,
    ) -> Result<Connection, String> {
        if let Some(message) = Self::credential_storage_limitation() {
            return Err(message.into());
        }
        if !valid_token(&token) {
            return Err("Enter a valid provider access token.".into());
        }
        let reviewed = self.saved(id)?.connection;
        let identity = http::verify_identity(&reviewed, &token, http)?;
        let (_lock, db) = self.lock()?;
        let saved = db
            .saved
            .get(id)
            .ok_or("This connection is no longer available.")?;
        if saved.connection != reviewed {
            return Err("The connection changed during verification. Try again.".into());
        }
        let mut envelope = Self::credential(&saved.connection)?;
        envelope.require_identity(&identity)?;
        envelope.token.zeroize();
        envelope.token = std::mem::take(&mut *token);
        envelope.github_user_id = identity.github_user_id;
        // Keep the vault key and registry metadata intact. One native write
        // replaces the credential without deleting the old one first.
        envelope.persist()?;
        Ok(saved.view())
    }
}
