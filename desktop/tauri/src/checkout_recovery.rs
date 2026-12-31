mod journal;
mod release;
pub use release::CheckoutReleaseReview;

use journal::check_cancel;

use serde::Serialize;
use std::{
    ffi::OsStr,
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

const CONFIRMATION_UNAVAILABLE: Option<&str> = if cfg!(windows) {
    None
} else {
    Some(
        "Automatic recreation cannot keep the verified folders in place on this platform. Restore the original checkout at its saved path or review a backup.",
    )
};

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutRecoveryRegistration {
    #[serde(flatten)]
    pub registration: RecoveryRegistration,
    pub at_saved_path: bool,
    pub detached: bool,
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
    pub can_review_release: bool,
    pub registrations: Vec<CheckoutRecoveryRegistration>,
    pub blockers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirmation_unavailable: Option<&'static str>,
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
            && self.summary.confirmation_unavailable.is_none()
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
        self.review_checkout_recovery_cancellable(
            workspace_id,
            repository_id,
            &AtomicBool::new(false),
        )
    }

    pub fn review_checkout_recovery_cancellable(
        &self,
        workspace_id: &str,
        repository_id: &str,
        cancel: &AtomicBool,
    ) -> Result<CheckoutRecoveryReview, WorkspaceError> {
        check_cancel(cancel)?;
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
        if !git_probe(git.is_standalone_repository_at(&bare, true, cancel), cancel)? {
            return Err(git_error(
                "The saved bare repository is unavailable or its Git metadata is invalid.",
            ));
        }

        let saved_path = workspace.path.join(repository_id);
        let occupied = recovery_path_exists(&saved_path)?;
        let nested_git = bare.path.join(".git");
        let nested_metadata = recovery_path_exists(&nested_git)?;
        let (expected_head, branch_issue) =
            match git.recovery_local_branch_tip(&bare.path, &member.branch, cancel) {
                Ok(head) => (head, None),
                Err(error) => (None, Some(error)),
            };
        check_cancel(cancel)?;
        let registrations = git_probe(
            git.recovery_registration_details(&bare.path, cancel),
            cancel,
        )?;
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
            can_review_release: false,
            registrations: Vec::with_capacity(registrations.len()),
            blockers: Vec::new(),
            confirmation_unavailable: CONFIRMATION_UNAVAILABLE,
            preserves: vec![
                "Recreation would use the saved local branch and keep its surviving commits, refs, and reflogs in the verified bare repository.",
                "If you have the original checkout, restore it to its saved path to preserve its working files and Git registration. A checkout found at a different path needs separate identity verification.",
            ],
            cannot_recover: vec![
                "A replacement checkout cannot recover lost staged changes, working-tree edits, or untracked and ignored files.",
                "It cannot recreate lost per-worktree refs, reflogs, or an unpublished detached commit that no longer survives in Git.",
            ],
        };
        for (mut registration, detached) in registrations {
            check_cancel(cancel)?;
            let at_saved_path =
                Git::same_recovery_path(&registration.path, &workspace, OsStr::new(repository_id))
                    .map_err(git_error)?;
            registration.stale |= at_saved_path && !occupied;
            summary.registrations.push(CheckoutRecoveryRegistration {
                registration,
                at_saved_path,
                detached,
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
        let other_branches = registry.workspaces.iter().filter_map(|(id, record)| {
            if id == workspace_id {
                return None;
            }
            record
                .members
                .get(repository_id)
                .map(|member| member.branch.as_str())
        });
        let reservations = git_probe(
            git.recovery_branch_reservations(
                &bare,
                &summary.expected_branch,
                other_branches,
                cancel,
            ),
            cancel,
        )?;
        for (id, record) in &registry.workspaces {
            check_cancel(cancel)?;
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
                .is_some_and(|member| reservations.contains(member.branch.as_str()))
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
            cancel,
            &mut summary,
        )?;
        if summary.blockers.is_empty()
            && let Some(head) = &summary.expected_head
            && let Err(error) =
                checkout_constraints(&git, &bare.path, &workspace.path, head, cancel)
        {
            summary.blockers.push(error);
        }
        if summary.blockers.is_empty()
            && let Err(error) = Git::preflight_recovery_flush(&workspace, &bare)
        {
            summary.blockers.push(error);
        }

        check_cancel(cancel)?;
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
        self.recheck_checkout_recovery_cancellable(reviewed, &AtomicBool::new(false))
    }

    fn recheck_checkout_recovery_cancellable(
        &self,
        reviewed: &CheckoutRecoveryReview,
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        if !reviewed.summary.blockers.is_empty() {
            return Err(WorkspaceError::new(
                "checkout_recovery_blocked",
                "Resolve the recovery blockers and review the checkout again.",
            ));
        }
        let current = self.review_checkout_recovery_cancellable(
            &reviewed.summary.workspace_id,
            &reviewed.summary.repository_id,
            cancel,
        );
        check_cancel(cancel)?;
        if current.map_err(|_| stale_review())? != *reviewed {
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
) -> Result<(), WorkspaceError> {
    let mut saved = summary.registrations.iter().filter(|row| row.at_saved_path);
    let exact = saved.next();
    let ambiguous = saved.next().is_some();
    let candidate = summary.blockers.is_empty()
        && !ambiguous
        && exact.is_some_and(|row| {
            !row.registration.locked
                && (!row.registration.incomplete || row.registration.stale)
                && !row.detached
                && row.registration.branch.as_ref() == Some(&summary.expected_branch)
                && row.registration.head == summary.expected_head
        })
        && (!occupied
            || storage::open_directory(&summary.saved_path)
                .is_ok_and(|dir| matches!(dir.has_entry(OsStr::new(".git")), Ok(false))));
    let mut missing_path_issue = None;
    if ambiguous {
        summary.blockers.push("Git has ambiguous registrations for the saved checkout path. Preserve each registration for separate recovery.".into());
    } else if occupied {
        if let Some(row) = exact.filter(|row| {
            !other_workspace_at_path && !row.registration.stale && !row.registration.incomplete
        }) && let Ok(checkout) = storage::open_directory(&summary.saved_path)
            && let Ok(branch) = git.verified_recovery_branch_at(&checkout, bare, cancel)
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
            missing_path_issue = Some(
                "The saved checkout path is occupied by an unverified entry. Preserve the existing files and resolve the path separately.",
            );
        }
    } else if exact.is_some() {
        missing_path_issue = Some(
            "Git still registers the missing checkout. Locate the original checkout and preserve its registrations and private history for separate recovery.",
        );
    }

    check_cancel(cancel)?;
    let reserved = git.recovery_branch_reservations(
        bare,
        &summary.expected_branch,
        summary
            .registrations
            .iter()
            .filter_map(|row| row.registration.branch.as_deref()),
        cancel,
    );
    check_cancel(cancel)?;
    let reserved = match reserved {
        Ok(reserved) => reserved,
        Err(error) => {
            summary.blockers.push(error);
            Default::default()
        }
    };
    for row in &summary.registrations {
        check_cancel(cancel)?;
        let registration = &row.registration;
        let same_branch = registration
            .branch
            .as_deref()
            .is_some_and(|branch| reserved.contains(branch));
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
        && (missing_path_issue.is_none() || candidate)
        && summary
            .registrations
            .iter()
            .any(|row| row.registration.branch.is_none())
    {
        match git.recovery_branch_reserved_by_operation(bare, &summary.expected_branch, cancel) {
            Ok(false) => (),
            Ok(true) => summary.blockers.push(
                "An in-progress Git operation in another worktree reserves the saved branch."
                    .into(),
            ),
            Err(error) => summary.blockers.push(error),
        }
    }
    // Only the stale or unlinked checkout itself may block recreation. A
    // separate review must prove the registration can safely be released.
    if let Some(issue) = missing_path_issue {
        summary.can_review_release = candidate && summary.blockers.is_empty();
        summary.blockers.push(issue.into());
    }
    check_cancel(cancel)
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
    cancel: &AtomicBool,
) -> Result<(), String> {
    let directory =
        storage::open_directory(bare).map_err(|_| "Could not verify the bare repository.")?;
    git.validate_recovery_write_config_at(&directory, cancel)?;
    git.check_recovery_attachment_support(cancel)?;
    if let Some(reason) = git.recovery_checkout_path_conflict(bare, workspace, head, cancel)? {
        return Err(reason);
    }
    checkout_pointer_constraints(git, bare, head, cancel)
}

fn checkout_pointer_constraints(
    git: &Git,
    bare: &Path,
    head: &str,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if !matches!(
        git.pointer_checkout_cancellable(bare, head, cancel)?,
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

fn git_probe<T>(result: Result<T, String>, cancel: &AtomicBool) -> Result<T, WorkspaceError> {
    check_cancel(cancel)?;
    result.map_err(git_error)
}

fn git_error(error: impl Into<String>) -> WorkspaceError {
    WorkspaceError::new("checkout_recovery_unavailable", error)
}
