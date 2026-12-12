mod journal;

use std::{
    fmt,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use serde::Serialize;

use crate::{
    WorkspaceError, WorkspaceStore, bare_storage,
    git::{Git, RecoveryRegistration},
    operation_file,
    state::Registry,
    storage::{self, DirectoryIdentity, OpenDirectory},
    workspace::overlaps,
};

#[derive(PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRelocationReview {
    workspace_id: String,
    saved_path: PathBuf,
    observed_path: PathBuf,
    saved_identity: String,
    observed_identity: String,
    identity_match: bool,
    can_confirm: bool,
    members: Vec<RelocationMember>,
    blockers: Vec<String>,
    preserves: [&'static str; 2],
    cannot_recover: [&'static str; 2],
    #[serde(skip)]
    data_path: PathBuf,
    #[serde(skip)]
    data_identity: DirectoryIdentity,
    #[serde(skip)]
    registry_revision: Vec<u8>,
}

impl WorkspaceRelocationReview {
    pub fn can_confirm(&self) -> bool {
        self.can_confirm
    }
}

impl fmt::Debug for WorkspaceRelocationReview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkspaceRelocationReview")
            .field("workspace_id", &self.workspace_id)
            .field("saved_path", &self.saved_path)
            .field("observed_path", &self.observed_path)
            .field("members", &self.members)
            .field("blockers", &self.blockers)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct RelocationMember {
    repository_id: String,
    saved_path: PathBuf,
    observed_path: PathBuf,
    expected_branch: String,
    expected_head: Option<String>,
    observed_branch: Option<String>,
    observed_head: Option<String>,
    registrations: Vec<RecoveryRegistration>,
    blockers: Vec<String>,
    #[serde(skip)]
    bare_identity: Option<DirectoryIdentity>,
    #[serde(skip)]
    checkout_identity: Option<DirectoryIdentity>,
}

impl WorkspaceStore {
    /// Review a verified original folder at a new location without updating its claim.
    pub fn review_workspace_relocation(
        &self,
        workspace_id: &str,
        candidate: &Path,
    ) -> Result<WorkspaceRelocationReview, WorkspaceError> {
        self.inspect_workspace_relocation(workspace_id, candidate, None)
    }

    fn inspect_workspace_relocation(
        &self,
        workspace_id: &str,
        candidate: &Path,
        journal: Option<(&Path, &str)>,
    ) -> Result<WorkspaceRelocationReview, WorkspaceError> {
        let data = storage::open_directory(self.data_dir()).map_err(folder_error)?;
        let (registry, revision) = Registry::read_with_revision(&data.path)?;
        let record = registry.workspaces.get(workspace_id).ok_or_else(|| {
            WorkspaceError::new("not_registered", "The workspace is no longer registered.")
        })?;
        let saved_path = journal.map_or(record.folder.as_path(), |(saved, _)| saved);
        let observed = storage::open_directory(candidate).map_err(folder_error)?;

        let identity_match = observed.identity == record.identity;
        let mut blockers = Vec::new();
        if !identity_match {
            blockers.push("The selected folder has a different directory identity. Locate the original workspace folder.".into());
        } else {
            check_destination(
                &data,
                &registry,
                workspace_id,
                saved_path,
                &observed,
                &mut blockers,
            );
        }
        let mut members = record
            .members
            .iter()
            .map(|(id, member)| RelocationMember {
                repository_id: id.clone(),
                saved_path: saved_path.join(id),
                observed_path: observed.path.join(id),
                expected_branch: member.branch.clone(),
                expected_head: None,
                observed_branch: None,
                observed_head: None,
                registrations: Vec::new(),
                blockers: Vec::new(),
                bare_identity: None,
                checkout_identity: None,
            })
            .collect::<Vec<_>>();
        if blockers.is_empty() {
            inspect_members(&registry, &observed, &mut members);
        } else {
            for member in &mut members {
                member.blockers.push(
                    "Choose a verified original workspace location before reviewing its checkouts."
                        .into(),
                );
            }
        }
        let pending = match journal {
            Some((_, filename)) => {
                operation_file::inspect_only_pending(&data.path, filename).map(|_| ())
            }
            None => bare_storage::check_pending_operations(&data.path),
        };
        if let Err(error) = pending {
            blockers.push(error.to_string());
        }
        if !still_matches(&data)
            || !still_matches(&observed)
            || Registry::read_with_revision(&data.path)?.1 != revision
        {
            return Err(stale_review());
        }

        Ok(WorkspaceRelocationReview {
            workspace_id: workspace_id.to_owned(),
            saved_path: saved_path.to_path_buf(),
            observed_path: observed.path,
            saved_identity: display_identity(&record.identity),
            observed_identity: display_identity(&observed.identity),
            identity_match,
            can_confirm: blockers.is_empty()
                && members.iter().all(|member| member.blockers.is_empty()),
            members,
            blockers,
            preserves: [
                "The saved workspace ID and repository memberships.",
                "Existing checkout files, Git refs, and verified registrations.",
            ],
            cannot_recover: [
                "Deleted files and missing checkouts.",
                "Lost Git objects, refs, or registration metadata.",
            ],
            data_path: data.path,
            data_identity: data.identity,
            registry_revision: revision,
        })
    }

    /// Check that a viable review still describes the same state.
    pub fn revalidate_workspace_relocation(
        &self,
        review: &WorkspaceRelocationReview,
    ) -> Result<(), WorkspaceError> {
        if !review.can_confirm() {
            return Err(WorkspaceError::new(
                "workspace_recovery_blocked",
                "Resolve the workspace and checkout blockers before reviewing the original location again.",
            ));
        }
        let data = storage::open_directory(self.data_dir()).map_err(|_| stale_review())?;
        if data.identity != review.data_identity
            || !storage::paths_equal(&data.path, &review.data_path)
            || Registry::read_with_revision(&data.path)
                .map_err(|_| stale_review())?
                .1
                != review.registry_revision
        {
            return Err(stale_review());
        }
        let current = self
            .review_workspace_relocation(&review.workspace_id, &review.observed_path)
            .map_err(|_| stale_review())?;
        if &current != review {
            return Err(stale_review());
        }
        Ok(())
    }
}

fn check_destination(
    data: &OpenDirectory,
    registry: &Registry,
    workspace_id: &str,
    saved_path: &Path,
    observed: &OpenDirectory,
    blockers: &mut Vec<String>,
) {
    if storage::open_directory(saved_path).is_ok_and(|saved| saved.identity == observed.identity) {
        blockers.push(
            "The original workspace is accessible at its saved path. Check that location again."
                .into(),
        );
    }
    if overlaps(&data.path, &observed.path) {
        blockers.push(
            "The original folder is inside or contains Bearforge's application storage.".into(),
        );
    }
    if let Err(error) = bare_storage::check_workspace_location(registry, observed) {
        blockers.push(error.to_string());
    } else if registry.bare_storage.as_ref().is_some_and(|saved| {
        storage::open_directory(&saved.folder)
            .is_ok_and(|current| overlaps(&current.path, &observed.path))
    }) {
        // A saved Windows path can resolve through a non-ASCII case alias.
        blockers.push("The original folder overlaps the saved bare repository storage.".into());
    }
    for (id, other) in &registry.workspaces {
        if id == workspace_id {
            continue;
        }
        if claimed_path_matches(&other.folder, observed) || other.identity == observed.identity {
            blockers.push(format!(
                "Another saved workspace claims {}.",
                other.folder.display()
            ));
        } else if other
            .folder
            .ancestors()
            .skip(1)
            .any(|parent| storage::paths_equal(parent, saved_path))
            && !storage::open_directory(&other.folder)
                .is_ok_and(|current| current.identity == other.identity)
        {
            blockers.push(format!(
                "The nested saved workspace at {} needs separate recovery.",
                other.folder.display()
            ));
        } else if let Some(checkout) = other
            .members
            .keys()
            .map(|id| other.folder.join(id))
            .find(|path| overlaps(path, &observed.path))
        {
            blockers.push(format!(
                "The selected folder overlaps another workspace's managed checkout at {}.",
                checkout.display()
            ));
        }
    }
}

fn claimed_path_matches(path: &Path, selected: &OpenDirectory) -> bool {
    #[cfg(windows)]
    {
        storage::paths_equal(path, &selected.path)
            || (path.to_string_lossy().to_uppercase()
                == selected.path.to_string_lossy().to_uppercase()
                && storage::open_directory(path)
                    .is_ok_and(|current| current.identity == selected.identity))
    }
    #[cfg(not(windows))]
    {
        storage::paths_equal(path, &selected.path)
    }
}

fn inspect_members(
    registry: &Registry,
    observed: &OpenDirectory,
    members: &mut [RelocationMember],
) {
    if members.is_empty() {
        return;
    }
    let dependencies = (|| {
        let storage = registry.bare_storage.as_ref().ok_or(
            "Register the original bare storage location before reviewing these checkouts.",
        )?;
        let storage = storage.observe().map_err(|issue| issue.message)?;
        let git = Git::find()
            .ok_or("Git is unavailable. Install Git before reviewing these checkouts.")?;
        Ok::<_, String>((storage, git))
    })();
    let (storage, git) = match dependencies {
        Ok(dependencies) => dependencies,
        Err(error) => {
            for member in members {
                member.blockers.push(error.clone());
            }
            return;
        }
    };
    let cancel = AtomicBool::new(false);
    for member in members {
        if let Err(error) = inspect_member(registry, observed, &storage, &git, &cancel, member) {
            member.blockers.push(error);
        }
    }
}

fn inspect_member(
    registry: &Registry,
    observed: &OpenDirectory,
    storage_root: &OpenDirectory,
    git: &Git,
    cancel: &AtomicBool,
    member: &mut RelocationMember,
) -> Result<(), String> {
    if !still_matches(storage_root) {
        return Err("The saved bare storage folder changed during inspection.".into());
    }
    if registry
        .repository_identity(&member.repository_id)
        .is_none()
    {
        return Err("The saved repository record has no bare directory identity. Review a verified backup or the original bare repository separately.".into());
    }
    let bare = bare_storage::observe_repository(registry, storage_root, &member.repository_id)
        .map_err(|issue| issue.message)?;
    member.bare_identity = Some(bare.identity.clone());
    if !git.is_standalone_repository(&bare.path, true, cancel)? {
        return Err(
            "The saved repository no longer contains a verified bare Git repository.".into(),
        );
    }
    member.expected_head =
        git.recovery_local_branch_tip(&bare.path, &member.expected_branch, cancel)?;
    member.registrations = git.recovery_registrations(&bare.path, cancel)?;
    if !still_matches(observed) {
        return Err("The located workspace changed during checkout inspection.".into());
    }
    let checkout = storage::open_directory(&member.observed_path).map_err(|error| format!(
        "Could not access the checkout in the located folder ({error}). Restore the original checkout and check again."
    ))?;
    member.checkout_identity = Some(checkout.identity.clone());
    if !storage::paths_equal(&checkout.path, &member.observed_path) {
        return Err(
            "The checkout does not match the expected path in the located workspace.".into(),
        );
    }
    let mut registrations = member
        .registrations
        .iter()
        .filter(|entry| Git::same_advisory_path(&entry.path, &checkout.path).unwrap_or(false));
    let registration = registrations.next().ok_or("Git does not register the checkout at the located path. Restore the workspace to its saved path or review the Git registration separately.")?;
    if registrations.next().is_some() || registration.incomplete {
        return Err("The Git registration at the located path is ambiguous or incomplete. Review it separately.".into());
    }
    member.observed_branch = git.verified_recovery_branch(&checkout.path, &bare.path, cancel)?;
    if registration.branch != member.observed_branch {
        return Err(
            "The Git registration and checkout branches disagree. Review them separately.".into(),
        );
    }
    member.observed_head = registration.head.clone();
    if registration.locked {
        member.blockers.push(
            "The Git registration is locked. Review it separately before changing the saved path."
                .into(),
        );
    }
    if member.expected_head.is_none() {
        member
            .blockers
            .push("The saved branch has no verified local commit.".into());
    }
    if member.observed_branch.as_ref() != Some(&member.expected_branch) {
        member.blockers.push(
            "The checkout is detached or on a different branch. Review that checkout separately."
                .into(),
        );
    } else if member.observed_head != member.expected_head {
        member
            .blockers
            .push("The checkout and the saved branch point to different commits.".into());
    }
    if member
        .registrations
        .iter()
        .filter(|entry| entry.branch.as_ref() == Some(&member.expected_branch))
        .count()
        > 1
    {
        member.blockers.push(
            "Other Git registrations also claim the saved branch. Review them separately.".into(),
        );
    }
    if !still_matches(&bare) || !still_matches(&checkout) || !still_matches(storage_root) {
        return Err("The bare repository or observed checkout changed during inspection.".into());
    }
    Ok(())
}

fn still_matches(directory: &OpenDirectory) -> bool {
    storage::open_directory(&directory.path).is_ok_and(|current| {
        current.identity == directory.identity
            && storage::paths_equal(&current.path, &directory.path)
    })
}

fn display_identity(identity: &DirectoryIdentity) -> String {
    format!(
        "{:016x}:{:016x}:{:016x}",
        identity.volume, identity.file, identity.created
    )
}

fn folder_error(error: std::io::Error) -> WorkspaceError {
    WorkspaceError::new(
        "invalid_folder",
        format!("Could not verify the workspace folder ({error})."),
    )
}

fn stale_review() -> WorkspaceError {
    WorkspaceError::new(
        "workspace_recovery_stale",
        "Workspace recovery evidence changed. Review the original location again.",
    )
}
