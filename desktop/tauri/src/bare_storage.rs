use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    WorkspaceError, WorkspaceStore,
    state::Registry,
    storage::{self, DirectoryIdentity, OpenDirectory},
    workspace::{is_empty, overlaps, physical_location},
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct StorageBinding {
    pub folder: PathBuf,
    pub identity: DirectoryIdentity,
}

impl StorageBinding {
    pub(crate) fn open(&self) -> Result<OpenDirectory, WorkspaceError> {
        let directory =
            storage::open_writable_local_directory(&self.folder).map_err(storage_error)?;
        if directory.identity != self.identity
            || !storage::paths_equal(&directory.path, &self.folder)
        {
            return Err(WorkspaceError::new(
                "storage_changed",
                "The bare storage folder was moved or replaced. Restore the original folder at its saved path.",
            ));
        }
        Ok(directory)
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BareStorageStatus {
    Unconfigured,
    Verified { folder: PathBuf },
    Unavailable { folder: PathBuf, detail: String },
}

#[derive(Debug)]
pub struct BareStorageReview {
    candidate: StorageBinding,
    previous: Option<StorageBinding>,
}

impl BareStorageReview {
    pub fn folder(&self) -> &Path {
        &self.candidate.folder
    }
}

impl WorkspaceStore {
    pub fn bare_storage(&self) -> Result<BareStorageStatus, WorkspaceError> {
        let registry = Registry::read(self.data_dir())?;
        let Some(saved) = registry.bare_storage else {
            return Ok(BareStorageStatus::Unconfigured);
        };
        Ok(match saved.open() {
            Ok(directory) => BareStorageStatus::Verified {
                folder: directory.path,
            },
            Err(error) => BareStorageStatus::Unavailable {
                folder: saved.folder,
                detail: error.to_string(),
            },
        })
    }

    pub(crate) fn open_bare_storage(&self) -> Result<Option<OpenDirectory>, WorkspaceError> {
        Registry::read(self.data_dir())?
            .bare_storage
            .as_ref()
            .map(StorageBinding::open)
            .transpose()
    }

    pub fn review_bare_storage(&self, folder: &Path) -> Result<BareStorageReview, WorkspaceError> {
        let directory = storage::open_writable_local_directory(folder).map_err(storage_error)?;
        let registry = Registry::read(self.data_dir())?;
        let data = physical_location(self.data_dir()).map_err(storage_error)?;
        check_candidate(&data, &registry, &directory)?;
        Ok(BareStorageReview {
            candidate: StorageBinding {
                folder: directory.path,
                identity: directory.identity,
            },
            previous: registry.bare_storage,
        })
    }

    pub fn confirm_bare_storage(
        &self,
        review: BareStorageReview,
    ) -> Result<BareStorageStatus, WorkspaceError> {
        let directory = review.candidate.open()?;
        let data = physical_location(self.data_dir()).map_err(storage_error)?;
        // Refuse an overlapping app-data path before its mutation lock creates any files.
        check_app_overlap(&data, &directory.path)?;
        let _lock = Registry::lock(&data)?;
        let mut registry = Registry::read(&data)?;
        if registry.bare_storage != review.previous {
            return Err(WorkspaceError::new(
                "stale_storage_review",
                "The storage setting changed after review. Choose the folder again.",
            ));
        }
        check_candidate(&data, &registry, &directory)?;
        registry.bare_storage = Some(review.candidate.clone());
        registry.publish(&data, || {
            let checked = review.candidate.open()?;
            require_empty(&checked.path)
        })?;
        Ok(BareStorageStatus::Verified {
            folder: directory.path,
        })
    }
}

pub(crate) fn check_workspace_location(
    registry: &Registry,
    workspace: &OpenDirectory,
) -> Result<(), WorkspaceError> {
    if let Some(storage) = &registry.bare_storage
        && (storage.identity == workspace.identity || overlaps(&storage.folder, &workspace.path))
    {
        return Err(WorkspaceError::new(
            "storage_overlap",
            "Choose separate folders for the workspace and bare repository storage.",
        ));
    }
    Ok(())
}

fn check_candidate(
    data: &Path,
    registry: &Registry,
    directory: &OpenDirectory,
) -> Result<(), WorkspaceError> {
    check_app_overlap(data, &directory.path)?;
    if registry.workspaces.values().any(|workspace| {
        workspace.identity == directory.identity || overlaps(&workspace.folder, &directory.path)
    }) {
        return Err(WorkspaceError::new(
            "storage_overlap",
            "Choose a bare storage folder separate from every registered workspace.",
        ));
    }
    if registry.bare_storage.is_some() && registry.repository_ids().next().is_some() {
        return Err(WorkspaceError::new(
            "storage_in_use",
            "Managed repositories depend on the saved bare storage folder.",
        ));
    }
    check_pending_operations(data)?;
    require_empty(&directory.path)
}

fn require_empty(folder: &Path) -> Result<(), WorkspaceError> {
    if is_empty(folder)? {
        return Ok(());
    }
    Err(WorkspaceError::new(
        "storage_not_empty",
        "Choose an empty folder for bare repository storage.",
    ))
}

fn check_app_overlap(data: &Path, folder: &Path) -> Result<(), WorkspaceError> {
    if overlaps(data, folder) {
        return Err(WorkspaceError::new(
            "reserved_folder",
            "Choose a bare storage folder separate from Bearforge application data.",
        ));
    }
    Ok(())
}

pub(crate) fn check_pending_operations(data: &Path) -> Result<(), WorkspaceError> {
    let pending = data.join("operations").join("pending");
    match storage::check_directory_chain(&pending) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(storage_error(error)),
    }
    if fs::read_dir(pending)
        .map_err(storage_error)?
        .next()
        .transpose()
        .map_err(storage_error)?
        .is_some()
    {
        return Err(WorkspaceError::new(
            "storage_in_use",
            "Resolve the pending operation in Settings before making changes.",
        ));
    }
    Ok(())
}

fn storage_error(error: io::Error) -> WorkspaceError {
    WorkspaceError::new(
        "storage_unavailable",
        format!("Could not access a writable local bare storage folder ({error})."),
    )
}
