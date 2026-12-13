use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use serde::Serialize;

use crate::{
    WorkspaceError, WorkspaceStore,
    git::{Git, GitRead},
    state::{Registry, valid_repository_id},
    storage::{self, DirectoryIdentity, OpenDirectory},
};

mod pending;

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
        self.scan_path_advisories_with_folder(scope, None, cancel)
    }

    pub fn scan_path_advisories_at(
        &self,
        scope: AdvisoryScope<'_>,
        expected_folder: &Path,
        cancel: &AtomicBool,
    ) -> Result<AdvisoryScan, WorkspaceError> {
        self.scan_path_advisories_with_folder(scope, Some(expected_folder), cancel)
    }

    fn scan_path_advisories_with_folder(
        &self,
        scope: AdvisoryScope<'_>,
        expected_folder: Option<&Path>,
        cancel: &AtomicBool,
    ) -> Result<AdvisoryScan, WorkspaceError> {
        let deadline = Instant::now() + ADVISORY_SCAN_BUDGET;
        check_cancel(cancel)?;
        let (registry, revision) = Registry::read_with_revision(self.data_dir())?;
        if let Some(expected) = expected_folder {
            let saved = match scope {
                AdvisoryScope::Workspace(id) => {
                    registry.workspaces.get(id).map(|saved| &saved.folder)
                }
                AdvisoryScope::Storage => registry.bare_storage.as_ref().map(|saved| &saved.folder),
            };
            if saved.is_none_or(|folder| folder.as_os_str() != expected.as_os_str()) {
                return Err(WorkspaceError::new(
                    "advisory_folder_changed",
                    "The saved folder changed. Refresh its location before checking again.",
                ));
            }
        }
        match scope {
            AdvisoryScope::Workspace(id) => {
                let (_, members, root) = Self::members_with_directory_in_registry(&registry, id)?;
                let pending =
                    pending::Destinations::load(self.data_dir(), scope, &root, cancel, deadline)?;
                let saved_children = members
                    .iter()
                    .map(|member| OsStr::new(&member.repository))
                    .chain(registry.workspaces.values().filter_map(|record| {
                        record.folder.parent().filter(|parent| {
                            *parent == root.path.as_path()
                                || (storage::paths_equal(parent, &root.path)
                                    && storage::open_directory(parent)
                                        .is_ok_and(|directory| directory.identity == root.identity))
                        })?;
                        record.folder.file_name()
                    }));
                let mut excluded: BTreeMap<OsString, Vec<&OsStr>> = BTreeMap::new();
                for name in saved_children {
                    excluded
                        .entry(name.to_ascii_lowercase())
                        .or_default()
                        .push(name);
                }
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
                    deadline,
                    |path| {
                        path.file_name().is_some_and(|name| {
                            !excluded
                                .get(&name.to_ascii_lowercase())
                                .is_some_and(|saved| saved.contains(&name))
                        })
                    },
                    |checkout, read| {
                        // Match the saved root even when its case spelling changed on disk.
                        if workspace_identities.contains(&checkout.identity)
                            || !pending.permits_unmanaged(checkout)
                        {
                            return Ok(None);
                        }
                        let checkout_name = checkout
                            .path
                            .file_name()
                            .ok_or("The checkout has no directory name.")?;
                        if let Some(aliases) = excluded.get(&checkout_name.to_ascii_lowercase()) {
                            for name in aliases {
                                if scan_expired(cancel, deadline)
                                    .map_err(|error| error.to_string())?
                                {
                                    return Ok(None);
                                }
                                if matches_child(&root, name, checkout)? {
                                    return Ok(None);
                                }
                            }
                        }
                        inspect_workspace_child_with_read(
                            &registry,
                            &root,
                            storage_root.as_ref(),
                            checkout,
                            &git,
                            read,
                        )
                    },
                )?;
                scan.inaccessible |= storage_unavailable;
                self.recheck_advisory_claims(
                    &mut scan, pending, &revision, scope, &root, cancel, deadline,
                )?;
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
                let pending =
                    pending::Destinations::load(self.data_dir(), scope, &root, cancel, deadline)?;
                let git = find_git()?;
                let mut scan = scan_entries(
                    &root,
                    cancel,
                    deadline,
                    |path| bare_entry_name(path).is_some(),
                    |directory, read| {
                        inspect_storage_child(
                            &registry,
                            &root,
                            directory,
                            &git,
                            read,
                            pending.permits_unmanaged(directory),
                        )
                    },
                )?;
                self.recheck_advisory_claims(
                    &mut scan, pending, &revision, scope, &root, cancel, deadline,
                )?;
                Ok(scan)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn recheck_advisory_claims(
        &self,
        scan: &mut AdvisoryScan,
        initial: pending::Destinations,
        revision: &[u8],
        scope: AdvisoryScope<'_>,
        root: &OpenDirectory,
        cancel: &AtomicBool,
        deadline: Instant,
    ) -> Result<(), WorkspaceError> {
        scan.capped |= initial.capped;
        scan.inaccessible |= initial.inaccessible;
        if scan
            .advisories
            .iter()
            .any(|row| row.kind != AdvisoryKind::OriginChanged)
        {
            let current =
                pending::Destinations::load(self.data_dir(), scope, root, cancel, deadline)?;
            scan.capped |= current.capped;
            scan.inaccessible |= current.inaccessible;
            scan.advisories.retain(|row| {
                row.kind == AdvisoryKind::OriginChanged || current.permits_unmanaged_path(&row.path)
            });
        }
        if scan_expired(cancel, deadline)? {
            scan.capped = true;
            scan.advisories
                .retain(|row| row.kind == AdvisoryKind::OriginChanged);
        }
        check_cancel(cancel)?;
        check_root(root)?;
        if !scan.advisories.is_empty()
            && Registry::read_with_revision(self.data_dir())?.1 != revision
        {
            scan.advisories.clear();
            scan.inaccessible = true;
        }
        Ok(())
    }
}

fn scan_entries(
    root: &OpenDirectory,
    cancel: &AtomicBool,
    deadline: Instant,
    eligible: impl Fn(&Path) -> bool,
    inspect: impl Fn(&OpenDirectory, GitRead<'_>) -> Result<Option<Advisory>, String>,
) -> Result<AdvisoryScan, WorkspaceError> {
    check_cancel(cancel)?;
    check_root(root)?;
    let read = GitRead::advisory(cancel, Some(deadline));
    let mut scan = AdvisoryScan::default();
    if scan_expired(cancel, deadline)? {
        scan.capped = true;
        return Ok(scan);
    }
    let mut entries = root
        .entry_names()
        .map_err(|error| {
            WorkspaceError::new(
                "advisory_unavailable",
                format!("Could not list the saved folder ({error})."),
            )
        })?
        .enumerate();
    loop {
        if scan_expired(cancel, deadline)? {
            scan.capped = true;
            break;
        }
        let Some((index, entry)) = entries.next() else {
            break;
        };
        if index == ADVISORY_ENTRY_LIMIT {
            scan.capped = true;
            break;
        }
        let Ok(name) = entry else {
            scan.inaccessible = true;
            continue;
        };
        let path = root.path.join(&name);
        if path.to_str().is_none() {
            scan.inaccessible = true;
            continue;
        }
        if !eligible(&path) {
            continue;
        }
        check_root(root)?;
        if scan_expired(cancel, deadline)? {
            scan.capped = true;
            break;
        }
        let observed = open_candidate(root, &name).and_then(|candidate| match candidate {
            Some(directory) => inspect(&directory, read),
            None => Ok(None),
        });
        if scan_expired(cancel, deadline)? {
            scan.capped = true;
            break;
        }
        match observed {
            Ok(Some(advisory)) => scan.advisories.push(advisory),
            Ok(None) => (),
            Err(_) => scan.inaccessible = true,
        }
    }
    check_cancel(cancel)?;
    check_root(root)?;
    scan.advisories.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    scan.capped |= scan_expired(cancel, deadline)?;
    Ok(scan)
}

fn scan_expired(cancel: &AtomicBool, deadline: Instant) -> Result<bool, WorkspaceError> {
    check_cancel(cancel)?;
    Ok(Instant::now() >= deadline)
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

fn open_candidate(parent: &OpenDirectory, name: &OsStr) -> Result<Option<OpenDirectory>, String> {
    let path = parent.path.join(name);
    #[cfg(unix)]
    let is_directory = {
        use rustix::fs::{AtFlags, FileType, statat};

        let metadata = statat(parent.handle(), name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|error| error.to_string())?;
        FileType::from_raw_mode(metadata.st_mode) == FileType::Directory
    };
    #[cfg(windows)]
    let is_directory = {
        let metadata = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
        metadata.is_dir() && !storage::is_link(&metadata)
    };
    if !is_directory {
        return Ok(None);
    }
    let directory = parent.open_child(name).map_err(|error| error.to_string())?;
    if !storage::paths_equal(&directory.path, &path) || !parent.is_current() {
        return Err("The entry changed during inspection.".into());
    }
    Ok(Some(directory))
}

fn matches_child(
    parent: &OpenDirectory,
    name: &OsStr,
    observed: &OpenDirectory,
) -> Result<bool, String> {
    if observed.path.file_name() == Some(name) {
        return Ok(true);
    }
    // A folded spelling is only a candidate. On a case-sensitive directory
    // it can name a separate entry, even on Windows.
    match parent.open_child(name) {
        Ok(saved) => Ok(saved.identity == observed.identity),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::InvalidInput
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) fn inspect_workspace_child(
    registry: &Registry,
    workspace: &OpenDirectory,
    storage_root: Option<&OpenDirectory>,
    checkout: &OpenDirectory,
    git: &Git,
    cancel: &AtomicBool,
) -> Result<Option<Advisory>, String> {
    inspect_workspace_child_with_read(
        registry,
        workspace,
        storage_root,
        checkout,
        git,
        GitRead::advisory(cancel, None),
    )
}

fn inspect_workspace_child_with_read(
    registry: &Registry,
    workspace: &OpenDirectory,
    storage_root: Option<&OpenDirectory>,
    checkout: &OpenDirectory,
    git: &Git,
    read: GitRead<'_>,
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
    let ordinary_clone = |git_dir: &OpenDirectory| {
        Ok(git
            .advisory_repository_at(git_dir, Some(checkout), read)?
            .then(|| Advisory {
                kind: AdvisoryKind::UnmanagedClone,
                path: checkout.path.clone(),
                branch: None,
                repository_id: None,
            }))
    };
    if metadata.is_dir() {
        let Some(git_dir) = open_candidate(checkout, OsStr::new(".git"))? else {
            return Ok(None);
        };
        return ordinary_clone(&git_dir);
    }
    if !metadata.is_file() {
        return Ok(None);
    }
    let target = Git::advisory_gitfile_target(checkout)?;
    let registered_workspace = |identity: &DirectoryIdentity| {
        registry
            .workspaces
            .values()
            .any(|record| &record.identity == identity)
    };
    if let Some(git_dir) =
        Git::advisory_workspace_gitdir(workspace, &target, registered_workspace, read)?
    {
        return ordinary_clone(&git_dir);
    }
    let Some(storage_root) = storage_root else {
        return Ok(None);
    };
    let Some(bare_hint) = Git::worktree_bare_hint_for_target(&target) else {
        return Ok(None);
    };
    let Some((parent, id)) = bare_hint.parent().zip(bare_entry_name(bare_hint)) else {
        return Ok(None);
    };
    if !Git::same_advisory_path(parent, &storage_root.path)?
        || !valid_repository_id(&id)
        || registry.repository_record(&id).is_none()
    {
        return Ok(None);
    }
    let hinted_root = storage::open_directory(parent).map_err(|error| error.to_string())?;
    if hinted_root.identity != storage_root.identity {
        return Ok(None);
    }
    let hinted_name = bare_hint
        .file_name()
        .ok_or("The Git directory has no directory name.")?;
    let Some(bare) = open_candidate(storage_root, hinted_name)? else {
        return Ok(None);
    };
    if !matches_child(storage_root, OsStr::new(&format!("{id}.git")), &bare)? {
        return Ok(None);
    }
    registry
        .verify_repository_identity(&id, &bare.identity)
        .map_err(|error| error.to_string())?;
    let branch = git.verified_linked_branch_with_read(checkout, &bare, read)?;
    Ok(Some(Advisory {
        kind: AdvisoryKind::UnmanagedLinkedWorktree,
        path: checkout.path.clone(),
        branch,
        repository_id: Some(id),
    }))
}

fn inspect_storage_child(
    registry: &Registry,
    root: &OpenDirectory,
    directory: &OpenDirectory,
    git: &Git,
    read: GitRead<'_>,
    permits_unmanaged: bool,
) -> Result<Option<Advisory>, String> {
    let Some(id) = bare_entry_name(&directory.path) else {
        return Ok(None);
    };
    let (kind, repository_id) = if let Some(origin) = registry.repository_origin(&id)
        && matches_child(root, OsStr::new(&format!("{id}.git")), directory)?
    {
        registry
            .verify_repository_identity(&id, &directory.identity)
            .map_err(|error| error.to_string())?;
        if git.managed_origin_matches_with_read(directory, origin, read)? {
            return Ok(None);
        }
        (AdvisoryKind::OriginChanged, Some(id))
    } else if permits_unmanaged && git.advisory_repository_at(directory, None, read)? {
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
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let prefix = name.strip_suffix(".git")?;
    (!prefix.is_empty()).then(|| prefix.to_ascii_lowercase())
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

    #[cfg(unix)]
    #[test]
    fn entries_remain_bound_to_the_opened_directory() {
        let fixture = tempfile::tempdir().unwrap();
        let parent = fixture.path().canonicalize().unwrap();
        let path = parent.join("workspace");
        fs::create_dir_all(path.join("original-entry")).unwrap();
        let saved = storage::open_directory(&path).unwrap();
        fs::rename(&path, parent.join("retained")).unwrap();
        fs::create_dir_all(path.join("replacement-entry")).unwrap();

        let names = saved
            .entry_names()
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(names, [OsString::from("original-entry")]);
    }

    #[test]
    fn interrupted_scan_does_not_return_partial_advisories() {
        let fixture = tempfile::tempdir().unwrap();
        let root = storage::open_directory(&fixture.path().canonicalize().unwrap()).unwrap();
        fs::create_dir(root.path.join("candidate")).unwrap();
        let cancel = AtomicBool::new(false);
        let result = scan_entries(
            &root,
            &cancel,
            Instant::now() + ADVISORY_SCAN_BUDGET,
            |_| true,
            |candidate, _| {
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

    #[cfg(unix)]
    fn slow_git_fixture() -> (tempfile::TempDir, OpenDirectory, Git, PathBuf) {
        use std::os::unix::fs::PermissionsExt;

        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let script = root.join("git");
        fs::write(
            &script,
            r#"#!/bin/sh
case "$*" in
    *repositoryformatversion*) exit 1 ;;
    *'--get-regexp ^extensions\.'*) exit 1 ;;
    *--get-regexp*) printf 'shape\n' >> "$0.calls"; printf 'core.bare\ntrue\0extensions.worktreeconfig\ntrue\0' ;;
    *'--get core.bare') printf 'worktree\n' >> "$0.calls"; sleep 10; printf 'true\n' ;;
    *) exit 1 ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let entries = root.join("entries");
        for name in ["first.git", "second.git"] {
            let candidate = entries.join(name);
            fs::create_dir_all(candidate.join("objects")).unwrap();
            fs::create_dir(candidate.join("refs")).unwrap();
            fs::write(candidate.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
            fs::write(
                candidate.join("config"),
                b"[core]\n\tbare = true\n[extensions]\n\tworktreeConfig = true\n",
            )
            .unwrap();
            fs::write(
                candidate.join("config.worktree"),
                b"[core]\n\tbare = true\n",
            )
            .unwrap();
        }
        (
            fixture,
            storage::open_directory(&entries).unwrap(),
            Git::for_test_program(script),
            root.join("git.calls"),
        )
    }

    #[cfg(unix)]
    #[test]
    fn slow_git_probe_uses_remaining_scan_budget() {
        let (_fixture, root, git, calls) = slow_git_fixture();
        let cancel = AtomicBool::new(false);
        let registry = Registry::default();
        let started = Instant::now();
        let scan = scan_entries(
            &root,
            &cancel,
            started + Duration::from_secs(1),
            |_| true,
            |candidate, read| inspect_storage_child(&registry, &root, candidate, &git, read, true),
        )
        .unwrap();
        assert!(scan.capped, "{scan:?}");
        assert!(!scan.inaccessible, "{scan:?}");
        assert!(scan.advisories.is_empty(), "{scan:?}");
        assert_eq!(fs::read_to_string(calls).unwrap(), "shape\nworktree\n");
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_interrupts_an_active_advisory_git_probe() {
        let (_fixture, root, git, calls) = slow_git_fixture();
        let cancel = AtomicBool::new(false);
        let registry = Registry::default();
        let result = std::thread::scope(|scope| {
            let canceler = scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(4);
                while !fs::read_to_string(&calls).is_ok_and(|calls| calls.ends_with("worktree\n")) {
                    assert!(Instant::now() < deadline, "Git probe did not start");
                    std::thread::sleep(Duration::from_millis(10));
                }
                cancel.store(true, Ordering::Release);
            });
            let started = Instant::now();
            let result = scan_entries(
                &root,
                &cancel,
                started + ADVISORY_SCAN_BUDGET,
                |_| true,
                |candidate, read| {
                    inspect_storage_child(&registry, &root, candidate, &git, read, true)
                },
            );
            canceler.join().unwrap();
            assert!(started.elapsed() < Duration::from_secs(5));
            result
        });
        assert_eq!(result.unwrap_err().code(), "advisory_cancelled");
        assert_eq!(fs::read_to_string(calls).unwrap(), "shape\nworktree\n");
    }
}
