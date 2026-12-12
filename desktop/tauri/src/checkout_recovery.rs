mod journal;

use serde::Serialize;
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use crate::{
    WorkspaceError, WorkspaceStore,
    bare_storage::{check_pending_operations, observe_repository},
    git::{Git, RecoveryRegistration},
    state::{Registry, valid_repository_id},
    storage::{self, DirectoryIdentity, OpenDirectory},
    workspace::overlaps,
};

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutRecoveryRegistration {
    #[serde(flatten)]
    pub registration: RecoveryRegistration,
    pub at_saved_path: bool,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutRecoverySummary {
    pub workspace_id: String,
    pub repository_id: String,
    pub workspace_path: PathBuf,
    pub bare_path: PathBuf,
    pub workspace_identity_verified: bool,
    pub bare_identity_verified: bool,
    pub saved_path: PathBuf,
    pub observed_path: Option<PathBuf>,
    pub expected_branch: String,
    pub expected_head: Option<String>,
    pub observed_branch: Option<String>,
    pub observed_head: Option<String>,
    pub observed_detached: bool,
    pub registrations: Vec<CheckoutRecoveryRegistration>,
    pub blockers: Vec<String>,
    pub preserves: Vec<&'static str>,
    pub cannot_recover: Vec<&'static str>,
}

#[derive(Eq, PartialEq)]
pub struct CheckoutRecoveryReview {
    summary: CheckoutRecoverySummary,
    snapshot: RecoverySnapshot,
}

#[derive(Eq, PartialEq)]
struct RecoverySnapshot {
    revision: Vec<u8>,
    data: DirectoryIdentity,
    workspace: DirectoryIdentity,
    storage: DirectoryIdentity,
    bare: DirectoryIdentity,
}

impl CheckoutRecoveryReview {
    pub fn summary(&self) -> &CheckoutRecoverySummary {
        &self.summary
    }

    pub fn can_confirm(&self) -> bool {
        self.summary.blockers.is_empty()
            && self.summary.expected_head.is_some()
            && self.summary.observed_path.is_none()
    }
}

impl fmt::Debug for CheckoutRecoveryReview {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CheckoutRecoveryReview")
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

impl WorkspaceStore {
    /// Inspect the known repositories, worktree registrations and saved intent without applying effects.
    pub fn review_checkout_recovery(
        &self,
        workspace_id: &str,
        repository_id: &str,
    ) -> Result<CheckoutRecoveryReview, WorkspaceError> {
        if !valid_repository_id(repository_id) {
            return Err(WorkspaceError::new(
                "checkout_recovery_unavailable",
                "Choose a saved workspace repository to review.",
            ));
        }
        let data = storage::open_directory(self.data_dir()).map_err(|error| {
            WorkspaceError::new(
                "checkout_recovery_unavailable",
                format!("Could not verify the app data folder ({error})."),
            )
        })?;
        let (registry, revision) = Registry::read_with_revision(&data.path)?;
        let (_, members, workspace) =
            Self::members_with_directory_in_registry(&registry, workspace_id)?;
        let member = members
            .into_iter()
            .find(|member| member.repository == repository_id)
            .ok_or_else(|| {
                WorkspaceError::new(
                    "checkout_recovery_unavailable",
                    "This repository is no longer saved in the workspace.",
                )
            })?;
        let storage = registry
            .bare_storage
            .as_ref()
            .ok_or_else(|| {
                WorkspaceError::new(
                    "checkout_recovery_unavailable",
                    "Restore the saved bare storage before reviewing checkout recovery.",
                )
            })?
            .open()?;
        if registry.repository_identity(repository_id).is_none() {
            return Err(WorkspaceError::new(
                "checkout_recovery_unavailable",
                "There is no saved identity for the bare repository. Verify its original storage separately before recovering this checkout.",
            ));
        }
        let bare = observe_repository(&registry, &storage, repository_id).map_err(|issue| {
            WorkspaceError::new(
                "checkout_recovery_unavailable",
                format!(
                    "Could not verify the bare repository at {}. {}",
                    issue.path.display(),
                    issue.message
                ),
            )
        })?;
        let git = Git::find()
            .ok_or_else(|| WorkspaceError::new("git_unavailable", "Git is unavailable."))?;
        let cancel = AtomicBool::new(false);
        if !git
            .is_standalone_repository(&bare.path, true, &cancel)
            .map_err(git_error)?
        {
            return Err(git_error(
                "The saved bare repository is unavailable or its Git metadata is invalid.",
            ));
        }

        let saved_path = workspace.path.join(repository_id);
        let occupied = recovery_path_exists(&saved_path)?;
        let nested_git = bare.path.join(".git");
        let nested_metadata = recovery_path_exists(&nested_git)?;
        let (expected_head, branch_issue) =
            match git.recovery_local_branch_tip(&bare.path, &member.branch, &cancel) {
                Ok(head) => (head, None),
                Err(error) => (None, Some(error)),
            };
        let registrations = git
            .recovery_registrations(&bare.path, &cancel)
            .map_err(git_error)?;
        let mut summary = CheckoutRecoverySummary {
            workspace_id: workspace_id.to_owned(),
            repository_id: repository_id.to_owned(),
            workspace_path: workspace.path.clone(),
            bare_path: bare.path.clone(),
            workspace_identity_verified: true,
            bare_identity_verified: true,
            observed_path: occupied.then(|| saved_path.clone()),
            saved_path,
            expected_branch: member.branch,
            expected_head,
            observed_branch: None,
            observed_head: None,
            observed_detached: false,
            registrations: Vec::with_capacity(registrations.len()),
            blockers: Vec::new(),
            preserves: vec![
                "Recreation would use the saved local branch and keep its surviving commits, refs, and reflogs in the verified bare repository.",
                "If you have the original checkout, restore it to its saved path to preserve its working files and Git registration. A checkout found at a different path needs separate identity verification.",
            ],
            cannot_recover: vec![
                "A replacement checkout cannot recover lost staged changes, working-tree edits, or untracked and ignored files.",
                "It cannot recreate lost per-worktree refs, reflogs, or an unpublished detached commit that no longer survives in Git.",
            ],
        };
        for mut registration in registrations {
            let at_saved_path = Git::same_advisory_path(&registration.path, &summary.saved_path)
                .map_err(git_error)?;
            registration.stale |= at_saved_path && !occupied;
            summary.registrations.push(CheckoutRecoveryRegistration {
                registration,
                at_saved_path,
            });
        }
        let pending_issue = check_pending_operations(&data.path).err();
        if let Some(error) = &pending_issue {
            summary.blockers.push(error.to_string());
        }
        if let Some(error) = branch_issue {
            summary.blockers.push(error);
        } else if summary.expected_head.is_none() {
            summary.blockers.push("The saved branch has no available local commit. Review the original repository or a verified backup first.".into());
        }
        if nested_metadata {
            summary.blockers.push("The bare repository contains nested Git metadata. Review that metadata separately before recovering the checkout.".into());
        }
        let mut other_workspace_at_path = false;
        for (id, record) in &registry.workspaces {
            if id == workspace_id {
                continue;
            }
            let other_root_is_in_destination = record
                .folder
                .ancestors()
                .any(|path| storage::paths_equal(path, &summary.saved_path));
            let overlaps_other_checkout = record
                .members
                .keys()
                .any(|repository| overlaps(&record.folder.join(repository), &summary.saved_path));
            if other_root_is_in_destination || overlaps_other_checkout {
                other_workspace_at_path = true;
                summary.blockers.push(format!("Another workspace claims a folder at {}. Resolve the overlapping saved folders before recovery.", record.folder.display()));
            }
            if record
                .members
                .get(repository_id)
                .is_some_and(|member| member.branch == summary.expected_branch)
            {
                summary.blockers.push(format!(
                    "The saved workspace at {} also reserves this branch.",
                    record.folder.display()
                ));
            }
        }
        inspect_registrations(
            &git,
            &bare,
            occupied,
            other_workspace_at_path,
            &cancel,
            &mut summary,
        );
        if summary.blockers.is_empty()
            && let Some(head) = &summary.expected_head
            && let Err(error) = checkout_constraints(&git, &bare.path, &workspace.path, head, false)
        {
            summary.blockers.push(error);
        }

        for (requested, directory) in [
            (self.data_dir(), &data),
            (workspace.path.as_path(), &workspace),
            (storage.path.as_path(), &storage),
            (bare.path.as_path(), &bare),
        ] {
            if !storage::open_directory(requested).is_ok_and(|current| {
                current.identity == directory.identity
                    && storage::paths_equal(&current.path, &directory.path)
            }) {
                return Err(stale_review());
            }
        }
        let (_, current_revision) = Registry::read_with_revision(&data.path)?;
        if current_revision != revision
            || recovery_path_exists(&summary.saved_path)? != occupied
            || recovery_path_exists(&nested_git)? != nested_metadata
            || check_pending_operations(&data.path).is_err() != pending_issue.is_some()
        {
            return Err(stale_review());
        }
        Ok(CheckoutRecoveryReview {
            summary,
            snapshot: RecoverySnapshot {
                revision,
                data: data.identity,
                workspace: workspace.identity,
                storage: storage.identity,
                bare: bare.identity,
            },
        })
    }

    /// Compare all reviewed facts anew. A caller that applies effects must hold the registry mutation lock.
    pub fn recheck_checkout_recovery(
        &self,
        reviewed: &CheckoutRecoveryReview,
    ) -> Result<(), WorkspaceError> {
        if !reviewed.summary.blockers.is_empty() {
            return Err(WorkspaceError::new(
                "checkout_recovery_blocked",
                "Resolve the recovery blockers and review the checkout again.",
            ));
        }
        let current = self
            .review_checkout_recovery(
                &reviewed.summary.workspace_id,
                &reviewed.summary.repository_id,
            )
            .map_err(|_| stale_review())?;
        if current != *reviewed {
            return Err(stale_review());
        }
        Ok(())
    }
}

fn inspect_registrations(
    git: &Git,
    bare: &OpenDirectory,
    occupied: bool,
    other_workspace_at_path: bool,
    cancel: &AtomicBool,
    summary: &mut CheckoutRecoverySummary,
) {
    let mut saved = summary.registrations.iter().filter(|row| row.at_saved_path);
    let exact = saved.next();
    let ambiguous = saved.next().is_some();
    if ambiguous {
        summary.blockers.push("Git has ambiguous registrations for the saved checkout path. Preserve each registration for separate recovery.".into());
    } else if occupied {
        if let Some(row) = exact.filter(|row| {
            !other_workspace_at_path && !row.registration.stale && !row.registration.incomplete
        }) && let Ok(branch) =
            git.verified_recovery_branch(&summary.saved_path, &bare.path, cancel)
            && branch == row.registration.branch
        {
            summary.observed_detached = branch.is_none();
            summary.observed_branch = branch;
            summary.observed_head.clone_from(&row.registration.head);
            if summary.observed_branch.as_deref() == Some(summary.expected_branch.as_str()) {
                summary.blockers.push("A verified checkout already exists. Check its status before taking any recovery action.".into());
            } else {
                summary.blockers.push("The checkout has a different branch or a detached HEAD. Resolve that checkout separately.".into());
            }
        } else {
            summary.blockers.push("The saved checkout path is occupied by an unverified entry. Preserve the existing files and resolve the path separately.".into());
        }
    } else if exact.is_some() {
        summary.blockers.push("Git still registers the missing checkout. Locate the original checkout and preserve its registrations and private history for separate recovery.".into());
    }

    for row in &summary.registrations {
        let registration = &row.registration;
        let same_branch = registration.branch.as_deref() == Some(summary.expected_branch.as_str());
        if (same_branch || row.at_saved_path) && registration.locked {
            summary.blockers.push(format!(
                "The Git registration at {} is locked and requires separate resolution.",
                registration.path.display()
            ));
        }
        if same_branch && !row.at_saved_path {
            let state = if registration.stale {
                "stale"
            } else {
                "existing"
            };
            summary.blockers.push(format!("The saved branch has a {state} registration at {}. Preserve that checkout and resolve the registration first.", registration.path.display()));
        }
    }
    if summary.blockers.is_empty()
        && summary
            .registrations
            .iter()
            .any(|row| row.registration.branch.is_none())
    {
        match Git::recovery_branch_reserved_by_operation(&bare.path, &summary.expected_branch) {
            Ok(false) => (),
            Ok(true) => summary.blockers.push(
                "An in-progress Git operation in another worktree reserves the saved branch."
                    .into(),
            ),
            Err(error) => summary.blockers.push(error),
        }
    }
}

fn stale_review() -> WorkspaceError {
    WorkspaceError::new(
        "checkout_recovery_stale",
        "The saved checkout, Git state, or pending operations changed. Review recovery again.",
    )
}

fn checkout_constraints(
    git: &Git,
    bare: &Path,
    workspace: &Path,
    head: &str,
    allow_filesystem_probe: bool,
) -> Result<(), String> {
    git.validate_recovery_checkout_config(bare)?;
    if let Some(reason) =
        git.checkout_path_conflict(bare, workspace, head, allow_filesystem_probe)?
    {
        return Err(reason);
    }
    if !matches!(
        git.pointer_checkout(bare, head)?,
        crate::PointerCheckout::None
    ) {
        return Err("The saved commit contains Git LFS pointers. Review the required assets separately before recreating the checkout.".into());
    }
    Ok(())
}

fn recovery_path_exists(path: &Path) -> Result<bool, WorkspaceError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(WorkspaceError::new(
            "checkout_recovery_unavailable",
            format!("Could not inspect {} ({error}).", path.display()),
        )),
    }
}

fn git_error(error: impl Into<String>) -> WorkspaceError {
    WorkspaceError::new("checkout_recovery_unavailable", error)
}
