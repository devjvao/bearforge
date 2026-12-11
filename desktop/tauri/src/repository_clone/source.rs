use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use super::{conflict, file_error, find_git, git_error};
use crate::{
    WorkspaceError,
    connections::{ConnectionStore, GitGrantBinding},
    git::{Git, RemoteUrl},
    storage::{self, DirectoryIdentity, OpenDirectory},
};

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CloneSourceKind {
    Remote,
    Local,
}

// The original local-only journal stored LocalSource directly.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum CloneSource {
    Local(LocalSource),
    Remote {
        url: RemoteUrl,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grant: Option<GitGrantBinding>,
    },
}

impl CloneSource {
    pub fn local(path: &Path) -> Result<Self, WorkspaceError> {
        LocalSource::inspect(&find_git()?, path).map(Self::Local)
    }

    pub fn remote(value: &str) -> Result<Self, WorkspaceError> {
        let url = RemoteUrl::parse(value).map_err(conflict)?;
        Ok(Self::Remote { url, grant: None })
    }

    pub fn connected(
        value: &str,
        connection_id: &str,
        data: &Path,
    ) -> Result<Self, WorkspaceError> {
        let url = RemoteUrl::parse(value).map_err(conflict)?;
        if !url.is_https() {
            return Err(conflict(
                "A saved Git connection requires an HTTPS repository URL.",
            ));
        }
        let grant = ConnectionStore::new(data)
            .binding_for(connection_id, url.as_str())
            .map_err(conflict)?;
        Ok(Self::Remote {
            url,
            grant: Some(grant),
        })
    }

    pub fn grant(&self) -> Option<&GitGrantBinding> {
        match self {
            Self::Remote { grant, .. } => grant.as_ref(),
            Self::Local(_) => None,
        }
    }

    pub fn check_grant(&self, data: &Path) -> Result<(), WorkspaceError> {
        if let Self::Remote {
            url,
            grant: Some(grant),
        } = self
        {
            let current = ConnectionStore::new(data)
                .binding_for(&grant.connection_id, url.as_str())
                .map_err(conflict)?;
            if &current != grant {
                return Err(conflict(
                    "Git access changed after review. Review the clone again.",
                ));
            }
        }
        Ok(())
    }

    pub fn origin(&self) -> Cow<'_, str> {
        match self {
            Self::Local(source) => source.path.to_string_lossy(),
            Self::Remote { url, .. } => Cow::Borrowed(url.as_str()),
        }
    }

    pub fn kind(&self) -> CloneSourceKind {
        match self {
            Self::Local(_) => CloneSourceKind::Local,
            Self::Remote { .. } => CloneSourceKind::Remote,
        }
    }

    pub fn valid_for_storage(&self, storage: &Path) -> bool {
        match self {
            Self::Local(source) => {
                source.path.is_absolute()
                    && source
                        .path
                        .to_str()
                        .is_some_and(|s| !s.chars().any(char::is_control))
                    && source.git_dir.is_absolute()
                    && !source.contains_storage(storage)
            }
            Self::Remote { url, grant } => grant.as_ref().is_none_or(|g| {
                url.is_https()
                    && crate::state::valid_uuid(&g.connection_id)
                    && crate::state::valid_uuid(&g.grant_id)
            }),
        }
    }

    pub fn verify(
        &self,
        git: &Git,
    ) -> Result<Option<(OpenDirectory, OpenDirectory)>, WorkspaceError> {
        match self {
            Self::Local(source) => source.verify(git).map(Some),
            Self::Remote { .. } => Ok(None),
        }
    }

    pub fn clone_into(
        &self,
        git: &Git,
        destination: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), String> {
        match self {
            Self::Local(source) => git.clone_local_bare(&source.path, destination, cancel),
            Self::Remote { url, .. } => git.clone_remote_bare(url, destination, cancel),
        }
    }

    pub fn verify_clone(&self, git: &Git, bare: &Path) -> Result<(), String> {
        match self {
            Self::Local(source) => git.verify_bare_clone(bare, &source.path),
            Self::Remote { url, .. } => git.verify_remote_bare(bare, url),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct LocalSource {
    path: PathBuf,
    identity: DirectoryIdentity,
    git_dir: PathBuf,
    git_identity: DirectoryIdentity,
}

impl LocalSource {
    fn contains_storage(&self, storage: &Path) -> bool {
        storage.ancestors().any(|ancestor| {
            storage::paths_equal(ancestor, &self.path)
                || storage::paths_equal(ancestor, &self.git_dir)
        })
    }

    fn inspect(git: &Git, path: &Path) -> Result<Self, WorkspaceError> {
        let selected = storage::open_directory(path).map_err(file_error)?;
        if selected
            .path
            .to_str()
            .is_none_or(|s| s.chars().any(char::is_control))
        {
            return Err(conflict("Choose a local source with a valid text path."));
        }
        let common = git
            .validate_clone_source(&selected.path)
            .map_err(git_error)?;
        let metadata = storage::open_directory(&common).map_err(file_error)?;
        Ok(Self {
            path: selected.path,
            identity: selected.identity,
            git_dir: metadata.path,
            git_identity: metadata.identity,
        })
    }

    fn verify(&self, git: &Git) -> Result<(OpenDirectory, OpenDirectory), WorkspaceError> {
        let selected = storage::open_directory(&self.path).map_err(file_error)?;
        let metadata = storage::open_directory(
            &git.validate_clone_source(&selected.path)
                .map_err(git_error)?,
        )
        .map_err(file_error)?;
        if selected.identity != self.identity
            || metadata.identity != self.git_identity
            || !storage::paths_equal(&metadata.path, &self.git_dir)
            || !storage::paths_equal(&selected.path, &self.path)
        {
            return Err(conflict(
                "The reviewed Git source changed. Restore the original repository or review a new clone.",
            ));
        }
        Ok((selected, metadata))
    }
}
