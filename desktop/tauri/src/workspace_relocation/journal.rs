use std::{
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    RecoveryOperation, RecoveryOperationKind, WorkspaceError, WorkspaceStore,
    operation_file::{self, BoundPending},
    recovery_operation::{fingerprint, pending_ids},
    state::{Registry, valid_uuid},
    storage::{self, DirectoryIdentity, OpenDirectory},
};

use super::{
    RelocationMemberDirectory, WorkspaceRelocationReview, check_cancel,
    relocation_members_still_match, stale_review, still_matches,
};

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
        let _lock = Registry::lock_open(&data)?;
        progress("Rechecking the reviewed workspace");
        self.revalidate_workspace_relocation_cancellable(&review, cancel)?;
        let (mut registry, revision) = Registry::read_with_revision_open(&data)?;
        if revision != review.registry_revision || !still_matches(&data) {
            return Err(stale_review());
        }
        let workspace = registry
            .workspaces
            .get_mut(&review.workspace_id)
            .ok_or_else(stale_review)?;
        let workspace_identity = workspace.identity.clone();
        workspace.folder = review.observed_path.clone();
        let id = Uuid::new_v4().to_string();
        let record = Record {
            version: 1,
            id: id.clone(),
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
        let record = Record::validate(record, &id)?;
        let pending = BoundPending::create(&data)?;
        pending.save(&filename(&record.id), &record, true)?;
        self.finish_workspace_relocation(&data, &pending, &record, cancel, &progress)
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
        let pending = BoundPending::open(&data)?;
        pending.inspect_only(&name)?;
        let record = Record::read_bound(&pending, id)?;
        if !record.matches_data(&data) {
            return Err(stale_review());
        }
        let _lock = Registry::lock_open(&data)?;
        pending.sync_for_replay(&name)?;
        if Record::read_bound(&pending, id)? != record {
            return Err(stale_review());
        }
        self.finish_workspace_relocation(&data, &pending, &record, cancel, &progress)
    }

    pub fn list_workspace_relocations(&self) -> Result<Vec<RecoveryOperation>, WorkspaceError> {
        let data = self.data_dir();
        pending_ids(data, RecoveryOperationKind::Relocate).map(|ids| {
            let active_data = storage::open_directory(data).ok();
            ids.into_iter()
                .map(|id| {
                    let path = data.join("operations/pending").join(filename(&id));
                    match Record::read(&path, &id) {
                        Ok(record) => {
                            let can_resume = active_data
                                .as_ref()
                                .is_some_and(|directory| record.matches_data(directory));
                            let detail = if can_resume {
                                "Relocate the original workspace folder."
                            } else {
                                "Resume this relocation with its original application data. Keep this record for inspection."
                            };
                            RecoveryOperation {
                                id,
                                kind: RecoveryOperationKind::Relocate,
                                workspace_id: Some(record.workspace_id),
                                repository_id: None,
                                destination: Some(record.destination),
                                detail: detail.into(),
                                can_resume,
                            }
                        }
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
        pending: &BoundPending<'_>,
        record: &Record,
        cancel: &AtomicBool,
        progress: &impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        let destination =
            storage::open_directory(&record.destination).map_err(|_| stale_review())?;
        if !record.matches_data(data)
            || destination.identity != record.workspace_identity
            || !storage::paths_equal(&destination.path, &record.destination)
        {
            return Err(stale_review());
        }
        let (mut registry, bytes) = Registry::read_with_revision_open(data)?;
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
            registry.publish_open(data, || {
                let member_directories = self.verify_unpublished_relocation(
                    data,
                    pending,
                    &destination,
                    record,
                    cancel,
                )?;
                check_cancel(cancel)?;
                Ok(member_directories)
            })?;
        }

        progress("Finalizing workspace relocation");
        check_cancel(cancel)?;
        // The published registry revision proves that the relocation took
        // effect. Git may have advanced since then, including in a different
        // worktree of a repository in the relocated workspace.
        let (published_registry, published_bytes) = Registry::read_with_revision_open(data)?;
        let name = filename(&record.id);
        pending.inspect_only(&name)?;
        if !record.published(&published_registry, &published_bytes)?
            || &Record::read_bound(pending, &record.id)? != record
            || !still_matches(data)
            || !still_matches(&destination)
        {
            return Err(stale_review());
        }
        check_cancel(cancel)?;
        pending.remove(&name)
    }

    fn verify_unpublished_relocation(
        &self,
        data: &OpenDirectory,
        pending: &BoundPending<'_>,
        destination: &OpenDirectory,
        record: &Record,
        cancel: &AtomicBool,
    ) -> Result<Vec<RelocationMemberDirectory>, WorkspaceError> {
        let name = filename(&record.id);
        pending.inspect_only(&name)?;
        if &Record::read_bound(pending, &record.id)? != record {
            return Err(stale_review());
        }
        let inspection = self.inspect_workspace_relocation(
            &record.workspace_id,
            &destination.path,
            Some((&record.saved_path, &name)),
            cancel,
        )?;
        let review = &inspection.review;
        if !review.can_confirm()
            || review.data_identity != data.identity
            || !storage::paths_equal(&review.data_path, &data.path)
            || fingerprint(&review.registry_revision) != record.before
            || member_fingerprint(review)? != record.members
            || !still_matches(data)
            || !still_matches(destination)
            || &Record::read_bound(pending, &record.id)? != record
            || fingerprint(&Registry::read_with_revision_open(data)?.1) != record.before
            || !relocation_members_still_match(&inspection.member_directories, cancel)?
        {
            return Err(stale_review());
        }
        Ok(inspection.member_directories)
    }
}

impl Record {
    fn matches_data(&self, data: &OpenDirectory) -> bool {
        data.identity == self.data_identity && storage::paths_equal(&data.path, &self.data_path)
    }

    fn read(path: &Path, expected_id: &str) -> Result<Self, WorkspaceError> {
        Self::validate(operation_file::read(path)?, expected_id)
    }

    fn read_bound(pending: &BoundPending<'_>, expected_id: &str) -> Result<Self, WorkspaceError> {
        Self::validate(pending.read_record(&filename(expected_id))?, expected_id)
    }

    fn validate(record: Self, expected_id: &str) -> Result<Self, WorkspaceError> {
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
            // Filesystem aliasing is checked through the reviewed paths. A
            // case-only spelling change can be a real relocation.
            || record.saved_path == record.destination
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
        if workspace.identity != self.workspace_identity || &workspace.folder != path {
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn case_only_destination_is_a_valid_relocation_record() {
        let id = Uuid::new_v4().to_string();
        let identity = DirectoryIdentity {
            volume: 1,
            file: 2,
            created: 0,
        };
        let record = Record {
            version: 1,
            id: id.clone(),
            workspace_id: "workspace".into(),
            data_path: PathBuf::from(r"C:\data"),
            data_identity: identity.clone(),
            saved_path: PathBuf::from(r"C:\workspaces\saved"),
            destination: PathBuf::from(r"C:\workspaces\Saved"),
            workspace_identity: identity,
            before: fingerprint(b"before"),
            after: fingerprint(b"after"),
            members: fingerprint(b"members"),
        };
        assert!(Record::validate(record, &id).is_ok());
    }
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
