mod inspection;
mod journal;

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use serde::Serialize;

use crate::{
    WorkspaceError, WorkspaceStore, bare_storage,
    git::RemovalEvidence,
    recovery_operation::fingerprint,
    state::Registry,
    storage::{self, DirectoryIdentity, OpenDirectory},
    workspace::verify_workspace_folder,
};

/// Only the summary crosses IPC. The native review owns the mode, directory
/// identities and registry revision that authorize confirmation.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRemovalReview {
    workspace_id: String,
    folder: PathBuf,
    delete_folder: bool,
    members: Vec<Member>,
    blockers: Vec<String>,
    #[serde(skip)]
    workspace_identity: DirectoryIdentity,
    #[serde(skip)]
    parent_identity: Option<DirectoryIdentity>,
    #[serde(skip)]
    data_path: PathBuf,
    #[serde(skip)]
    data_identity: DirectoryIdentity,
    #[serde(skip)]
    revision: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Member {
    repository_id: String,
    path: PathBuf,
    branch: String,
    head: Option<String>,
    blockers: Vec<String>,
    #[serde(skip)]
    evidence: Option<RemovalEvidence>,
}

impl WorkspaceRemovalReview {
    pub fn can_confirm(&self) -> bool {
        self.blockers.is_empty()
            && (!self.delete_folder || self.parent_identity.is_some())
            && self.members.iter().all(|row| {
                row.blockers.is_empty()
                    && (!self.delete_folder
                        || row.evidence.as_ref().is_some_and(RemovalEvidence::is_valid))
            })
    }

    fn first_blocker(&self) -> Option<String> {
        self.blockers.first().cloned().or_else(|| {
            self.members.iter().find_map(|row| {
                row.blockers
                    .first()
                    .map(|reason| format!("{} — {reason}", row.path.display()))
            })
        })
    }

    fn verify_before(&self, data: &OpenDirectory) -> Result<OpenDirectory, WorkspaceError> {
        bare_storage::check_pending_operations(&data.path)?;
        if fingerprint(&Registry::read_revision_open(data)?) != self.revision {
            return Err(stale());
        }
        verified_folder(&self.folder, &self.workspace_identity)
    }
}

impl WorkspaceStore {
    pub fn review_workspace_removal(
        &self,
        workspace_id: &str,
        expected_folder: &Path,
        delete_folder: bool,
    ) -> Result<WorkspaceRemovalReview, WorkspaceError> {
        self.review_workspace_removal_cancellable(
            workspace_id,
            expected_folder,
            delete_folder,
            &AtomicBool::new(false),
        )
    }

    pub fn review_workspace_removal_cancellable(
        &self,
        workspace_id: &str,
        expected_folder: &Path,
        delete_folder: bool,
        cancel: &AtomicBool,
    ) -> Result<WorkspaceRemovalReview, WorkspaceError> {
        check_cancel(cancel)?;
        let data = storage::open_directory(self.data_dir()).map_err(io_error)?;
        let (registry, revision) = Registry::read_with_revision_open(&data)?;
        let saved = registry.workspaces.get(workspace_id).ok_or_else(|| {
            WorkspaceError::new("not_registered", "This workspace is no longer registered.")
        })?;
        if saved.folder.as_os_str() != expected_folder.as_os_str() {
            return Err(stale());
        }
        let workspace = verified_folder(&saved.folder, &saved.identity)?;
        let mut review = WorkspaceRemovalReview {
            workspace_id: workspace_id.to_owned(),
            folder: saved.folder.clone(),
            delete_folder,
            members: saved
                .members
                .iter()
                .map(|(id, member)| Member {
                    repository_id: id.clone(),
                    path: saved.folder.join(id),
                    branch: member.branch.clone(),
                    head: None,
                    blockers: Vec::new(),
                    evidence: None,
                })
                .collect(),
            blockers: Vec::new(),
            workspace_identity: saved.identity.clone(),
            parent_identity: None,
            data_path: data.path.clone(),
            data_identity: data.identity.clone(),
            revision: fingerprint(&revision),
        };
        if delete_folder {
            review.inspect_deletion(&registry, &data, &workspace, cancel)?;
        }
        check_cancel(cancel)?;
        if let Err(error) = bare_storage::check_pending_operations(&data.path) {
            review.blockers.push(error.to_string());
        }
        if !workspace.is_current() || Registry::read_revision_open(&data)? != revision {
            return Err(stale());
        }
        Ok(review)
    }

    pub fn confirm_workspace_removal(
        &self,
        review: WorkspaceRemovalReview,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        if !review.can_confirm() {
            return Err(blocked(
                review
                    .first_blocker()
                    .unwrap_or_else(|| "Inspection is incomplete.".into()),
            ));
        }
        let data = storage::open_directory(self.data_dir()).map_err(io_error)?;
        if data.path != review.data_path || data.identity != review.data_identity {
            return Err(stale());
        }
        let _lock = Registry::lock_open(&data)?;
        progress("Rechecking the workspace and its registered repositories");
        let (mut registry, bytes) = Registry::read_with_revision_open(&data)?;
        if fingerprint(&bytes) != review.revision {
            return Err(stale());
        }
        check_cancel(cancel)?;
        if review.delete_folder {
            let current = self.review_workspace_removal_cancellable(
                &review.workspace_id,
                &review.folder,
                true,
                cancel,
            )?;
            if current != review {
                if let Some(reason) = current.first_blocker() {
                    return Err(blocked(reason));
                }
                if let Some((row, _)) = current
                    .members
                    .iter()
                    .zip(&review.members)
                    .find(|(now, then)| now != then)
                {
                    return Err(stale().with_context(&row.path.display().to_string()));
                }
                return Err(stale());
            }
            return journal::start(&data, registry, review, cancel, &progress);
        }

        // Unregistering is a single registry replacement. No Git command,
        // directory cleanup or multi-step journal is needed.
        progress("Removing the workspace from Bearforge");
        registry
            .workspaces
            .remove(&review.workspace_id)
            .ok_or_else(stale)?;
        let published = registry.publish_open_rechecked(
            &data,
            || review.verify_before(&data),
            || {
                review.verify_before(&data)?;
                check_cancel(cancel)
            },
        )?;
        if Registry::read_revision_open(&data)? != published {
            return Err(stale());
        }
        Ok(())
    }
}

fn verified_folder(
    path: &Path,
    identity: &DirectoryIdentity,
) -> Result<OpenDirectory, WorkspaceError> {
    verify_workspace_folder(path, identity)
        .map_err(|issue| WorkspaceError::for_path_issue("workspace_changed", issue))
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), WorkspaceError> {
    if cancel.load(Ordering::Acquire) {
        return Err(WorkspaceError::new(
            "workspace_removal_canceled",
            "Workspace removal paused. Check Operations and recovery for a pending deletion.",
        ));
    }
    Ok(())
}

fn stale() -> WorkspaceError {
    WorkspaceError::new(
        "workspace_removal_stale",
        "The workspace, its registered repositories or the reviewed checkout evidence changed. Review removal again.",
    )
}

fn blocked(message: impl Into<String>) -> WorkspaceError {
    WorkspaceError::new("workspace_removal_blocked", message)
}

fn io_error(error: std::io::Error) -> WorkspaceError {
    blocked(format!(
        "Could not verify the folders for workspace removal ({error})."
    ))
}
