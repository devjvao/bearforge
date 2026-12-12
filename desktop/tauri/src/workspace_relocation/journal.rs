use std::{
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    RecoveryOperation, RecoveryOperationKind, WorkspaceError, WorkspaceStore, operation_file,
    recovery_operation::{fingerprint, pending_ids},
    state::{Registry, valid_uuid},
    storage::{self, DirectoryIdentity, OpenDirectory},
};

use super::{WorkspaceRelocationReview, stale_review, still_matches};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    id: String,
    workspace_id: String,
    data_path: PathBuf,
    data_identity: DirectoryIdentity,
    saved_path: PathBuf,
    destination: PathBuf,
    workspace_identity: DirectoryIdentity,
    before: String,
    after: String,
    members: String,
}

impl WorkspaceStore {
    /// Publish the verified original folder as the workspace's saved location.
    pub fn confirm_workspace_relocation(
        &self,
        review: WorkspaceRelocationReview,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        let data = storage::open_directory(self.data_dir()).map_err(|_| stale_review())?;
        if data.identity != review.data_identity
            || !storage::paths_equal(&data.path, &review.data_path)
        {
            return Err(stale_review());
        }
        let _lock = Registry::lock(&data.path)?;
        self.revalidate_workspace_relocation(&review)?;
        let (mut registry, revision) = Registry::read_with_revision(&data.path)?;
        if revision != review.registry_revision || !still_matches(&data) {
            return Err(stale_review());
        }
        let workspace = registry
            .workspaces
            .get_mut(&review.workspace_id)
            .ok_or_else(stale_review)?;
        let workspace_identity = workspace.identity.clone();
        workspace.folder = review.observed_path.clone();
        let record = Record {
            version: 1,
            id: Uuid::new_v4().to_string(),
            workspace_id: review.workspace_id.clone(),
            data_path: data.path.clone(),
            data_identity: data.identity.clone(),
            saved_path: review.saved_path.clone(),
            destination: review.observed_path.clone(),
            workspace_identity,
            before: fingerprint(&revision),
            after: fingerprint(&registry.encoded()?),
            members: member_fingerprint(&review)?,
        };
        check_cancel(cancel)?;
        operation_file::save(&data.path, &filename(&record.id), &record, true)?;
        self.finish_workspace_relocation(&data, &record, cancel, &progress)
    }

    /// Resume a journaled relocation without repeating a published update.
    pub fn resume_workspace_relocation(
        &self,
        id: &str,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        if !valid_uuid(id) {
            return Err(invalid_record());
        }
        let data = storage::open_directory(self.data_dir()).map_err(|_| stale_review())?;
        let name = filename(id);
        let path = operation_file::inspect_only_pending(&data.path, &name)?;
        let record = Record::read(&path, id)?;
        if data.identity != record.data_identity
            || !storage::paths_equal(&data.path, &record.data_path)
        {
            return Err(stale_review());
        }
        let _lock = Registry::lock(&data.path)?;
        let path = operation_file::only_pending(&data.path, &name)?;
        if Record::read(&path, id)? != record {
            return Err(stale_review());
        }
        self.finish_workspace_relocation(&data, &record, cancel, &progress)
    }

    pub fn list_workspace_relocations(&self) -> Result<Vec<RecoveryOperation>, WorkspaceError> {
        let data = self.data_dir();
        pending_ids(data, RecoveryOperationKind::Relocate).map(|ids| {
            ids.into_iter()
                .map(|id| {
                    let path = data.join("operations/pending").join(filename(&id));
                    match Record::read(&path, &id) {
                        Ok(record) => RecoveryOperation {
                            id,
                            kind: RecoveryOperationKind::Relocate,
                            workspace_id: Some(record.workspace_id),
                            repository_id: None,
                            destination: Some(record.destination),
                            detail: "Relocate the original workspace folder.".into(),
                            can_resume: true,
                        },
                        Err(error) => RecoveryOperation {
                            id,
                            kind: RecoveryOperationKind::Relocate,
                            workspace_id: None,
                            repository_id: None,
                            destination: None,
                            detail: error.to_string(),
                            can_resume: false,
                        },
                    }
                })
                .collect()
        })
    }

    fn finish_workspace_relocation(
        &self,
        data: &OpenDirectory,
        record: &Record,
        cancel: &AtomicBool,
        progress: &impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        let destination =
            storage::open_directory(&record.destination).map_err(|_| stale_review())?;
        if data.identity != record.data_identity
            || !storage::paths_equal(&data.path, &record.data_path)
            || destination.identity != record.workspace_identity
            || !storage::paths_equal(&destination.path, &record.destination)
        {
            return Err(stale_review());
        }
        let (mut registry, bytes) = Registry::read_with_revision(&data.path)?;
        if !record.published(&registry, &bytes)? {
            progress("Applying workspace location");
            check_cancel(cancel)?;
            registry
                .workspaces
                .get_mut(&record.workspace_id)
                .ok_or_else(stale_review)?
                .folder = record.destination.clone();
            if fingerprint(&registry.encoded()?) != record.after {
                return Err(stale_review());
            }
            registry.publish(&data.path, || {
                self.verify_workspace_relocation(data, &destination, record, &record.before)?;
                check_cancel(cancel)
            })?;
        }

        progress("Finalizing workspace relocation");
        check_cancel(cancel)?;
        self.verify_workspace_relocation(data, &destination, record, &record.after)?;
        check_cancel(cancel)?;
        operation_file::remove(&data.path, &filename(&record.id))
    }

    fn verify_workspace_relocation(
        &self,
        data: &OpenDirectory,
        destination: &OpenDirectory,
        record: &Record,
        expected_revision: &str,
    ) -> Result<(), WorkspaceError> {
        let name = filename(&record.id);
        let path = operation_file::inspect_only_pending(&data.path, &name)?;
        if &Record::read(&path, &record.id)? != record {
            return Err(stale_review());
        }
        let review = self.inspect_workspace_relocation(
            &record.workspace_id,
            &destination.path,
            Some((&record.saved_path, &name)),
        )?;
        if !review.can_confirm()
            || review.data_identity != data.identity
            || !storage::paths_equal(&review.data_path, &data.path)
            || fingerprint(&review.registry_revision) != expected_revision
            || member_fingerprint(&review)? != record.members
            || !still_matches(data)
            || !still_matches(destination)
            || &Record::read(&path, &record.id)? != record
        {
            return Err(stale_review());
        }
        Ok(())
    }
}

impl Record {
    fn read(path: &Path, expected_id: &str) -> Result<Self, WorkspaceError> {
        let record: Self = operation_file::read(path)?;
        let safe_path = |path: &Path| {
            path.is_absolute() && !path.components().any(|part| part == Component::ParentDir)
        };
        let digest =
            |value: &str| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit());
        if record.version != 1
            || record.id != expected_id
            || !valid_uuid(&record.id)
            || record.workspace_id.is_empty()
            || !safe_path(&record.data_path)
            || !safe_path(&record.saved_path)
            || !safe_path(&record.destination)
            || storage::paths_equal(&record.saved_path, &record.destination)
            || !digest(&record.before)
            || !digest(&record.after)
            || !digest(&record.members)
            || record.before == record.after
        {
            return Err(invalid_record());
        }
        Ok(record)
    }

    fn published(&self, registry: &Registry, bytes: &[u8]) -> Result<bool, WorkspaceError> {
        let revision = fingerprint(bytes);
        let published = if revision == self.after {
            true
        } else if revision == self.before {
            false
        } else {
            return Err(stale_review());
        };
        let workspace = registry
            .workspaces
            .get(&self.workspace_id)
            .ok_or_else(stale_review)?;
        let path = if published {
            &self.destination
        } else {
            &self.saved_path
        };
        if workspace.identity != self.workspace_identity
            || !storage::paths_equal(&workspace.folder, path)
        {
            return Err(stale_review());
        }
        Ok(published)
    }
}

fn member_fingerprint(review: &WorkspaceRelocationReview) -> Result<String, WorkspaceError> {
    let identities: Vec<_> = review
        .members
        .iter()
        .map(|member| (&member.bare_identity, &member.checkout_identity))
        .collect();
    serde_json::to_vec(&(&review.members, identities))
        .map(|bytes| fingerprint(&bytes))
        .map_err(|_| invalid_record())
}

fn filename(id: &str) -> String {
    format!("relocate-{id}.json")
}

fn invalid_record() -> WorkspaceError {
    WorkspaceError::new(
        "workspace_recovery_record",
        "The workspace relocation record could not be verified. Keep it for inspection.",
    )
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), WorkspaceError> {
    if cancel.load(Ordering::Acquire) {
        return Err(WorkspaceError::new(
            "workspace_recovery_canceled",
            "Workspace relocation was paused. Check Operations and recovery to resume a pending relocation.",
        ));
    }
    Ok(())
}
