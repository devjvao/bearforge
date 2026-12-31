use super::*;
use crate::connections::{CloneAccount, ConnectionStore};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase", tag = "status")]
pub enum HttpsCloneOutcome {
    Cloned,
    AccountRequired {
        accounts: Vec<CloneAccount>,
        message: String,
    },
}

impl WorkspaceStore {
    pub fn clone_https(
        &self,
        review: &mut CloneReview,
        connection_id: Option<&str>,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<HttpsCloneOutcome, WorkspaceError> {
        self.clone_https_with(
            review,
            connection_id,
            cancel,
            progress,
            |url, account, flag| match account {
                None => crate::git::probe_anonymous_https(url, flag),
                Some(account) => {
                    ConnectionStore::new(self.data_dir()).probe_clone_account(account, url, flag)
                }
            },
        )
    }

    fn clone_https_with(
        &self,
        review: &mut CloneReview,
        connection_id: Option<&str>,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
        mut probe: impl FnMut(&str, Option<&CloneAccount>, &AtomicBool) -> Result<bool, String>,
    ) -> Result<HttpsCloneOutcome, WorkspaceError> {
        if review.is_rebuild() {
            return Err(conflict(
                "Use the reviewed rebuild with its original Git access.",
            ));
        }
        let url = match &review.source {
            CloneSource::Remote { url, grant: None } if url.is_https() => url.clone(),
            _ => return Err(conflict("Choose an HTTPS repository URL.")),
        };
        check_cancel(cancel)?;
        let _lock = Registry::lock(self.data_dir())?;
        self.checked_clone_registry(review)?;
        let git = find_git()?;
        progress("Checking anonymous Git access");
        check_cancel(cancel)?;
        let accessible = probe(url.as_str(), None, cancel);
        check_cancel(cancel)?;
        let accessible = accessible.map_err(git_error)?;
        let mut registry = self.checked_clone_registry(review)?;
        if !accessible {
            let store = ConnectionStore::new(self.data_dir());
            let accounts = store.clone_accounts(url.as_str()).map_err(conflict)?;
            let selected = match connection_id {
                Some(id) => {
                    let selected = accounts.iter().find(|a| a.id==id)
                        .ok_or_else(|| conflict("The selected account is unavailable for this repository. Review the clone again."))?;
                    if let Some(old) = review
                        .offered_accounts
                        .as_ref()
                        .and_then(|shown| shown.iter().find(|a| a.id == id))
                        && !selected.same_access(old)
                    {
                        return Err(conflict("Git access changed. Review the clone again."));
                    }
                    Some(selected)
                }
                None if accounts.len() == 1
                    && !accounts[0].was_revoked()
                    && review.offered_accounts.as_ref().is_none_or(Vec::is_empty) =>
                {
                    accounts.first()
                }
                None => None,
            };
            let Some(account) = selected else {
                let message = match accounts.as_slice() {
                    [] => {
                        "Anonymous access is unavailable. Check the repository URL or add a connection for this installation."
                    }
                    [one] if one.was_revoked() => {
                        "Git access for this repository was revoked. Choose the account to authorize it again."
                    }
                    _ => "Choose the account to use for this repository.",
                };
                review.offered_accounts = Some(accounts.clone());
                return Ok(HttpsCloneOutcome::AccountRequired {
                    accounts,
                    message: message.into(),
                });
            };
            registry.check_clone_capacity([(
                review.repository_id.as_str(),
                url.as_str(),
                Some(account.id.as_str()),
            )])?;
            progress("Checking repository access with the selected account");
            check_cancel(cancel)?;
            let access = probe(url.as_str(), Some(account), cancel);
            check_cancel(cancel)?;
            if !access.map_err(git_error)? {
                return Err(git_error(format!(
                    "Check the repository URL and read access for the {} connection.",
                    account.name
                )));
            }
            // Storage or the destination can change outside the app while the host answers.
            registry = self.checked_clone_registry(review)?;
            check_cancel(cancel)?;
            let grant = store
                .bind_clone_account(account, url.as_str(), cancel)
                .map_err(conflict)?;
            review.source = CloneSource::Remote {
                url,
                grant: Some(grant),
            };
        }
        check_cancel(cancel)?;
        self.start_reviewed_clone(review, &mut registry, &git, cancel, &progress)?;
        Ok(HttpsCloneOutcome::Cloned)
    }
}

#[cfg(test)]
mod tests;
