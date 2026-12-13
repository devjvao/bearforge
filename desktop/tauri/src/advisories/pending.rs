use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Instant,
};

use crate::{
    WorkspaceError,
    operation_file::BoundPending,
    repository_clone::pending_advisory_destinations,
    storage::{self, DirectoryIdentity, OpenDirectory},
    workspace_add::pending_advisory_checkout,
};

use super::{ADVISORY_ENTRY_LIMIT, AdvisoryScope, scan_expired};

#[derive(Default)]
pub(super) struct Destinations {
    claims: Vec<(PathBuf, DirectoryIdentity)>,
    pub(super) capped: bool,
    pub(super) inaccessible: bool,
}

impl Destinations {
    pub(super) fn load(
        data: &Path,
        scope: AdvisoryScope<'_>,
        root: &OpenDirectory,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<Self, WorkspaceError> {
        let mut destinations = Self::default();
        if scan_expired(cancel, deadline)? {
            destinations.capped = true;
            return Ok(destinations);
        }
        let Ok(data) = storage::open_directory(data) else {
            destinations.inaccessible = true;
            return Ok(destinations);
        };
        let pending = match BoundPending::open_if_exists(&data) {
            Ok(Some(pending)) => pending,
            Ok(None) => return Ok(destinations),
            Err(_) => {
                destinations.inaccessible = true;
                return Ok(destinations);
            }
        };
        let Ok(entries) = pending.entry_names() else {
            destinations.inaccessible = true;
            return Ok(destinations);
        };
        let mut entries = entries.enumerate();
        loop {
            if scan_expired(cancel, deadline)? {
                destinations.capped = true;
                break;
            }
            let Some((index, entry)) = entries.next() else {
                break;
            };
            if index == ADVISORY_ENTRY_LIMIT {
                destinations.capped = true;
                break;
            }
            let Ok(name) = entry else {
                destinations.inaccessible = true;
                continue;
            };
            let Some(name) = name.to_str() else {
                destinations.inaccessible = true;
                continue;
            };
            let checked = match scope {
                AdvisoryScope::Workspace(id) => pending_advisory_checkout(&pending, name, id, root)
                    .map(|claim| claim.into_iter().collect()),
                AdvisoryScope::Storage => pending_advisory_destinations(&pending, name, root),
            };
            match checked {
                Ok(claims) => destinations.claims.extend(claims),
                Err(_) => destinations.inaccessible = true,
            }
        }
        if pending.verify_location().is_err() {
            destinations.claims.clear();
            destinations.inaccessible = true;
        }
        Ok(destinations)
    }

    pub(super) fn permits_unmanaged(&self, candidate: &OpenDirectory) -> bool {
        !self.capped
            && !self.inaccessible
            && !self.claims.iter().any(|(path, identity)| {
                *identity == candidate.identity && storage::paths_equal(path, &candidate.path)
            })
    }

    pub(super) fn permits_unmanaged_path(&self, candidate: &Path) -> bool {
        if self.capped || self.inaccessible {
            return false;
        }
        storage::open_directory(candidate).is_ok_and(|observed| {
            !self.claims.iter().any(|(path, identity)| {
                storage::paths_equal(path, candidate) && observed.identity == *identity
            })
        })
    }
}
