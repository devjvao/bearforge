use std::{
    io,
    path::{Path, PathBuf},
};

use serde::Serialize;

use super::{
    CloneSourceKind, conflict, file_error,
    journal::{Phase, Record},
};
use crate::{
    WorkspaceError, WorkspaceStore,
    state::{Registry, RepositoryRecord},
    storage::{self, DirectoryIdentity},
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneAbandonDetails {
    pub id: String,
    pub repository_id: String,
    pub source: String,
    pub source_kind: CloneSourceKind,
    pub destination: PathBuf,
    pub destination_present: bool,
    pub staging: Option<PathBuf>,
    pub staging_present: bool,
    pub registered: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub struct CloneAbandonReview {
    record: Record,
    staging: Option<DirectoryIdentity>,
    destination: Option<DirectoryIdentity>,
    registration: Option<RepositoryRecord>,
}

impl CloneAbandonReview {
    fn staging_path(record: &Record) -> Option<PathBuf> {
        match &record.phase {
            Phase::Cloning { stage, .. } | Phase::Ready { stage } => {
                Some(record.storage.folder.join(&stage.name))
            }
            Phase::Planned => None,
        }
    }

    pub fn details(&self) -> CloneAbandonDetails {
        CloneAbandonDetails {
            id: self.record.id.clone(),
            repository_id: self.record.repository_id.clone(),
            source: self.record.source.origin().into_owned(),
            source_kind: self.record.source.kind(),
            destination: self.record.destination(),
            destination_present: self.destination.is_some(),
            staging: Self::staging_path(&self.record),
            staging_present: self.staging.is_some(),
            registered: self.registration.is_some(),
        }
    }

    fn observe(data: &Path, record: Record) -> Result<Self, WorkspaceError> {
        if !record.can_abandon() {
            return Err(conflict(
                "Git may still be writing to staging. Resume this clone to recover into a new staging folder.",
            ));
        }
        let registry = Registry::read(data)?;
        if registry.bare_storage.as_ref() != Some(&record.storage) {
            return Err(conflict(
                "The storage setting has changed since this clone started.",
            ));
        }
        let _storage = record.storage.open()?;
        let registration = registry.repository_record(&record.repository_id).cloned();
        let staging = match Self::staging_path(&record) {
            Some(path) => observed_entry(&path)?,
            None => None,
        };
        let destination = observed_entry(&record.destination())?;
        Ok(Self {
            record,
            staging,
            destination,
            registration,
        })
    }
}

fn observed_entry(path: &Path) -> Result<Option<DirectoryIdentity>, WorkspaceError> {
    match storage::entry_identity(path) {
        Ok(identity) => Ok(Some(identity)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(file_error(error)),
    }
}

impl WorkspaceStore {
    pub fn review_clone_abandon(&self, id: &str) -> Result<CloneAbandonReview, WorkspaceError> {
        let data = self.data_dir();
        CloneAbandonReview::observe(data, Record::for_abandon_review(data, id)?)
    }

    pub fn confirm_clone_abandon(
        &self,
        review: CloneAbandonReview,
    ) -> Result<Vec<PathBuf>, WorkspaceError> {
        let data = self.data_dir();
        let _lock = Registry::lock(data)?;
        let current =
            CloneAbandonReview::observe(data, Record::for_resume(data, &review.record.id)?)?;
        if current != review {
            return Err(conflict(
                "The clone changed after review. Review the pending clone again.",
            ));
        }
        let mut paths = Vec::new();
        if review.staging.is_some() {
            paths.extend(CloneAbandonReview::staging_path(&review.record));
        }
        if review.destination.is_some() {
            paths.push(review.record.destination());
        }
        // Ready may have reached the publication rename just before a crash.
        // Make the observed entries durable before retiring their checkpoint.
        let storage = review.record.storage.open()?;
        storage::sync_directory(&storage.path).map_err(file_error)?;
        review.record.remove(data)?;
        Ok(paths)
    }
}
