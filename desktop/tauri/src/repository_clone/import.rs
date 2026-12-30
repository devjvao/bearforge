use super::{
    CloneJournal, CloneSource, Git, Phase, Record, StorageBinding, conflict, file_error, find_git,
};
use crate::{
    WorkspaceError, WorkspaceStore,
    bare_storage::check_pending_operations,
    connections::ConnectionStore,
    git::RemoteUrl,
    operation_file,
    repository_import::{ImportCatalog, ImportReview, ImportRow},
    state::{Registry, valid_repository_id, valid_uuid as valid_id},
    storage,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportStatus {
    Pending,
    Failed,
    Completed,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRowResult {
    pub repository_id: String,
    pub status: ImportStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub id: String,
    pub rows: Vec<ImportRowResult>,
    pub can_resume: bool,
    pub can_archive: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchRow {
    selection: ImportRow,
    status: ImportStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    // The proposed grant ID is durable before the provider credential is used.
    // Recovery can recognize a published grant even if the app closed during authorization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    requested_grant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completed_identity: Option<storage::DirectoryIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    child: Option<Record>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    version: u32,
    id: String,
    connection: String,
    storage: StorageBinding,
    rows: Vec<BatchRow>,
}

pub(super) fn operation_id(name: &str) -> Option<&str> {
    name.strip_prefix("import-")?
        .strip_suffix(".json")
        .filter(|id| valid_id(id))
}

pub(super) fn pending_advisory_destinations(
    pending: &operation_file::BoundPending<'_>,
    name: &str,
    id: &str,
    root: &storage::OpenDirectory,
) -> Result<Vec<(PathBuf, storage::DirectoryIdentity)>, WorkspaceError> {
    let batch: Batch = pending.read_record(name)?;
    Ok(batch
        .validate(id)?
        .rows
        .into_iter()
        .filter_map(|row| row.child?.pending_advisory_destination(root))
        .collect())
}

pub(crate) fn archive_entries(
    pending: &operation_file::BoundPending<'_>,
    filename: &str,
    id: &str,
    registry: &Registry,
) -> Result<Vec<crate::operation_archive::ArchiveEntry>, WorkspaceError> {
    let batch = pending.read_record::<Batch>(filename)?.validate(id)?;
    if registry.bare_storage.as_ref() != Some(&batch.storage) || !batch.can_archive() {
        return Err(conflict(
            "Storage changed or Git may still be writing. Resume the import before archiving.",
        ));
    }
    let root = batch.storage.open()?;
    batch
        .rows
        .into_iter()
        .map(|row| {
            let staging = row.child.and_then(|child| match child.phase {
                Phase::Cloning { stage, .. } | Phase::Ready { stage } => Some(stage.name),
                Phase::Planned => None,
            });
            let s = row.selection;
            let registered = registry.repository_record(&s.repository_id).is_some();
            crate::operation_archive::ArchiveEntry::observe(
                &root,
                s.repository_id,
                None,
                s.destination,
                staging,
                registered,
            )
        })
        .collect()
}

impl Batch {
    fn can_archive(&self) -> bool {
        self.rows
            .iter()
            .all(|row| row.child.as_ref().is_none_or(Record::can_abandon))
    }

    fn new(review: &ImportReview) -> Self {
        Self {
            version: 1,
            id: Uuid::new_v4().to_string(),
            connection: review.connection_id.clone(),
            storage: review.storage.clone(),
            rows: review
                .rows
                .iter()
                .cloned()
                .map(|selection| BatchRow {
                    selection,
                    status: ImportStatus::Pending,
                    child: None,
                    requested_grant: None,
                    completed_identity: None,
                    error: None,
                })
                .collect(),
        }
    }
    fn check_size(&self) -> Result<(), WorkspaceError> {
        // Leave room for a staged clone checkpoint and an error or grant ID per row.
        let size = serde_json::to_vec(self).map_err(file_error)?.len();
        if 3 * size + 512 * self.rows.len() + 8192 > operation_file::MAX_RECORD as usize {
            return Err(conflict(
                "This selection exceeds the recovery record limit. Import it in smaller batches.",
            ));
        }
        Ok(())
    }

    fn filename(&self) -> String {
        format!("import-{}.json", self.id)
    }
    fn save(&self, data: &Path, initial: bool) -> Result<(), WorkspaceError> {
        operation_file::save(data, &self.filename(), self, initial)
    }
    fn read(path: &Path, id: &str) -> Result<Self, WorkspaceError> {
        let batch: Self = operation_file::read(path)?;
        batch.validate(id)
    }

    fn validate(self, id: &str) -> Result<Self, WorkspaceError> {
        let batch = self;
        let bad = || conflict("The import journal contains invalid fields.");
        if batch.id != id
            || batch.version != 1
            || !valid_id(id)
            || !valid_id(&batch.connection)
            || !batch.storage.folder.is_absolute()
            || batch.rows.is_empty()
        {
            return Err(bad());
        }
        let mut ids = HashSet::new();
        let mut urls = HashSet::new();
        for row in &batch.rows {
            let s = &row.selection;
            if !valid_repository_id(&s.repository_id)
                || !ids.insert(&s.repository_id)
                || !urls.insert(&s.clone_url)
                || !RemoteUrl::parse(&s.clone_url).is_ok_and(|u| u.is_https())
                || s.destination
                    != batch
                        .storage
                        .folder
                        .join(format!("{}.git", s.repository_id))
                || s.grant
                    .as_ref()
                    .is_some_and(|g| g.connection_id != batch.connection || !valid_id(&g.grant_id))
                || row
                    .requested_grant
                    .as_ref()
                    .is_some_and(|g| !valid_id(g) || s.grant.is_some())
                || (row.status == ImportStatus::Completed
                    && (row.child.is_some() || s.grant.is_none()))
                || (row.status == ImportStatus::Completed) != row.completed_identity.is_some()
            {
                return Err(bad());
            }
            if let Some(child) = &row.child {
                child.validate(&child.id)?;
                if child.rebuild.is_some()
                    || child.storage != batch.storage
                    || child.repository_id != s.repository_id
                    || child.source.origin() != s.clone_url
                    || s.grant.is_none()
                    || child.source.grant() != s.grant.as_ref()
                {
                    return Err(bad());
                }
            }
        }
        Ok(batch)
    }
    fn summary(&self) -> ImportResult {
        ImportResult {
            id: self.id.clone(),
            can_archive: self.can_archive(),
            rows: self
                .rows
                .iter()
                .map(|r| ImportRowResult {
                    repository_id: r.selection.repository_id.clone(),
                    status: r.status,
                    error: r.error.clone(),
                })
                .collect(),
            can_resume: self
                .rows
                .iter()
                .any(|r| r.status == ImportStatus::Pending || r.child.is_some()),
            detail: None,
        }
    }

    fn verify_completed(&self, registry: &Registry, git: &Git) -> Result<(), WorkspaceError> {
        for row in &self.rows {
            let Some(expected) = &row.completed_identity else {
                continue;
            };
            let s = &row.selection;
            let bare = storage::open_directory(&s.destination).map_err(file_error)?;
            if &bare.identity != expected
                || registry.repository_origin(&s.repository_id) != Some(s.clone_url.as_str())
                || registry.repository_connection_id(&s.repository_id)
                    != Some(self.connection.as_str())
            {
                return Err(conflict(
                    "A completed import row changed. Restore its registered bare repository before continuing.",
                ));
            }
            registry.verify_repository_identity(&s.repository_id, expected)?;
            git.verify_remote_bare(
                &bare.path,
                &RemoteUrl::parse(&s.clone_url).map_err(conflict)?,
            )
            .map_err(super::git_error)?;
        }
        Ok(())
    }
}

struct RowJournal<'a> {
    batch: &'a mut Batch,
    data: &'a Path,
    index: usize,
    finished: bool,
}
impl CloneJournal for RowJournal<'_> {
    fn save(&mut self, record: &Record) -> Result<(), WorkspaceError> {
        self.batch.rows[self.index].child = Some(record.clone());
        self.batch.save(self.data, false)
    }
    fn finish(&mut self, _: &Record) -> Result<(), WorkspaceError> {
        // Keep the last checkpoint on disk until the result and its removal
        // can be published together, including after successful registration.
        self.finished = true;
        Ok(())
    }
}

impl ImportReview {
    pub(crate) fn check_journal_capacity(&self) -> Result<(), WorkspaceError> {
        Batch::new(self).check_size()
    }
}

impl WorkspaceStore {
    pub fn confirm_import(
        &self,
        review: ImportReview,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<ImportResult, WorkspaceError> {
        super::check_cancel(cancel)?;
        let data = self.data_dir();
        let _lock = Registry::lock(data)?;
        check_pending_operations(data)?;
        let (mut registry, revision) = Registry::read_with_revision(data)?;
        let connections = ConnectionStore::new(data);
        let saved = connections.saved(&review.connection_id).map_err(conflict)?;
        let catalog = ImportCatalog::new(&registry, saved.connection.clone())?;
        review.revalidate(&registry, &revision, &catalog)?;
        for row in &review.rows {
            if saved.binding(&row.clone_url) != row.grant
                || row.reviewed_revocation != Some(saved.revocation(&row.clone_url))
            {
                return Err(conflict("Git access changed. Review the import again."));
            }
        }
        let mut batch = Batch::new(&review);
        batch.check_size()?;
        let git = Git::find().ok_or_else(|| {
            WorkspaceError::new(
                "git_unavailable",
                "Install Git or add it to PATH, then confirm the import again.",
            )
        })?;
        super::check_cancel(cancel)?;
        batch.save(data, true)?;
        self.run_import(
            &mut registry,
            &mut batch,
            Ok(catalog),
            &git,
            cancel,
            &progress,
        )
    }

    pub fn resume_import(
        &self,
        id: &str,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<ImportResult, WorkspaceError> {
        super::check_cancel(cancel)?;
        let data = self.data_dir();
        if !valid_id(id) {
            return Err(conflict("Invalid import identifier."));
        }
        let _lock = Registry::lock(data)?;
        let path = operation_file::only_pending(data, &format!("import-{id}.json"))?;
        let mut batch = Batch::read(&path, id)?;
        let mut registry = Registry::read(data)?;
        let catalog = ConnectionStore::new(data)
            .get(&batch.connection)
            .and_then(|connection| {
                // Old import journals may predate capacity review. Reconcile existing
                // children independently and refuse new transfers if the batch won't fit.
                let outstanding = batch.rows.iter().filter(|row| {
                    row.status == ImportStatus::Pending
                        && registry
                            .repository_origin(&row.selection.repository_id)
                            .is_none()
                });
                registry
                    .check_clone_capacity(outstanding.map(|row| {
                        (
                            row.selection.repository_id.as_str(),
                            row.selection.clone_url.as_str(),
                            Some(connection.id.as_str()),
                        )
                    }))
                    .map_err(|e| e.to_string())?;
                ImportCatalog::new(&registry, connection).map_err(|error| error.to_string())
            });
        let git = find_git()?;
        self.run_import(&mut registry, &mut batch, catalog, &git, cancel, &progress)
    }

    pub fn list_import_operations(&self) -> Result<Vec<ImportResult>, WorkspaceError> {
        let pending = self.data_dir().join("operations/pending");
        match storage::check_directory_chain(&pending) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(file_error(e)),
        }
        let mut records = vec![];
        for entry in fs::read_dir(pending).map_err(file_error)? {
            let entry = entry.map_err(file_error)?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(operation_id) else {
                continue;
            };
            records.push(match Batch::read(&entry.path(), id) {
                Ok(batch) => {
                    // A crash may leave only removal of the finished journal.
                    let mut summary = batch.summary();
                    summary.can_resume = true;
                    summary
                }
                Err(e) => ImportResult {
                    id: id.into(),
                    rows: vec![],
                    can_resume: false,
                    can_archive: false,
                    detail: Some(e.to_string()),
                },
            });
        }
        records.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(records)
    }

    fn run_import(
        &self,
        registry: &mut Registry,
        batch: &mut Batch,
        mut catalog: Result<ImportCatalog, String>,
        git: &Git,
        cancel: &AtomicBool,
        progress: &impl Fn(&str),
    ) -> Result<ImportResult, WorkspaceError> {
        let data = self.data_dir();
        if registry.bare_storage.as_ref() != Some(&batch.storage) {
            return Err(conflict("Restore the storage reviewed for this import."));
        }
        let _storage = batch.storage.open()?;
        batch.verify_completed(registry, git)?;
        // Clone registration is serialized by the root lock. Build the index once
        // and add completed origins as this batch publishes them.
        for index in 0..batch.rows.len() {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let row = &batch.rows[index];
            if row.status != ImportStatus::Pending && row.child.is_none() {
                continue;
            }
            let id = row.selection.repository_id.clone();
            progress(&format!("Importing {id}"));
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let checked = if row.child.is_none() {
                catalog
                    .as_ref()
                    .map_err(|e| conflict(e.clone()))
                    .and_then(|c| c.check_row(registry, &row.selection))
            } else {
                Ok(())
            };
            let result = checked.and_then(|()| {
                self.import_one(registry, batch, index, git, cancel, &|phase| {
                    progress(&format!("{id} · {phase}"))
                })
            });
            let row = &mut batch.rows[index];
            match result {
                Err(e)
                    if matches!(
                        e.code(),
                        "operation_io" | "operation_sync" | "operation_conflict"
                    ) =>
                {
                    return Err(e);
                }
                Ok(()) => {
                    if let Ok(catalog) = &mut catalog {
                        catalog.record_registration(&row.selection.clone_url)?;
                    }
                    row.status = ImportStatus::Completed;
                    row.error = None;
                }
                Err(_) if cancel.load(Ordering::Acquire) => {
                    row.status = ImportStatus::Pending;
                    row.error = None;
                }
                Err(e) => {
                    row.status = ImportStatus::Failed;
                    // A capacity recovery message identifies the repository kept on disk.
                    row.error = Some(if e.code() == "registry_capacity" {
                        e.to_string()
                    } else {
                        e.to_string().chars().take(220).collect()
                    });
                }
            }
            batch.save(data, false)?;
            // Keep at most one unfinished staging/publication checkpoint. Later
            // clean failures are independent and don't discard earlier results.
            if batch.rows[index].child.is_some() {
                break;
            }
        }
        let summary = batch.summary();
        if !summary.can_resume {
            operation_file::only_pending(data, &batch.filename())?;
            operation_file::remove(data, &batch.filename())?;
        }
        Ok(summary)
    }

    fn import_one(
        &self,
        registry: &mut Registry,
        batch: &mut Batch,
        index: usize,
        git: &Git,
        cancel: &AtomicBool,
        progress: &impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        let data = self.data_dir();
        let resuming = batch.rows[index].child.is_some();
        if !resuming {
            let store = ConnectionStore::new(data);
            let row = &batch.rows[index];
            let url = row.selection.clone_url.clone();
            let grant = if let Some(binding) = &row.selection.grant {
                if store
                    .binding_for(&batch.connection, &url)
                    .map_err(conflict)?
                    != *binding
                {
                    return Err(conflict("Git access changed. Review the import again."));
                }
                binding.clone()
            } else if let Some(epoch) = row.selection.reviewed_revocation {
                let requested = match &row.requested_grant {
                    Some(id) => id.clone(),
                    None => {
                        let requested = Uuid::new_v4().to_string();
                        batch.rows[index].requested_grant = Some(requested.clone());
                        batch.save(data, false)?;
                        requested
                    }
                };
                store
                    .authorize_import_grant(&batch.connection, &url, &requested, epoch)
                    .map_err(conflict)?
            } else {
                // Legacy journals did not record revocations. A missing grant
                // could have been explicitly revoked since that import started.
                let current = store.binding_for(&batch.connection, &url).map_err(|_| {
                    conflict("Review this repository again to authorize Git access.")
                })?;
                if row.requested_grant.as_ref() != Some(&current.grant_id) {
                    return Err(conflict("Git access changed. Review the import again."));
                }
                current
            };
            let source = CloneSource::Remote {
                url: RemoteUrl::parse(&url).map_err(conflict)?,
                grant: Some(grant.clone()),
            };
            let row = &mut batch.rows[index];
            row.selection.grant = Some(grant);
            row.requested_grant = None;
            row.child = Some(Record::new(
                row.selection.repository_id.clone(),
                source,
                batch.storage.clone(),
            ));
            batch.save(data, false)?;
        }

        let mut child = batch.rows[index]
            .child
            .clone()
            .expect("checkpoint was saved");
        let mut journal = RowJournal {
            batch,
            data,
            index,
            finished: false,
        };
        let capacity = if resuming {
            super::check_resume_capacity(registry, &child, &mut journal)
        } else {
            Ok(())
        };
        let result = capacity.and_then(|()| {
            self.run_clone(registry, &mut child, git, cancel, progress, &mut journal)
        });
        if result.is_ok() {
            let Phase::Ready { stage } = &child.phase else {
                return Err(conflict(
                    "The imported repository has no verified staging identity.",
                ));
            };
            journal.batch.rows[index].completed_identity = Some(stage.identity.clone());
        }
        if journal.finished || (result.is_err() && matches!(child.phase, Phase::Planned)) {
            journal.batch.rows[index].child = None;
        }
        result
    }
}

#[cfg(test)]
#[path = "import_tests.rs"]
mod tests;
