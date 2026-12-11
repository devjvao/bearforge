use super::{Connection, ConnectionStore, registry::Database};
use crate::{WorkspaceStore, bare_storage::check_pending_operations, state::Registry};
use serde::Serialize;

#[derive(Serialize)]
pub struct ReassignmentAccount {
    pub id: String,
    pub name: String,
    pub authorized: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReassignmentOptions {
    pub origin: String,
    pub previous_connection_id: String,
    pub accounts: Vec<ReassignmentAccount>,
}

fn orphaned_origin<'a>(
    registry: &'a Registry,
    db: &Database,
    repository_id: &str,
) -> Result<(&'a str, &'a str), String> {
    // Registry validation requires an exact HTTPS origin for any attached account.
    let old = registry
        .repository_connection_id(repository_id)
        .ok_or("This repository has no saved connection to replace.")?;
    if db.saved.contains_key(old) {
        return Err("The repository's current connection is still available.".into());
    }
    let origin = registry
        .repository_origin(repository_id)
        .ok_or("The managed repository is missing.")?;
    Ok((old, origin))
}

fn checked_origin<'a>(
    registry: &'a Registry,
    db: &Database,
    repository_id: &str,
    previous: &str,
    expected: &str,
) -> Result<&'a str, String> {
    let (old, origin) = orphaned_origin(registry, db, repository_id)?;
    if old != previous || origin != expected {
        return Err("The repository connection or origin changed. Review it again.".into());
    }
    Ok(origin)
}

impl WorkspaceStore {
    pub fn repository_reassignment_options(
        &self,
        repository_id: &str,
    ) -> Result<ReassignmentOptions, String> {
        let registry = Registry::read(self.data_dir()).map_err(|e| e.to_string())?;
        let db = ConnectionStore::new(self.data_dir()).read()?;
        let (old, origin) = orphaned_origin(&registry, &db, repository_id)?;
        let mut accounts: Vec<_> = db
            .saved
            .values()
            .filter(|s| s.connection.repository(origin).is_ok())
            .map(|s| ReassignmentAccount {
                id: s.connection.id.clone(),
                name: s.connection.name.clone(),
                authorized: s.grants.contains_key(origin),
            })
            .collect();
        accounts.sort_by_key(|a| a.name.to_lowercase());
        Ok(ReassignmentOptions {
            previous_connection_id: old.into(),
            origin: origin.into(),
            accounts,
        })
    }

    pub fn authorize_reassignment(
        &self,
        repository_id: &str,
        previous: &str,
        expected: &str,
        next: &str,
    ) -> Result<(), String> {
        let data = self.data_dir();
        let _lock = Registry::lock(data).map_err(|e| e.to_string())?;
        check_pending_operations(data).map_err(|e| e.to_string())?;
        let registry = Registry::read(data).map_err(|e| e.to_string())?;
        let connections = ConnectionStore::new(data);
        let origin = checked_origin(
            &registry,
            &connections.read()?,
            repository_id,
            previous,
            expected,
        )?;
        connections.authorize_git(next, origin).map(|_| ())
    }

    pub fn reassign_repository(
        &self,
        repository_id: &str,
        previous: &str,
        expected: &str,
        next: &str,
    ) -> Result<(), String> {
        self.reassign_repository_with(
            repository_id,
            previous,
            expected,
            next,
            ConnectionStore::verify_git_access,
        )
    }

    pub(super) fn reassign_repository_with(
        &self,
        repository_id: &str,
        previous: &str,
        expected: &str,
        next: &str,
        verify: impl FnOnce(&Connection, &str) -> Result<(), String>,
    ) -> Result<(), String> {
        let data = self.data_dir();
        let _registry_lock = Registry::lock(data).map_err(|e| e.to_string())?;
        check_pending_operations(data).map_err(|e| e.to_string())?;
        let mut registry = Registry::read(data).map_err(|e| e.to_string())?;
        // Match clone/import lock ordering. Hold the selected grant and secret
        // stable through the Git read and the catalog's atomic publication.
        let connections = ConnectionStore::new(data);
        let (_accounts_lock, db) = connections.lock()?;
        let origin = checked_origin(&registry, &db, repository_id, previous, expected)?;
        let saved = db
            .saved
            .get(next)
            .ok_or("The selected connection is no longer available.")?;
        saved.connection.repository(origin)?;
        if !saved.grants.contains_key(origin) {
            return Err("Authorize Git access for this exact repository first.".into());
        }
        verify(&saved.connection, origin)?;
        registry
            .set_repository_connection(repository_id, next)
            .map_err(|e| e.to_string())?;
        registry.publish(data, || Ok(())).map_err(|e| e.to_string())
    }
}
