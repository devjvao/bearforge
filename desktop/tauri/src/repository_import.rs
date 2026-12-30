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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImportSelection {
    pub id: String,
    pub repository_id: String,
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

fn check_origin(
    connection: &Connection,
    registered: &HashSet<String>,
    url: &str,
) -> Result<(), WorkspaceError> {
    let key = connection
        .repository_key(url)
        .map_err(conflict)?
        .ok_or_else(|| conflict("The repository is outside this connection."))?;
    if registered.contains(&key.to_ascii_lowercase()) {
        return Err(conflict("This repository is already registered."));
    }
    Ok(())
}

fn occupied_destinations(folder: &Path) -> Result<HashSet<String>, WorkspaceError> {
    let inaccessible = |_| conflict("Bare storage destinations cannot be inspected.");
    let mut names = HashSet::new();
    for entry in fs::read_dir(folder).map_err(inaccessible)? {
        let name = entry.map_err(inaccessible)?.file_name();
        if let Some(name) = name.to_str() {
            let name = name.to_ascii_lowercase();
            if name.ends_with(".git") {
                names.insert(name);
            }
        }
    }
    Ok(names)
}

pub(crate) struct ImportCatalog {
    connection: Connection,
    registered: HashSet<String>,
    occupied: HashSet<String>,
}

impl ImportCatalog {
    pub(crate) fn new(registry: &Registry, connection: Connection) -> Result<Self, WorkspaceError> {
        let storage = registry
            .bare_storage
            .as_ref()
            .ok_or_else(|| conflict("Configure bare storage in Settings."))?
            .open()?;
        let occupied = occupied_destinations(&storage.path)?;
        let registered = registered_keys(registry, &connection);
        Ok(Self {
            connection,
            registered,
            occupied,
        })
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
        let id = &row.repository_id;
        if !valid_repository_id(id) {
            return Err(conflict(
                "Use a portable repository ID with up to 64 lowercase letters, digits, dots, dashes or underscores.",
            ));
        }
        check_origin(&self.connection, &self.registered, &row.clone_url)?;
        if registry.repository_origin(id).is_some() {
            return Err(conflict(format!(
                "Another registered repository uses the ID {id}."
            )));
        }
        let occupied = || {
            conflict(format!(
                "The bare storage destination for {id} is already occupied."
            ))
        };
        if self.occupied.contains(&format!("{id}.git")) {
            return Err(occupied());
        }
        match fs::symlink_metadata(&row.destination) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Ok(_) => Err(occupied()),
            Err(_) => Err(conflict(
                "The bare storage destination cannot be inspected.",
            )),
        }
    }

    fn check_rows(&self, registry: &Registry, rows: &[ImportRow]) -> Result<(), WorkspaceError> {
        let mut ids = HashSet::new();
        let mut urls = HashSet::new();
        for row in rows {
            self.check_row(registry, row)?;
            if !ids.insert(&row.repository_id) {
                return Err(conflict(format!(
                    "Multiple selected repositories use the ID {}. Choose distinct local IDs.",
                    row.repository_id
                )));
            }
            if !urls.insert(&row.clone_url) {
                return Err(conflict(
                    "Multiple selected repositories use the same origin.",
                ));
            }
        }
        Ok(())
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
        catalog.check_rows(registry, &self.rows)?;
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
        let _storage = registry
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
        Discovery::from_provider(&connection, &registry, found)
    }

    pub fn review_import(
        &self,
        discovery: &Discovery,
        selections: &[ImportSelection],
    ) -> Result<ImportReview, WorkspaceError> {
        let selected: HashMap<_, _> = selections
            .iter()
            .map(|entry| (entry.id.as_str(), entry.repository_id.as_str()))
            .collect();
        if selected.is_empty() || selected.len() != selections.len() {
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
        let catalog = ImportCatalog::new(&registry, saved.connection.clone())?;
        let mut rows = Vec::with_capacity(selected.len());
        for candidate in &discovery.rows {
            let Some(&id) = selected.get(candidate.id.as_str()) else {
                continue;
            };
            if let Some(reason) = &candidate.disabled_reason {
                return Err(conflict(reason));
            }
            let row = ImportRow {
                id: candidate.id.clone(),
                full_name: candidate.full_name.clone(),
                repository_id: id.to_owned(),
                clone_url: candidate.clone_url.clone(),
                destination: storage.path.join(format!("{id}.git")),
                grant: saved.binding(&candidate.clone_url),
                reviewed_revocation: Some(saved.revocation(&candidate.clone_url)),
            };
            rows.push(row);
        }
        if rows.len() != selected.len() {
            return Err(conflict(
                "Repository selection no longer matches discovery.",
            ));
        }
        catalog.check_rows(&registry, &rows)?;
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

impl Discovery {
    pub(crate) fn from_provider(
        connection: &Connection,
        registry: &Registry,
        found: Vec<DiscoveredRepository>,
    ) -> Result<Self, WorkspaceError> {
        Ok(Self {
            connection_id: connection.id.clone(),
            rows: candidates(found, registry, connection)?,
        })
    }
}

fn candidates(
    found: Vec<DiscoveredRepository>,
    registry: &Registry,
    connection: &Connection,
) -> Result<Vec<ImportCandidate>, WorkspaceError> {
    let registered = registered_keys(registry, connection);
    let mut ids = HashSet::new();
    let mut rows = Vec::with_capacity(found.len());
    for repo in found {
        if !ids.insert(repo.id.clone()) {
            return Err(conflict(
                "The provider returned duplicate repository identifiers.",
            ));
        }
        let disabled_reason = check_origin(connection, &registered, &repo.clone_url)
            .err()
            .map(|error| error.to_string());
        let repository_id = if connection.provider == crate::connections::Provider::BitbucketServer
        {
            // Data Center slugs are unique within a project. Keep existing
            // registrations untouched and offer an editable, portable flat ID.
            let normalized: String = repo
                .full_name
                .chars()
                .map(|c| match c {
                    'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '_' | '-' => c.to_ascii_lowercase(),
                    _ => '-',
                })
                .collect();
            let name = normalized.trim_matches(['.', '-', '_']);
            if valid_repository_id(name) {
                name.to_owned()
            } else {
                // The server discovery ID is an unsigned integer.
                format!("repo-{}", repo.id)
            }
        } else {
            repo.name.to_ascii_lowercase()
        };
        rows.push(ImportCandidate {
            id: repo.id,
            full_name: repo.full_name,
            repository_id,
            clone_url: repo.clone_url,
            disabled_reason,
        });
    }
    rows.sort_by(|a, b| a.full_name.cmp(&b.full_name));
    if connection.provider == crate::connections::Provider::BitbucketServer {
        // Different project/slug pairs may still normalize to the same ID.
        // Allocate in display order so API pagination cannot change the names.
        let mut used: HashSet<_> = registry.repository_ids().cloned().collect();
        for row in rows.iter_mut().filter(|row| row.disabled_reason.is_none()) {
            let base = row.repository_id.clone();
            let mut index = 2;
            while !used.insert(row.repository_id.clone()) {
                let suffix = format!("-{index}");
                let end = base.len().min(64 - suffix.len());
                row.repository_id = format!("{}{suffix}", &base[..end]);
                index += 1;
            }
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{connections::Provider, storage};

    #[test]
    fn discovery_disables_registered_origins_and_keeps_local_conflicts_editable() {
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
        let rows = candidates(repos, &registry, &connection).unwrap();
        for row in rows {
            assert_eq!(
                row.disabled_reason.is_none(),
                row.full_name != "team/already",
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
    ) -> (
        tempfile::TempDir,
        WorkspaceStore,
        Discovery,
        Vec<ImportSelection>,
    ) {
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
        let selections = ids
            .into_iter()
            .map(|id| ImportSelection {
                repository_id: id.clone(),
                id,
            })
            .collect();
        (temp, store, discovery, selections)
    }

    #[test]
    fn review_keeps_discovered_origins_when_duplicate_defaults_are_renamed() {
        let (temp, store, mut discovery, mut selections) = import_review_fixture(2);
        for (candidate, owner) in discovery.rows.iter_mut().zip(["team", "other"]) {
            candidate.full_name = format!("{owner}/api");
            candidate.clone_url = format!("https://github.com/{owner}/api.git");
            candidate.repository_id = "api".into();
        }
        for selection in &mut selections {
            selection.repository_id = "api".into();
        }
        for selection in &selections {
            let review = store
                .review_import(&discovery, std::slice::from_ref(selection))
                .unwrap();
            assert!(review.rows[0].destination.ends_with("api.git"));
        }

        let refused = |requested: &[ImportSelection]| {
            store
                .review_import(&discovery, requested)
                .err()
                .expect("accepted an invalid import mapping")
                .to_string()
        };
        assert!(refused(&selections).contains("distinct local IDs"));
        selections[1].repository_id = "../escaped".into();
        assert!(refused(&selections).contains("portable repository ID"));
        selections[1].repository_id = "registered-1".into();
        assert!(refused(&selections).contains("registered repository"));
        let occupied = temp.path().join("bare/Other-API.GIT");
        fs::write(&occupied, b"preserve").unwrap();
        selections[1].repository_id = "other-api".into();
        assert!(refused(&selections).contains("occupied"));
        assert_eq!(fs::read(&occupied).unwrap(), b"preserve");

        selections[1].id = "unknown".into();
        assert!(refused(&selections).contains("no longer matches discovery"));
        selections[1].id.clone_from(&discovery.rows[1].id);
        selections[1].repository_id = "second-api".into();
        let approved = store.review_import(&discovery, &selections).unwrap();
        assert_eq!(approved.rows.len(), 2);
        for (row, (origin, destination)) in approved.rows.iter().zip([
            ("https://github.com/team/api.git", "api.git"),
            ("https://github.com/other/api.git", "second-api.git"),
        ]) {
            assert_eq!(row.clone_url, origin);
            assert!(row.destination.ends_with(destination));
        }
        assert!(store.list_import_operations().unwrap().is_empty());
    }

    #[test]
    fn confirm_refuses_a_case_only_destination_occupied_since_review() {
        let (temp, store, discovery, ids) = import_review_fixture(1);
        let review = store.review_import(&discovery, &ids).unwrap();
        let occupant = temp.path().join("bare/Repo0.GIT");
        fs::write(&occupant, b"preserve").unwrap();
        let error = store
            .confirm_import(review, &std::sync::atomic::AtomicBool::new(false), |_| {
                panic!("started transfer at an occupied destination")
            })
            .err()
            .expect("confirmation accepted occupied destination");
        assert!(error.to_string().contains("occupied"));
        assert_eq!(fs::read(&occupant).unwrap(), b"preserve");
        assert!(store.list_import_operations().unwrap().is_empty());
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

    #[test]
    fn cli_parity_data_center_projects_keep_distinct_default_ids() {
        let c = Connection {
            id: uuid::Uuid::new_v4().to_string(),
            provider: Provider::BitbucketServer,
            installation: "https://dc.example:8443/stash".into(),
            username: "example".into(),
            workspace: "".into(),
            name: "DC".into(),
            account: "example".into(),
            git_repositories: vec![],
        };
        let found = ["TEST", "OPS"]
            .into_iter()
            .enumerate()
            .map(|(i, project)| DiscoveredRepository {
                id: (i + 1).to_string(),
                name: "Service1".into(),
                full_name: format!("{project}/Service1"),
                clone_url: format!(
                    "{}/scm/{}/Service1.git",
                    c.installation,
                    project.to_lowercase()
                ),
            })
            .collect();
        let rows = candidates(found, &Registry::default(), &c).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.disabled_reason.is_none()));
        assert_eq!(rows[0].repository_id, "ops-service1");
        assert_eq!(rows[1].repository_id, "test-service1");

        let found = [
            "OPS-TEAM/Service1",
            "OPS/Team-Service1",
            "OPS/TEAM-SERVICE1",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, full_name)| DiscoveredRepository {
            id: (i + 1).to_string(),
            name: full_name.split_once('/').unwrap().1.into(),
            full_name: full_name.into(),
            clone_url: format!("{}/scm/{full_name}.git", c.installation),
        })
        .collect();
        let rows = candidates(found, &Registry::default(), &c).unwrap();
        let names: HashSet<_> = rows.iter().map(|r| r.repository_id.as_str()).collect();
        assert!(names.iter().all(|id| valid_repository_id(id)));
        assert_eq!(names.len(), 3);
    }
}
