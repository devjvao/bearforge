use std::{collections::BTreeSet, ffi::OsStr, path::Path, sync::atomic::AtomicBool};

use crate::{
    WorkspaceError, bare_storage,
    git::Git,
    state::Registry,
    storage::{self, OpenDirectory},
    workspace_root::Claims,
};

use super::{WorkspaceRemovalReview, blocked, check_cancel, io_error, stale};

impl WorkspaceRemovalReview {
    pub(super) fn inspect_deletion(
        &mut self,
        registry: &Registry,
        data: &OpenDirectory,
        workspace: &OpenDirectory,
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        match open_parent(workspace) {
            Ok(parent) => self.parent_identity = Some(parent.identity),
            Err(error) => self.blockers.push(error.to_string()),
        }
        match layout(registry, data, &self.workspace_id, workspace, 0, cancel) {
            Ok(blockers) => self.blockers.extend(blockers),
            Err(error) => self.blockers.push(error.to_string()),
        }
        for row in &mut self.members {
            check_cancel(cancel)?;
            let inspect = || {
                let repo = Repository::open(registry, &row.repository_id, cancel)?;
                Git::preflight_recovery_flush(workspace, &repo.bare)?;
                let checkout = workspace.open_child(OsStr::new(&row.repository_id));
                workspace.verify_location().map_err(|e| e.to_string())?;
                let checkout = checkout
                    .map_err(|e| format!("Could not open the registered checkout ({e})."))?;
                if checkout.path != row.path
                    || checkout.identity.volume != workspace.identity.volume
                {
                    return Err(
                        "The checkout path or volume differs from the managed location.".into(),
                    );
                }
                let evidence =
                    repo.git
                        .inspect_removal(&repo.bare, &checkout, &row.branch, cancel)?;
                if !repo.current() || !checkout.is_current() || !workspace.is_current() {
                    return Err(
                        "The checkout or its bare repository changed during inspection.".into(),
                    );
                }
                Ok(evidence)
            };
            match inspect() {
                Ok(evidence) => {
                    row.head = Some(evidence.head.clone());
                    row.blockers.clone_from(&evidence.blockers);
                    row.evidence = Some(evidence);
                }
                Err(reason) => row.blockers.push(reason),
            }
        }
        check_cancel(cancel)
    }
}

pub(super) struct Repository {
    pub git: Git,
    pub bare: OpenDirectory,
    storage: OpenDirectory,
}

impl Repository {
    pub fn open(registry: &Registry, id: &str, cancel: &AtomicBool) -> Result<Self, String> {
        let git = Git::find().ok_or("Git is unavailable. Install Git to verify this checkout.")?;
        let storage = registry
            .bare_storage
            .as_ref()
            .ok_or("The bare repository location is missing.")?
            .observe()
            .map_err(|issue| issue.message)?;
        if registry.repository_identity(id).is_none() {
            return Err("The catalog has no verified identity for this bare repository.".into());
        }
        let bare = bare_storage::observe_repository(registry, &storage, id)
            .map_err(|issue| format!("{} — {}", issue.path.display(), issue.message))?;
        let origin = registry
            .repository_origin(id)
            .ok_or("The saved origin is missing.")?;
        if bare
            .has_entry(OsStr::new(".git"))
            .map_err(|e| e.to_string())?
            || !git.is_standalone_repository_at(&bare, true, cancel)?
            || !git.managed_origin_matches_at(&bare, origin, cancel)?
            || !bare.is_current()
            || !storage.is_current()
        {
            return Err(
                "The managed bare repository or its saved origin could not be verified.".into(),
            );
        }
        // A successful object walk alone cannot establish that history is
        // independent of the checkout. Reuse backup review's no-link checks.
        let backend = git.verified_recovery_ref_storage_at(&bare, cancel)?;
        crate::recovery_backup::verify_stores(&bare, backend.as_deref(), cancel)
            .map_err(|_| "Could not verify self-contained Git objects, refs and reflogs. Check the bare repository for linked, alternate or unreadable paths.")?;
        Ok(Self { git, storage, bare })
    }

    pub fn current(&self) -> bool {
        self.storage.is_current() && self.bare.is_current()
    }
}

fn open_parent(workspace: &OpenDirectory) -> Result<OpenDirectory, WorkspaceError> {
    let path = workspace
        .path
        .parent()
        .ok_or_else(|| blocked("A volume root cannot be deleted."))?;
    let parent = storage::open_directory(path).map_err(io_error)?;
    let child = parent.open_child(workspace.path.file_name().ok_or_else(stale)?);
    parent.verify_location().map_err(io_error)?;
    if child.map_err(io_error)?.identity != workspace.identity
        || parent.identity.volume != workspace.identity.volume
    {
        return Err(blocked(
            "The workspace is not a verified child on its parent's volume.",
        ));
    }
    #[cfg(unix)]
    if !parent.owner_controls_names().map_err(io_error)?
        || !workspace.owner_controls_names().map_err(io_error)?
    {
        return Err(blocked(
            "The workspace and its parent must protect entries against replacement by other users.",
        ));
    }
    #[cfg(windows)]
    parent.open_flush_handle().map_err(io_error)?;
    Ok(parent)
}

// Inspect all direct entries, including hidden files. Only exact, still-pending
// membership names may remain. A completed checkout coming back is never ours.
pub(super) fn layout(
    registry: &Registry,
    data: &OpenDirectory,
    workspace_id: &str,
    workspace: &OpenDirectory,
    completed: usize,
    cancel: &AtomicBool,
) -> Result<Vec<String>, WorkspaceError> {
    check_cancel(cancel)?;
    let remaining: BTreeSet<_> = registry
        .workspaces
        .get(workspace_id)
        .ok_or_else(stale)?
        .members
        .keys()
        .skip(completed)
        .map(String::as_str)
        .collect();
    let mut claims = Claims::read(workspace).map_err(io_error)?;
    let mut blockers = Vec::new();
    #[cfg(target_os = "linux")]
    if claims.includes_mount(&workspace.path) {
        blockers.push(
            "The workspace is or contains a filesystem mount. Check its paths separately.".into(),
        );
    }
    if claims
        .overlaps(workspace, &data.path, Some(&data.identity))
        .map_err(io_error)?
    {
        blockers.push(format!(
            "The folder overlaps Bearforge application data at {}.",
            data.path.display()
        ));
    }
    if let Some(root) = &registry.workspace_root
        && (root.identity == workspace.identity
            || claims
                .contains(&workspace.path, Some(&workspace.identity), &root.folder)
                .map_err(io_error)?)
    {
        blockers.push(format!(
            "The folder contains the saved Workspace Root at {}.",
            root.folder.display()
        ));
    }
    for (id, other) in &registry.workspaces {
        check_cancel(cancel)?;
        if id != workspace_id
            && claims
                .overlaps(workspace, &other.folder, Some(&other.identity))
                .map_err(io_error)?
        {
            blockers.push(format!(
                "Another workspace claims an overlapping folder at {}.",
                other.folder.display()
            ));
        }
    }
    if let Some(saved) = &registry.bare_storage {
        if claims
            .overlaps(workspace, &saved.folder, Some(&saved.identity))
            .map_err(io_error)?
        {
            blockers.push(format!(
                "The folder overlaps bare repository storage at {}.",
                saved.folder.display()
            ));
        } else {
            let root = saved
                .observe()
                .map_err(|issue| WorkspaceError::for_path_issue("storage_changed", issue))?;
            check_registrations(
                &root,
                workspace,
                registry,
                &remaining,
                &mut claims,
                cancel,
                &mut blockers,
            )?;
        }
    }
    blockers.extend(check_entries(workspace, &remaining, cancel)?);
    blockers.sort();
    Ok(blockers)
}

pub(super) fn check_entries(
    workspace: &OpenDirectory,
    remaining: &BTreeSet<&str>,
    cancel: &AtomicBool,
) -> Result<Vec<String>, WorkspaceError> {
    let mut seen = BTreeSet::new();
    let mut blockers = Vec::new();
    for name in workspace.entry_names().map_err(io_error)? {
        check_cancel(cancel)?;
        let name = name.map_err(io_error)?;
        if let Some(id) = name.to_str().and_then(|id| remaining.get(id)) {
            seen.insert(*id);
        } else {
            let path = workspace.path.join(&name);
            let kind = if name.eq_ignore_ascii_case(".git")
                || workspace.open_child(&name).is_ok_and(|child| {
                    child.has_entry(OsStr::new(".git")).unwrap_or(false)
                        || Git::has_standalone_metadata_at(&child).unwrap_or(false)
                }) {
                "Unmanaged Git repository or worktree"
            } else {
                "File or folder outside the managed checkouts"
            };
            blockers.push(format!(
                "{kind} at {}. Move it to a safe location first.",
                path.display()
            ));
            if blockers.len() >= 100 {
                blockers.push("The workspace has too many unexpected paths to list. Inspection is incomplete.".into());
                break;
            }
        }
    }
    for missing in remaining.difference(&seen) {
        blockers.push(format!(
            "Missing registered checkout at {}.",
            workspace.path.join(missing).display()
        ));
    }
    workspace.verify_location().map_err(io_error)?;
    check_cancel(cancel)?;
    Ok(blockers)
}

// A missing checkout can still have a live claim in a different repository.
// Inspect backlinks even for bare folders outside the saved catalog.
fn check_registrations(
    root: &OpenDirectory,
    workspace: &OpenDirectory,
    registry: &Registry,
    remaining: &BTreeSet<&str>,
    claims: &mut Claims,
    cancel: &AtomicBool,
    blockers: &mut Vec<String>,
) -> Result<(), WorkspaceError> {
    for entry in root.entry_names().map_err(io_error)? {
        check_cancel(cancel)?;
        let name = entry.map_err(io_error)?;
        if !Path::new(&name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("git"))
        {
            continue;
        }
        let bare = root.open_child(&name);
        root.verify_location().map_err(io_error)?;
        let inspection = bare.map_err(|e| e.to_string()).and_then(|bare| {
            let paths = Git::backup_unregistered_checkout_paths(&bare, cancel)?;
            bare.verify_location().map_err(|e| e.to_string())?;
            Ok((bare.identity, paths))
        });
        let (identity, paths) = match inspection {
            Ok(result) => result,
            Err(reason) => {
                blockers.push(format!(
                    "Could not check worktree registrations in {} ({reason}).",
                    root.path.join(&name).display()
                ));
                continue;
            }
        };
        // A case-distinct sibling such as api.GIT may claim the very same
        // checkout. Only the saved bare directory can own its registration.
        let managed = name
            .to_str()
            .and_then(|name| name.strip_suffix(".git"))
            .filter(|id| {
                remaining.contains(id) && registry.repository_identity(id) == Some(&identity)
            });
        for path in paths {
            check_cancel(cancel)?;
            if let Some(id) = managed
                && Git::same_recovery_path(&path, workspace, OsStr::new(id)).map_err(blocked)?
            {
                continue;
            }
            if claims.overlaps(workspace, &path, None).map_err(io_error)? {
                blockers.push(format!(
                    "Unmanaged worktree registration in {} at {}.",
                    name.to_string_lossy(),
                    path.display()
                ));
            }
        }
    }
    root.verify_location().map_err(io_error)?;
    workspace.verify_location().map_err(io_error)?;
    check_cancel(cancel)
}
