use std::{
    collections::BTreeMap,
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use serde::Serialize;

use crate::{
    path_issue::{PathAsset, PathIssue, PathIssueKind},
    state::{Registry, WorkspaceRecord},
    storage,
};

pub struct WorkspaceStore {
    data_dir: PathBuf,
    folder_observations: Mutex<()>,
}

#[derive(Debug)]
pub enum FolderInspection {
    Empty(FolderReview),
    Managed(WorkspaceSummary),
    UnmanagedNonempty,
}

#[derive(Debug)]
pub struct FolderReview {
    folder: PathBuf,
    identity: storage::DirectoryIdentity,
}

impl FolderReview {
    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct WorkspaceSummary {
    pub id: String,
    pub name: String,
    pub folder: PathBuf,
    #[serde(skip)]
    folder_observation: Option<u64>,
}

impl WorkspaceSummary {
    pub fn folder_observation(&self) -> Option<u64> {
        self.folder_observation
    }

    pub(crate) fn with_folder_observation(mut self, sequence: u64) -> Self {
        self.folder_observation = Some(sequence);
        self
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceListEntry {
    #[serde(flatten)]
    pub workspace: WorkspaceSummary,
    pub worktree_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<PathIssue>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryListEntry {
    pub id: String,
    pub workspace_count: usize,
    pub workspaces: Vec<WorkspaceSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<PathIssue>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeAddCandidates {
    pub repository_ids: Vec<String>,
    pub catalog_empty: bool,
}

pub struct WorkspaceMember {
    pub repository: String,
    pub branch: String,
}

#[derive(Debug)]
pub struct WorkspaceError {
    code: &'static str,
    message: String,
    issue: Option<Box<PathIssue>>,
    folder_observation: Option<u64>,
}

impl WorkspaceError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            issue: None,
            folder_observation: None,
        }
    }

    pub fn code(&self) -> &str {
        self.code
    }

    pub fn issue(&self) -> Option<&PathIssue> {
        self.issue.as_deref()
    }

    pub(crate) fn with_context(mut self, context: &str) -> Self {
        self.message = format!("{context}: {}", self.message);
        self
    }

    pub(crate) fn for_path_issue(code: &'static str, issue: PathIssue) -> Self {
        Self {
            code,
            message: issue.message.clone(),
            issue: Some(Box::new(issue)),
            folder_observation: None,
        }
    }

    pub fn folder_observation(&self) -> Option<u64> {
        self.folder_observation
    }

    pub(crate) fn with_folder_observation(mut self, sequence: u64) -> Self {
        if self.issue.is_some() {
            self.folder_observation = Some(sequence);
        }
        self
    }
}

impl fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for WorkspaceError {}

impl WorkspaceStore {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            folder_observations: Mutex::new(()),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Give a new data directory private permissions before the Linux webview uses it.
    #[cfg(target_os = "linux")]
    pub fn prepare_data_directory(&self) -> io::Result<()> {
        match fs::symlink_metadata(&self.data_dir) {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                storage::ensure_state_directory(&self.data_dir)
            }
            Err(error) => Err(error),
        }
    }

    pub fn list_repositories(&self) -> Result<Vec<RepositoryListEntry>, WorkspaceError> {
        let registry = Registry::read(&self.data_dir)?;
        let storage = registry.bare_storage.as_ref().map(|saved| saved.observe());
        let git = crate::git::Git::find();
        let mut entries = repository_catalog(&registry);
        for entry in &mut entries {
            entry.issue = match &storage {
                Some(Ok(root)) => crate::bare_storage::verify_catalog_repository(
                    &registry,
                    root,
                    &entry.id,
                    git.as_ref(),
                )
                .err(),
                Some(Err(issue)) => Some(issue.clone()),
                None => None,
            };
        }
        Ok(entries)
    }

    /// Read saved catalog metadata without observing repository health.
    pub fn list_repository_catalog(&self) -> Result<Vec<RepositoryListEntry>, WorkspaceError> {
        let registry = Registry::read(&self.data_dir)?;
        Ok(repository_catalog(&registry))
    }

    pub fn list_worktree_add_candidates(
        &self,
        workspace_id: &str,
    ) -> Result<WorktreeAddCandidates, WorkspaceError> {
        let registry = Registry::read(&self.data_dir)?;
        let workspace = registry.workspaces.get(workspace_id).ok_or_else(|| {
            WorkspaceError::new("not_registered", "This workspace is no longer registered.")
        })?;
        let mut repository_ids = registry.repository_ids().peekable();
        let catalog_empty = repository_ids.peek().is_none();
        Ok(WorktreeAddCandidates {
            repository_ids: repository_ids
                .filter(|id| !workspace.members.contains_key(*id))
                .cloned()
                .collect(),
            catalog_empty,
        })
    }

    pub(crate) fn observe_workspace_folders<T>(&self, verify: impl FnOnce(u64) -> T) -> T {
        // Order the registry snapshot and folder checks together. Git work and
        // streamed results run after the caller leaves this preflight.
        let _guard = self
            .folder_observations
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        verify(crate::state::next_observation_sequence())
    }

    pub fn list_workspaces(&self) -> Result<Vec<WorkspaceListEntry>, WorkspaceError> {
        let mut entries: Vec<_> = self.observe_workspace_folders(|sequence| {
            let registry = Registry::read(&self.data_dir)?;
            Ok::<_, WorkspaceError>(
                registry
                    .workspaces
                    .iter()
                    .map(|(id, record)| WorkspaceListEntry {
                        workspace: summary(id, record).with_folder_observation(sequence),
                        worktree_count: record.members.len(),
                        issue: verify_workspace_folder(&record.folder, &record.identity).err(),
                    })
                    .collect(),
            )
        })?;
        entries.sort_unstable_by(|left, right| {
            (&left.workspace.name, &left.workspace.id)
                .cmp(&(&right.workspace.name, &right.workspace.id))
        });
        Ok(entries)
    }

    pub fn inspect_folder(&self, folder: &Path) -> Result<FolderInspection, WorkspaceError> {
        self.observe_workspace_folders(|sequence| {
            let directory = storage::open_directory(folder).map_err(folder_error)?;
            let registry = Registry::read(&self.data_dir)?;
            crate::bare_storage::check_workspace_location(&registry, &directory)?;
            for (id, known) in &registry.workspaces {
                let same_path = storage::paths_equal(&known.folder, &directory.path);
                let same_identity = known.identity == directory.identity;
                if same_path && same_identity {
                    let (record, _verified) = verify_registered_workspace(&registry, id)
                        .map_err(|error| error.with_folder_observation(sequence))?;
                    return Ok(FolderInspection::Managed(
                        summary(id, record).with_folder_observation(sequence),
                    ));
                }
                if same_path || same_identity {
                    return Err(workspace_changed());
                }
            }
            if !is_empty(&directory.path)? {
                return Ok(FolderInspection::UnmanagedNonempty);
            }
            Ok(FolderInspection::Empty(FolderReview {
                folder: directory.path,
                identity: directory.identity,
            }))
        })
    }

    pub fn create_workspace(
        &self,
        reviewed: FolderReview,
    ) -> Result<WorkspaceSummary, WorkspaceError> {
        let directory = verify_empty(&reviewed)?;
        let data_dir = physical_location(&self.data_dir).map_err(folder_error)?;
        // Application state must stay outside the user's workspace.
        if overlaps(&directory.path, &data_dir) {
            return Err(WorkspaceError::new(
                "reserved_folder",
                "Choose a folder outside Bearforge's application storage.",
            ));
        }
        let _lock = Registry::lock(&data_dir)?;
        crate::bare_storage::check_pending_operations(&data_dir)?;
        let mut registry = Registry::read(&data_dir)?;
        crate::bare_storage::check_workspace_location(&registry, &directory)?;
        for known in registry.workspaces.values() {
            let same_path = storage::paths_equal(&known.folder, &directory.path);
            let same_identity = known.identity == directory.identity;
            if same_path && same_identity {
                return Err(WorkspaceError::new(
                    "already_registered",
                    "This workspace already exists. Open it again.",
                ));
            }
            if same_path || same_identity {
                return Err(workspace_changed());
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let record = WorkspaceRecord {
            folder: directory.path.clone(),
            identity: directory.identity.clone(),
            members: BTreeMap::new(),
        };
        let result = summary(&id, &record);
        registry.workspaces.insert(id, record);
        registry.publish(&data_dir, || verify_empty(&reviewed).map(|_| ()))?;
        Ok(result)
    }

    pub fn open_workspace(&self, id: &str) -> Result<WorkspaceSummary, WorkspaceError> {
        self.observe_workspace_folders(|sequence| {
            let registry = Registry::read(&self.data_dir)?;
            let (record, _directory) = verify_registered_workspace(&registry, id)
                .map_err(|error| error.with_folder_observation(sequence))?;
            Ok(summary(id, record).with_folder_observation(sequence))
        })
    }

    pub fn workspace_with_members(
        &self,
        id: &str,
    ) -> Result<(WorkspaceSummary, Vec<WorkspaceMember>), WorkspaceError> {
        let registry = Registry::read(&self.data_dir)?;
        let (workspace, members, _directory) =
            Self::members_with_directory_in_registry(&registry, id)?;
        Ok((workspace, members))
    }

    pub(crate) fn members_with_directory_in_registry(
        registry: &Registry,
        id: &str,
    ) -> Result<
        (
            WorkspaceSummary,
            Vec<WorkspaceMember>,
            storage::OpenDirectory,
        ),
        WorkspaceError,
    > {
        let (record, directory) = verify_registered_workspace(registry, id)?;
        let members = record
            .members
            .iter()
            .map(|(repository, member)| WorkspaceMember {
                repository: repository.clone(),
                branch: member.branch.clone(),
            })
            .collect();
        Ok((summary(id, record), members, directory))
    }
}

pub(crate) fn is_empty(folder: &Path) -> Result<bool, WorkspaceError> {
    Ok(fs::read_dir(folder)
        .map_err(folder_error)?
        .next()
        .transpose()
        .map_err(folder_error)?
        .is_none())
}

fn verify_empty(reviewed: &FolderReview) -> Result<storage::OpenDirectory, WorkspaceError> {
    let directory = storage::open_directory(&reviewed.folder).map_err(folder_error)?;
    if directory.identity != reviewed.identity
        || !storage::paths_equal(&directory.path, &reviewed.folder)
    {
        return Err(workspace_changed());
    }
    if !is_empty(&directory.path)? {
        return Err(WorkspaceError::new(
            "not_empty",
            "This folder is no longer empty. Choose an empty folder for your workspace.",
        ));
    }
    Ok(directory)
}

fn verify_registered_workspace<'a>(
    registry: &'a Registry,
    id: &str,
) -> Result<(&'a WorkspaceRecord, storage::OpenDirectory), WorkspaceError> {
    let record = registry.workspaces.get(id).ok_or_else(|| {
        WorkspaceError::new("not_registered", "This workspace is no longer registered.")
    })?;
    let directory = verify_workspace_folder(&record.folder, &record.identity).map_err(|issue| {
        WorkspaceError {
            code: if matches!(issue.kind, PathIssueKind::Replaced) {
                "workspace_changed"
            } else {
                "invalid_folder"
            },
            message: issue.message.clone(),
            issue: Some(Box::new(issue)),
            folder_observation: None,
        }
    })?;
    Ok((record, directory))
}

pub(crate) fn verify_workspace_folder(
    folder: &Path,
    identity: &storage::DirectoryIdentity,
) -> Result<storage::OpenDirectory, PathIssue> {
    let directory = storage::open_directory(folder).map_err(|error| {
        let kind = PathIssueKind::from_directory_error(&error);
        let message = match kind {
            PathIssueKind::Missing => {
                "Restore the original workspace folder to its saved path and check again."
                    .to_owned()
            }
            PathIssueKind::Replaced => {
                format!(
                    "The saved workspace path no longer leads to its original folder ({error})."
                )
            }
            _ => format!("Could not inspect the saved workspace folder ({error})."),
        };
        PathIssue::new(PathAsset::Workspace, kind, folder, message)
    })?;
    if directory.identity != *identity || !storage::paths_equal(&directory.path, folder) {
        return Err(PathIssue::new(
            PathAsset::Workspace,
            PathIssueKind::Replaced,
            folder,
            "Restore the original workspace folder to its saved path and check again.",
        ));
    }
    Ok(directory)
}

fn repository_catalog(registry: &Registry) -> Vec<RepositoryListEntry> {
    let mut memberships = BTreeMap::<&str, Vec<WorkspaceSummary>>::new();
    for (id, workspace) in &registry.workspaces {
        let workspace_summary = summary(id, workspace);
        for repository in workspace.members.keys() {
            memberships
                .entry(repository)
                .or_default()
                .push(workspace_summary.clone());
        }
    }
    registry
        .repository_ids()
        .map(|id| {
            let mut workspaces = memberships.remove(id.as_str()).unwrap_or_default();
            workspaces.sort_unstable_by(|left, right| {
                (&left.name, &left.id).cmp(&(&right.name, &right.id))
            });
            RepositoryListEntry {
                id: id.clone(),
                workspace_count: workspaces.len(),
                workspaces,
                connection_id: registry.repository_connection_id(id).map(str::to_owned),
                issue: None,
            }
        })
        .collect()
}

pub(crate) fn summary(id: &str, record: &WorkspaceRecord) -> WorkspaceSummary {
    let display_name = record
        .folder
        .file_name()
        .unwrap_or_else(|| record.folder.as_os_str());
    WorkspaceSummary {
        id: id.to_owned(),
        name: display_name.to_string_lossy().into_owned(),
        folder: record.folder.clone(),
        folder_observation: None,
    }
}

pub(crate) fn physical_location(path: &Path) -> io::Result<PathBuf> {
    match storage::open_directory(path) {
        Ok(directory) => Ok(directory.path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or(error)?;
            let name = path.file_name().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid application data folder",
                )
            })?;
            Ok(physical_location(parent)?.join(name))
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn overlaps(first: &Path, second: &Path) -> bool {
    first
        .ancestors()
        .any(|ancestor| storage::paths_equal(ancestor, second))
        || second
            .ancestors()
            .any(|ancestor| storage::paths_equal(ancestor, first))
}

fn workspace_changed() -> WorkspaceError {
    WorkspaceError::new(
        "workspace_changed",
        "The folder no longer matches the reviewed or registered workspace. Choose the folder again.",
    )
}

fn folder_error(error: io::Error) -> WorkspaceError {
    WorkspaceError::new(
        "invalid_folder",
        format!("Could not inspect the folder ({error})."),
    )
}
