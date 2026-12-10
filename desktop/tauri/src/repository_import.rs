use crate::{
    WorkspaceError, WorkspaceStore,
    bare_storage::{StorageBinding, check_pending_operations},
    connections::{Connection, ConnectionStore, DiscoveredRepository, GitGrantBinding},
    state::{Registry, valid_repository_id},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
};

fn conflict(message: impl Into<String>) -> WorkspaceError {
    WorkspaceError::new("import_conflict", message)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCandidate {
    pub id: String,
    pub full_name: String,
    pub repository_id: String,
    pub clone_url: String,
    pub disabled_reason: Option<String>,
}

#[derive(Clone)]
pub struct Discovery {
    connection_id: String,
    pub rows: Vec<ImportCandidate>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImportRow {
    pub id: String,
    pub full_name: String,
    pub repository_id: String,
    pub clone_url: String,
    pub destination: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) grant: Option<GitGrantBinding>,
    // Older journals lack a revocation checkpoint. Only an already-published
    // matching grant can establish consent for an interrupted legacy request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reviewed_revocation: Option<u64>,
}

pub struct ImportReview {
    pub(crate) connection_id: String,
    pub(crate) storage: StorageBinding,
    pub(crate) revision: Vec<u8>,
    pub rows: Vec<ImportRow>,
}

pub(crate) fn connection_by_id(
    store: &ConnectionStore,
    id: &str,
) -> Result<Connection, WorkspaceError> {
    store.get(id).map_err(conflict)
}

#[cfg(test)]
thread_local! {
    static REGISTRY_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn registered_keys(registry: &Registry, connection: &Connection) -> HashSet<String> {
    #[cfg(test)]
    REGISTRY_SCANS.set(REGISTRY_SCANS.get() + 1);
    registry
        .repository_ids()
        .filter_map(|id| registry.repository_origin(id))
        .filter_map(|origin| connection.repository_key(origin).ok().flatten())
        .map(|key| key.to_ascii_lowercase())
        .collect()
}

fn check_candidate(
    registry: &Registry,
    connection: &Connection,
    keys: &HashSet<String>,
    id: &str,
    url: &str,
    destination: &Path,
) -> Result<(), WorkspaceError> {
    if !valid_repository_id(id) {
        return Err(conflict(
            "The repository name cannot be used as a portable storage folder.",
        ));
    }
    let key = connection
        .repository_key(url)
        .map_err(conflict)?
        .ok_or_else(|| conflict("The repository is outside this connection."))?;
    if keys.contains(&key.to_ascii_lowercase()) {
        return Err(conflict("This repository is already registered."));
    }
    if registry.repository_origin(id).is_some() {
        return Err(conflict(
            "Another registered repository uses this storage name.",
        ));
    }
    match fs::symlink_metadata(destination) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(conflict(
            "The bare storage destination is already occupied.",
        )),
        Err(_) => Err(conflict(
            "The bare storage destination cannot be inspected.",
        )),
    }
}

pub(crate) struct ImportCatalog {
    connection: Connection,
    registered: HashSet<String>,
}

impl ImportCatalog {
    pub(crate) fn new(registry: &Registry, connection: Connection) -> Self {
        let registered = registered_keys(registry, &connection);
        Self {
            connection,
            registered,
        }
    }

    pub(crate) fn check_row(
        &self,
        registry: &Registry,
        row: &ImportRow,
    ) -> Result<(), WorkspaceError> {
        let storage = registry
            .bare_storage
            .as_ref()
            .ok_or_else(|| conflict("Configure bare storage in Settings."))?;
        if row.destination != storage.folder.join(format!("{}.git", row.repository_id)) {
            return Err(conflict("The reviewed bare destination has changed."));
        }
        check_candidate(
            registry,
            &self.connection,
            &self.registered,
            &row.repository_id,
            &row.clone_url,
            &row.destination,
        )
    }

    pub(crate) fn record_registration(&mut self, url: &str) -> Result<(), WorkspaceError> {
        if let Some(key) = self.connection.repository_key(url).map_err(conflict)? {
            self.registered.insert(key.to_ascii_lowercase());
        }
        Ok(())
    }
}

impl ImportReview {
    pub(crate) fn check_catalog_capacity(&self, registry: &Registry) -> Result<(), WorkspaceError> {
        registry.check_clone_capacity(self.rows.iter().map(|row| {
            (
                row.repository_id.as_str(),
                row.clone_url.as_str(),
                Some(self.connection_id.as_str()),
            )
        }))
    }

    pub(crate) fn revalidate(
        &self,
        registry: &Registry,
        revision: &[u8],
        catalog: &ImportCatalog,
    ) -> Result<(), WorkspaceError> {
        if self.revision != revision
            || registry.bare_storage.as_ref() != Some(&self.storage)
            || self.connection_id != catalog.connection.id
        {
            return Err(conflict(
                "Storage, catalog or connection changed. Review the import again.",
            ));
        }
        self.storage.open()?;
        for row in &self.rows {
            catalog.check_row(registry, row)?;
        }
        self.check_catalog_capacity(registry)
    }
}

impl WorkspaceStore {
    pub fn discover_for_import(&self, connection_id: &str) -> Result<Discovery, WorkspaceError> {
        self.discover_for_import_with_cancel(
            connection_id,
            &std::sync::atomic::AtomicBool::new(false),
        )
    }

    pub fn discover_for_import_with_cancel(
        &self,
        connection_id: &str,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<Discovery, WorkspaceError> {
        let store = ConnectionStore::new(self.data_dir());
        let connection = connection_by_id(&store, connection_id)?;
        let registry = Registry::read(self.data_dir())?;
        let storage = registry
            .bare_storage
            .as_ref()
            .ok_or_else(|| conflict("Configure bare storage in Settings."))?
            .open()?;
        check_pending_operations(self.data_dir())?;
        let found = store
            .discover_with_cancel(connection_id, cancelled)
            .map_err(conflict)?;
        if cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return Err(conflict("Repository discovery was canceled."));
        }
        let rows = candidates(found, &registry, &connection, &storage.path)?;
        Ok(Discovery {
            connection_id: connection_id.to_owned(),
            rows,
        })
    }

    pub fn review_import(
        &self,
        discovery: &Discovery,
        ids: &[String],
    ) -> Result<ImportReview, WorkspaceError> {
        let selected: HashSet<_> = ids.iter().collect();
        if selected.is_empty() || selected.len() != ids.len() {
            return Err(conflict(
                "Choose one or more distinct repositories to import.",
            ));
        }
        let (registry, revision) = Registry::read_with_revision(self.data_dir())?;
        let binding = registry
            .bare_storage
            .as_ref()
            .ok_or_else(|| conflict("Configure bare storage in Settings."))?;
        let storage = binding.open()?;
        check_pending_operations(self.data_dir())?;
        let store = ConnectionStore::new(self.data_dir());
        let saved = store.saved(&discovery.connection_id).map_err(conflict)?;
        let catalog = ImportCatalog::new(&registry, saved.connection.clone());
        let mut rows = Vec::with_capacity(selected.len());
        for candidate in discovery.rows.iter().filter(|r| selected.contains(&r.id)) {
            if let Some(reason) = &candidate.disabled_reason {
                return Err(conflict(reason));
            }
            let row = ImportRow {
                id: candidate.id.clone(),
                full_name: candidate.full_name.clone(),
                repository_id: candidate.repository_id.clone(),
                clone_url: candidate.clone_url.clone(),
                destination: storage
                    .path
                    .join(format!("{}.git", candidate.repository_id)),
                grant: saved.binding(&candidate.clone_url),
                reviewed_revocation: Some(saved.revocation(&candidate.clone_url)),
            };
            catalog.check_row(&registry, &row)?;
            rows.push(row);
        }
        if rows.len() != selected.len() {
            return Err(conflict(
                "Repository selection no longer matches discovery.",
            ));
        }
        let review = ImportReview {
            connection_id: saved.connection.id,
            storage: binding.clone(),
            revision,
            rows,
        };
        review.check_journal_capacity()?;
        review.check_catalog_capacity(&registry)?;
        Ok(review)
    }
}

fn candidates(
    found: Vec<DiscoveredRepository>,
    registry: &Registry,
    connection: &Connection,
    folder: &Path,
) -> Result<Vec<ImportCandidate>, WorkspaceError> {
    let keys = registered_keys(registry, connection);
    let mut destinations = HashMap::new();
    let mut ids = HashSet::new();
    for repo in &found {
        if !ids.insert(&repo.id) {
            return Err(conflict(
                "The provider returned duplicate repository identifiers.",
            ));
        }
        *destinations
            .entry(repo.name.to_ascii_lowercase())
            .or_insert(0) += 1;
    }
    let mut rows: Vec<_> = found
        .into_iter()
        .map(|repo| {
            let id = repo.name.to_ascii_lowercase();
            let reason = if destinations[&id] > 1 {
                Some("Multiple discovered repositories use this storage name.".into())
            } else {
                check_candidate(
                    registry,
                    connection,
                    &keys,
                    &id,
                    &repo.clone_url,
                    &folder.join(format!("{id}.git")),
                )
                .err()
                .map(|e| e.to_string())
            };
            ImportCandidate {
                id: repo.id,
                full_name: repo.full_name,
                repository_id: id,
                clone_url: repo.clone_url,
                disabled_reason: reason,
            }
        })
        .collect();
    rows.sort_by(|a, b| a.full_name.cmp(&b.full_name));
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{connections::Provider, storage};

    #[test]
    fn discovery_reports_existing_origins_case_collisions_and_occupied_destinations() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().canonicalize().unwrap();
        let connection = Connection {
            id: "fixture".into(),
            name: "Fixture".into(),
            provider: Provider::Github,
            installation: "https://github.com".into(),
            username: String::new(),
            workspace: String::new(),
            account: "fixture".into(),
            git_repositories: Vec::new(),
        };
        let mut registry = Registry::default();
        registry.register_repository(
            "custom-id".into(),
            "git@github.com:team/already.git".into(),
            storage::open_directory(&folder).unwrap().identity,
            None,
        );
        fs::write(folder.join("taken.git"), "preserve").unwrap();
        let repos = [
            "team/already",
            "else/API",
            "team/api",
            "team/taken",
            "team/con",
            "team/new",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, full)| DiscoveredRepository {
            id: i.to_string(),
            full_name: full.into(),
            name: full.split('/').nth(1).unwrap().into(),
            clone_url: format!("https://github.com/{full}.git"),
        })
        .collect();
        let rows = candidates(repos, &registry, &connection, &folder).unwrap();
        for row in rows {
            assert_eq!(
                row.disabled_reason.is_none(),
                row.full_name == "team/new",
                "{}",
                row.full_name
            );
        }
        assert_eq!(
            fs::read_to_string(folder.join("taken.git")).unwrap(),
            "preserve"
        );
    }

    fn import_review_fixture(
        count: usize,
    ) -> (tempfile::TempDir, WorkspaceStore, Discovery, Vec<String>) {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("state");
        let store = WorkspaceStore::new(data.clone());
        let bare = temp.path().join("bare");
        fs::create_dir(&bare).unwrap();
        store
            .confirm_bare_storage(store.review_bare_storage(&bare).unwrap())
            .unwrap();
        let connection_id = uuid::Uuid::new_v4().to_string();
        let saved = serde_json::json!({"id":connection_id,"name":"Fixture","provider":"github","installation":"https://github.com","username":"","account":"fixture","workspace":"","gitRepositories":[]});
        let db = serde_json::json!({"version":1,"saved":{&connection_id:{"connection":saved,"grants":{}}},"cleanup":[]});
        fs::create_dir(data.join("provider-connections")).unwrap();
        fs::write(
            data.join("provider-connections/connections.json"),
            serde_json::to_vec(&db).unwrap(),
        )
        .unwrap();
        let mut registry = Registry::read(&data).unwrap();
        let identity = crate::storage::open_directory(&bare).unwrap().identity;
        for i in 0..32 {
            registry.register_repository(
                format!("registered-{i}"),
                format!("https://github.com/fixture/registered-{i}.git"),
                identity.clone(),
                None,
            );
        }
        registry.publish(&data, || Ok(())).unwrap();
        let ids: Vec<_> = (0..count).map(|i| format!("repo{i}")).collect();
        let discovery = Discovery {
            connection_id: connection_id.clone(),
            rows: ids
                .iter()
                .map(|id| ImportCandidate {
                    id: id.clone(),
                    repository_id: id.clone(),
                    full_name: format!("fixture/{id}"),
                    clone_url: format!("https://github.com/fixture/{id}.git"),
                    disabled_reason: None,
                })
                .collect(),
        };
        (temp, store, discovery, ids)
    }

    #[test]
    fn oversized_selection_can_be_reduced_without_discovering_again() {
        let (_temp, store, discovery, ids) = import_review_fixture(2048);
        let error = store
            .review_import(&discovery, &ids)
            .err()
            .expect("review accepted an unjournalable batch");
        assert!(error.to_string().contains("smaller batch"));
        assert!(store.list_import_operations().unwrap().is_empty());
        assert_eq!(
            store
                .review_import(&discovery, &ids[..1])
                .unwrap()
                .rows
                .len(),
            1
        );
    }

    #[test]
    fn import_review_and_confirmation_scan_each_registry_snapshot_once() {
        let (_temp, store, discovery, ids) = import_review_fixture(24);
        REGISTRY_SCANS.set(0);
        let review = store.review_import(&discovery, &ids).unwrap();
        assert_eq!(REGISTRY_SCANS.get(), 1, "scan once for all selected rows");
        REGISTRY_SCANS.set(0);
        let pause = std::sync::atomic::AtomicBool::new(false);
        let result = store
            .confirm_import(review, &pause, |_| {
                pause.store(true, std::sync::atomic::Ordering::Release)
            })
            .unwrap();
        assert!(result.can_resume);
        assert_eq!(
            REGISTRY_SCANS.get(),
            1,
            "scan once for the entire confirmation"
        );
    }
}
