use std::{fs, io::ErrorKind, path::Path};

use serde::Serialize;

use crate::{
    WorkspaceError, WorkspaceMember, WorkspaceStore,
    git::{Git, Observation},
    state::Registry,
    storage,
};

#[derive(Serialize)]
pub struct WorkspaceStatus {
    pub rows: Vec<Row>,
    pub warnings: Vec<String>,
}

#[derive(Serialize)]
pub struct Row {
    pub id: String,
    pub folder: String,
    pub branch: String,
    pub head: String,
    pub status: RowStatus,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<u32>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RowStatus {
    Clean,
    Dirty,
    Missing,
    Drift,
    Error,
    Unavailable,
}

impl WorkspaceStore {
    pub fn workspace_status(&self, id: &str) -> Result<WorkspaceStatus, WorkspaceError> {
        let registry = Registry::read(self.data_dir())?;
        let (workspace, members) = Self::members_in_registry(&registry, id)?;
        if members.is_empty() {
            return Ok(WorkspaceStatus {
                rows: Vec::new(),
                warnings: Vec::new(),
            });
        }

        let repos = match registry.bare_storage.as_ref().map(|s| s.open()).transpose() {
            Ok(Some(directory)) => directory,
            Ok(None) => {
                return Ok(WorkspaceStatus::storage_unavailable(
                    &workspace.folder,
                    members,
                    "Choose a bare repository folder under Storage in Settings.".to_owned(),
                ));
            }
            Err(error) => {
                return Ok(WorkspaceStatus::storage_unavailable(
                    &workspace.folder,
                    members,
                    error.to_string(),
                ));
            }
        };
        let git = Git::find();
        let rows = members
            .into_iter()
            .map(|member| {
                let mut row = Row::for_member(&workspace.folder, &member);
                let checkout = workspace.folder.join(&member.repository);
                let bare = repos.path.join(format!("{}.git", member.repository));
                match inspect(
                    &registry,
                    &member.repository,
                    &bare,
                    &checkout,
                    git.as_ref(),
                ) {
                    Ok(observation) => row.observe(observation, &member.branch),
                    Err((status, detail)) => {
                        row.status = status;
                        row.detail = detail;
                    }
                }
                row
            })
            .collect();
        let warnings = git
            .is_none()
            .then(|| "Git is not available on PATH.".to_owned())
            .into_iter()
            .collect();
        Ok(WorkspaceStatus { rows, warnings })
    }
}

impl WorkspaceStatus {
    fn storage_unavailable(folder: &Path, members: Vec<WorkspaceMember>, reason: String) -> Self {
        let rows = members
            .into_iter()
            .map(|member| {
                let mut row = Row::for_member(folder, &member);
                row.status = RowStatus::Unavailable;
                row.detail = reason.clone();
                row
            })
            .collect();
        Self {
            rows,
            warnings: vec![reason],
        }
    }
}

fn inspect(
    registry: &Registry,
    repository: &str,
    bare: &Path,
    checkout: &Path,
    git: Option<&Git>,
) -> Result<Observation, (RowStatus, String)> {
    let failure = |message| (RowStatus::Error, message);
    let bare = storage::open_directory(bare)
        .map_err(|_| failure("The managed bare repository is missing or replaced.".into()))?;
    registry
        .verify_repository_identity(repository, &bare.identity)
        .map_err(|e| failure(e.to_string()))?;
    if !is_real_directory(checkout).map_err(failure)? {
        return Err((
            RowStatus::Missing,
            "The mapped checkout folder is missing.".to_owned(),
        ));
    }

    let link = fs::symlink_metadata(checkout.join(".git")).map_err(|error| {
        failure(format!(
            "Could not inspect the checkout's Git link: {error}"
        ))
    })?;
    if !link.is_file() || crate::storage::is_link(&link) {
        return Err(failure(
            "The checkout's Git link is not a regular file.".to_owned(),
        ));
    }
    let git = git.ok_or_else(|| {
        (
            RowStatus::Unavailable,
            "Git is not available on PATH.".to_owned(),
        )
    })?;
    git.verify_worktree(checkout, &bare.path).map_err(failure)?;
    git.status(checkout).map_err(failure)
}

fn is_real_directory(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !crate::storage::is_link(&metadata) => Ok(true),
        Ok(_) => Err(format!("{} is not a real directory.", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("Could not inspect {}: {error}", path.display())),
    }
}

impl Row {
    fn for_member(workspace: &Path, member: &WorkspaceMember) -> Self {
        Row {
            id: member.repository.clone(),
            folder: workspace
                .join(&member.repository)
                .to_string_lossy()
                .into_owned(),
            branch: String::new(),
            head: String::new(),
            status: RowStatus::Error,
            detail: String::new(),
            ahead: None,
            behind: None,
        }
    }

    fn observe(&mut self, state: Observation, expected: &str) {
        self.branch = state.branch;
        self.head = state.head;
        self.ahead = state.ahead;
        self.behind = state.behind;
        let changes = match state.changes {
            0 => String::new(),
            1 => "1 local change.".to_owned(),
            count => format!("{count} local changes."),
        };
        if state.detached || self.branch != expected {
            self.status = RowStatus::Drift;
            let actual = if state.detached {
                "HEAD is detached".to_owned()
            } else {
                format!("checked out {}", self.branch)
            };
            self.detail = format!("Expected {expected}, {actual}.");
            if !changes.is_empty() {
                self.detail.push(' ');
                self.detail.push_str(&changes);
            }
        } else if changes.is_empty() {
            self.status = RowStatus::Clean;
            self.detail = "Working tree is clean.".to_owned();
        } else {
            self.status = RowStatus::Dirty;
            self.detail = changes;
        }
    }
}
