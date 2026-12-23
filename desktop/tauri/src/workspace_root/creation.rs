use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fmt, io,
    path::{Path, PathBuf},
};

use uuid::Uuid;

use crate::{
    WorkspaceError, WorkspaceStore, WorkspaceSummary, bare_storage,
    path_issue::PathIssue,
    state::{Registry, WorkspaceRecord, storage_error as registry_io},
    storage::{self, DirectoryIdentity, OpenDirectory},
    workspace::summary,
};

use super::claims::check_saved_claims;
use super::{check_location, verify_root};

mod staging;
#[cfg(test)]
mod tests;

#[derive(Debug)]
pub struct NamedWorkspaceError {
    error: WorkspaceError,
    path: Option<PathBuf>,
    issue: Option<Box<PathIssue>>,
}

impl NamedWorkspaceError {
    pub fn code(&self) -> &str {
        self.error.code()
    }

    pub fn issue(&self) -> Option<&PathIssue> {
        self.issue.as_deref().or_else(|| self.error.issue())
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn at(error: WorkspaceError, path: PathBuf) -> Self {
        Self {
            error,
            path: Some(path),
            issue: None,
        }
    }
}

impl From<WorkspaceError> for NamedWorkspaceError {
    fn from(error: WorkspaceError) -> Self {
        Self {
            error,
            path: None,
            issue: None,
        }
    }
}

impl fmt::Display for NamedWorkspaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for NamedWorkspaceError {}

impl WorkspaceStore {
    pub fn create_named_workspace(
        &self,
        name: &str,
        expected_binding: &str,
    ) -> Result<WorkspaceSummary, NamedWorkspaceError> {
        self.create_named_workspace_with(
            name,
            expected_binding,
            |_| {},
            |sync| sync(),
            publish_workspace,
        )
    }

    fn create_named_workspace_with(
        &self,
        name: &str,
        expected_binding: &str,
        before_destination: impl FnOnce(&Path),
        sync_parent: impl FnOnce(&dyn Fn() -> io::Result<()>) -> io::Result<()>,
        publish: impl FnOnce(
            &Registry,
            &OpenDirectory,
            &PublishedFolder<'_>,
        ) -> Result<(), WorkspaceError>,
    ) -> Result<WorkspaceSummary, NamedWorkspaceError> {
        validate_name(name)?;
        let name = OsStr::new(name);
        let unconfigured = || {
            WorkspaceError::new(
                "workspace_root_unconfigured",
                "Choose a Workspace Root in Storage settings to create a workspace.",
            )
        };
        if Registry::read(self.data_dir())?.workspace_root.is_none() {
            return Err(unconfigured().into());
        }
        let data = storage::open_directory(self.data_dir()).map_err(registry_io)?;
        let _lock = Registry::lock_open(&data)?;
        let (mut registry, _) = Registry::read_with_revision_open(&data)?;
        bare_storage::check_pending_operations(&data.path)?;
        let saved = registry.workspace_root.as_ref().ok_or_else(unconfigured)?;
        if saved.binding() != expected_binding {
            return Err(WorkspaceError::new(
                "stale_workspace_root",
                "The Workspace Root changed. Check the current setting before creating the workspace.",
            )
            .into());
        }
        let root = saved.open()?;
        check_location(&data.path, &registry, &root)?;
        let destination = root.path.join(name);
        if child_exists(&root, name)? {
            return Err(destination_exists().into());
        }
        check_saved_claims(&registry, &root, &destination, None)?;
        let id = Uuid::new_v4().to_string();
        check_capacity(&registry, &id, &destination)?;
        data.verify_location().map_err(registry_io)?;
        verify_root(&root)?;
        #[cfg(windows)]
        let flush = root
            .open_flush_handle()
            .map_err(|error| super::root_io(&root.path, error))?;

        // Preserve the originating handle through final verification. On Unix
        // this prevents an unlinked staging inode from being reused mid-operation.
        let created = staging::create_folder(&data, &root, name, &id, before_destination)?;
        let folder = PublishedFolder {
            root: &root,
            name,
            path: destination,
            identity: created.identity.clone(),
        };
        let checked = folder
            .verify()
            .map_err(|error| unconfirmed(&folder.path, error))?;
        check_saved_claims(&registry, &root, &folder.path, Some(&checked.identity))
            .map_err(|error| unconfirmed(&folder.path, error))?;
        let record = WorkspaceRecord {
            folder: checked.path.clone(),
            identity: checked.identity.clone(),
            members: BTreeMap::new(),
        };
        let result = summary(&id, &record);
        registry.workspaces.insert(id.clone(), record);
        let synced = sync_parent(&|| {
            #[cfg(unix)]
            return created.sync_entries().and_then(|()| root.sync_entries());
            #[cfg(windows)]
            flush.sync_all()
        });
        verify_root(&root)
            .and_then(|()| synced.map_err(sync_error))
            .map_err(|error| unconfirmed(&folder.path, error))?;
        if let Err(error) = publish(&registry, &data, &folder) {
            return Err(reconcile(&data, &folder, &id, error));
        }
        data.verify_location()
            .map_err(|error| unconfirmed(&folder.path, registry_io(error)))?;
        folder
            .verify_identity()
            .map_err(|error| unconfirmed(&folder.path, error))?;
        Ok(result)
    }
}

struct PublishedFolder<'a> {
    root: &'a OpenDirectory,
    name: &'a OsStr,
    path: PathBuf,
    identity: DirectoryIdentity,
}

impl PublishedFolder<'_> {
    fn verify_identity(&self) -> Result<OpenDirectory, WorkspaceError> {
        let child = open_child(self.root, self.name)?;
        if child.identity != self.identity || !storage::paths_equal(&child.path, &self.path) {
            return Err(WorkspaceError::new(
                "workspace_changed",
                "The destination no longer names the folder Bearforge created.",
            ));
        }
        Ok(child)
    }

    fn verify(&self) -> Result<OpenDirectory, WorkspaceError> {
        let child = self.verify_identity()?;
        let entries = child
            .entry_names()
            .and_then(|mut entries| entries.next().transpose());
        verify_root(self.root)?;
        child.verify_location().map_err(creation_error)?;
        if entries.map_err(creation_error)?.is_some() {
            return Err(WorkspaceError::new(
                "not_empty",
                "The workspace folder has files in it.",
            ));
        }
        Ok(child)
    }
}

fn validate_name(name: &str) -> Result<(), WorkspaceError> {
    let invalid = || {
        WorkspaceError::new(
            "invalid_workspace_name",
            "Enter a portable folder name of up to 255 bytes, without surrounding whitespace, a trailing dot, or path punctuation.",
        )
    };
    if name.is_empty()
        || name.len() > 255
        || name.trim() != name
        || name.ends_with('.')
        || name.chars().any(|character| {
            character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*'
                )
        })
    {
        return Err(invalid());
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let numbered_device = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if numbered_device
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
    {
        return Err(WorkspaceError::new(
            "invalid_workspace_name",
            "Choose a name that is available for folders on Windows.",
        ));
    }
    Ok(())
}

fn check_capacity(registry: &Registry, id: &str, folder: &Path) -> Result<(), WorkspaceError> {
    let mut projected = registry.clone();
    projected.workspaces.insert(
        id.to_owned(),
        WorkspaceRecord {
            folder: folder.to_path_buf(),
            identity: DirectoryIdentity {
                volume: u64::MAX,
                file: u64::MAX,
                created: u64::MAX,
            },
            members: BTreeMap::new(),
        },
    );
    projected.encoded().map(drop)
}

fn publish_workspace(
    registry: &Registry,
    data: &OpenDirectory,
    folder: &PublishedFolder<'_>,
) -> Result<(), WorkspaceError> {
    registry
        .publish_open_rechecked(data, || folder.verify(), || folder.verify().map(drop))
        .map(drop)
}

fn reconcile(
    data: &OpenDirectory,
    folder: &PublishedFolder<'_>,
    id: &str,
    cause: WorkspaceError,
) -> NamedWorkspaceError {
    let read_back = Registry::read_with_revision_open(data);
    if let Ok((registry, _)) = read_back {
        match registry.workspaces.get(id) {
            None if folder.verify().is_ok()
                && check_saved_claims(
                    &registry,
                    folder.root,
                    &folder.path,
                    Some(&folder.identity),
                )
                .is_ok() =>
            {
                return NamedWorkspaceError::at(
                    WorkspaceError::new(
                        "workspace_folder_created",
                        format!(
                            "The folder was created and registration failed. Choose it with Add Existing Workspace ({cause})."
                        ),
                    ),
                    folder.path.clone(),
                );
            }
            Some(record)
                if record.identity == folder.identity
                    && storage::paths_equal(&record.folder, &folder.path) =>
            {
                return NamedWorkspaceError::at(
                    WorkspaceError::new(
                        "workspace_creation_unconfirmed",
                        format!(
                            "The workspace is visible in the registry and its save could not be confirmed. Refresh Workspaces before retrying ({cause})."
                        ),
                    ),
                    folder.path.clone(),
                );
            }
            _ => (),
        }
    }
    unconfirmed(&folder.path, cause)
}

fn unconfirmed(path: &Path, cause: WorkspaceError) -> NamedWorkspaceError {
    let mut error = NamedWorkspaceError::at(
        WorkspaceError::new(
            "workspace_creation_unconfirmed",
            format!(
                "Workspace creation could not be confirmed. Check the folder and refresh Workspaces before retrying ({cause})."
            ),
        ),
        path.to_path_buf(),
    );
    error.issue = cause.issue().cloned().map(Box::new);
    error
}

fn child_exists(root: &OpenDirectory, name: &OsStr) -> Result<bool, WorkspaceError> {
    let occupied = root.has_entry(name);
    verify_root(root)?;
    occupied.map_err(creation_error)
}

fn open_child(root: &OpenDirectory, name: &OsStr) -> Result<OpenDirectory, WorkspaceError> {
    let child = root.open_child(name);
    verify_root(root)?;
    child.map_err(creation_error)
}

fn creation_error(error: io::Error) -> WorkspaceError {
    WorkspaceError::new(
        "workspace_creation_failed",
        format!("Could not create the workspace folder ({error})."),
    )
}

fn sync_error(error: io::Error) -> WorkspaceError {
    WorkspaceError::new(
        "workspace_folder_sync",
        format!("Could not confirm the new folder was saved to disk ({error})."),
    )
}

fn destination_exists() -> WorkspaceError {
    WorkspaceError::new(
        "workspace_destination_exists",
        "An entry already uses this name in the Workspace Root. Choose another name or use Add Existing Workspace for an empty folder.",
    )
}
