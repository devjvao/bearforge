use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};

use crate::{
    bare_storage::StorageBinding,
    storage,
    workspace::{WorkspaceError, overlaps},
    workspace_root::WorkspaceRootBinding,
};

const SCHEMA_VERSION: u32 = 1;
const MAX_STATE: u64 = 2 * 1024 * 1024;
const STATE_FILE: &str = "state.json";
const INITIALIZED_FILE: &str = "registry-initialized";

/// Order local observations across native commands in this process.
pub(crate) fn next_observation_sequence() -> u64 {
    static NEXT_SEQUENCE: AtomicU64 = AtomicU64::new(1);
    NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
}

pub(crate) struct RegistryLock(File);

impl Drop for RegistryLock {
    fn drop(&mut self) {
        // On Unix a concurrent fork can retain the same open file description
        // until exec. End the mutation's lock even if that duplicate is open.
        let _ = self.0.unlock();
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registry {
    schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bare_storage: Option<StorageBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<WorkspaceRootBinding>,
    pub workspaces: BTreeMap<String, WorkspaceRecord>,
    repositories: BTreeMap<String, RepositoryRecord>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceRecord {
    pub folder: PathBuf,
    pub identity: storage::DirectoryIdentity,
    pub members: BTreeMap<String, MemberRecord>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberRecord {
    pub branch: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RepositoryRecord {
    origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<storage::DirectoryIdentity>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            bare_storage: None,
            workspace_root: None,
            workspaces: BTreeMap::new(),
            repositories: BTreeMap::new(),
        }
    }
}

impl Registry {
    pub fn repository_record(&self, id: &str) -> Option<&RepositoryRecord> {
        self.repositories.get(id)
    }

    pub fn repository_ids(&self) -> impl Iterator<Item = &String> {
        self.repositories.keys()
    }

    pub(crate) fn repository_identity(&self, id: &str) -> Option<&storage::DirectoryIdentity> {
        self.repositories.get(id)?.identity.as_ref()
    }

    pub fn repository_origin(&self, id: &str) -> Option<&str> {
        self.repositories
            .get(id)
            .map(|record| record.origin.as_str())
    }

    pub fn repository_connection_id(&self, id: &str) -> Option<&str> {
        self.repositories.get(id)?.connection_id.as_deref()
    }

    pub fn set_repository_connection(
        &mut self,
        id: &str,
        connection: &str,
    ) -> Result<(), WorkspaceError> {
        let record = self
            .repositories
            .get_mut(id)
            .ok_or_else(|| invalid_state("The managed repository is missing."))?;
        record.connection_id = Some(connection.to_owned());
        Ok(())
    }

    pub fn verify_repository_identity(
        &self,
        id: &str,
        observed: &storage::DirectoryIdentity,
    ) -> Result<(), WorkspaceError> {
        let record = self
            .repositories
            .get(id)
            .ok_or_else(|| invalid_state("This repository is no longer registered."))?;
        if record
            .identity
            .as_ref()
            .is_some_and(|saved| saved != observed)
        {
            return Err(WorkspaceError::new(
                "repository_changed",
                "The managed bare repository was replaced. Restore its registered folder before continuing.",
            ));
        }
        Ok(())
    }

    pub fn register_repository(
        &mut self,
        id: String,
        origin: String,
        identity: storage::DirectoryIdentity,
        connection_id: Option<String>,
    ) {
        self.repositories.insert(
            id,
            RepositoryRecord {
                origin,
                connection_id,
                identity: Some(identity),
            },
        );
    }

    /// Budget the entire selection before cloning allocates directory identities.
    pub(crate) fn check_clone_capacity<'a>(
        &self,
        rows: impl IntoIterator<Item = (&'a str, &'a str, Option<&'a str>)>,
    ) -> Result<(), WorkspaceError> {
        let mut projected = self.clone();
        let largest_identity = storage::DirectoryIdentity {
            volume: u64::MAX,
            file: u64::MAX,
            created: u64::MAX,
        };
        for (id, origin, connection) in rows {
            projected.register_repository(
                id.into(),
                origin.into(),
                largest_identity.clone(),
                connection.map(str::to_owned),
            );
        }
        projected.encoded().map(drop)
    }

    pub(crate) fn encoded(&self) -> Result<Vec<u8>, WorkspaceError> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| {
            invalid_state(format!(
                "The workspace registry could not be saved ({error})."
            ))
        })?;
        if bytes.len() as u64 > MAX_STATE {
            return Err(WorkspaceError::new(
                "registry_capacity",
                "The workspace registry has insufficient space within its 2 MiB limit.",
            ));
        }
        Ok(bytes)
    }

    pub fn read(data_dir: &Path) -> Result<Self, WorkspaceError> {
        Self::read_with_revision(data_dir).map(|(registry, _)| registry)
    }

    pub fn read_with_revision(data_dir: &Path) -> Result<(Self, Vec<u8>), WorkspaceError> {
        let Some(bytes) = read_registry_file(&data_dir.join(STATE_FILE)).map_err(storage_error)?
        else {
            return Self::uninitialized(
                fs::symlink_metadata(data_dir.join(INITIALIZED_FILE)).map(drop),
                || storage::check_directory_chain(&data_dir.join("operations/pending")),
            );
        };
        Ok((Self::decode(&bytes)?, bytes))
    }

    /// Read the registry backing a repair through its verified data directory.
    pub(crate) fn read_with_revision_open(
        data: &storage::OpenDirectory,
    ) -> Result<(Self, Vec<u8>), WorkspaceError> {
        let bytes = Self::read_revision_open(data)?;
        Ok((Self::decode(&bytes)?, bytes))
    }

    pub(crate) fn read_revision_open(
        data: &storage::OpenDirectory,
    ) -> Result<Vec<u8>, WorkspaceError> {
        data.verify_location().map_err(storage_error)?;
        let file = data
            .open_regular_file(OsStr::new(STATE_FILE))
            .map_err(storage_error)?;
        let observed = storage::opened_file_identity(&file).map_err(storage_error)?;
        let bytes = Self::registry_bytes_open(data, &file)?;
        let current = data
            .open_regular_file(OsStr::new(STATE_FILE))
            .map_err(storage_error)?;
        if storage::opened_file_identity(&current).map_err(storage_error)? != observed {
            return Err(storage_error(io::Error::other(
                "the workspace registry changed during inspection",
            )));
        }
        data.verify_location().map_err(storage_error)?;
        if bytes.len() as u64 > MAX_STATE {
            return Err(registry_recovery_error(
                "invalid_registry",
                "The workspace registry exceeds 2 MiB.",
            ));
        }
        Ok(bytes)
    }

    pub(crate) fn read_open_allow_uninitialized(
        data: &storage::OpenDirectory,
    ) -> Result<Self, WorkspaceError> {
        Self::read_with_revision_open_allow_uninitialized(data).map(|(registry, _)| registry)
    }

    pub(crate) fn read_with_revision_open_allow_uninitialized(
        data: &storage::OpenDirectory,
    ) -> Result<(Self, Vec<u8>), WorkspaceError> {
        data.verify_location().map_err(storage_error)?;
        let read = match data.open_regular_file(OsStr::new(STATE_FILE)) {
            Ok(file) => Self::decode_open(data, file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::uninitialized(
                data.open_regular_file(OsStr::new(INITIALIZED_FILE))
                    .map(drop),
                || {
                    data.open_child(OsStr::new("operations"))?
                        .open_child(OsStr::new("pending"))
                        .map(drop)
                },
            ),
            Err(error) => Err(storage_error(error)),
        };
        data.verify_location().map_err(storage_error)?;
        read
    }

    fn uninitialized(
        marker: io::Result<()>,
        pending: impl FnOnce() -> io::Result<()>,
    ) -> Result<(Self, Vec<u8>), WorkspaceError> {
        match marker {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Ok(()) => {
                return Err(registry_recovery_error(
                    "registry_missing",
                    "The workspace registry is missing from initialized application storage.",
                ));
            }
            Err(_) => {
                return Err(registry_recovery_error(
                    "registry_missing",
                    "The workspace registry is missing and initialization could not be checked.",
                ));
            }
        }
        // The operation directory survives retirement of its last record.
        match pending() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Ok((Self::default(), Vec::new()))
            }
            Ok(()) => Err(registry_recovery_error(
                "registry_missing",
                "The workspace registry is missing, but its operation directory still exists.",
            )),
            Err(_) => Err(registry_recovery_error(
                "registry_missing",
                "The workspace registry is missing and the operation directory could not be checked.",
            )),
        }
    }

    fn decode_open(
        data: &storage::OpenDirectory,
        file: File,
    ) -> Result<(Self, Vec<u8>), WorkspaceError> {
        let bytes = Self::registry_bytes_open(data, &file)?;
        Ok((Self::decode(&bytes)?, bytes))
    }

    fn registry_bytes_open(
        data: &storage::OpenDirectory,
        file: &File,
    ) -> Result<Vec<u8>, WorkspaceError> {
        let mut bytes = Vec::new();
        file.take(MAX_STATE + 1)
            .read_to_end(&mut bytes)
            .map_err(storage_error)?;
        data.verify_location().map_err(storage_error)?;
        Ok(bytes)
    }

    pub(crate) fn read_recovery_backup(
        parent: &storage::OpenDirectory,
        filename: &OsStr,
    ) -> Result<(Self, Vec<u8>), WorkspaceError> {
        let file = parent.open_regular_file(filename).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                registry_recovery_error(
                    "invalid_registry",
                    "The selected registry backup is missing.",
                )
            } else {
                storage_error(error)
            }
        })?;
        let mut bytes = Vec::new();
        file.take(MAX_STATE + 1)
            .read_to_end(&mut bytes)
            .map_err(storage_error)?;
        parent.verify_location().map_err(storage_error)?;
        Ok((Self::decode(&bytes)?, bytes))
    }

    fn decode(bytes: &[u8]) -> Result<Self, WorkspaceError> {
        if bytes.len() as u64 > MAX_STATE {
            return Err(registry_recovery_error(
                "invalid_registry",
                "The workspace registry exceeds 2 MiB.",
            ));
        }
        let registry: Self = serde_json::from_slice(bytes).map_err(|error| {
            registry_recovery_error(
                "invalid_registry",
                &format!(
                    "The workspace registry could not be read at line {}, column {}.",
                    error.line(),
                    error.column()
                ),
            )
        })?;
        registry
            .validate()
            .map_err(|error| registry_recovery_error("invalid_registry", &error.to_string()))?;
        Ok(registry)
    }

    fn validate(&self) -> Result<(), WorkspaceError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(invalid_state(
                "The workspace registry has an unsupported schema.",
            ));
        }
        if self.workspace_root.as_ref().is_some_and(|root| {
            !root.folder.is_absolute()
                || root
                    .folder
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
        }) {
            return Err(invalid_state(
                "The workspace registry contains an invalid Workspace Root.",
            ));
        }
        if let Some(storage) = &self.bare_storage
            && (!storage.folder.is_absolute()
                || storage
                    .folder
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
                || self.workspaces.values().any(|workspace| {
                    workspace.identity == storage.identity
                        || overlaps(&workspace.folder, &storage.folder)
                }))
        {
            return Err(invalid_state(
                "The workspace registry contains an invalid bare storage folder.",
            ));
        }
        let mut folders = BTreeSet::new();
        let mut identities = BTreeSet::new();
        for workspace in self.workspaces.values() {
            let folder = workspace.folder.as_os_str();
            #[cfg(windows)]
            let folder = folder.to_ascii_lowercase();
            if !workspace.folder.is_absolute()
                || workspace
                    .folder
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
                || !folders.insert(folder)
                || !identities.insert(&workspace.identity)
            {
                return Err(invalid_state(
                    "The workspace registry contains an invalid or duplicate folder claim.",
                ));
            }
            if workspace.members.iter().any(|(repository, member)| {
                !self.repositories.contains_key(repository) || member.branch.is_empty()
            }) {
                return Err(invalid_state(
                    "The workspace registry contains an invalid repository membership.",
                ));
            }
        }
        if self.repositories.iter().any(|(id, repository)| {
            !valid_repository_id(id)
                || repository.origin.is_empty()
                || repository.connection_id.as_ref().is_some_and(|id| {
                    !valid_uuid(id)
                        || !crate::git::RemoteUrl::parse(&repository.origin)
                            .is_ok_and(|u| u.is_https())
                })
        }) {
            return Err(invalid_state(
                "The workspace registry contains an invalid repository record.",
            ));
        }
        Ok(())
    }

    pub fn lock(data_dir: &Path) -> Result<RegistryLock, WorkspaceError> {
        storage::ensure_state_directory(data_dir).map_err(storage_error)?;
        let path = data_dir.join("mutation.lock");
        match fs::symlink_metadata(&path) {
            Ok(metadata) => storage::require_regular_file(&metadata).map_err(storage_error)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(storage_error(error)),
        }
        let file = storage::lock_options().open(&path).map_err(storage_error)?;
        storage::require_regular_file(&file.metadata().map_err(storage_error)?)
            .map_err(storage_error)?;
        Self::try_lock_file(file)
    }

    pub(crate) fn lock_open(data: &storage::OpenDirectory) -> Result<RegistryLock, WorkspaceError> {
        data.verify_location().map_err(storage_error)?;
        let file = data
            .lock_file(OsStr::new("mutation.lock"))
            .map_err(storage_error)?;
        let lock = Self::try_lock_file(file)?;
        data.verify_location().map_err(storage_error)?;
        Ok(lock)
    }

    fn try_lock_file(file: File) -> Result<RegistryLock, WorkspaceError> {
        match file.try_lock() {
            Ok(()) => Ok(RegistryLock(file)),
            Err(TryLockError::WouldBlock) => Err(WorkspaceError::new(
                "registry_busy",
                "Another Bearforge window is updating the workspace registry. Try again.",
            )),
            Err(TryLockError::Error(error)) => Err(storage_error(error)),
        }
    }

    pub fn publish(
        &self,
        data_dir: &Path,
        verify_folder: impl FnOnce() -> Result<(), WorkspaceError>,
    ) -> Result<(), WorkspaceError> {
        let data = storage::open_directory(data_dir).map_err(storage_error)?;
        self.publish_open(&data, verify_folder)
    }

    pub(crate) fn publish_open<Guard>(
        &self,
        data: &storage::OpenDirectory,
        verify_folder: impl FnOnce() -> Result<Guard, WorkspaceError>,
    ) -> Result<(), WorkspaceError> {
        self.publish_with_sync(
            data,
            verify_folder,
            None::<fn() -> Result<(), WorkspaceError>>,
            storage::OpenDirectory::sync_entries,
        )
        .map(drop)
    }

    pub(crate) fn publish_open_rechecked<Guard>(
        &self,
        data: &storage::OpenDirectory,
        verify_folder: impl FnOnce() -> Result<Guard, WorkspaceError>,
        before_replace: impl FnOnce() -> Result<(), WorkspaceError>,
    ) -> Result<Vec<u8>, WorkspaceError> {
        self.publish_with_sync(
            data,
            verify_folder,
            Some(before_replace),
            storage::OpenDirectory::sync_entries,
        )
    }

    fn publish_with_sync<Guard>(
        &self,
        data: &storage::OpenDirectory,
        verify_folder: impl FnOnce() -> Result<Guard, WorkspaceError>,
        before_replace: Option<impl FnOnce() -> Result<(), WorkspaceError>>,
        sync: impl FnOnce(&storage::OpenDirectory) -> io::Result<()>,
    ) -> Result<Vec<u8>, WorkspaceError> {
        let bytes = self.encoded()?;
        data.verify_location().map_err(storage_error)?;
        let mut staged = storage::bound_file::StagedFile::new(data).map_err(storage_error)?;
        staged.file_mut().write_all(&bytes).map_err(storage_error)?;
        staged.file_mut().sync_all().map_err(storage_error)?;
        // Keep verified checkout handles alive through publication and sync.
        let _verified = verify_folder()?;
        let first_marker =
            record_initialization(data, before_replace.is_some()).map_err(storage_error)?;
        staged.publish_when(
            data,
            OsStr::new(STATE_FILE),
            false,
            || {
                before_replace
                    .map_or(Ok(()), |check| check())
                    .map_err(|refusal| {
                        // The callback refused before replacement ran. Only this first
                        // attempt's marker can be rolled back.
                        if let Some(marker) = first_marker
                            && let Err(error) = undo_first_initialization(data, marker)
                        {
                            return storage_error(io::Error::other(format!(
                                "{refusal} Could not undo the initialization marker ({error})."
                            )));
                        }
                        refusal
                    })
            },
            storage_error,
        )?;
        sync(data).map_err(storage_error)?;
        Ok(bytes)
    }
}

struct FirstMarker {
    file: File,
    #[cfg(windows)]
    parent_flush: File,
}

fn record_initialization(
    data: &storage::OpenDirectory,
    may_refuse_replacement: bool,
) -> io::Result<Option<FirstMarker>> {
    data.verify_location()?;
    let name = OsStr::new(INITIALIZED_FILE);
    let first_marker = match data.open_regular_file(name) {
        Ok(_) => None,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let needs_rollback =
                may_refuse_replacement && !data.has_entry(OsStr::new(STATE_FILE))?;
            #[cfg(unix)]
            if needs_rollback && !data.owner_controls_names()? {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "The first save requires an application data folder whose entries Bearforge can protect from replacement by other users.",
                ));
            }
            let mut marker = storage::bound_file::StagedFile::new(data)?;
            marker.file_mut().sync_all()?;
            let retained = if needs_rollback {
                #[cfg(windows)]
                marker.verify_delete_access()?;
                // Keep the new marker's handle through a deterministic refusal
                // so it cannot be confused with a reused inode or file ID.
                Some(FirstMarker {
                    file: marker.file_mut().try_clone()?,
                    #[cfg(windows)]
                    parent_flush: data.open_flush_handle()?,
                })
            } else {
                None
            };
            marker.publish(data, name, true)?;
            retained
        }
        Err(error) => return Err(error),
    };
    // Make the evidence durable before publishing state. An interruption after
    // accepting a first write must never make the installation look fresh.
    data.sync_entries()?;
    Ok(first_marker)
}

fn undo_first_initialization(
    data: &storage::OpenDirectory,
    original: FirstMarker,
) -> io::Result<()> {
    data.verify_location()?;
    if data.has_entry(OsStr::new(STATE_FILE))? {
        return Err(io::Error::other("a registry already exists"));
    }
    let name = OsStr::new(INITIALIZED_FILE);
    let expected = storage::opened_file_identity(&original.file)?;
    #[cfg(unix)]
    let removed = (|| {
        let marker = data.open_regular_file(name)?;
        if !data.owner_controls_names()? || storage::opened_file_identity(&marker)? != expected {
            return Err(io::Error::other("the initialization marker was replaced"));
        }
        data.verify_location()?;
        data.unlink_entry(name)
    })();
    #[cfg(windows)]
    let removed = storage::remove_owned_regular_file(data, name, &expected);
    drop(original.file);
    match removed {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    data.verify_location()?;
    #[cfg(unix)]
    return data.sync_entries();
    #[cfg(windows)]
    original.parent_flush.sync_all()
}

fn read_registry_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "expected a registry file path")
    })?;
    match storage::check_directory_chain(parent) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    storage::require_regular_file(&metadata)?;
    let mut options = OpenOptions::new();
    options.read(true);
    storage::protect_against_reparse(&mut options);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    storage::require_regular_file(&file.metadata()?)?;
    let mut bytes = Vec::new();
    file.take(MAX_STATE + 1).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

pub(crate) fn valid_uuid(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|value| value.to_string() == id)
}

pub(crate) fn valid_repository_id(id: &str) -> bool {
    let is_lower_or_digit = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let base = id.split('.').next().unwrap_or_default();
    let reserved = matches!(base, "con" | "prn" | "aux" | "nul" | "repos")
        || ((base.starts_with("com") || base.starts_with("lpt"))
            && base.len() == 4
            && base.as_bytes()[3].is_ascii_digit());
    !reserved
        && id.len() <= 64
        && !id.ends_with('.')
        && id.bytes().next().is_some_and(is_lower_or_digit)
        && id
            .bytes()
            .all(|byte| is_lower_or_digit(byte) || matches!(byte, b'.' | b'_' | b'-'))
}

fn invalid_state(message: impl Into<String>) -> WorkspaceError {
    WorkspaceError::new("invalid_registry", message)
}

fn registry_recovery_error(code: &'static str, detail: &str) -> WorkspaceError {
    WorkspaceError::new(
        code,
        format!(
            "{detail} Keep the registry file and operation records for inspection. Verify a known backup before restoring it."
        ),
    )
}

pub(crate) fn storage_error(error: io::Error) -> WorkspaceError {
    WorkspaceError::new(
        "registry_io",
        format!("Could not access the workspace registry ({error})."),
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn bound_lock_rejects_replacement_app_data() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap().join("data");
        fs::create_dir(&path).unwrap();
        let data = storage::open_directory(&path).unwrap();
        fs::rename(&path, path.with_extension("original")).unwrap();
        fs::create_dir(&path).unwrap();

        assert!(Registry::lock_open(&data).is_err());
        assert!(!path.join("mutation.lock").exists());
    }

    #[test]
    fn bound_publication_refuses_replacement_app_data_at_commit() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap().join("data");
        let moved = path.with_extension("original");
        fs::create_dir(&path).unwrap();
        fs::write(path.join(STATE_FILE), b"original registry").unwrap();
        let data = storage::open_directory(&path).unwrap();

        let error = Registry::default()
            .publish_open(&data, || {
                fs::rename(&path, &moved).unwrap();
                fs::create_dir(&path).unwrap();
                fs::write(path.join(STATE_FILE), b"foreign registry").unwrap();
                // A path-based publisher could mistake this entry for its stage.
                let stage = fs::read_dir(&moved)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .find(|name| name != STATE_FILE)
                    .unwrap();
                fs::write(path.join(&stage), b"foreign stage").unwrap();
                Ok(())
            })
            .unwrap_err();

        assert_eq!(error.code(), "registry_io");
        assert_eq!(
            fs::read(path.join(STATE_FILE)).unwrap(),
            b"foreign registry"
        );
        assert_eq!(
            fs::read(moved.join(STATE_FILE)).unwrap(),
            b"original registry"
        );
        assert_eq!(fs::read_dir(path).unwrap().count(), 2);
        assert_eq!(fs::read_dir(moved).unwrap().count(), 1);
    }

    #[test]
    fn the_replacement_hook_cannot_move_publication_to_displaced_app_data() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().canonicalize().unwrap().join("data");
        let moved = path.with_extension("original");
        fs::create_dir(&path).unwrap();
        fs::write(path.join(STATE_FILE), b"original registry").unwrap();
        let data = storage::open_directory(&path).unwrap();

        let error = Registry::default()
            .publish_open_rechecked(
                &data,
                || Ok(()),
                || {
                    fs::rename(&path, &moved).unwrap();
                    fs::create_dir(&path).unwrap();
                    fs::write(path.join(STATE_FILE), b"foreign registry").unwrap();
                    Ok(())
                },
            )
            .unwrap_err();

        assert_eq!(error.code(), "registry_io");
        assert_eq!(
            fs::read(path.join(STATE_FILE)).unwrap(),
            b"foreign registry"
        );
        assert_eq!(
            fs::read(moved.join(STATE_FILE)).unwrap(),
            b"original registry"
        );
        assert!(!path.join(INITIALIZED_FILE).exists());
    }

    #[test]
    fn registry_lock_releases_while_a_fork_holds_the_old_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let lock = Registry::lock(dir.path()).unwrap();
        // dup and fork both retain the same open file description until
        // the child executes Git and its close-on-exec descriptors close.
        let inherited = lock.0.try_clone().unwrap();
        assert!(Registry::lock(dir.path()).is_err());
        drop(lock);
        let next =
            Registry::lock(dir.path()).expect("the completed mutation must release the lock");
        drop(inherited);
        assert!(
            Registry::lock(dir.path()).is_err(),
            "the new writer still owns its lock"
        );
        drop(next);
        assert!(Registry::lock(dir.path()).is_ok());
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    #[test]
    fn refused_first_publication_leaves_the_registry_uninitialized() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().canonicalize().unwrap();
        let error = Registry::default()
            .publish(&data, || Err(invalid_state("injected failed validation")))
            .unwrap_err();

        assert_eq!(error.code(), "invalid_registry");
        let (_, revision) = Registry::read_with_revision(&data).unwrap();
        assert!(revision.is_empty());
        assert_eq!(fs::read_dir(&data).unwrap().count(), 0);
    }

    #[test]
    fn first_publication_can_retry_after_the_replacement_hook_refuses() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().canonicalize().unwrap();
        let data = storage::open_directory(&path).unwrap();
        let registry = Registry::default();

        let error = registry
            .publish_open_rechecked(
                &data,
                || Ok(()),
                || {
                    assert!(path.join(INITIALIZED_FILE).is_file());
                    assert!(!path.join(STATE_FILE).exists());
                    Err(invalid_state("injected replacement refusal"))
                },
            )
            .unwrap_err();

        assert_eq!(error.code(), "invalid_registry");
        assert!(Registry::read_with_revision(&path).unwrap().1.is_empty());
        assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
        registry
            .publish_open_rechecked(&data, || Ok(()), || Ok(()))
            .unwrap();
        assert!(path.join(INITIALIZED_FILE).is_file());
        assert!(path.join(STATE_FILE).is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_new_app_data_directory_is_private_and_existing_modes_are_preserved() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = tempfile::tempdir().unwrap();
        let parent = fixture.path().canonicalize().unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o775)).unwrap();
        let path = parent.join("app-data");
        storage::ensure_state_directory(&path).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
            0o775
        );

        fs::set_permissions(&path, fs::Permissions::from_mode(0o775)).unwrap();
        storage::ensure_state_directory(&path).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o775
        );
    }

    #[cfg(unix)]
    #[test]
    fn first_rechecked_publication_refuses_shared_app_data_before_marking_it() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().canonicalize().unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o775)).unwrap();
        let data = storage::open_directory(&path).unwrap();
        let registry = Registry::default();

        let error = registry
            .publish_open_rechecked(
                &data,
                || Ok(()),
                || panic!("the replacement hook requires a recoverable first write"),
            )
            .unwrap_err();
        assert_eq!(error.code(), "registry_io");
        assert!(error.to_string().contains("The first save requires"));
        assert!(Registry::read_with_revision(&path).unwrap().1.is_empty());
        assert_eq!(fs::read_dir(&path).unwrap().count(), 0);

        registry.publish_open(&data, || Ok(())).unwrap();
        let (_, revision) = Registry::read_with_revision(&path).unwrap();
        assert!(!revision.is_empty());
        assert!(path.join(INITIALIZED_FILE).is_file());
    }

    #[test]
    fn refusal_does_not_remove_a_substituted_initialization_marker() {
        let fixture = tempfile::tempdir().unwrap();
        let path = fixture.path().canonicalize().unwrap();
        let data = storage::open_directory(&path).unwrap();
        let marker = path.join(INITIALIZED_FILE);
        let retained = path.join("retained");

        let error = Registry::default()
            .publish_open_rechecked(
                &data,
                || Ok(()),
                || {
                    fs::rename(&marker, &retained).unwrap();
                    fs::write(&marker, b"unrelated marker").unwrap();
                    Err(invalid_state("injected replacement refusal"))
                },
            )
            .unwrap_err();

        assert_eq!(error.code(), "registry_io");
        assert!(
            error
                .to_string()
                .contains("Could not undo the initialization marker")
        );
        assert_eq!(fs::read(&marker).unwrap(), b"unrelated marker");
        assert!(retained.is_file());
        assert!(!path.join(STATE_FILE).exists());
    }

    #[test]
    fn registry_publication_reports_a_failed_directory_sync() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        let data = storage::open_directory(&path).unwrap();
        let err = Registry::default()
            .publish_with_sync(
                &data,
                || Ok(()),
                Some(|| Ok(())),
                |dir| {
                    assert_eq!(dir.path, path);
                    assert!(dir.path.join(STATE_FILE).is_file());
                    assert!(dir.path.join(INITIALIZED_FILE).is_file());
                    Err(io::Error::other("injected registry directory sync failure"))
                },
            )
            .expect_err("a visible rename can still fail durability");
        assert!(err.to_string().contains("injected registry"));
    }
}
