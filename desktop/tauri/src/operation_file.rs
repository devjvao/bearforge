use crate::{WorkspaceError, storage};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    cell::RefCell,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub(crate) const MAX_RECORD: u64 = 1024 * 1024;

/// Keeps the application and journal directories verified while a repair runs.
pub(crate) struct BoundPending<'a> {
    data: &'a storage::OpenDirectory,
    operations: storage::OpenDirectory,
    pending: storage::OpenDirectory,
    checkpoint: RefCell<Option<Checkpoint>>,
}

#[derive(Clone, PartialEq)]
pub(crate) struct Checkpoint {
    filename: String,
    identity: storage::DirectoryIdentity,
    bytes: Vec<u8>,
}

impl<'a> BoundPending<'a> {
    pub(crate) fn data(&self) -> &storage::OpenDirectory {
        self.data
    }

    pub(crate) fn create(data: &'a storage::OpenDirectory) -> Result<Self, WorkspaceError> {
        data.verify_location().map_err(file_error)?;
        let operations = data
            .ensure_child(OsStr::new("operations"))
            .map_err(file_error)?;
        sync_journal_directory(data).map_err(file_error)?;
        let pending = operations
            .ensure_child(OsStr::new("pending"))
            .map_err(file_error)?;
        sync_journal_directory(&operations).map_err(file_error)?;
        let bound = Self {
            data,
            operations,
            pending,
            checkpoint: RefCell::default(),
        };
        bound.verify_location()?;
        Ok(bound)
    }

    pub(crate) fn open(data: &'a storage::OpenDirectory) -> Result<Self, WorkspaceError> {
        Self::open_if_exists(data)?
            .ok_or_else(|| file_error(io::Error::from(io::ErrorKind::NotFound)))
    }

    pub(crate) fn open_if_exists(
        data: &'a storage::OpenDirectory,
    ) -> Result<Option<Self>, WorkspaceError> {
        let operations = data.open_child(OsStr::new("operations"));
        data.verify_location().map_err(file_error)?;
        let operations = match operations {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result.map_err(file_error)?,
        };
        let pending = operations.open_child(OsStr::new("pending"));
        data.verify_location().map_err(file_error)?;
        operations.verify_location().map_err(file_error)?;
        let pending = match pending {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result.map_err(file_error)?,
        };
        let bound = Self {
            data,
            operations,
            pending,
            checkpoint: RefCell::default(),
        };
        bound.verify_location()?;
        Ok(Some(bound))
    }

    pub(crate) fn verify_location(&self) -> Result<(), WorkspaceError> {
        for directory in [self.data, &self.operations, &self.pending] {
            directory.verify_location().map_err(file_error)?;
        }
        Ok(())
    }

    pub(crate) fn entry_names(
        &self,
    ) -> Result<impl Iterator<Item = io::Result<std::ffi::OsString>> + use<>, WorkspaceError> {
        self.verify_location()?;
        self.pending.entry_names().map_err(file_error)
    }

    pub(crate) fn inspect_only(&self, filename: &str) -> Result<(), WorkspaceError> {
        self.verify_location()?;
        if self
            .pending
            .has_other_entry(OsStr::new(filename))
            .map_err(file_error)?
        {
            return Err(conflict(
                "Another pending record also needs inspection. Review Operations and recovery.",
            ));
        }
        Ok(())
    }

    pub(crate) fn sync_for_replay(&self, filename: &str) -> Result<(), WorkspaceError> {
        self.inspect_only(filename)?;
        sync_journal_directory(&self.pending).map_err(file_error)?;
        sync_journal_directory(&self.operations).map_err(file_error)?;
        sync_journal_directory(self.data).map_err(file_error)
    }

    pub(crate) fn read_record<T: DeserializeOwned>(
        &self,
        filename: &str,
    ) -> Result<T, WorkspaceError> {
        let current = self.observe_checkpoint(filename)?;
        let record = decode_record(&current.bytes)?;
        let mut checkpoint = self.checkpoint.borrow_mut();
        if let Some(previous) = checkpoint
            .as_ref()
            .filter(|entry| entry.filename == filename)
            && previous != &current
        {
            return Err(checkpoint_changed());
        }
        *checkpoint = Some(current);
        Ok(record)
    }

    fn observe_checkpoint(&self, filename: &str) -> Result<Checkpoint, WorkspaceError> {
        self.verify_location()?;
        let file = self
            .pending
            .open_regular_file(OsStr::new(filename))
            .map_err(file_error)?;
        let identity = storage::opened_file_identity(&file).map_err(file_error)?;
        let bytes = record_bytes(&file)?;
        let current = self
            .pending
            .open_regular_file(OsStr::new(filename))
            .map_err(file_error)?;
        if storage::opened_file_identity(&current).map_err(file_error)? != identity {
            return Err(checkpoint_changed());
        }
        self.verify_location()?;
        Ok(Checkpoint {
            filename: filename.to_owned(),
            identity,
            bytes,
        })
    }

    fn verify_checkpoint(&self, filename: &str) -> Result<(), WorkspaceError> {
        let current = self.observe_checkpoint(filename)?;
        if self.checkpoint.borrow().as_ref() != Some(&current) {
            return Err(checkpoint_changed());
        }
        Ok(())
    }

    pub(crate) fn reviewed_checkpoint(&self, filename: &str) -> Result<Checkpoint, WorkspaceError> {
        self.inspect_only(filename)?;
        let current = self.observe_checkpoint(filename)?;
        if self.checkpoint.borrow().as_ref() != Some(&current) {
            return Err(checkpoint_changed());
        }
        Ok(current)
    }

    /// Publish the exact reviewed bytes outside pending before retiring the
    /// checkpoint. A crash between these steps can leave both names in place.
    pub(crate) fn archive(
        &self,
        reviewed: &Checkpoint,
        recheck: impl Fn() -> Result<(), WorkspaceError>,
    ) -> Result<(), WorkspaceError> {
        let filename = &reviewed.filename;
        let name = OsStr::new(filename);
        self.sync_for_replay(filename)?;
        if self.reviewed_checkpoint(filename)? != *reviewed {
            return Err(checkpoint_changed());
        }
        let archived = self
            .operations
            .ensure_child(OsStr::new("archived"))
            .map_err(file_error)?;
        sync_journal_directory(&self.operations).map_err(file_error)?;
        if !archived.has_entry(name).map_err(file_error)? {
            let mut stage =
                storage::bound_file::StagedFile::new(&self.operations).map_err(file_error)?;
            stage
                .file_mut()
                .write_all(&reviewed.bytes)
                .map_err(file_error)?;
            stage.file_mut().sync_all().map_err(file_error)?;
            stage.publish_when(
                &archived,
                name,
                true,
                || {
                    self.verify_checkpoint(filename)?;
                    recheck()
                },
                file_error,
            )?;
        }
        sync_journal_directory(&archived).map_err(sync_error)?;
        sync_journal_directory(&self.operations).map_err(sync_error)?;
        let saved = archived.open_regular_file(name).map_err(file_error)?;
        if record_bytes(&saved)? != reviewed.bytes {
            return Err(conflict(
                "Another archive already uses this name. Both records have been kept.",
            ));
        }
        recheck()?;
        archived.verify_location().map_err(file_error)?;
        let current = archived.open_regular_file(name).map_err(file_error)?;
        if storage::opened_file_identity(&saved).map_err(file_error)?
            != storage::opened_file_identity(&current).map_err(file_error)?
            || record_bytes(&current)? != reviewed.bytes
        {
            return Err(checkpoint_changed());
        }
        self.remove(filename)
    }

    pub(crate) fn has_exact_checkpoint(&self, filename: &str) -> Result<bool, WorkspaceError> {
        self.inspect_only(filename)?;
        if self.checkpoint.borrow().is_some() {
            self.verify_checkpoint(filename)?;
            return Ok(true);
        }
        let present = self.pending.has_entry(OsStr::new(filename));
        self.verify_location()?;
        if present.map_err(file_error)? {
            return Err(checkpoint_changed());
        }
        Ok(false)
    }

    pub(crate) fn save(
        &self,
        filename: &str,
        record: &impl Serialize,
        initial: bool,
    ) -> Result<(), WorkspaceError> {
        self.inspect_only(filename)?;
        // Stage outside pending so an incomplete write cannot be mistaken for
        // a repair record. Both directories stay bound until the sync completes.
        let mut stage =
            storage::bound_file::StagedFile::new(&self.operations).map_err(file_error)?;
        let bytes = serde_json::to_vec(record).map_err(file_error)?;
        if bytes.len() as u64 > MAX_RECORD {
            return Err(conflict("The operation record is too large."));
        }
        let file = stage.file_mut();
        file.write_all(&bytes).map_err(file_error)?;
        file.sync_all().map_err(file_error)?;
        let identity = storage::opened_file_identity(file).map_err(file_error)?;
        let name = OsStr::new(filename);
        stage.publish_when(
            &self.pending,
            name,
            initial,
            || {
                self.inspect_only(filename)?;
                if !initial {
                    self.verify_checkpoint(filename)?;
                }
                Ok(())
            },
            file_error,
        )?;
        self.checkpoint.replace(Some(Checkpoint {
            filename: filename.to_owned(),
            identity,
            bytes,
        }));
        sync_journal_directory(&self.pending).map_err(sync_error)?;
        sync_journal_directory(&self.operations).map_err(sync_error)
    }

    pub(crate) fn remove(&self, filename: &str) -> Result<(), WorkspaceError> {
        // The registry update may already have been renamed on a prior run.
        sync_journal_directory(self.data).map_err(file_error)?;
        self.inspect_only(filename)?;
        let name = OsStr::new(filename);
        self.verify_checkpoint(filename)?;
        self.pending.unlink_entry(name).map_err(file_error)?;
        self.checkpoint.replace(None);
        sync_journal_directory(&self.pending).map_err(file_error)
    }
}

fn sync_journal_directory(directory: &storage::OpenDirectory) -> io::Result<()> {
    #[cfg(unix)]
    return directory.sync_entries();
    #[cfg(windows)]
    return directory.open_flush_handle()?.sync_all();
}

fn checkpoint_changed() -> WorkspaceError {
    conflict("The pending operation checkpoint changed. Keep it for inspection.")
}

fn file_error(error: impl std::fmt::Display) -> WorkspaceError {
    WorkspaceError::new(
        "operation_io",
        format!("Could not access the operation record ({error})."),
    )
}

fn conflict(message: &str) -> WorkspaceError {
    WorkspaceError::new("operation_conflict", message)
}

fn sync_error(e: io::Error) -> WorkspaceError {
    WorkspaceError::new(
        "operation_sync",
        format!("Could not sync the published operation checkpoint ({e})."),
    )
}

pub(crate) fn save(
    data: &Path,
    filename: &str,
    record: &impl Serialize,
    initial: bool,
) -> Result<(), WorkspaceError> {
    save_with_sync(data, filename, record, initial, storage::sync_directory)
}

fn save_with_sync(
    data: &Path,
    filename: &str,
    record: &impl Serialize,
    initial: bool,
    sync: impl Fn(&Path) -> io::Result<()>,
) -> Result<(), WorkspaceError> {
    let parent = data.join("operations");
    let pending = parent.join("pending");
    // Check each new directory before descending into it.
    for (directory, containing) in [(&parent, data), (&pending, parent.as_path())] {
        match fs::create_dir(directory) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(file_error(e)),
        }
        storage::check_directory_chain(directory).map_err(file_error)?;
        if initial {
            sync(containing).map_err(file_error)?;
        }
    }
    // An interrupted temporary write must not look like a pending operation.
    let mut file = tempfile::NamedTempFile::new_in(&parent).map_err(file_error)?;
    write_record(file.as_file_mut(), record)?;
    let path = pending.join(filename);
    if initial {
        file.persist_noclobber(path)
            .map_err(|e| file_error(e.error))?;
    } else {
        storage::require_regular_file(&fs::symlink_metadata(&path).map_err(file_error)?)
            .map_err(file_error)?;
        file.persist(path).map_err(|e| file_error(e.error))?;
    }
    // Commit the new checkpoint name before committing removal of the old
    // temporary name from the directory above pending.
    sync(&pending).map_err(sync_error)?;
    sync(&parent).map_err(sync_error)
}

fn write_record(file: &mut File, record: &impl Serialize) -> Result<(), WorkspaceError> {
    serde_json::to_writer(&mut *file, record).map_err(file_error)?;
    if file.metadata().map_err(file_error)?.len() > MAX_RECORD {
        return Err(conflict("The operation record is too large."));
    }
    file.flush().map_err(file_error)?;
    file.sync_all().map_err(file_error)
}

/// Transfer ownership of a new stage to its journal checkpoint.
pub(crate) fn retain_for_checkpoint(
    directory: tempfile::TempDir,
    checkpoint: impl FnOnce() -> Result<(), WorkspaceError>,
) -> Result<(), WorkspaceError> {
    let parent = directory
        .path()
        .parent()
        .ok_or_else(|| conflict("Missing staging parent."))?;
    storage::sync_directory(parent).map_err(file_error)?;
    let result = checkpoint();
    if result.is_ok() || result.as_ref().is_err_and(|e| e.code() == "operation_sync") {
        // A visible checkpoint owns the reservation even if its sync failed.
        let _ = directory.keep();
    }
    result
}

pub(crate) fn remove(data: &Path, filename: &str) -> Result<(), WorkspaceError> {
    let pending = data.join("operations/pending");
    storage::check_directory_chain(&pending).map_err(file_error)?;
    // Resume may have observed an already renamed registry after an earlier
    // directory-sync failure. Make it durable before retiring its journal.
    storage::sync_directory(data).map_err(file_error)?;
    fs::remove_file(pending.join(filename)).map_err(file_error)?;
    storage::sync_directory(&pending).map_err(file_error)
}

pub(crate) fn read<T: DeserializeOwned>(path: &Path) -> Result<T, WorkspaceError> {
    let meta = fs::symlink_metadata(path).map_err(file_error)?;
    storage::require_regular_file(&meta).map_err(file_error)?;
    let mut options = OpenOptions::new();
    options.read(true);
    storage::protect_against_reparse(&mut options);
    let file = options.open(path).map_err(file_error)?;
    storage::require_regular_file(&file.metadata().map_err(file_error)?).map_err(file_error)?;
    read_record(file)
}

fn read_record<T: DeserializeOwned>(file: File) -> Result<T, WorkspaceError> {
    decode_record(&record_bytes(&file)?)
}

fn record_bytes(file: &File) -> Result<Vec<u8>, WorkspaceError> {
    let mut bytes = Vec::new();
    file.take(MAX_RECORD + 1)
        .read_to_end(&mut bytes)
        .map_err(file_error)?;
    if bytes.len() as u64 > MAX_RECORD {
        return Err(conflict("The operation record is too large."));
    }
    Ok(bytes)
}

fn decode_record<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, WorkspaceError> {
    serde_json::from_slice(bytes)
        .map_err(|_| conflict("The operation record cannot be read or uses an unsupported format."))
}

pub(crate) fn inspect_only_pending(data: &Path, filename: &str) -> Result<PathBuf, WorkspaceError> {
    let pending = data.join("operations/pending");
    storage::check_directory_chain(&pending).map_err(file_error)?;
    for entry in fs::read_dir(&pending).map_err(file_error)? {
        if entry.map_err(file_error)?.file_name() != std::ffi::OsStr::new(filename) {
            return Err(conflict(
                "Another pending record also needs inspection. Review Operations and recovery.",
            ));
        }
    }
    Ok(pending.join(filename))
}

pub(crate) fn only_pending(data: &Path, filename: &str) -> Result<PathBuf, WorkspaceError> {
    let path = inspect_only_pending(data, filename)?;
    let pending = data.join("operations/pending");
    // Resolve a possibly interrupted checkpoint publication before replay.
    storage::sync_directory(&pending).map_err(file_error)?;
    storage::sync_directory(&data.join("operations")).map_err(file_error)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn bound_journal_checkpoints_and_removes_its_record() {
        let root = tempfile::tempdir().unwrap();
        let data = storage::open_directory(&root.path().canonicalize().unwrap()).unwrap();
        let journal = BoundPending::create(&data).unwrap();
        let name = "repair.json";

        journal.save(name, &1, true).unwrap();
        assert!(journal.save(name, &99, true).is_err());
        assert_eq!(journal.read_record::<u32>(name).unwrap(), 1);
        journal.save(name, &2, false).unwrap();
        assert_eq!(journal.read_record::<u32>(name).unwrap(), 2);
        journal.remove(name).unwrap();
        assert!(journal.read_record::<u32>(name).is_err());
    }

    #[test]
    fn archive_rechecks_bytes_and_recovers_if_both_names_exist() {
        let root = tempfile::tempdir().unwrap();
        let data = storage::open_directory(&root.path().canonicalize().unwrap()).unwrap();
        let journal = BoundPending::create(&data).unwrap();
        let name = "add-test.json";
        journal.save(name, &1, true).unwrap();
        let checkpoint = journal.reviewed_checkpoint(name).unwrap();
        let pending = data.path.join("operations/pending").join(name);
        let archive = data.path.join("operations/archived").join(name);
        fs::create_dir(archive.parent().unwrap()).unwrap();
        fs::write(&archive, b"2").unwrap();
        assert!(journal.archive(&checkpoint, || Ok(())).is_err());
        assert_eq!(fs::read(&pending).unwrap(), b"1");
        assert_eq!(fs::read(&archive).unwrap(), b"2");
        fs::write(&archive, b"1").unwrap();
        let other = pending.with_file_name("other.json");
        fs::write(&other, b"3").unwrap();
        assert!(journal.archive(&checkpoint, || Ok(())).is_err());
        assert_eq!(fs::read(&other).unwrap(), b"3");
        fs::remove_file(other).unwrap();
        assert!(
            journal
                .archive(&checkpoint, || {
                    fs::write(&archive, b"4").unwrap();
                    Ok(())
                })
                .is_err()
        );
        assert_eq!(fs::read(&pending).unwrap(), b"1");
        fs::write(&archive, b"1").unwrap();
        journal.archive(&checkpoint, || Ok(())).unwrap();
        assert!(!pending.exists());
        assert_eq!(fs::read(&archive).unwrap(), b"1");
    }

    #[test]
    fn bound_journal_preserves_a_replaced_checkpoint_even_with_identical_contents() {
        let root = tempfile::tempdir().unwrap();
        let data = storage::open_directory(&root.path().canonicalize().unwrap()).unwrap();
        let journal = BoundPending::create(&data).unwrap();
        let name = "repair.json";
        journal.save(name, &1, true).unwrap();
        let path = data.path.join("operations/pending").join(name);
        let original = path.with_extension("original");
        let replacement = data.path.join("operations/replacement");
        fs::write(&replacement, b"1").unwrap();
        fs::rename(&path, &original).unwrap();
        fs::rename(&replacement, &path).unwrap();
        fs::remove_file(original).unwrap();

        assert!(journal.save(name, &2, false).is_err());
        assert!(journal.remove(name).is_err());
        assert_eq!(fs::read(path).unwrap(), b"1");
    }

    #[cfg(unix)]
    #[test]
    fn bound_journal_cannot_report_absence_in_detached_app_data() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap().join("app-data");
        fs::create_dir(&path).unwrap();
        let data = storage::open_directory(&path).unwrap();
        fs::rename(&path, path.with_extension("original")).unwrap();
        fs::create_dir_all(path.join("operations/pending")).unwrap();
        assert!(BoundPending::open_if_exists(&data).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn bound_journal_refuses_replacement_pending_directory() {
        let root = tempfile::tempdir().unwrap();
        let data = storage::open_directory(&root.path().canonicalize().unwrap()).unwrap();
        let journal = BoundPending::create(&data).unwrap();
        let name = "repair.json";
        journal.save(name, &1, true).unwrap();

        let pending = data.path.join("operations/pending");
        let moved = pending.with_extension("original");
        fs::rename(&pending, &moved).unwrap();
        fs::create_dir(&pending).unwrap();
        fs::write(pending.join(name), b"foreign operation").unwrap();

        assert!(journal.read_record::<u32>(name).is_err());
        assert!(journal.save(name, &2, false).is_err());
        assert!(journal.remove(name).is_err());
        assert_eq!(read::<u32>(&moved.join(name)).unwrap(), 1);
        assert_eq!(fs::read(pending.join(name)).unwrap(), b"foreign operation");
    }

    #[test]
    fn a_visible_checkpoint_keeps_its_reserved_directory_after_sync_error() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        let stage = tempfile::tempdir_in(&data).unwrap();
        let reserved = stage.path().to_owned();
        let pending = data.join("operations/pending");
        let result = retain_for_checkpoint(stage, || {
            save_with_sync(&data, "example.json", &reserved, true, |dir| {
                if dir == pending {
                    return Err(io::Error::other("injected sync failure"));
                }
                Ok(())
            })
        });
        assert_eq!(result.unwrap_err().code(), "operation_sync");
        let unpublished = tempfile::tempdir_in(&data).unwrap();
        let discarded = unpublished.path().to_owned();
        assert!(
            retain_for_checkpoint(unpublished, || Err(file_error("before publication"))).is_err()
        );
        assert!(!discarded.exists());
        assert_eq!(
            read::<PathBuf>(&pending.join("example.json")).unwrap(),
            reserved
        );
        assert!(
            reserved.is_dir(),
            "an already-visible journal still owns the reservation"
        );
    }

    #[test]
    fn journal_creation_and_replacement_sync_directory_entries_before_returning() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        let operations = data.join("operations");
        let pending = operations.join("pending");
        let path = pending.join("example.json");
        let events = RefCell::new(Vec::new());
        let result = save_with_sync(&data, "example.json", &1u32, true, |dir| {
            events.borrow_mut().push(dir.to_owned());
            if dir == pending {
                assert_eq!(read::<u32>(&path).unwrap(), 1);
            }
            Ok(())
        });
        result.unwrap();
        assert_eq!(
            *events.borrow(),
            [
                data.clone(),
                operations.clone(),
                pending.clone(),
                operations.clone()
            ]
        );
        let err = save_with_sync(&data, "example.json", &2u32, false, |dir| {
            if dir == pending {
                assert_eq!(read::<u32>(&path).unwrap(), 2);
                return Err(io::Error::other("injected journal directory sync failure"));
            }
            Ok(())
        })
        .expect_err("publishing a checkpoint must report a pending-directory sync failure");
        assert!(err.to_string().contains("injected journal"));
    }
}
