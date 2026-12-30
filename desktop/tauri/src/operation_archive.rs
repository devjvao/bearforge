//! Retire a blocked import or Add without undoing any Git or catalog effects.
use std::{
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    WorkspaceError, WorkspaceStore,
    operation_file::{BoundPending, Checkpoint},
    state::{Registry, storage_error, valid_uuid},
    storage::{self, DirectoryIdentity, OpenDirectory},
};

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchiveKind {
    Add,
    Import,
}

impl ArchiveKind {
    fn filename(self, id: &str) -> Result<String, WorkspaceError> {
        if !valid_uuid(id) {
            return Err(stale());
        }
        let prefix = match self {
            Self::Add => "add",
            Self::Import => "import",
        };
        Ok(format!("{prefix}-{id}.json"))
    }
}

#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveEntry {
    pub repository_id: String,
    pub branch: Option<String>,
    pub destination: PathBuf,
    pub present: bool,
    pub staging: Option<PathBuf>,
    pub staging_present: bool,
    pub registered: bool,
    #[serde(skip)]
    identities: [Option<DirectoryIdentity>; 2],
}

impl ArchiveEntry {
    pub(crate) fn observe(
        parent: &OpenDirectory,
        repository_id: String,
        branch: Option<String>,
        destination: PathBuf,
        staging: Option<String>,
        registered: bool,
    ) -> Result<Self, WorkspaceError> {
        let entry = |name: &OsStr| {
            let child = parent.open_child(name);
            parent.verify_location().map_err(storage_error)?;
            match child {
                Ok(directory) => Ok(Some(directory.identity)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(storage_error(e)),
            }
        };
        let target = entry(destination.file_name().ok_or_else(stale)?)?;
        let stage = staging
            .as_deref()
            .map(|s| entry(OsStr::new(s)))
            .transpose()?
            .flatten();
        Ok(Self {
            repository_id,
            branch,
            destination,
            present: target.is_some(),
            staging: staging.map(|name| parent.path.join(name)),
            staging_present: stage.is_some(),
            registered,
            identities: [target, stage],
        })
    }
}

#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationArchiveSummary {
    pub id: String,
    pub kind: ArchiveKind,
    pub archive: PathBuf,
    pub entries: Vec<ArchiveEntry>,
}

#[derive(PartialEq)]
pub struct OperationArchiveReview {
    summary: OperationArchiveSummary,
    data: DirectoryIdentity,
    checkpoint: Checkpoint,
    revision: Vec<u8>,
}

impl OperationArchiveReview {
    pub fn summary(&self) -> &OperationArchiveSummary {
        &self.summary
    }

    fn observe(
        pending: &BoundPending<'_>,
        kind: ArchiveKind,
        id: &str,
    ) -> Result<Self, WorkspaceError> {
        let filename = kind.filename(id)?;
        pending.inspect_only(&filename)?;
        let data = pending.data();
        let (registry, revision) = Registry::read_with_revision_open(data)?;
        let inspect = match kind {
            ArchiveKind::Import => crate::repository_clone::archive_entries,
            ArchiveKind::Add => crate::workspace_add::archive_entries,
        };
        let entries = inspect(pending, &filename, id, &registry)?;
        Ok(Self {
            summary: OperationArchiveSummary {
                id: id.to_owned(),
                kind,
                entries,
                archive: archive_path(&data.path, &filename),
            },
            data: data.identity.clone(),
            checkpoint: pending.reviewed_checkpoint(&filename)?,
            revision,
        })
    }
}

fn archive_path(data: &Path, filename: &str) -> PathBuf {
    data.join("operations/archived").join(filename)
}

fn stale() -> WorkspaceError {
    WorkspaceError::new(
        "operation_conflict",
        "The pending operation changed. Review it again before archiving.",
    )
}

impl WorkspaceStore {
    pub fn review_operation_archive(
        &self,
        kind: ArchiveKind,
        id: &str,
    ) -> Result<OperationArchiveReview, WorkspaceError> {
        let data = storage::open_directory(self.data_dir()).map_err(storage_error)?;
        OperationArchiveReview::observe(&BoundPending::open(&data)?, kind, id)
    }

    pub fn confirm_operation_archive(
        &self,
        review: OperationArchiveReview,
    ) -> Result<PathBuf, WorkspaceError> {
        let data = storage::open_directory(self.data_dir()).map_err(storage_error)?;
        if data.identity != review.data {
            return Err(stale());
        }
        let _lock = Registry::lock_open(&data)?;
        let pending = BoundPending::open(&data)?;
        let recheck = || {
            if OperationArchiveReview::observe(&pending, review.summary.kind, &review.summary.id)?
                != review
            {
                return Err(stale());
            }
            Ok(())
        };
        recheck()?;
        pending.archive(&review.checkpoint, recheck)?;
        Ok(review.summary.archive)
    }
}
