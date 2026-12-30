mod https;
pub use https::HttpsCloneOutcome;
mod abandon;
mod import;
pub(crate) use import::archive_entries;
mod journal;
mod rebuild;
use crate::storage::publication;
pub use abandon::{CloneAbandonDetails, CloneAbandonReview};
pub use import::ImportResult;
use rebuild::Rebuild;
mod source;
use source::CloneSource;
pub use source::CloneSourceKind;

use crate::{
    WorkspaceError, WorkspaceStore,
    bare_storage::{StorageBinding, check_pending_operations},
    git::Git,
    state::{Registry, valid_repository_id},
    storage::{self, OpenDirectory},
};
use journal::{Phase, Record, Stage};
use serde::Serialize;
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub(crate) fn pending_advisory_destinations(
    pending: &crate::operation_file::BoundPending<'_>,
    name: &str,
    root: &OpenDirectory,
) -> Result<Vec<(PathBuf, storage::DirectoryIdentity)>, WorkspaceError> {
    if let Some(id) = import::operation_id(name) {
        return import::pending_advisory_destinations(pending, name, id, root);
    }
    let Some(id) = name
        .strip_suffix(".json")
        .filter(|id| crate::state::valid_uuid(id))
    else {
        return Ok(Vec::new());
    };
    let record: Record = pending.read_record(name)?;
    record.validate(id)?;
    Ok(record
        .pending_advisory_destination(root)
        .into_iter()
        .collect())
}

#[derive(Debug)]
pub struct CloneReview {
    repository_id: String,
    source: CloneSource,
    destination: PathBuf,
    storage: StorageBinding,
    registry_revision: Vec<u8>,
    offered_accounts: Option<Vec<crate::connections::CloneAccount>>,
    rebuild: Option<Rebuild>,
}

impl CloneReview {
    pub fn is_rebuild(&self) -> bool {
        self.rebuild.is_some()
    }

    pub fn repository_id(&self) -> &str {
        &self.repository_id
    }
    pub fn source(&self) -> std::borrow::Cow<'_, str> {
        self.source.origin()
    }
    pub fn source_kind(&self) -> CloneSourceKind {
        self.source.kind()
    }
    pub fn connection_id(&self) -> Option<&str> {
        self.source.grant().map(|g| g.connection_id.as_str())
    }
    pub fn destination(&self) -> &Path {
        &self.destination
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneOperation {
    pub id: String,
    pub repository_id: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<CloneSourceKind>,
    pub destination: PathBuf,
    pub detail: String,
    pub can_resume: bool,
    pub can_abandon: bool,
}

impl WorkspaceStore {
    pub fn review_clone(
        &self,
        source: &Path,
        repository_id: &str,
    ) -> Result<CloneReview, WorkspaceError> {
        self.review_source(repository_id, || CloneSource::local(source))
    }

    pub fn review_remote_clone(
        &self,
        url: &str,
        repository_id: &str,
    ) -> Result<CloneReview, WorkspaceError> {
        self.review_source(repository_id, || CloneSource::remote(url))
    }

    pub fn review_connected_clone(
        &self,
        url: &str,
        repository_id: &str,
        connection_id: &str,
    ) -> Result<CloneReview, WorkspaceError> {
        self.review_source(repository_id, || {
            CloneSource::connected(url, connection_id, self.data_dir())
        })
    }

    fn review_source(
        &self,
        repository_id: &str,
        inspect: impl FnOnce() -> Result<CloneSource, WorkspaceError>,
    ) -> Result<CloneReview, WorkspaceError> {
        if !valid_repository_id(repository_id) {
            return Err(conflict(
                "Choose a portable repository ID using 1 to 64 lowercase letters, digits, periods, underscores or hyphens.",
            ));
        }
        let (registry, registry_revision) = Registry::read_with_revision(self.data_dir())?;
        let binding = registry.bare_storage.as_ref().ok_or_else(|| {
            conflict("Choose a bare repository folder under Storage in Settings.")
        })?;
        let storage = binding.open()?;
        check_pending_operations(self.data_dir())?;
        let destination = storage.path.join(format!("{repository_id}.git"));
        if destination_occupied(&registry, repository_id, &destination)? {
            if let Some(name) = destination.file_name()
                && let Ok(directory) = storage.open_child(name)
                && storage::paths_equal(&directory.path, &destination)
                && storage.is_current()
                && Git::find().is_some_and(|git| {
                    git.is_standalone_repository_at(&directory, true, &AtomicBool::new(false))
                        .unwrap_or(false)
                })
                && storage.is_current()
                && directory.is_current()
            {
                return Err(conflict(format!(
                    "Unregistered bare repository at {}. Choose a different repository ID or use Clone → Local folder to copy it to a new managed destination.",
                    directory.path.display()
                )));
            }
            return Err(occupied_destination(&destination));
        }
        let source = inspect()?;
        if !source.valid_for_storage(&storage.path) {
            return Err(conflict("Choose storage outside the source repository."));
        }
        check_capacity(&registry, repository_id, &source)?;
        Ok(CloneReview {
            repository_id: repository_id.to_owned(),
            source,
            destination,
            storage: binding.clone(),
            registry_revision,
            offered_accounts: None,
            rebuild: None,
        })
    }

    pub fn confirm_clone(
        &self,
        review: CloneReview,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        let data = self.data_dir();
        let _lock = Registry::lock(data)?;
        let mut registry = self.checked_clone_registry(&review)?;
        self.start_reviewed_clone(&review, &mut registry, &find_git()?, cancel, &progress)
    }

    fn checked_clone_registry(&self, review: &CloneReview) -> Result<Registry, WorkspaceError> {
        let data = self.data_dir();
        check_pending_operations(data)?;
        let (registry, revision) = Registry::read_with_revision(data)?;
        if revision != review.registry_revision
            || registry.bare_storage.as_ref() != Some(&review.storage)
        {
            return Err(conflict(
                "The registry changed after review. Review the clone again.",
            ));
        }
        let storage = review.storage.open()?;
        if let Some(rebuild) = &review.rebuild {
            let data = storage::open_directory(data).map_err(file_error)?;
            rebuild.verify(&registry, &review.repository_id, &review.source, &data)?;
            rebuild::check_absent(&storage, &review.destination)?;
        } else {
            check_vacancy(&registry, &review.repository_id, &review.destination)?;
        }
        check_capacity(&registry, &review.repository_id, &review.source)?;
        Ok(registry)
    }

    // The caller holds the registry mutation lock throughout execution.
    fn start_reviewed_clone(
        &self,
        review: &CloneReview,
        registry: &mut Registry,
        git: &Git,
        cancel: &AtomicBool,
        progress: &impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        let data = self.data_dir();
        review.source.check_grant(data)?;
        review.source.verify(git)?;
        let mut record = Record::new(
            review.repository_id.clone(),
            review.source.clone(),
            review.storage.clone(),
        );
        record.rebuild.clone_from(&review.rebuild);
        check_cancel(cancel)?;
        record.save(data, true)?;
        self.run_clone(
            registry,
            &mut record,
            git,
            cancel,
            progress,
            &mut SingleJournal(data),
        )
    }

    pub fn list_clone_operations(&self) -> Result<Vec<CloneOperation>, WorkspaceError> {
        journal::list(self.data_dir())
    }

    pub fn resume_clone(
        &self,
        id: &str,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        let data = self.data_dir();
        let _lock = Registry::lock(data)?;
        let mut record = Record::for_resume(data, id)?;
        let mut registry = Registry::read(data)?;
        if registry.bare_storage.as_ref() != Some(&record.storage) {
            return Err(conflict(
                "Restore the storage folder recorded for this clone.",
            ));
        }
        let mut journal = SingleJournal(data);
        check_resume_capacity(&registry, &record, &mut journal)?;
        self.run_clone(
            &mut registry,
            &mut record,
            &find_git()?,
            cancel,
            &progress,
            &mut journal,
        )
    }

    fn run_clone(
        &self,
        registry: &mut Registry,
        record: &mut Record,
        git: &Git,
        cancel: &AtomicBool,
        progress: &impl Fn(&str),
        journal: &mut impl CloneJournal,
    ) -> Result<(), WorkspaceError> {
        let data = self.data_dir();
        let storage = record.storage.open()?;
        let destination = record.destination();
        let app_data = storage::open_directory(data).map_err(file_error)?;
        let already_registered = matches!(&record.phase, Phase::Ready { stage }
            if registry.repository_identity(&record.repository_id) == Some(&stage.identity));
        let rebuilding = record.rebuild.as_ref().filter(|_| !already_registered);
        if let Some(rebuild) = rebuilding {
            rebuild.verify(registry, &record.repository_id, &record.source, &app_data)?;
        }
        let stage = match &record.phase {
            Phase::Ready { stage } => stage.clone(),
            _ => {
                record.check_vacancy(registry, &storage)?;
                prepare_stage(record, data, git, cancel, progress, journal)?
            }
        };
        let source = record.source.origin();
        let connection_id = record
            .source
            .grant()
            .map(|grant| grant.connection_id.as_str());
        let staged = storage.path.join(&stage.name);
        let in_staging = exists(&staged)?;
        let verified = if in_staging {
            record.check_vacancy(registry, &storage)?;
            stage.open(&storage.path)?
        } else {
            let opened = storage::open_directory(&destination).map_err(file_error)?;
            if opened.identity != stage.identity {
                return Err(conflict(
                    "The published folder does not match the verified clone. Restore the original before recovery.",
                ));
            }
            opened
        };
        record
            .source
            .verify_clone(git, &verified.path)
            .map_err(git_error)?;
        let rebuilding = record.rebuild.as_ref().filter(|_| !already_registered);
        let registration = match registry
            .repository_origin(&record.repository_id)
            .filter(|_| rebuilding.is_none())
        {
            Some(origin)
                if origin == source
                    && registry.repository_connection_id(&record.repository_id)
                        == connection_id =>
            {
                registry.verify_repository_identity(&record.repository_id, &verified.identity)?;
                None
            }
            Some(_) => {
                return Err(conflict(
                    "The repository ID is now registered to a different source.",
                ));
            }
            None => {
                let mut next = registry.clone();
                next.register_repository(
                    record.repository_id.clone(),
                    source.into_owned(),
                    verified.identity.clone(),
                    connection_id.map(str::to_owned),
                );
                if let Err(error) = next.encoded() {
                    if error.code() != "registry_capacity" {
                        return Err(error);
                    }
                    // A previous version could publish the clone before checking capacity.
                    // Preserve the verified repository and finish the journal (or batch row).
                    check_cancel(cancel)?;
                    storage::sync_directory(&storage.path).map_err(file_error)?;
                    journal.finish(record)?;
                    return Err(WorkspaceError::new(
                        "registry_capacity",
                        format!(
                            "Verified bare repository preserved at {}. Registration stopped at the catalog's 2 MiB limit.",
                            verified.path.display()
                        ),
                    ));
                }
                Some(next)
            }
        };
        let published = if in_staging {
            progress("Publishing bare repository");
            check_cancel(cancel)?;
            record.storage.open()?;
            record.verify_layout(git, &verified, cancel)?;
            if let Some(rebuild) = rebuilding {
                rebuild.verify(registry, &record.repository_id, &record.source, &app_data)?;
                rebuild::check_absent(&storage, &destination)?;
            }
            drop(verified);
            publication::publish(&staged, &destination, &stage.identity).map_err(file_error)?;
            let published = storage::open_directory(&destination).map_err(file_error)?;
            if published.identity != stage.identity {
                return Err(conflict(
                    "The verified clone was replaced during publication.",
                ));
            }
            record
                .source
                .verify_clone(git, &published.path)
                .map_err(git_error)?;
            published
        } else {
            verified
        };
        storage::sync_directory(&storage.path).map_err(file_error)?;
        progress("Registering bare repository");
        check_cancel(cancel)?;
        if let Some(next) = registration {
            record.verify_layout(git, &published, cancel)?;
            next.publish_open_rechecked(
                &app_data,
                || {
                    record.storage.open()?;
                    let checked = storage::open_directory(&destination).map_err(file_error)?;
                    if checked.identity != published.identity {
                        return Err(conflict("The published clone was replaced."));
                    }
                    Ok(checked)
                },
                || {
                    check_cancel(cancel)?;
                    if let Some(rebuild) = rebuilding {
                        rebuild.verify(
                            registry,
                            &record.repository_id,
                            &record.source,
                            &app_data,
                        )?;
                    }
                    storage.verify_location().map_err(file_error)?;
                    published.verify_location().map_err(file_error)
                },
            )?;
            *registry = next;
        }
        progress("Finishing operation");
        check_cancel(cancel)?;
        journal.finish(record)
    }
}

// A single clone owns its own journal. An import commits the same checkpoints
// inside its row, atomically with the rest of the batch.
trait CloneJournal {
    fn save(&mut self, record: &Record) -> Result<(), WorkspaceError>;
    fn finish(&mut self, record: &Record) -> Result<(), WorkspaceError>;
}
struct SingleJournal<'a>(&'a Path);
impl CloneJournal for SingleJournal<'_> {
    fn save(&mut self, record: &Record) -> Result<(), WorkspaceError> {
        record.save(self.0, false)
    }
    fn finish(&mut self, record: &Record) -> Result<(), WorkspaceError> {
        record.remove(self.0)
    }
}

fn prepare_stage(
    record: &mut Record,
    data: &Path,
    git: &Git,
    cancel: &AtomicBool,
    progress: &impl Fn(&str),
    journal: &mut impl CloneJournal,
) -> Result<Stage, WorkspaceError> {
    let _source = record.source.verify(git)?;
    let storage = &record.storage.folder;
    let stage = match &record.phase {
        Phase::Cloning {
            stage,
            child_running,
        } if exists(&storage.join(&stage.name))? => {
            let old = stage.open(storage)?;
            // A partial fetch or a file added after interruption is not ours
            // to discard. On POSIX a writer can also outlive the desktop.
            if (cfg!(unix) && *child_running) || !crate::workspace::is_empty(&old.path)? {
                progress(&format!(
                    "Retaining interrupted staging at {}",
                    old.path.display()
                ));
                drop(old);
                record.begin_staging(journal)?
            } else {
                stage.clone()
            }
        }
        _ => record.begin_staging(journal)?,
    };
    let staged = stage.open(&record.storage.folder)?;
    progress("Cloning into staging");
    check_cancel(cancel)?;
    staged.verify_location().map_err(file_error)?;
    record.phase = Phase::Cloning {
        stage: stage.clone(),
        child_running: true,
    };
    journal.save(record)?;
    let scoped = git.with_grant(data, record.source.grant());
    let cloned = record.source.clone_into(&scoped, &staged.path, cancel);
    record.phase = Phase::Cloning {
        stage: stage.clone(),
        child_running: false,
    };
    journal.save(record)?;
    if let Err(error) = cloned {
        check_cancel(cancel)?;
        drop(staged);
        if record.source.kind() == CloneSourceKind::Remote {
            finish_empty_remote_failure(record, journal, &stage)?;
        }
        return Err(git_error(error));
    }
    let layout = git
        .clone_layout_fingerprint(&staged.path, cancel)
        .map_err(git_error)?;
    progress("Verifying staged clone");
    stage.open(&record.storage.folder)?;
    record
        .source
        .verify_clone(git, &staged.path)
        .map_err(git_error)?;
    record.layout = Some(layout);
    record.phase = Phase::Ready {
        stage: stage.clone(),
    };
    journal.save(record)?;
    check_cancel(cancel)?;
    Ok(stage)
}

// Git ordinarily rolls back a refused transfer. Once the child has exited,
// leave the user free to correct the URL if there is nothing to recover.
fn finish_empty_remote_failure(
    record: &Record,
    journal: &mut impl CloneJournal,
    stage: &Stage,
) -> Result<(), WorkspaceError> {
    let storage = record.storage.open()?;
    let path = storage.path.join(&stage.name);
    if exists(&record.destination())? {
        return Ok(());
    }
    if exists(&path)? {
        let original = stage.open(&storage.path)?;
        if !crate::workspace::is_empty(&original.path)? {
            return Ok(());
        }
        drop(original);
        // Move exclusively by the reviewed identity before removing anything.
        // remove_dir also refuses a concurrent write into the empty directory.
        let discarded = storage
            .path
            .join(format!(".bearforge-empty-{}", uuid::Uuid::new_v4()));
        publication::publish(&path, &discarded, &stage.identity).map_err(file_error)?;
        fs::remove_dir(&discarded).map_err(file_error)?;
    }
    journal.finish(record)
}

fn find_git() -> Result<Git, WorkspaceError> {
    Git::find().ok_or_else(|| WorkspaceError::new("git_unavailable", "Git is unavailable on PATH."))
}

fn check_capacity(
    registry: &Registry,
    id: &str,
    source: &CloneSource,
) -> Result<(), WorkspaceError> {
    registry.check_clone_capacity([(
        id,
        source.origin().as_ref(),
        source.grant().map(|grant| grant.connection_id.as_str()),
    )])
}

fn check_resume_capacity(
    registry: &Registry,
    record: &Record,
    journal: &mut impl CloneJournal,
) -> Result<(), WorkspaceError> {
    if matches!(record.phase, Phase::Ready { .. }) {
        // A verified clone may already be published or registered. Reconcile it in run_clone.
        return Ok(());
    }
    let Err(error) = check_capacity(registry, &record.repository_id, &record.source) else {
        return Ok(());
    };
    if error.code() != "registry_capacity" {
        return Err(error);
    }
    let storage = record.storage.open()?;
    record.check_vacancy(registry, &storage)?;
    let mut error = error;
    if let Phase::Cloning { stage, .. } = &record.phase
        && exists(&storage.path.join(&stage.name))?
    {
        let original = stage.open(&storage.path)?;
        storage::sync_directory(&storage.path).map_err(file_error)?;
        error = WorkspaceError::new(
            "registry_capacity",
            format!(
                "Interrupted clone staging preserved at {}. Registration stopped at the catalog's 2 MiB limit.",
                original.path.display()
            ),
        );
    }
    journal.finish(record)?;
    Err(error)
}

impl Record {
    fn verify_layout(
        &self,
        git: &Git,
        directory: &OpenDirectory,
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        directory.verify_location().map_err(file_error)?;
        if !git
            .managed_origin_matches_at(directory, &self.source.origin(), cancel)
            .map_err(git_error)?
        {
            return Err(conflict(
                "The clone origin changed. Restore the reviewed origin before continuing.",
            ));
        }
        if let Some(expected) = &self.layout {
            let actual = git.clone_layout_fingerprint(&directory.path, cancel);
            check_cancel(cancel)?;
            if actual.map_err(git_error)? != *expected {
                return Err(conflict(
                    "The verified clone's refs, HEAD or upstream configuration changed. Preserve the directory and review the pending operation.",
                ));
            }
        }
        directory.verify_location().map_err(file_error)
    }

    fn check_vacancy(
        &self,
        registry: &Registry,
        storage: &OpenDirectory,
    ) -> Result<(), WorkspaceError> {
        if self.rebuild.is_some() {
            return rebuild::check_absent(storage, &self.destination());
        }
        check_vacancy(registry, &self.repository_id, &self.destination())
    }
}

fn check_vacancy(registry: &Registry, id: &str, destination: &Path) -> Result<(), WorkspaceError> {
    if destination_occupied(registry, id, destination)? {
        return Err(occupied_destination(destination));
    }
    Ok(())
}

fn destination_occupied(
    registry: &Registry,
    id: &str,
    destination: &Path,
) -> Result<bool, WorkspaceError> {
    if registry.repository_origin(id).is_some() {
        return Err(conflict("A repository with this ID is already registered."));
    }
    exists(destination)
}

fn occupied_destination(path: &Path) -> WorkspaceError {
    conflict(format!(
        "The bare clone destination is already occupied at {}. Choose a different repository ID and review again.",
        path.display()
    ))
}

fn exists(path: &Path) -> Result<bool, WorkspaceError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(file_error(e)),
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), WorkspaceError> {
    if cancel.load(Ordering::Acquire) {
        return Err(WorkspaceError::new(
            "clone_cancelled",
            "The clone was interrupted. Check Operations and recovery for pending work.",
        ));
    }
    Ok(())
}

fn conflict(message: impl Into<String>) -> WorkspaceError {
    WorkspaceError::new("clone_conflict", message)
}
fn file_error(error: impl fmt::Display) -> WorkspaceError {
    WorkspaceError::new(
        "clone_io",
        format!("Could not access the clone or operation record ({error})."),
    )
}
fn git_error(message: String) -> WorkspaceError {
    WorkspaceError::new("clone_git", message)
}
