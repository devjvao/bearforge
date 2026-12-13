mod journal;

use std::{
    ffi::OsStr,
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
    workspace::{physical_location, verify_workspace_folder},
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

struct RelocationInspection {
    review: WorkspaceRelocationReview,
    member_directories: Vec<RelocationMemberDirectory>,
}

struct RelocationMemberDirectory {
    path: PathBuf,
    identity: DirectoryIdentity,
    // Windows can keep the verified directory from being renamed. Unix permits
    // renames of open directories, so retain the identity for the final check.
    #[cfg(windows)]
    _pin: OpenDirectory,
}

impl From<OpenDirectory> for RelocationMemberDirectory {
    fn from(directory: OpenDirectory) -> Self {
        Self {
            path: directory.path.clone(),
            identity: directory.identity.clone(),
            #[cfg(windows)]
            _pin: directory,
        }
    }
}

fn relocation_members_still_match(
    directories: &[RelocationMemberDirectory],
    cancel: &AtomicBool,
) -> Result<bool, WorkspaceError> {
    for directory in directories {
        check_cancel(cancel)?;
        if !matches_observation(&directory.path, &directory.identity) {
            return Ok(false);
        }
    }
    Ok(true)
}

impl WorkspaceStore {
    /// Review a verified original folder at a new location without updating its claim.
    pub fn review_workspace_relocation(
        &self,
        workspace_id: &str,
        candidate: &Path,
    ) -> Result<WorkspaceRelocationReview, WorkspaceError> {
        self.review_workspace_relocation_cancellable(
            workspace_id,
            candidate,
            &AtomicBool::new(false),
        )
    }

    pub fn review_workspace_relocation_cancellable(
        &self,
        workspace_id: &str,
        candidate: &Path,
        cancel: &AtomicBool,
    ) -> Result<WorkspaceRelocationReview, WorkspaceError> {
        self.inspect_workspace_relocation(workspace_id, candidate, None, cancel)
            .map(|inspection| inspection.review)
    }

    fn inspect_workspace_relocation(
        &self,
        workspace_id: &str,
        candidate: &Path,
        journal: Option<(&Path, &str)>,
        cancel: &AtomicBool,
    ) -> Result<RelocationInspection, WorkspaceError> {
        check_cancel(cancel)?;
        let data = storage::open_directory(self.data_dir()).map_err(folder_error)?;
        let (registry, revision) = Registry::read_with_revision_open(&data)?;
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
        let member_directories = if blockers.is_empty() {
            inspect_members(&registry, &observed, &mut members, cancel)?
        } else {
            for member in &mut members {
                member.blockers.push(
                    "Choose a verified original workspace location before reviewing its checkouts."
                        .into(),
                );
            }
            Vec::new()
        };
        check_cancel(cancel)?;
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
            || Registry::read_with_revision_open(&data)?.1 != revision
            || !relocation_members_still_match(&member_directories, cancel)?
        {
            return Err(stale_review());
        }

        let review = WorkspaceRelocationReview {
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
        };
        Ok(RelocationInspection {
            review,
            member_directories,
        })
    }

    /// Check that a viable review still describes the same state.
    pub fn revalidate_workspace_relocation(
        &self,
        review: &WorkspaceRelocationReview,
    ) -> Result<(), WorkspaceError> {
        self.revalidate_workspace_relocation_cancellable(review, &AtomicBool::new(false))
    }

    fn revalidate_workspace_relocation_cancellable(
        &self,
        review: &WorkspaceRelocationReview,
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        if !review.can_confirm() {
            return Err(WorkspaceError::new(
                "workspace_recovery_blocked",
                "Resolve the workspace and checkout blockers before reviewing the original location again.",
            ));
        }
        let data = storage::open_directory(self.data_dir()).map_err(|_| stale_review())?;
        if data.identity != review.data_identity
            || !storage::paths_equal(&data.path, &review.data_path)
            || Registry::read_with_revision_open(&data)
                .map_err(|_| stale_review())?
                .1
                != review.registry_revision
        {
            return Err(stale_review());
        }
        let current = self.inspect_workspace_relocation(
            &review.workspace_id,
            &review.observed_path,
            None,
            cancel,
        );
        check_cancel(cancel)?;
        if &current.map_err(|_| stale_review())?.review != review {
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
    if verify_workspace_folder(saved_path, &observed.identity).is_ok() {
        blockers.push(
            "The original workspace is accessible at its saved path. Check that location again."
                .into(),
        );
    }
    if claims_overlap(&data.path, &observed.path) {
        blockers.push(
            "The original folder is inside or contains Bearforge's application storage.".into(),
        );
    }
    if registry.bare_storage.as_ref().is_some_and(|saved| {
        saved.identity == observed.identity
            || claims_overlap(&resolved_claim(&saved.folder), &observed.path)
    }) {
        blockers.push("The original folder overlaps the saved bare repository storage.".into());
    }

    let old_location = resolved_claim(saved_path);
    let prospective_checkouts: Vec<_> = registry.workspaces[workspace_id]
        .members
        .keys()
        .map(|id| resolved_claim(&observed.path.join(id)))
        .collect();
    for (id, other) in &registry.workspaces {
        if id == workspace_id {
            continue;
        }
        let other_location = resolved_claim(&other.folder);
        if other_location == observed.path || other.identity == observed.identity {
            blockers.push(format!(
                "Another saved workspace claims {}.",
                other.folder.display()
            ));
        } else if projected_nested_location(&old_location, &other_location, &observed.path)
            .and_then(|path| storage::open_directory(&path).ok())
            .is_some_and(|current| current.identity == other.identity)
            && verify_workspace_folder(&other.folder, &other.identity).is_err()
        {
            blockers.push(format!(
                "The nested saved workspace at {} needs separate recovery.",
                other.folder.display()
            ));
        } else if prospective_checkouts
            .iter()
            .any(|checkout| other_location.starts_with(checkout))
        {
            blockers.push(format!(
                "A managed checkout would overlap the saved workspace at {}.",
                other.folder.display()
            ));
        } else if let Some(checkout) = other
            .members
            .keys()
            .map(|id| other.folder.join(id))
            .find(|path| claims_overlap(&resolved_claim(path), &observed.path))
        {
            blockers.push(format!(
                "The selected folder overlaps another workspace's managed checkout at {}.",
                checkout.display()
            ));
        }
    }
}

fn resolved_claim(path: &Path) -> PathBuf {
    physical_location(path).unwrap_or_else(|_| path.to_path_buf())
}

fn claims_overlap(first: &Path, second: &Path) -> bool {
    first.starts_with(second) || second.starts_with(first)
}

fn projected_nested_location(old: &Path, nested: &Path, destination: &Path) -> Option<PathBuf> {
    // A missing ancestor cannot prove its spelling. A Windows alias only
    // selects a location to check. The caller must verify the child identity.
    #[cfg(windows)]
    let old_name = old.to_string_lossy().to_uppercase();
    let matching_ancestor = nested.ancestors().skip(1).find(|parent| {
        #[cfg(windows)]
        {
            parent.to_string_lossy().to_uppercase() == old_name
        }
        #[cfg(not(windows))]
        {
            *parent == old
        }
    })?;
    let suffix = nested.strip_prefix(matching_ancestor).ok()?;
    Some(destination.join(suffix))
}

fn inspect_members(
    registry: &Registry,
    observed: &OpenDirectory,
    members: &mut [RelocationMember],
    cancel: &AtomicBool,
) -> Result<Vec<RelocationMemberDirectory>, WorkspaceError> {
    if members.is_empty() {
        return Ok(Vec::new());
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
                check_cancel(cancel)?;
                member.blockers.push(error.clone());
            }
            return Ok(Vec::new());
        }
    };
    let mut directories = Vec::new();
    for member in members {
        check_cancel(cancel)?;
        let checked = inspect_member(registry, observed, &storage, &git, cancel, member);
        check_cancel(cancel)?;
        match checked {
            Ok(checked) => directories.extend(checked.map(RelocationMemberDirectory::from)),
            Err(error) => member.blockers.push(error),
        }
    }
    directories.push(storage.into());
    Ok(directories)
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), WorkspaceError> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(WorkspaceError::new(
            "workspace_recovery_canceled",
            "Workspace relocation was paused. Check Operations and recovery to resume a pending relocation.",
        ));
    }
    Ok(())
}

fn inspect_member(
    registry: &Registry,
    observed: &OpenDirectory,
    storage_root: &OpenDirectory,
    git: &Git,
    cancel: &AtomicBool,
    member: &mut RelocationMember,
) -> Result<[OpenDirectory; 2], String> {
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
    if !git.is_standalone_repository_at(&bare, true, cancel)? {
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
    let checkout = observed.open_child(OsStr::new(&member.repository_id)).map_err(|error| format!(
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
    member.observed_branch = git.verified_recovery_branch_at(&checkout, &bare, cancel)?;
    if registration.branch != member.observed_branch {
        return Err(
            "The Git registration and checkout branches disagree. Review them separately.".into(),
        );
    }
    member.observed_head = registration.head.clone();
    git.verify_relocated_worktree(&checkout, &bare, cancel)?;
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
    let reserved = git.recovery_branch_reservations(
        &bare,
        &member.expected_branch,
        member
            .registrations
            .iter()
            .filter_map(|entry| entry.branch.as_deref()),
        cancel,
    )?;
    if member
        .registrations
        .iter()
        .filter(|entry| {
            entry
                .branch
                .as_deref()
                .is_some_and(|branch| reserved.contains(branch))
        })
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
    Ok([bare, checkout])
}

fn still_matches(directory: &OpenDirectory) -> bool {
    matches_observation(&directory.path, &directory.identity)
}

fn matches_observation(path: &Path, identity: &DirectoryIdentity) -> bool {
    storage::open_directory(path).is_ok_and(|current| {
        current.identity == *identity && storage::paths_equal(&current.path, path)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{MemberRecord, WorkspaceRecord};
    use std::fs;

    fn claim(path: &Path, managed: bool) -> WorkspaceRecord {
        let folder = storage::open_directory(path).unwrap();
        WorkspaceRecord {
            folder: folder.path,
            identity: folder.identity,
            members: managed
                .then(|| {
                    (
                        "api".to_owned(),
                        MemberRecord {
                            branch: "main".into(),
                        },
                    )
                })
                .into_iter()
                .collect(),
        }
    }

    #[test]
    fn prospective_checkout_cannot_occupy_another_saved_workspace_root() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let data = root.join("data");
        let saved = root.join("saved");
        let observed = root.join("observed");
        let claimed = observed.join("api");
        let checkout = saved.join("api");
        fs::create_dir(&data).unwrap();
        fs::create_dir_all(&checkout).unwrap();
        fs::create_dir_all(&claimed).unwrap();
        let mut registry = Registry::default();
        registry
            .workspaces
            .insert("original".into(), claim(&saved, true));
        registry
            .workspaces
            .insert("nested".into(), claim(&claimed, false));
        fs::rename(&observed, root.join("aside")).unwrap();
        fs::rename(&saved, &observed).unwrap();

        let mut blockers = Vec::new();
        check_destination(
            &storage::open_directory(&data).unwrap(),
            &registry,
            "original",
            &saved,
            &storage::open_directory(&observed).unwrap(),
            &mut blockers,
        );
        assert!(
            blockers
                .iter()
                .any(|reason| reason.contains("saved workspace") && reason.contains("checkout")),
            "{blockers:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn relocation_cannot_enter_a_checkout_under_a_unicode_aliased_workspace() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().canonicalize().unwrap();
        let data = root.join("data");
        let saved = root.join("saved");
        let other = root.join("báré");
        let renamed = root.join("BÁRÉ");
        let aside = root.join("aside");
        fs::create_dir(&data).unwrap();
        fs::create_dir(&saved).unwrap();
        fs::create_dir_all(other.join("api")).unwrap();
        let mut registry = Registry::default();
        registry
            .workspaces
            .insert("original".into(), claim(&saved, false));
        registry
            .workspaces
            .insert("other".into(), claim(&other, true));
        fs::rename(&other, &aside).unwrap();
        fs::rename(&aside, &renamed).unwrap();
        if !other.is_dir() {
            return; // This fixture exercises a case-insensitive filesystem.
        }
        let observed = renamed.join("api/observed");
        fs::rename(&saved, &observed).unwrap();

        let mut blockers = Vec::new();
        check_destination(
            &storage::open_directory(&data).unwrap(),
            &registry,
            "original",
            &saved,
            &storage::open_directory(&observed).unwrap(),
            &mut blockers,
        );
        assert!(
            blockers
                .iter()
                .any(|reason| reason.contains("another workspace's managed checkout")),
            "{blockers:?}"
        );
    }

    #[test]
    fn publication_rechecks_the_members_inspected_earlier() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let first = root.join("first");
        let second = root.join("second");
        let moved = root.join("moved");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        let first_evidence =
            RelocationMemberDirectory::from(storage::open_directory(&first).unwrap());

        // Windows holds the earlier checkout open without delete sharing. Unix
        // allows the rename, so publication must recheck the earlier identity.
        #[cfg(windows)]
        assert!(fs::rename(&first, &moved).is_err());
        #[cfg(unix)]
        {
            fs::rename(&first, &moved).unwrap();
            fs::create_dir(&first).unwrap();
        }

        let checked = [
            first_evidence,
            RelocationMemberDirectory::from(storage::open_directory(&second).unwrap()),
        ];
        assert_eq!(
            relocation_members_still_match(&checked, &AtomicBool::new(false)).unwrap(),
            cfg!(windows)
        );
        #[cfg(windows)]
        {
            drop(checked);
            fs::rename(&first, &moved).unwrap();
        }
    }
}
