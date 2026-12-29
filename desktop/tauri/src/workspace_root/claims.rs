#[cfg(target_os = "linux")]
mod mounts;

use std::{
    collections::HashMap,
    ffi::OsStr,
    io,
    path::{Path, PathBuf},
};

use crate::{
    WorkspaceError,
    state::Registry,
    storage::{self, DirectoryIdentity, OpenDirectory, names},
};

pub(crate) struct Claims {
    identities: HashMap<PathBuf, Option<DirectoryIdentity>>,
    #[cfg(target_os = "linux")]
    mounts: mounts::Mounts,
}

impl Claims {
    pub(crate) fn read(anchor: &OpenDirectory) -> io::Result<Self> {
        Ok(Self {
            identities: HashMap::from([(anchor.path.clone(), Some(anchor.identity.clone()))]),
            #[cfg(target_os = "linux")]
            mounts: mounts::Mounts::read()?,
        })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn includes_mount(&self, path: &Path) -> bool {
        self.mounts.includes_mount(path)
    }

    pub(crate) fn contains(
        &mut self,
        parent: &Path,
        saved: Option<&DirectoryIdentity>,
        child: &Path,
    ) -> io::Result<bool> {
        if self.contains_location(parent, child) {
            return Ok(true);
        }
        // The saved name is still claimed after a replacement. Its current
        // identity lets us detect an alias of that name in the candidate chain.
        let current = self.identity(parent)?;
        if saved.is_none() && current.is_none() {
            return Ok(false);
        }
        for path in absolute_ancestors(child) {
            if let Some(identity) = self.identity(path)?.as_ref()
                && (Some(identity) == saved || Some(identity) == current.as_ref())
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn overlaps(
        &mut self,
        directory: &OpenDirectory,
        claimed_path: &Path,
        claimed_identity: Option<&DirectoryIdentity>,
    ) -> io::Result<bool> {
        Ok(
            self.contains(claimed_path, claimed_identity, &directory.path)?
                || self.contains(&directory.path, Some(&directory.identity), claimed_path)?,
        )
    }

    fn contains_location(&self, parent: &Path, child: &Path) -> bool {
        let lexical = absolute_ancestors(child).any(|path| path == parent);
        #[cfg(target_os = "linux")]
        return lexical || self.mounts.contains(parent, child);
        #[cfg(not(target_os = "linux"))]
        lexical
    }

    fn overlaps_location(&self, first: &Path, second: &Path) -> bool {
        self.contains_location(first, second) || self.contains_location(second, first)
    }

    fn identity(&mut self, path: &Path) -> io::Result<Option<DirectoryIdentity>> {
        if let Some(cached) = self.identities.get(path) {
            return Ok(cached.clone());
        }
        let value = match storage::inspect_directory_identity(path) {
            Ok(identity) => Some(identity),
            Err(error) if is_absent_directory(&error) => None,
            Err(error) => return Err(error),
        };
        self.identities.insert(path.to_path_buf(), value.clone());
        Ok(value)
    }

    fn claims_child_name(
        &mut self,
        root: &OpenDirectory,
        requested: &OsStr,
        claim: &Path,
        case_sensitive: bool,
    ) -> io::Result<bool> {
        for component in absolute_ancestors(claim) {
            let (Some(name), Some(parent)) = (component.file_name(), component.parent()) else {
                continue;
            };
            if names::equivalent_child_name(name, requested, case_sensitive)
                && self.identity(parent)?.as_ref() == Some(&root.identity)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn absolute_ancestors(path: &Path) -> impl Iterator<Item = &Path> {
    path.ancestors().take_while(|path| path.is_absolute())
}

fn is_absent_directory(error: &io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return true;
    }
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::InvalidInput
    )
}

pub(super) fn check_saved_claims(
    registry: &Registry,
    root: &OpenDirectory,
    destination: &Path,
    observed: Option<&DirectoryIdentity>,
) -> Result<(), WorkspaceError> {
    if registry.workspaces.is_empty() {
        return Ok(());
    }
    let requested = destination
        .file_name()
        .expect("workspace names are leaf components");
    let case_sensitive = names::case_sensitive_in(root) == Some(true);
    let mut claims = Claims::read(root).map_err(claim_error)?;
    for workspace in registry.workspaces.values() {
        let overlap = observed == Some(&workspace.identity)
            || claims.overlaps_location(destination, &workspace.folder)
            || claims
                .claims_child_name(root, requested, &workspace.folder, case_sensitive)
                .map_err(claim_error)?;
        let mut physical_overlap = false;
        if !overlap && let Some(identity) = observed {
            physical_overlap = claims
                .contains(destination, Some(identity), &workspace.folder)
                .map_err(claim_error)?;
        }
        // Every member already lies under the workspace's path claim. A
        // nested mount can establish an additional claim elsewhere on disk.
        #[cfg(target_os = "linux")]
        let checkout_overlap = claims.mounts.has_nested_mounts(&workspace.folder)
            && workspace.members.keys().any(|repository| {
                claims.overlaps_location(destination, &workspace.folder.join(repository))
            });
        #[cfg(not(target_os = "linux"))]
        let checkout_overlap = false;
        if overlap || physical_overlap || checkout_overlap {
            return Err(WorkspaceError::new(
                "workspace_destination_claimed",
                "A saved workspace or managed checkout already claims this location.",
            ));
        }
    }
    Ok(())
}

fn claim_error(error: io::Error) -> WorkspaceError {
    WorkspaceError::new(
        "workspace_destination_unverified",
        format!("Could not verify that the destination is separate from saved folders ({error})."),
    )
}
