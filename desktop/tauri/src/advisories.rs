use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use serde::Serialize;

use crate::{
    WorkspaceError, WorkspaceStore, bare_storage,
    git::Git,
    state::{Registry, valid_repository_id},
    storage::{self, OpenDirectory},
};

const ADVISORY_ENTRY_LIMIT: usize = 256;
const ADVISORY_SCAN_BUDGET: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug)]
pub enum AdvisoryScope<'a> {
    Workspace(&'a str),
    Storage,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AdvisoryKind {
    UnregisteredBare,
    UnmanagedClone,
    UnmanagedLinkedWorktree,
    OriginChanged,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Advisory {
    pub kind: AdvisoryKind,
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct AdvisoryScan {
    pub advisories: Vec<Advisory>,
    pub capped: bool,
    pub inaccessible: bool,
}

impl WorkspaceStore {
    pub fn scan_path_advisories(
        &self,
        scope: AdvisoryScope<'_>,
        cancel: &AtomicBool,
    ) -> Result<AdvisoryScan, WorkspaceError> {
        check_cancel(cancel)?;
        let registry = Registry::read(self.data_dir())?;
        match scope {
            AdvisoryScope::Workspace(id) => {
                let (_, members, root) = Self::members_with_directory_in_registry(&registry, id)?;
                let excluded: BTreeSet<_> = members
                    .iter()
                    .map(|member| entry_key(OsStr::new(&member.repository)))
                    .chain(registry.workspaces.values().filter_map(|record| {
                        record
                            .folder
                            .parent()
                            .filter(|parent| storage::paths_equal(parent, &root.path))?;
                        record.folder.file_name().map(entry_key)
                    }))
                    .collect();
                let workspace_identities: BTreeSet<_> = registry
                    .workspaces
                    .values()
                    .map(|record| &record.identity)
                    .collect();
                let storage_root = registry.bare_storage.as_ref().map(|saved| saved.open());
                let storage_unavailable = matches!(storage_root, Some(Err(_)));
                let storage_root = storage_root.and_then(Result::ok);
                let git = find_git()?;
                let mut scan = scan_entries(
                    &root,
                    cancel,
                    |path| {
                        path.file_name()
                            .is_some_and(|name| !excluded.contains(&entry_key(name)))
                    },
                    |checkout| {
                        // Match the saved root even when its case spelling changed on disk.
                        if workspace_identities.contains(&checkout.identity) {
                            return Ok(None);
                        }
                        inspect_workspace_child(
                            &registry,
                            storage_root.as_ref(),
                            checkout,
                            &git,
                            cancel,
                        )
                    },
                )?;
                scan.inaccessible |= storage_unavailable;
                Ok(scan)
            }
            AdvisoryScope::Storage => {
                let saved = registry.bare_storage.as_ref().ok_or_else(|| {
                    WorkspaceError::new(
                        "storage_unconfigured",
                        "Configure bare storage before checking for external Git directories.",
                    )
                })?;
                let root = saved.open()?;
                let git = find_git()?;
                scan_entries(
                    &root,
                    cancel,
                    |path| bare_entry_name(path).is_some(),
                    |directory| inspect_storage_child(&registry, directory, &git, cancel),
                )
            }
        }
    }
}

fn scan_entries(
    root: &OpenDirectory,
    cancel: &AtomicBool,
    eligible: impl Fn(&Path) -> bool,
    inspect: impl Fn(&OpenDirectory) -> Result<Option<Advisory>, String>,
) -> Result<AdvisoryScan, WorkspaceError> {
    check_cancel(cancel)?;
    check_root(root)?;
    let mut scan = AdvisoryScan::default();
    let started = Instant::now();
    let entries = fs::read_dir(&root.path).map_err(|error| {
        WorkspaceError::new(
            "advisory_unavailable",
            format!("Could not list the saved folder ({error})."),
        )
    })?;
    for (index, entry) in entries.enumerate() {
        check_cancel(cancel)?;
        if index == ADVISORY_ENTRY_LIMIT || started.elapsed() >= ADVISORY_SCAN_BUDGET {
            scan.capped = true;
            break;
        }
        let Ok(entry) = entry else {
            scan.inaccessible = true;
            continue;
        };
        let path = entry.path();
        if !eligible(&path) {
            continue;
        }
        check_root(root)?;
        let observed = open_candidate(&path).and_then(|candidate| match candidate {
            Some(directory) => inspect(&directory),
            None => Ok(None),
        });
        match observed {
            Ok(Some(advisory)) => scan.advisories.push(advisory),
            Ok(None) => (),
            Err(_) => scan.inaccessible = true,
        }
    }
    check_cancel(cancel)?;
    check_root(root)?;
    scan.advisories.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(scan)
}

fn check_root(root: &OpenDirectory) -> Result<(), WorkspaceError> {
    if storage::open_directory(&root.path).is_ok_and(|current| {
        current.identity == root.identity && storage::paths_equal(&current.path, &root.path)
    }) {
        return Ok(());
    }
    Err(WorkspaceError::new(
        "advisory_root_changed",
        "The saved folder changed or became unavailable during inspection. Check it again.",
    ))
}

fn open_candidate(path: &Path) -> Result<Option<OpenDirectory>, String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_dir() || storage::is_link(&metadata) {
        return Ok(None);
    }
    let directory = storage::open_directory(path).map_err(|error| error.to_string())?;
    if !storage::paths_equal(&directory.path, path) {
        return Err("The entry changed during inspection.".into());
    }
    Ok(Some(directory))
}

pub(crate) fn inspect_workspace_child(
    registry: &Registry,
    storage_root: Option<&OpenDirectory>,
    checkout: &OpenDirectory,
    git: &Git,
    cancel: &AtomicBool,
) -> Result<Option<Advisory>, String> {
    let gitfile = checkout.path.join(".git");
    let metadata = match fs::symlink_metadata(&gitfile) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if storage::is_link(&metadata) {
        return Ok(None);
    }
    if metadata.is_dir() {
        let Some(git_dir) = open_candidate(&gitfile)? else {
            return Ok(None);
        };
        return Ok(git
            .is_standalone_repository(&git_dir.path, false, cancel)?
            .then(|| Advisory {
                kind: AdvisoryKind::UnmanagedClone,
                path: checkout.path.clone(),
                branch: None,
                repository_id: None,
            }));
    }
    let Some(storage_root) = storage_root.filter(|_| metadata.is_file()) else {
        return Ok(None);
    };
    let Some(bare) = Git::worktree_bare_hint(&checkout.path)? else {
        return Ok(None);
    };
    let Some((parent, id)) = bare.parent().zip(bare_entry_name(&bare)) else {
        return Ok(None);
    };
    if !Git::same_advisory_path(parent, &storage_root.path)?
        || !valid_repository_id(&id)
        || registry.repository_record(&id).is_none()
    {
        return Ok(None);
    }
    check_root(storage_root).map_err(|error| error.to_string())?;
    let bare = bare_storage::observe_repository(registry, storage_root, &id)
        .map_err(|issue| issue.message)?;
    let branch = git.verified_linked_branch(&checkout.path, &bare.path, cancel)?;
    Ok(Some(Advisory {
        kind: AdvisoryKind::UnmanagedLinkedWorktree,
        path: checkout.path.clone(),
        branch,
        repository_id: Some(id),
    }))
}

fn inspect_storage_child(
    registry: &Registry,
    directory: &OpenDirectory,
    git: &Git,
    cancel: &AtomicBool,
) -> Result<Option<Advisory>, String> {
    let Some(id) = bare_entry_name(&directory.path) else {
        return Ok(None);
    };
    let (kind, repository_id) = if let Some(origin) = registry.repository_origin(&id) {
        registry
            .verify_repository_identity(&id, &directory.identity)
            .map_err(|error| error.to_string())?;
        if git.managed_origin_matches(&directory.path, origin, cancel)? {
            return Ok(None);
        }
        (AdvisoryKind::OriginChanged, Some(id))
    } else if git.is_standalone_repository(&directory.path, true, cancel)? {
        (AdvisoryKind::UnregisteredBare, None)
    } else {
        return Ok(None);
    };
    Ok(Some(Advisory {
        kind,
        path: directory.path.clone(),
        branch: None,
        repository_id,
    }))
}

fn bare_entry_name(path: &Path) -> Option<String> {
    let name = entry_key(path.file_name()?);
    let prefix = name.to_str()?.strip_suffix(".git")?;
    (!prefix.is_empty()).then(|| prefix.to_owned())
}

fn entry_key(name: &OsStr) -> OsString {
    #[cfg(windows)]
    return name.to_ascii_lowercase();
    #[cfg(not(windows))]
    name.to_os_string()
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), WorkspaceError> {
    if cancel.load(Ordering::Acquire) {
        return Err(WorkspaceError::new(
            "advisory_cancelled",
            "The external Git directory check was canceled.",
        ));
    }
    Ok(())
}

fn find_git() -> Result<Git, WorkspaceError> {
    Git::find().ok_or_else(|| WorkspaceError::new("git_unavailable", "Git is unavailable."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_scan_does_not_return_partial_advisories() {
        let fixture = tempfile::tempdir().unwrap();
        let root = storage::open_directory(&fixture.path().canonicalize().unwrap()).unwrap();
        fs::create_dir(root.path.join("candidate")).unwrap();
        let cancel = AtomicBool::new(false);
        let result = scan_entries(
            &root,
            &cancel,
            |_| true,
            |candidate| {
                cancel.store(true, Ordering::Release);
                Ok(Some(Advisory {
                    kind: AdvisoryKind::UnmanagedClone,
                    path: candidate.path.clone(),
                    branch: None,
                    repository_id: None,
                }))
            },
        );
        assert_eq!(result.unwrap_err().code(), "advisory_cancelled");
    }
}
