mod creation;
pub use creation::NamedWorkspaceError;

use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    WorkspaceError, WorkspaceStore,
    bare_storage::check_pending_operations,
    path_issue::{PathAsset, PathIssue, PathIssueKind},
    state::{Registry, storage_error as registry_io},
    storage::{self, DirectoryIdentity, OpenDirectory},
    workspace::{overlaps, physical_location},
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkspaceRootBinding {
    pub(crate) folder: PathBuf,
    pub(crate) identity: DirectoryIdentity,
}

impl WorkspaceRootBinding {
    pub(crate) fn binding(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(self.identity.volume.to_le_bytes());
        digest.update(self.identity.file.to_le_bytes());
        digest.update(self.identity.created.to_le_bytes());
        digest.update(self.folder.as_os_str().as_encoded_bytes());
        base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            digest.finalize(),
        )
    }

    fn matches(&self, directory: &OpenDirectory) -> bool {
        directory.identity == self.identity && storage::paths_equal(&directory.path, &self.folder)
    }

    fn open_saved(&self) -> Result<OpenDirectory, WorkspaceError> {
        let directory =
            storage::open_directory(&self.folder).map_err(|error| root_io(&self.folder, error))?;
        if !self.matches(&directory) {
            return Err(root_issue(&self.folder, PathIssueKind::Replaced, None));
        }
        Ok(directory)
    }

    pub(crate) fn open(&self) -> Result<OpenDirectory, WorkspaceError> {
        let _original = self.open_saved()?;
        let writable = storage::open_writable_local_directory(&self.folder);
        // Prefer evidence of a changed root over a failure from the writable probe.
        self.open_saved()?;
        let directory = writable.map_err(|error| root_io(&self.folder, error))?;
        if !self.matches(&directory) {
            return Err(root_issue(&self.folder, PathIssueKind::Replaced, None));
        }
        Ok(directory)
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum WorkspaceRootStatus {
    Unconfigured,
    Verified {
        folder: PathBuf,
        binding: String,
    },
    Unavailable {
        folder: PathBuf,
        detail: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        issue: Option<PathIssue>,
    },
}

impl WorkspaceRootStatus {
    fn verified(root: WorkspaceRootBinding) -> Self {
        Self::Verified {
            binding: root.binding(),
            folder: root.folder,
        }
    }
}

#[derive(Debug)]
pub struct WorkspaceRootReview {
    candidate: WorkspaceRootBinding,
    previous: Option<WorkspaceRootBinding>,
}

impl WorkspaceRootReview {
    pub fn folder(&self) -> &Path {
        &self.candidate.folder
    }
}

impl WorkspaceStore {
    pub fn workspace_root(&self) -> Result<WorkspaceRootStatus, WorkspaceError> {
        let registry = Registry::read(self.data_dir())?;
        let Some(saved) = registry.workspace_root.clone() else {
            return Ok(WorkspaceRootStatus::Unconfigured);
        };
        let data = physical_location(self.data_dir()).map_err(registry_io)?;
        let verified = saved
            .open()
            .and_then(|root| check_location(&data, &registry, &root));
        Ok(match verified {
            Ok(()) => WorkspaceRootStatus::verified(saved),
            Err(error) => WorkspaceRootStatus::Unavailable {
                folder: saved.folder,
                detail: error.to_string(),
                issue: error.issue().cloned(),
            },
        })
    }

    pub fn review_workspace_root(
        &self,
        folder: &Path,
    ) -> Result<WorkspaceRootReview, WorkspaceError> {
        let directory = storage::open_writable_local_directory(folder)
            .map_err(|error| root_io(folder, error))?;
        let data = physical_location(self.data_dir()).map_err(registry_io)?;
        let registry = Registry::read(self.data_dir())?;
        check_location(&data, &registry, &directory)?;
        check_pending_operations(&data)?;
        Ok(WorkspaceRootReview {
            candidate: WorkspaceRootBinding {
                folder: directory.path,
                identity: directory.identity,
            },
            previous: registry.workspace_root,
        })
    }

    pub fn confirm_workspace_root(
        &self,
        review: WorkspaceRootReview,
    ) -> Result<WorkspaceRootStatus, WorkspaceError> {
        let directory = review.candidate.open()?;
        let app_path = physical_location(self.data_dir()).map_err(registry_io)?;
        check_app_overlap(&app_path, &directory)?;
        storage::ensure_state_directory(&app_path).map_err(registry_io)?;
        let data = storage::open_directory(&app_path).map_err(registry_io)?;
        let _lock = Registry::lock_open(&data)?;
        let mut registry = Registry::read_open_allow_uninitialized(&data)?;
        if registry.workspace_root != review.previous {
            return Err(WorkspaceError::new(
                "stale_workspace_root_review",
                "Workspace Root changed after review. Choose the folder again.",
            ));
        }
        check_pending_operations(&data.path)?;
        check_location(&data.path, &registry, &directory)?;
        registry.workspace_root = Some(review.candidate.clone());
        registry.publish_open(&data, || {
            let current = review.candidate.open()?;
            check_location(&data.path, &registry, &current)?;
            Ok(current)
        })?;
        Ok(WorkspaceRootStatus::verified(review.candidate))
    }
}

pub(crate) fn check_location(
    data: &Path,
    registry: &Registry,
    root: &OpenDirectory,
) -> Result<(), WorkspaceError> {
    check_app_overlap(data, root)?;
    if let Some(bare) = &registry.bare_storage
        && overlaps_claim(root, &bare.folder, Some(&bare.identity))
    {
        return Err(WorkspaceError::new(
            "workspace_root_conflict",
            "Choose a Workspace Root separate from bare repository storage.",
        ));
    }
    if !registry.workspaces.is_empty() {
        // The root can contain registered workspaces. It cannot be contained by one.
        let ancestors = ancestry(&root.path).collect::<BTreeSet<_>>();
        if registry.workspaces.values().any(|saved| {
            root.path
                .ancestors()
                .any(|part| storage::paths_equal(part, &saved.folder))
                || ancestors.contains(&saved.identity)
        }) {
            return Err(WorkspaceError::new(
                "workspace_root_conflict",
                "Choose a Workspace Root outside registered workspace folders.",
            ));
        }
    }
    verify_root(root)
}

fn verify_root(root: &OpenDirectory) -> Result<(), WorkspaceError> {
    let current =
        storage::open_directory(&root.path).map_err(|error| root_io(&root.path, error))?;
    if current.identity != root.identity || !storage::paths_equal(&current.path, &root.path) {
        return Err(root_issue(&root.path, PathIssueKind::Replaced, None));
    }
    Ok(())
}

pub(crate) fn check_bare_candidate(
    registry: &Registry,
    candidate: &OpenDirectory,
) -> Result<(), WorkspaceError> {
    if let Some(root) = &registry.workspace_root
        && overlaps_claim(candidate, &root.folder, Some(&root.identity))
    {
        return Err(WorkspaceError::new(
            "storage_overlap",
            "Choose bare repository storage separate from Workspace Root.",
        ));
    }
    Ok(())
}

fn check_app_overlap(data: &Path, root: &OpenDirectory) -> Result<(), WorkspaceError> {
    let data_identity = storage::open_directory(data)
        .ok()
        .map(|directory| directory.identity);
    if overlaps_claim(root, data, data_identity.as_ref()) {
        return Err(WorkspaceError::new(
            "workspace_root_conflict",
            "Choose a Workspace Root separate from Bearforge application data.",
        ));
    }
    Ok(())
}

fn overlaps_claim(
    directory: &OpenDirectory,
    folder: &Path,
    identity: Option<&DirectoryIdentity>,
) -> bool {
    overlaps(&directory.path, folder)
        || identity
            .is_some_and(|identity| ancestry(&directory.path).any(|ancestor| &ancestor == identity))
        || ancestry(folder).any(|ancestor| ancestor == directory.identity)
}

fn ancestry(path: &Path) -> impl Iterator<Item = DirectoryIdentity> {
    path.ancestors().filter_map(|path| {
        storage::open_directory(path)
            .ok()
            .map(|opened| opened.identity)
    })
}

fn root_io(folder: &Path, error: io::Error) -> WorkspaceError {
    root_issue(
        folder,
        PathIssueKind::from_directory_error(&error),
        Some(error),
    )
}

fn root_issue(folder: &Path, kind: PathIssueKind, error: Option<io::Error>) -> WorkspaceError {
    let (code, message) = match kind {
        PathIssueKind::Missing => (
            "workspace_root_missing",
            "Workspace Root is missing. Restore the original folder or choose a new Workspace Root.",
        ),
        PathIssueKind::Replaced => (
            "workspace_root_replaced",
            "Workspace Root no longer leads to the reviewed folder. Restore it or choose a folder again.",
        ),
        _ => (
            "workspace_root_inaccessible",
            "Choose a writable local directory for Workspace Root.",
        ),
    };
    let message = match error {
        Some(error) if kind == PathIssueKind::Inaccessible => {
            format!("{message} Could not access the folder ({error}).")
        }
        _ => message.to_owned(),
    };
    WorkspaceError::for_path_issue(
        code,
        PathIssue::new(PathAsset::WorkspaceRoot, kind, folder, message),
    )
}
