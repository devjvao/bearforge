//! Rebuild only an absent, unused catalog destination. The original catalog
//! entry remains authoritative until the new bare directory is published.
use super::*;
use crate::{recovery_operation::fingerprint, storage::DirectoryIdentity};
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rebuild {
    data: DirectoryIdentity,
    previous: DirectoryIdentity,
    revision: String,
}

impl WorkspaceStore {
    pub fn review_repository_rebuild(&self, id: &str) -> Result<CloneReview, WorkspaceError> {
        if !valid_repository_id(id) {
            return Err(changed());
        }
        let data = storage::open_directory(self.data_dir()).map_err(file_error)?;
        let (registry, registry_revision) = Registry::read_with_revision_open(&data)?;
        check_pending_operations(&data.path)?;
        let binding = registry.bare_storage.as_ref().ok_or_else(changed)?;
        let storage = binding.open()?;
        let previous = registry
            .repository_identity(id)
            .ok_or_else(changed)?
            .clone();
        let destination = storage.path.join(format!("{id}.git"));
        let origin = registry.repository_origin(id).ok_or_else(changed)?;
        let rebuild = Rebuild {
            data: data.identity.clone(),
            previous,
            revision: fingerprint(&registry_revision),
        };
        rebuild.check_unused(&registry, id)?;
        check_absent(&storage, &destination)?;
        let source = match registry.repository_connection_id(id) {
            Some(connection) => CloneSource::connected(origin, connection, &data.path)?,
            None if Path::new(origin).is_absolute() => CloneSource::local(Path::new(origin))?,
            None => CloneSource::remote(origin)?,
        };
        if !source.valid_for_storage(&storage.path) || source.origin() != origin {
            return Err(changed());
        }
        check_capacity(&registry, id, &source)?;
        rebuild.recheck(&data)?;
        Ok(CloneReview {
            repository_id: id.to_owned(),
            source,
            destination,
            storage: binding.clone(),
            registry_revision,
            offered_accounts: None,
            rebuild: Some(rebuild),
        })
    }
}

impl Rebuild {
    fn check_unused(&self, registry: &Registry, id: &str) -> Result<(), WorkspaceError> {
        if registry
            .workspaces
            .values()
            .any(|w| w.members.contains_key(id))
        {
            return Err(conflict(
                "A workspace still uses this repository. Restore its original bare folder from a verified backup.",
            ));
        }
        if registry.repository_identity(id) != Some(&self.previous) {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn recheck(&self, data: &OpenDirectory) -> Result<(), WorkspaceError> {
        if data.identity != self.data
            || fingerprint(&Registry::read_revision_open(data)?) != self.revision
        {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn verify(
        &self,
        registry: &Registry,
        id: &str,
        source: &CloneSource,
        data: &OpenDirectory,
    ) -> Result<(), WorkspaceError> {
        self.recheck(data)?;
        self.check_unused(registry, id)?;
        if registry.repository_origin(id) != Some(source.origin().as_ref())
            || registry.repository_connection_id(id)
                != source.grant().map(|g| g.connection_id.as_str())
        {
            return Err(changed());
        }
        Ok(())
    }
}

pub(super) fn check_absent(storage: &OpenDirectory, path: &Path) -> Result<(), WorkspaceError> {
    let name = path.file_name().ok_or_else(changed)?;
    if storage.has_entry(name).map_err(file_error)? {
        return Err(occupied_destination(path));
    }
    for other in storage.entry_names().map_err(file_error)? {
        if storage::names::equivalent_child_name(name, &other.map_err(file_error)?, false) {
            return Err(occupied_destination(path));
        }
    }
    storage.verify_location().map_err(file_error)
}

fn changed() -> WorkspaceError {
    conflict(
        "The saved repository identity, origin or catalog changed. Review the missing repository again.",
    )
}
