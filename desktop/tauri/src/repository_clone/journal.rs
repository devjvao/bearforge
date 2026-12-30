use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{CloneJournal, CloneOperation, CloneSource, conflict, file_error};
use crate::{
    WorkspaceError,
    bare_storage::StorageBinding,
    operation_file,
    state::{valid_repository_id, valid_uuid as valid_id},
    storage::{self, DirectoryIdentity, OpenDirectory},
};

const STAGE_PREFIX: &str = ".bearforge-clone-";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    version: u32,
    pub id: String,
    pub repository_id: String,
    pub source: CloneSource,
    pub storage: StorageBinding,
    pub phase: Phase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebuild: Option<super::Rebuild>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Phase {
    Planned,
    Cloning { stage: Stage, child_running: bool },
    Ready { stage: Stage },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Stage {
    pub name: String,
    pub identity: DirectoryIdentity,
}

impl Stage {
    pub fn open(&self, storage: &Path) -> Result<OpenDirectory, WorkspaceError> {
        let dir = storage::open_directory(&storage.join(&self.name)).map_err(file_error)?;
        if dir.identity != self.identity {
            return Err(conflict(
                "The staging folder was replaced. Restore the original staging folder to recover.",
            ));
        }
        Ok(dir)
    }
}

impl Record {
    pub fn new(repository_id: String, source: CloneSource, storage: StorageBinding) -> Self {
        Self {
            version: 1,
            id: Uuid::new_v4().to_string(),
            repository_id,
            source,
            storage,
            phase: Phase::Planned,
            rebuild: None,
            layout: None,
        }
    }

    pub fn destination(&self) -> PathBuf {
        self.storage
            .folder
            .join(format!("{}.git", self.repository_id))
    }

    pub(super) fn pending_advisory_destination(
        &self,
        root: &OpenDirectory,
    ) -> Option<(PathBuf, DirectoryIdentity)> {
        let Phase::Ready { stage } = &self.phase else {
            return None;
        };
        (self.storage.identity == root.identity
            && storage::paths_equal(&self.storage.folder, &root.path))
        .then(|| (self.destination(), stage.identity.clone()))
    }

    pub fn save(&self, data: &Path, initial: bool) -> Result<(), WorkspaceError> {
        operation_file::save(data, &format!("{}.json", self.id), self, initial)
    }

    pub fn begin_staging(
        &mut self,
        journal: &mut impl CloneJournal,
    ) -> Result<Stage, WorkspaceError> {
        // If power is lost before the identity is journaled, this unique directory
        // can contain no Git effects. A later attempt uses a fresh empty directory.
        let dir = tempfile::Builder::new()
            .prefix(&format!("{STAGE_PREFIX}{}-", self.id))
            .tempdir_in(&self.storage.folder)
            .map_err(file_error)?;
        let opened = storage::open_directory(dir.path()).map_err(file_error)?;
        let stage = Stage {
            name: dir
                .path()
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| conflict("Invalid staging folder name."))?
                .to_owned(),
            identity: opened.identity,
        };
        self.phase = Phase::Cloning {
            stage: stage.clone(),
            child_running: false,
        };
        operation_file::retain_for_checkpoint(dir, || journal.save(self))?;
        Ok(stage)
    }

    pub fn remove(&self, data: &Path) -> Result<(), WorkspaceError> {
        operation_file::remove(data, &format!("{}.json", self.id))
    }

    fn read(path: &Path, id: &str) -> Result<Self, WorkspaceError> {
        if !valid_id(id) {
            return Err(conflict("Unrecognized operation identifier."));
        }
        let record: Self = operation_file::read(path)?;
        record.validate(id)?;
        Ok(record)
    }

    pub fn validate(&self, id: &str) -> Result<(), WorkspaceError> {
        let record = self;
        let stage_valid = match &record.phase {
            Phase::Planned => true,
            Phase::Cloning { stage, .. } | Phase::Ready { stage } => stage
                .name
                .strip_prefix(&format!("{STAGE_PREFIX}{id}-"))
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric())),
        };
        if !valid_id(id)
            || record.version != 1
            || record.id != id
            || !valid_repository_id(&record.repository_id)
            || !stage_valid
            || record.layout.as_ref().is_some_and(|digest| {
                !matches!(record.phase, Phase::Ready { .. })
                    || digest.len() != 64
                    || !digest.bytes().all(|b| b.is_ascii_hexdigit())
            })
            || !record.storage.folder.is_absolute()
            || !record.source.valid_for_storage(&record.storage.folder)
        {
            return Err(conflict(
                "The saved clone operation has invalid or unsupported fields.",
            ));
        }
        Ok(())
    }

    pub fn for_resume(data: &Path, id: &str) -> Result<Self, WorkspaceError> {
        if !valid_id(id) {
            return Err(conflict("Unrecognized operation identifier."));
        }
        let path = operation_file::only_pending(data, &format!("{id}.json"))?;
        Self::read(&path, id)
    }

    pub fn for_abandon_review(data: &Path, id: &str) -> Result<Self, WorkspaceError> {
        if !valid_id(id) {
            return Err(conflict("Unrecognized operation identifier."));
        }
        let path = operation_file::inspect_only_pending(data, &format!("{id}.json"))?;
        Self::read(&path, id)
    }

    pub fn can_abandon(&self) -> bool {
        // Windows Git descendants belong to a kill-on-close job. On POSIX a
        // crash can release the mutation lock while Git still writes to staging.
        !(cfg!(unix)
            && matches!(
                self.phase,
                Phase::Cloning {
                    child_running: true,
                    ..
                }
            ))
    }

    fn summary(&self) -> CloneOperation {
        let detail = match self.phase {
            Phase::Planned => "Clone requested. Staging has not completed.",
            Phase::Cloning { .. } if !self.can_abandon() => {
                "Git may still be writing to the interrupted staging folder. Resume uses a new staging folder."
            }
            Phase::Cloning { .. } => {
                "The clone was interrupted during staging. Resume to retry the clone."
            }
            Phase::Ready { .. } => "Clone verified. Resume to check publication and registration.",
        };
        CloneOperation {
            id: self.id.clone(),
            repository_id: self.repository_id.clone(),
            source: self.source.origin().into_owned(),
            source_kind: Some(self.source.kind()),
            destination: self.destination(),
            detail: detail.to_owned(),
            can_resume: true,
            can_abandon: self.can_abandon(),
        }
    }
}

pub(super) fn list(data: &Path) -> Result<Vec<CloneOperation>, WorkspaceError> {
    let pending = data.join("operations/pending");
    match storage::check_directory_chain(&pending) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(file_error(e)),
    }
    let mut result = Vec::new();
    for entry in fs::read_dir(&pending).map_err(file_error)? {
        let entry = entry.map_err(file_error)?;
        let filename = entry.file_name();
        let name = filename.to_string_lossy();
        if crate::workspace_add::operation_filename(&name)
            || crate::recovery_operation::operation_filename(&name)
            || super::import::operation_id(&name).is_some()
        {
            continue;
        }
        let record = name
            .strip_suffix(".json")
            .ok_or_else(|| conflict("Unrecognized operation record."))
            .and_then(|id| Record::read(&entry.path(), id));
        result.push(match record {
            Ok(record) => record.summary(),
            Err(err) => CloneOperation {
                id: name.to_string(),
                repository_id: String::new(),
                source: String::new(),
                source_kind: None,
                destination: PathBuf::new(),
                detail: err.to_string(),
                can_resume: false,
                can_abandon: false,
            },
        });
    }
    result.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(result)
}
