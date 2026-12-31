use crate::{
    WorkspaceError, WorkspaceStore,
    connections::{Connection, ConnectionStore, ProviderPullRequest},
    git::Git,
    state::{Registry, next_observation_sequence},
    storage,
};
use serde::Serialize;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePullRequests {
    pub workspace_id: String,
    pub rows: Vec<PullRequestObservation>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestObservation {
    pub repository_id: String,
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout_observation: Option<u64>,
    pub observed_at: u64,
    pub pull_requests: Vec<ProviderPullRequest>,
    pub error: Option<String>,
}

fn choose_connection<'a>(
    connections: &'a [Connection],
    selected: Option<&str>,
    bound: Option<&str>,
    origin: &str,
) -> Result<&'a Connection, String> {
    let mut matches = connections
        .iter()
        .filter(|c| c.repository_key(origin).ok().flatten().is_some());
    if let Some(id) = selected {
        return matches.find(|c| c.id == id).ok_or_else(|| {
            "The selected connection does not match this repository origin.".into()
        });
    }
    if let Some(id) = bound {
        return matches.find(|c| c.id == id).ok_or_else(|| {
            "This repository's connection is unavailable. Reassign it or choose a matching account for this inspection.".into()
        });
    }
    let first = matches
        .next()
        .ok_or("Add a provider connection matching this repository origin.")?;
    if matches.next().is_some() {
        return Err("Several connections match this repository. Choose a connection to inspect pull requests.".into());
    }
    Ok(first)
}

fn check_cancellation(cancelled: &AtomicBool) -> Result<(), WorkspaceError> {
    if cancelled.load(Ordering::Acquire) {
        return Err(WorkspaceError::new(
            "cancelled",
            "Pull request inspection was canceled.",
        ));
    }
    Ok(())
}

impl WorkspaceStore {
    pub fn inspect_workspace_pull_requests(
        &self,
        workspace_id: &str,
        connection_id: Option<&str>,
    ) -> Result<WorkspacePullRequests, WorkspaceError> {
        self.inspect_workspace_pull_requests_with_cancel(
            workspace_id,
            connection_id,
            &AtomicBool::new(false),
        )
    }

    pub fn inspect_workspace_pull_requests_with_cancel(
        &self,
        workspace_id: &str,
        connection_id: Option<&str>,
        cancelled: &AtomicBool,
    ) -> Result<WorkspacePullRequests, WorkspaceError> {
        check_cancellation(cancelled)?;
        let (workspace, members) = self.workspace_with_members(workspace_id)?;
        let registry = Registry::read(self.data_dir())?;
        let store = ConnectionStore::new(self.data_dir());
        let connections = store.list();
        let git = Git::find();
        let storage = self.open_bare_storage();
        let mut rows = Vec::with_capacity(members.len());
        for member in members {
            check_cancellation(cancelled)?;
            let id = member.repository;
            let mut branch = None;
            let result = (|| {
                let git = git.as_ref().ok_or("Git is unavailable.")?;
                let repos = storage
                    .as_ref()
                    .map_err(ToString::to_string)?
                    .as_ref()
                    .ok_or("Configure bare storage in Settings.")?;
                let origin = registry
                    .repository_origin(&id)
                    .ok_or("The repository is no longer registered.")?;
                let bare = storage::open_directory(&repos.path.join(format!("{id}.git")))
                    .map_err(|_| "The registered bare repository is missing or replaced.")?;
                registry
                    .verify_repository_identity(&id, &bare.identity)
                    .map_err(|e| e.to_string())?;
                let checkout = storage::open_directory(&workspace.folder.join(&id))
                    .map_err(|_| "The workspace checkout is missing or replaced.")?;
                git.verify_managed_origin(&bare.path, origin)?;
                git.verify_worktree_paths(&checkout.path, &bare.path)?;
                let actual = git.checked_out_branch_name(&checkout.path)?;
                git.verify_added_worktree(&bare.path, &checkout.path, &actual)?;
                branch = Some(actual.clone());
                let connection = choose_connection(
                    connections.as_deref().map_err(Clone::clone)?,
                    connection_id,
                    registry.repository_connection_id(&id),
                    origin,
                )?;
                let prs =
                    store.pull_requests_with_cancel(&connection.id, origin, &actual, cancelled)?;
                if git.checked_out_branch_name(&checkout.path)? != actual {
                    return Err(
                        "The checkout branch changed during inspection. Refresh pull requests."
                            .into(),
                    );
                }
                Ok((prs, next_observation_sequence()))
            })();
            check_cancellation(cancelled)?;
            let (pull_requests, checkout_observation, error) = match result {
                Ok((prs, checkout_observation)) => (prs, Some(checkout_observation), None),
                Err(error) => (vec![], None, Some(error)),
            };
            rows.push(PullRequestObservation {
                repository_id: id,
                branch,
                checkout_observation,
                observed_at: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs(),
                pull_requests,
                error,
            });
        }
        Ok(WorkspacePullRequests {
            workspace_id: workspace.id,
            rows,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::Provider;
    #[test]
    fn independently_cloned_origins_require_an_unambiguous_api_connection() {
        let make = |id: &str, host: &str| Connection {
            id: id.into(),
            name: id.into(),
            provider: Provider::Github,
            installation: host.into(),
            username: String::new(),
            workspace: String::new(),
            account: "fixture".into(),
            git_repositories: Vec::new(),
        };
        let connections = [
            make("a", "https://github.com"),
            make("b", "https://github.com"),
            make("c", "https://forge.example"),
        ];
        let origin = "git@github.com:team/repo.git";
        assert!(choose_connection(&connections[..1], None, Some("disconnected"), origin).is_err());
        assert_eq!(
            choose_connection(&connections[..1], Some("a"), Some("disconnected"), origin)
                .unwrap()
                .id,
            "a"
        );
        assert!(choose_connection(&connections, None, None, origin).is_err());
        assert_eq!(
            choose_connection(&connections, None, Some("b"), origin)
                .unwrap()
                .id,
            "b"
        );
        assert_eq!(
            choose_connection(&connections, Some("a"), Some("b"), origin)
                .unwrap()
                .id,
            "a"
        );
        assert!(choose_connection(&connections, Some("c"), None, origin).is_err());
        assert_eq!(
            choose_connection(&connections[..1], None, None, origin)
                .unwrap()
                .id,
            "a"
        );
    }
}
