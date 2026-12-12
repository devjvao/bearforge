use crate::{WorkspaceError, storage};
use serde::{Serialize, de::DeserializeOwned};
use std::{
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
}

impl<'a> BoundPending<'a> {
    pub(crate) fn create(data: &'a storage::OpenDirectory) -> Result<Self, WorkspaceError> {
        data.verify_location().map_err(file_error)?;
        let operations = data
            .ensure_child(OsStr::new("operations"))
            .map_err(file_error)?;
        data.sync_entries().map_err(file_error)?;
        let pending = operations
            .ensure_child(OsStr::new("pending"))
            .map_err(file_error)?;
        operations.sync_entries().map_err(file_error)?;
        let bound = Self {
            data,
            operations,
            pending,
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
        let open = || -> io::Result<_> {
            let operations = data.open_child(OsStr::new("operations"))?;
            let pending = operations.open_child(OsStr::new("pending"))?;
            Ok((operations, pending))
        };
        let (operations, pending) = match open() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result.map_err(file_error)?,
        };
        let bound = Self {
            data,
            operations,
            pending,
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

    pub(crate) fn entries(&self) -> Result<fs::ReadDir, WorkspaceError> {
        self.verify_location()?;
        fs::read_dir(&self.pending.path).map_err(file_error)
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
        self.pending.sync_entries().map_err(file_error)?;
        self.operations.sync_entries().map_err(file_error)
    }

    pub(crate) fn read_record<T: DeserializeOwned>(
        &self,
        filename: &str,
    ) -> Result<T, WorkspaceError> {
        self.verify_location()?;
        let file = self
            .pending
            .open_regular_file(OsStr::new(filename))
            .map_err(file_error)?;
        let record = read_record(file)?;
        self.verify_location()?;
        Ok(record)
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
        write_record(stage.file_mut(), record)?;
        let name = OsStr::new(filename);
        if !initial {
            self.pending.open_regular_file(name).map_err(file_error)?;
        }
        self.verify_location()?;
        stage
            .publish(&self.pending, name, initial)
            .map_err(file_error)?;
        self.pending.sync_entries().map_err(sync_error)?;
        self.operations.sync_entries().map_err(sync_error)
    }

    pub(crate) fn remove(&self, filename: &str) -> Result<(), WorkspaceError> {
        self.inspect_only(filename)?;
        // The registry update may already have been renamed on a prior run.
        self.data.sync_entries().map_err(file_error)?;
        let name = OsStr::new(filename);
        self.pending.open_regular_file(name).map_err(file_error)?;
        self.verify_location()?;
        self.pending.unlink_entry(name).map_err(file_error)?;
        self.pending.sync_entries().map_err(file_error)
    }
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
    let mut bytes = Vec::new();
    file.take(MAX_RECORD + 1)
        .read_to_end(&mut bytes)
        .map_err(file_error)?;
    if bytes.len() as u64 > MAX_RECORD {
        return Err(conflict("The operation record is too large."));
    }
    serde_json::from_slice(&bytes)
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
