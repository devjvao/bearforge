use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    WorkspaceError, WorkspaceStore,
    git::Git,
    path_issue::{PathAsset, PathIssue, PathIssueKind},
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
        if !self.matches(&directory) {
            return Err(WorkspaceError::new(
                "storage_changed",
                "The bare storage folder was moved or replaced. Restore the original folder at its saved path.",
            ));
        }
        Ok(directory)
    }

    pub(crate) fn observe(&self) -> Result<OpenDirectory, PathIssue> {
        self.observe_with_writable_probe(storage::open_writable_local_directory)
    }

    fn observe_with_writable_probe(
        &self,
        probe: impl FnOnce(&Path) -> io::Result<OpenDirectory>,
    ) -> Result<OpenDirectory, PathIssue> {
        let replaced =
            || directory_issue(PathAsset::Storage, PathIssueKind::Replaced, &self.folder);
        let original = storage::open_directory(&self.folder)
            .map_err(|error| storage_observation_error(&self.folder, error))?;
        if !self.matches(&original) {
            return Err(replaced());
        }
        let directory = match probe(&self.folder) {
            Ok(directory) => directory,
            Err(error) => {
                verify_observed_storage_root(&original)?;
                return Err(storage_observation_error(&self.folder, error));
            }
        };
        if !self.matches(&directory) {
            return Err(replaced());
        }
        verify_observed_storage_root(&directory)?;
        Ok(directory)
    }

    fn matches(&self, directory: &OpenDirectory) -> bool {
        directory.identity == self.identity && storage::paths_equal(&directory.path, &self.folder)
    }
}

/// Observe a saved bare directory beneath a storage root already verified by the caller.
pub(crate) fn observe_repository(
    registry: &Registry,
    root: &OpenDirectory,
    repository_id: &str,
) -> Result<OpenDirectory, PathIssue> {
    observe_repository_with_lookup(registry, root, repository_id, |name| root.open_child(name))
}

fn observe_repository_with_lookup(
    registry: &Registry,
    root: &OpenDirectory,
    repository_id: &str,
    open_child: impl FnOnce(&std::ffi::OsStr) -> io::Result<OpenDirectory>,
) -> Result<OpenDirectory, PathIssue> {
    let name = format!("{repository_id}.git");
    let path = root.path.join(&name);
    let observed = open_child(std::ffi::OsStr::new(&name));
    // The child handle can still refer to the original when its root has moved.
    verify_observed_storage_root(root)?;
    let issue = |kind| directory_issue(PathAsset::Bare, kind, &path);
    let directory = observed.map_err(|error| issue(PathIssueKind::from_directory_error(&error)))?;
    registry
        .verify_repository_identity(repository_id, &directory.identity)
        .map_err(|_| issue(PathIssueKind::Replaced))?;
    if !storage::paths_equal(&directory.path, &path) {
        return Err(issue(PathIssueKind::Replaced));
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    directory.check_search_access().map_err(|error| {
        PathIssue::new(
            PathAsset::Bare,
            PathIssueKind::Inaccessible,
            &path,
            format!("Git needs search access to the managed bare folder ({error})."),
        )
    })?;
    let current = root.open_child(std::ffi::OsStr::new(&name));
    verify_observed_storage_root(root)?;
    let current = current.map_err(|error| issue(PathIssueKind::from_directory_error(&error)))?;
    if current.identity != directory.identity {
        return Err(issue(PathIssueKind::Replaced));
    }
    Ok(directory)
}

fn verify_observed_storage_root(root: &OpenDirectory) -> Result<(), PathIssue> {
    let observed = storage::open_directory(&root.path)
        .map_err(|error| storage_observation_error(&root.path, error))?;
    if observed.identity != root.identity || !storage::paths_equal(&observed.path, &root.path) {
        return Err(directory_issue(
            PathAsset::Storage,
            PathIssueKind::Replaced,
            &root.path,
        ));
    }
    Ok(())
}

fn storage_observation_error(path: &Path, error: io::Error) -> PathIssue {
    let kind = PathIssueKind::from_directory_error(&error);
    if kind == PathIssueKind::Inaccessible {
        return PathIssue::new(
            PathAsset::Storage,
            kind,
            path,
            format!(
                "Bare storage requires a writable local folder. Could not access the saved folder ({error})."
            ),
        );
    }
    directory_issue(PathAsset::Storage, kind, path)
}

pub(crate) fn verify_repository_metadata(bare: &OpenDirectory) -> Result<(), PathIssue> {
    let message = match Git::has_standalone_metadata_at(bare) {
        Ok(true) => return Ok(()),
        Ok(false) => "The managed bare repository is missing essential Git metadata.".into(),
        Err(error) => {
            format!("Could not verify the managed bare repository's Git metadata ({error}).")
        }
    };
    Err(PathIssue::new(
        PathAsset::Bare,
        PathIssueKind::InvalidGit,
        &bare.path,
        message,
    ))
}

pub(crate) fn verify_catalog_repository(
    registry: &Registry,
    root: &OpenDirectory,
    repository_id: &str,
    git: Option<&Git>,
) -> Result<(), PathIssue> {
    let bare = observe_repository(registry, root, repository_id)?;
    if registry.repository_identity(repository_id).is_none() {
        return Err(PathIssue::new(
            PathAsset::Bare,
            PathIssueKind::IdentityUnverified,
            &bare.path,
            "The catalog has no saved identity for this bare repository. Verify the original folder before relying on it.",
        ));
    }
    verify_repository_metadata(&bare)?;
    let message = match git {
        Some(git) => match git.advisory_repository_at(
            &bare,
            None,
            crate::git::GitRead::advisory(&std::sync::atomic::AtomicBool::new(false), None),
        ) {
            Ok(true) => return Ok(()),
            Ok(false) => {
                "The managed folder is not configured as a standalone bare repository.".to_owned()
            }
            Err(reason) => format!(
                "Could not verify the managed bare repository's Git configuration ({reason})."
            ),
        },
        None => {
            "Git is unavailable. Install Git to verify the managed bare repository's configuration."
                .to_owned()
        }
    };
    let kind = if git.is_some() {
        PathIssueKind::InvalidGit
    } else {
        PathIssueKind::Inaccessible
    };
    Err(PathIssue::new(PathAsset::Bare, kind, &bare.path, message))
}

fn directory_issue(asset: PathAsset, kind: PathIssueKind, path: &Path) -> PathIssue {
    let message = match kind {
        PathIssueKind::Missing => {
            "Restore the original folder at its saved path, then check again."
        }
        PathIssueKind::Replaced => {
            "The folder at this path was replaced. Restore the original, then check again."
        }
        _ => {
            "Check that the saved folder is on an available local drive and that Bearforge can access it."
        }
    };
    PathIssue::new(asset, kind, path, message)
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BareStorageStatus {
    Unconfigured,
    Verified {
        folder: PathBuf,
    },
    Unavailable {
        folder: PathBuf,
        detail: String,
        issue: PathIssue,
    },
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
        Ok(match saved.observe() {
            Ok(_) => BareStorageStatus::Verified {
                folder: saved.folder,
            },
            Err(issue) => BareStorageStatus::Unavailable {
                folder: saved.folder,
                detail: issue.message.clone(),
                issue,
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
            crate::workspace_root::check_bare_candidate(&registry, &checked)?;
            require_empty(&checked.path)
        })?;
        Ok(BareStorageStatus::Verified {
            folder: review.candidate.folder,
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
    crate::workspace_root::check_bare_candidate(registry, directory)?;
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

#[cfg(all(test, unix))]
mod observation_tests {
    use super::*;

    #[test]
    fn storage_observation_rechecks_a_successful_writable_probe() {
        let fixture = tempfile::tempdir().unwrap();
        let parent = fixture.path().canonicalize().unwrap();
        let folder = parent.join("storage");
        fs::create_dir(&folder).unwrap();
        let verified = storage::open_directory(&folder).unwrap();
        let saved = StorageBinding {
            folder: folder.clone(),
            identity: verified.identity,
        };

        let issue = saved
            .observe_with_writable_probe(|path| {
                let directory = storage::open_writable_local_directory(path).unwrap();
                fs::rename(&folder, parent.join("retained")).unwrap();
                fs::create_dir(&folder).unwrap();
                Ok(directory)
            })
            .err()
            .expect("replacement root should fail verification");

        assert_eq!(issue.asset, PathAsset::Storage);
        assert_eq!(issue.kind, PathIssueKind::Replaced);
    }

    #[test]
    fn repository_lookup_rechecks_replaced_child_with_unchanged_root() {
        let fixture = tempfile::tempdir().unwrap();
        let parent = fixture.path().canonicalize().unwrap();
        let folder = parent.join("storage");
        let bare = folder.join("api.git");
        fs::create_dir_all(&bare).unwrap();
        let root = storage::open_directory(&folder).unwrap();
        let original = storage::open_directory(&bare).unwrap();
        let mut registry = Registry::default();
        registry.register_repository(
            "api".into(),
            "https://example.invalid/api".into(),
            original.identity,
            None,
        );

        let issue = observe_repository_with_lookup(&registry, &root, "api", |name| {
            let opened = root.open_child(name).unwrap();
            fs::rename(&bare, parent.join("retained.git")).unwrap();
            fs::create_dir(&bare).unwrap();
            Ok(opened)
        })
        .err()
        .expect("replacement bare child should fail verification");

        assert_eq!(issue.asset, PathAsset::Bare);
        assert_eq!(issue.kind, PathIssueKind::Replaced);
    }

    #[test]
    fn repository_lookup_reports_storage_replacement_after_either_child_result() {
        for child_exists in [true, false] {
            let fixture = tempfile::tempdir().unwrap();
            let parent = fixture.path().canonicalize().unwrap();
            let storage = parent.join("storage");
            let moved = parent.join("moved");
            let bare = storage.join("api.git");
            fs::create_dir_all(&bare).unwrap();
            let root = storage::open_directory(&storage).unwrap();
            let directory = storage::open_directory(&bare).unwrap();
            let mut registry = Registry::default();
            registry.register_repository(
                "api".into(),
                "https://example.invalid/api".into(),
                directory.identity,
                None,
            );
            if !child_exists {
                fs::remove_dir(&bare).unwrap();
            }

            let issue = observe_repository_with_lookup(&registry, &root, "api", |name| {
                let result = root.open_child(name);
                assert_eq!(result.is_ok(), child_exists);
                fs::rename(&storage, &moved).unwrap();
                fs::create_dir(&storage).unwrap();
                result
            })
            .err()
            .expect("the storage path changed during the lookup");

            assert_eq!(issue.asset, PathAsset::Storage);
            assert_eq!(issue.kind, PathIssueKind::Replaced);
            assert_eq!(issue.path, storage);
        }
    }
}
