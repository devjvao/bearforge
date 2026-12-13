use super::{
    CONFIRMATION_UNAVAILABLE, CheckoutRecoveryReview, Git, OpenDirectory, Path, PathBuf,
    RecoveryRegistration, Registry, WorkspaceError, WorkspaceStore, checkout_pointer_constraints,
    git_error, git_probe, observe_repository, recovery_path_exists, stale_review, storage,
    valid_repository_id,
};
use crate::{
    RecoveryOperation, RecoveryOperationKind,
    bare_storage::check_pending_operations,
    git::RecoveryWrite,
    operation_file::BoundPending,
    recovery_operation::{fingerprint, pending_ids},
    state::valid_uuid,
    storage::DirectoryIdentity,
    workspace::is_empty,
    workspace_add::Reservation,
};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    id: String,
    workspace_id: String,
    repository_id: String,
    registry_digest: String,
    data_identity: DirectoryIdentity,
    workspace_path: PathBuf,
    workspace_identity: DirectoryIdentity,
    storage_identity: DirectoryIdentity,
    bare_identity: DirectoryIdentity,
    branch: String,
    head: String,
    registrations: Vec<RecoveryRegistration>,
    phase: Phase,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Phase {
    Planned,
    Reserving,
    Reserved { reservation: Reservation },
    Attaching { identity: DirectoryIdentity },
    CheckingOut { identity: DirectoryIdentity },
    Verified { identity: DirectoryIdentity },
}

impl Phase {
    fn requires_checkout_writes(&self) -> bool {
        // Opening an identity-verified directory on Unix does not prevent a
        // rename before publication or before Git opens the path again. Later
        // phases only verify existing checkout effects.
        matches!(
            self,
            Self::Planned | Self::Reserving | Self::Reserved { .. } | Self::Attaching { .. }
        )
    }
}

struct Locations {
    workspace: OpenDirectory,
    storage: OpenDirectory,
    bare: OpenDirectory,
}

impl WorkspaceStore {
    pub fn confirm_checkout_recovery(
        &self,
        review: CheckoutRecoveryReview,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        if let Some(reason) = CONFIRMATION_UNAVAILABLE {
            return Err(blocked(reason));
        }
        if !review.can_confirm() {
            return Err(blocked(
                "Resolve the recovery blockers and review the checkout again.",
            ));
        }
        let data = storage::open_directory(self.data_dir()).map_err(io_error)?;
        if data.identity != review.snapshot.data {
            return Err(stale_review());
        }
        let _lock = Registry::lock_open(&data)?;
        progress("Rechecking the reviewed checkout");
        self.recheck_checkout_recovery_cancellable(&review, cancel)?;
        let git = find_git()?;
        let mut record = Record::new(review)?;
        let locations = record.locations(&data)?;
        Git::preflight_recovery_flush(&locations.workspace, &locations.bare).map_err(git_error)?;
        #[cfg(windows)]
        let _parent_guards = hold_recovery_parents(&locations)?;
        record.check_unattached_git(&git, &locations, cancel)?;
        if recovery_path_exists(&record.destination())? {
            return Err(stale_review());
        }
        record.locations(&data)?;
        check_pending_operations(&data.path)?;
        check_cancel(cancel)?;
        let pending = BoundPending::create(&data)?;
        record.save(&pending, true)?;
        record.apply(&data, &pending, &locations, &git, cancel, &progress)
    }

    pub fn resume_checkout_recovery(
        &self,
        id: &str,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        if !valid_uuid(id) {
            return Err(blocked("Unrecognized checkout recovery identifier."));
        }
        let data = storage::open_directory(self.data_dir()).map_err(io_error)?;
        let name = filename(id);
        let pending = BoundPending::open(&data)?;
        pending.inspect_only(&name)?;
        let mut record = Record::read_bound(&pending, id)?;
        if record.phase.requires_checkout_writes()
            && let Some(reason) = CONFIRMATION_UNAVAILABLE
        {
            return Err(blocked(reason));
        }
        if record.data_identity != data.identity {
            return Err(stale_review());
        }
        let _lock = Registry::lock_open(&data)?;
        pending.sync_for_replay(&name)?;
        record.check_checkpoint(&pending)?;
        let git = find_git()?;
        let locations = record.locations(&data)?;
        if record.phase.requires_checkout_writes() {
            Git::preflight_recovery_flush(&locations.workspace, &locations.bare)
                .map_err(git_error)?;
        }
        #[cfg(windows)]
        let _parent_guards = if record.phase.requires_checkout_writes() {
            hold_recovery_parents(&locations)?
        } else {
            Vec::new()
        };
        record.apply(&data, &pending, &locations, &git, cancel, &progress)
    }

    pub fn list_checkout_recoveries(&self) -> Result<Vec<RecoveryOperation>, WorkspaceError> {
        let mut operations = Vec::new();
        let ids = pending_ids(self.data_dir(), RecoveryOperationKind::Recreate)?;
        if ids.is_empty() {
            return Ok(operations);
        }
        let data = storage::open_directory(self.data_dir()).map_err(io_error)?;
        let pending = BoundPending::open(&data)?;
        for id in ids {
            operations.push(match Record::read_bound(&pending, &id) {
                Ok(record) => record.summary(&data.identity),
                Err(error) => RecoveryOperation {
                    id,
                    kind: RecoveryOperationKind::Recreate,
                    workspace_id: None,
                    repository_id: None,
                    destination: None,
                    detail: error.to_string(),
                    can_resume: false,
                },
            });
        }
        Ok(operations)
    }
}

impl Record {
    fn new(review: CheckoutRecoveryReview) -> Result<Self, WorkspaceError> {
        let summary = review.summary;
        let snapshot = review.snapshot;
        Ok(Self {
            version: 1,
            id: uuid::Uuid::new_v4().to_string(),
            workspace_id: summary.workspace_id,
            repository_id: summary.repository_id,
            registry_digest: fingerprint(&snapshot.revision),
            data_identity: snapshot.data,
            workspace_path: summary.workspace_path,
            workspace_identity: snapshot.workspace,
            storage_identity: snapshot.storage,
            bare_identity: snapshot.bare,
            branch: summary.expected_branch,
            head: summary.expected_head.ok_or_else(stale_review)?,
            registrations: summary
                .registrations
                .into_iter()
                .map(|row| row.registration)
                .collect(),
            phase: Phase::Planned,
        })
    }

    fn read_bound(pending: &BoundPending<'_>, id: &str) -> Result<Self, WorkspaceError> {
        Self::validate(pending.read_record(&filename(id))?, id)
    }

    fn validate(record: Self, id: &str) -> Result<Self, WorkspaceError> {
        if record.version != 1
            || record.id != id
            || !valid_uuid(id)
            || record.workspace_id.is_empty()
            || !valid_repository_id(&record.repository_id)
            || !record.workspace_path.is_absolute()
            || record
                .workspace_path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            || record.branch.is_empty()
            || record.branch.chars().any(char::is_control)
            || !valid_oid(&record.head)
            || record.registry_digest.len() != 64
            || !record
                .registry_digest
                .bytes()
                .all(|c| c.is_ascii_hexdigit())
            || matches!(&record.phase, Phase::Reserved { reservation }
                if !reservation.has_prefix(&record.reservation_prefix()))
        {
            return Err(blocked(
                "The saved checkout recovery record contains unsupported or invalid fields.",
            ));
        }
        Ok(record)
    }

    fn save(&self, pending: &BoundPending<'_>, initial: bool) -> Result<(), WorkspaceError> {
        pending.save(&filename(&self.id), self, initial)
    }

    fn advance(&mut self, pending: &BoundPending<'_>, phase: Phase) -> Result<(), WorkspaceError> {
        self.check_checkpoint(pending)?;
        self.phase = phase;
        self.save(pending, false)
    }

    fn destination(&self) -> PathBuf {
        self.workspace_path.join(&self.repository_id)
    }

    fn reservation_prefix(&self) -> String {
        format!(".bearforge-recreate-{}-", self.id)
    }

    fn reservation_name(&self) -> String {
        format!("{}stage", self.reservation_prefix())
    }

    fn link_staging_path(&self) -> PathBuf {
        self.workspace_path
            .join(format!("{}link", self.reservation_prefix()))
    }

    fn check_checkpoint(&self, pending: &BoundPending<'_>) -> Result<(), WorkspaceError> {
        pending.inspect_only(&filename(&self.id))?;
        if Self::read_bound(pending, &self.id)? != *self {
            return Err(blocked(
                "The checkout recovery record changed. Preserve the current record for inspection.",
            ));
        }
        Ok(())
    }

    fn locations(&self, data: &OpenDirectory) -> Result<Locations, WorkspaceError> {
        matching_directory(&data.path, &self.data_identity)?;
        let (registry, revision) = Registry::read_with_revision_open(data)?;
        if fingerprint(&revision) != self.registry_digest {
            return Err(stale_review());
        }
        let (_, members, workspace) =
            WorkspaceStore::members_with_directory_in_registry(&registry, &self.workspace_id)?;
        if workspace.identity != self.workspace_identity
            || !storage::paths_equal(&workspace.path, &self.workspace_path)
            || !members.iter().any(|member| {
                member.repository == self.repository_id && member.branch == self.branch
            })
        {
            return Err(stale_review());
        }
        let storage = registry
            .bare_storage
            .as_ref()
            .ok_or_else(stale_review)?
            .open()?;
        if storage.identity != self.storage_identity
            || registry.repository_identity(&self.repository_id) != Some(&self.bare_identity)
        {
            return Err(stale_review());
        }
        let bare = observe_repository(&registry, &storage, &self.repository_id)
            .map_err(|issue| blocked(issue.message))?;
        if bare.identity != self.bare_identity || recovery_path_exists(&bare.path.join(".git"))? {
            return Err(stale_review());
        }
        Ok(Locations {
            workspace,
            storage,
            bare,
        })
    }

    fn check_effect_boundary(
        &self,
        data: &OpenDirectory,
        pending: &BoundPending<'_>,
        locations: &Locations,
    ) -> Result<(), WorkspaceError> {
        matching_directory(&data.path, &self.data_identity)?;
        matching_directory(&locations.workspace.path, &self.workspace_identity)?;
        matching_directory(&locations.storage.path, &self.storage_identity)?;
        matching_directory(&locations.bare.path, &self.bare_identity)?;
        if fingerprint(&Registry::read_with_revision_open(data)?.1) != self.registry_digest
            || recovery_path_exists(&locations.bare.path.join(".git"))?
        {
            return Err(stale_review());
        }
        self.check_checkpoint(pending)
    }

    fn check_tip(
        &self,
        git: &Git,
        bare: &OpenDirectory,
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        if !git_probe(git.is_standalone_repository_at(bare, true, cancel), cancel)?
            || git_probe(
                git.recovery_local_branch_tip(&bare.path, &self.branch, cancel),
                cancel,
            )?
            .as_deref()
                != Some(self.head.as_str())
        {
            return Err(stale_review());
        }
        Ok(())
    }

    fn check_unattached_git(
        &self,
        git: &Git,
        locations: &Locations,
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        let bare = &locations.bare;
        self.check_tip(git, bare, cancel)?;
        let current = git_probe(git.recovery_registrations(&bare.path, cancel), cancel)?;
        let reserved = git_probe(
            git.recovery_branch_reservations(
                bare,
                &self.branch,
                current
                    .iter()
                    .filter_map(|registration| registration.branch.as_deref()),
                cancel,
            ),
            cancel,
        )?;
        for registration in &current {
            check_cancel(cancel)?;
            if Git::same_recovery_path(
                &registration.path,
                &locations.workspace,
                OsStr::new(&self.repository_id),
            )
            .map_err(git_error)?
                || registration
                    .branch
                    .as_deref()
                    .is_some_and(|branch| reserved.contains(branch))
            {
                return Err(blocked(
                    "The saved path or branch now has a Git registration. Preserve it and review the checkout separately.",
                ));
            }
        }
        if current != self.registrations
            || (current
                .iter()
                .any(|registration| registration.branch.is_none())
                && git_probe(
                    git.recovery_branch_reserved_by_operation(bare, &self.branch, cancel),
                    cancel,
                )?)
        {
            return Err(stale_review());
        }
        Ok(())
    }

    fn verify_checkout(
        &self,
        git: &Git,
        locations: &Locations,
        identity: &DirectoryIdentity,
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        let bare = &locations.bare;
        let checkout = matching_directory(&self.destination(), identity)?;
        self.check_tip(git, bare, cancel)?;
        let mut existing = Vec::new();
        let mut found = false;
        for record in git_probe(git.recovery_registrations(&bare.path, cancel), cancel)? {
            check_cancel(cancel)?;
            if Git::same_recovery_path(
                &record.path,
                &locations.workspace,
                OsStr::new(&self.repository_id),
            )
            .map_err(git_error)?
            {
                if found
                    || record.incomplete
                    || record.locked
                    || record.stale
                    || record.branch.as_deref() != Some(self.branch.as_str())
                    || record.head.as_deref() != Some(self.head.as_str())
                {
                    return Err(unverified_checkout());
                }
                found = true;
            } else {
                existing.push(record);
            }
        }
        if !found
            || !git_probe(
                git.recovery_branch_reservations(
                    bare,
                    &self.branch,
                    existing
                        .iter()
                        .filter_map(|registration| registration.branch.as_deref()),
                    cancel,
                ),
                cancel,
            )?
            .is_empty()
            || (existing.iter().any(|record| record.branch.is_none())
                && git_probe(
                    git.recovery_branch_reserved_by_operation(bare, &self.branch, cancel),
                    cancel,
                )?)
            || git_probe(
                git.verified_recovery_branch_at(&checkout, bare, cancel),
                cancel,
            )?
            .as_deref()
                != Some(self.branch.as_str())
        {
            return Err(unverified_checkout());
        }
        git_probe(
            git.verify_and_sync_recovery_checkout(&checkout, bare, &self.head, cancel),
            cancel,
        )?;
        matching_directory(&checkout.path, identity)?;
        Ok(())
    }

    fn check_reserved_paths(
        &self,
        data: &OpenDirectory,
        pending: &BoundPending<'_>,
        locations: &Locations,
        checkout: &OpenDirectory,
        git: &Git,
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        require_empty_reservation(checkout)?;
        let Some(reason) = git_probe(
            git.recovery_checkout_path_conflict(
                &locations.bare.path,
                &checkout.path,
                &self.head,
                cancel,
            ),
            cancel,
        )?
        else {
            return Ok(());
        };

        // Both callers are before the Git effect. Release the journal only
        // while the reviewed Git state and empty reservation are still ours.
        self.check_unattached_git(git, locations, cancel)?;
        self.check_effect_boundary(data, pending, locations)?;
        let current = matching_directory(&checkout.path, &checkout.identity)?;
        require_empty_reservation(&current)?;
        check_cancel(cancel)?;
        pending.remove(&filename(&self.id))?;
        Err(blocked(format!(
            "{reason} Recovery was released. The empty reservation at {} was preserved.",
            checkout.path.display()
        )))
    }

    fn restore_before_checkout(
        &mut self,
        data: &OpenDirectory,
        pending: &BoundPending<'_>,
        identity: &DirectoryIdentity,
    ) -> Result<(), WorkspaceError> {
        matching_directory(&data.path, &self.data_identity)?;
        self.advance(
            pending,
            Phase::Attaching {
                identity: identity.clone(),
            },
        )
    }

    fn checkpoint_checkout_retry(
        &mut self,
        pending: &BoundPending<'_>,
        identity: &DirectoryIdentity,
        git_stopped: bool,
        verify_no_effect: impl FnOnce(&Self, &AtomicBool) -> Result<(), WorkspaceError>,
    ) -> Result<bool, WorkspaceError> {
        // Finish settling a stopped writer even if Pause arrived during the write.
        // Resume cannot prove that the original process has exited.
        if !git_stopped || verify_no_effect(self, &AtomicBool::new(false)).is_err() {
            return Ok(false);
        }
        self.advance(
            pending,
            Phase::Attaching {
                identity: identity.clone(),
            },
        )?;
        Ok(true)
    }

    fn apply(
        &mut self,
        data: &OpenDirectory,
        pending: &BoundPending<'_>,
        locations: &Locations,
        git: &Git,
        cancel: &AtomicBool,
        progress: &impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        let destination = self.destination();
        if matches!(self.phase, Phase::Planned) {
            progress("Reserving checkout directory");
            check_cancel(cancel)?;
            self.check_effect_boundary(data, pending, locations)?;
            if recovery_path_exists(&destination)? {
                pending.remove(&filename(&self.id))?;
                return Err(blocked(format!(
                    "The saved checkout path at {} is occupied. Recovery was released and the existing files were preserved.",
                    destination.display()
                )));
            }
            self.check_unattached_git(git, locations, cancel)?;
            self.advance(pending, Phase::Reserving)?;
        }
        if matches!(self.phase, Phase::Reserving) {
            progress("Creating the checkout reservation");
            check_cancel(cancel)?;
            self.check_effect_boundary(data, pending, locations)?;
            let stage_name = self.reservation_name();
            let stage = locations.workspace.path.join(&stage_name);
            if recovery_path_exists(&stage)? || recovery_path_exists(&destination)? {
                pending.remove(&filename(&self.id))?;
                return Err(blocked(format!(
                    "The interrupted reservation at {} or the saved path at {} is occupied. Recovery was released and the existing files were preserved.",
                    stage.display(),
                    destination.display()
                )));
            }
            self.check_unattached_git(git, locations, cancel)?;
            let reservation =
                Reservation::create_persistent(&locations.workspace.path, &stage_name)?;
            self.check_effect_boundary(data, pending, locations)?;
            storage::sync_directory(&locations.workspace.path).map_err(io_error)?;
            self.advance(pending, Phase::Reserved { reservation })?;
        }
        if let Phase::Reserved { reservation } = &self.phase {
            progress("Publishing the checkout reservation");
            check_cancel(cancel)?;
            self.check_unattached_git(git, locations, cancel)?;
            self.check_effect_boundary(data, pending, locations)?;
            let reserved =
                reservation.open_before_publication(&locations.workspace.path, &destination)?;
            self.check_reserved_paths(data, pending, locations, &reserved, git, cancel)?;
            drop(reserved);
            self.check_effect_boundary(data, pending, locations)?;
            check_cancel(cancel)?;
            let checkout = reservation.publish(&locations.workspace.path, &destination)?;
            storage::sync_directory(&locations.workspace.path).map_err(io_error)?;
            self.check_effect_boundary(data, pending, locations)?;
            self.advance(
                pending,
                Phase::Attaching {
                    identity: checkout.identity,
                },
            )?;
        }
        if let Phase::Attaching { identity } = &self.phase {
            progress("Checking out the saved branch");
            check_cancel(cancel)?;
            let checkout = matching_directory(&destination, identity)?;
            let bare = &locations.bare;
            self.check_effect_boundary(data, pending, locations)?;
            git_probe(git.validate_recovery_write_config_at(bare, cancel), cancel)?;
            git_probe(git.check_recovery_attachment_support(cancel), cancel)?;
            self.check_reserved_paths(data, pending, locations, &checkout, git, cancel)?;
            git_probe(
                checkout_pointer_constraints(git, &bare.path, &self.head, cancel),
                cancel,
            )?;
            self.check_unattached_git(git, locations, cancel)?;
            require_empty_reservation(&checkout)?;
            self.check_effect_boundary(data, pending, locations)?;
            check_cancel(cancel)?;
            self.advance(
                pending,
                Phase::CheckingOut {
                    identity: checkout.identity.clone(),
                },
            )?;
            progress("Preparing the reviewed checkout");
            let stage = self.link_staging_path();
            let no_checkout_effect = |record: &Self, cancel: &AtomicBool| {
                check_cancel(cancel)?;
                record.check_unattached_git(git, locations, cancel)?;
                record.check_effect_boundary(data, pending, locations)?;
                let current = matching_directory(&checkout.path, &checkout.identity)?;
                require_empty_reservation(&current)?;
                if recovery_path_exists(&stage)? {
                    return Err(blocked(format!(
                        "The registration staging path at {} is occupied. Preserve its files and inspect the interrupted operation separately.",
                        stage.display()
                    )));
                }
                Ok(())
            };
            if let Err(error) = no_checkout_effect(self, cancel) {
                // This caller knows Git has not started. Restore the resumable
                // phase only while the same app data still owns our record.
                self.restore_before_checkout(data, pending, &checkout.identity)?;
                check_cancel(cancel)?;
                return Err(error);
            }
            // Git checks Pause again before it starts. Once it starts, preserve
            // the existing bounded write and verify its effects before retrying.
            let write = RecoveryWrite {
                bare,
                checkout: &checkout,
                stage: &stage,
                branch: &self.branch,
                expected: &self.head,
            };
            if let Err(error) = git.add_recovered_worktree(write, cancel, progress, || {
                no_checkout_effect(self, cancel).map_err(|error| error.to_string())
            }) {
                if !error.started {
                    if !recovery_path_exists(&stage)? {
                        self.restore_before_checkout(data, pending, &checkout.identity)?;
                    }
                    check_cancel(cancel)?;
                    return Err(git_error(error.message));
                }
                let retry = self.checkpoint_checkout_retry(
                    pending,
                    &checkout.identity,
                    error.stopped,
                    no_checkout_effect,
                )?;
                check_cancel(cancel)?;
                if retry {
                    return Err(git_error(format!(
                        "{} The verified reservation is unchanged. Resume to retry checkout.",
                        error.message
                    )));
                }
                return Err(git_error(error.message));
            }
        }
        if let Phase::CheckingOut { identity } = &self.phase {
            progress("Verifying the recreated checkout");
            check_cancel(cancel)?;
            self.verify_checkout(git, locations, identity, cancel)?;
            self.check_effect_boundary(data, pending, locations)?;
            let _checkout = matching_directory(&destination, identity)?;
            check_cancel(cancel)?;
            self.advance(
                pending,
                Phase::Verified {
                    identity: identity.clone(),
                },
            )?;
        }
        let Phase::Verified { identity } = &self.phase else {
            return Err(blocked("Unrecognized checkout recovery phase."));
        };
        progress("Finishing checkout recovery");
        check_cancel(cancel)?;
        // Verified already records the pinned checkout effect. Its current
        // branch, commit, and other registrations can change afterward.
        let checkout = matching_directory(&destination, identity)?;
        git_probe(
            git.verified_linked_branch(&checkout, &locations.bare, cancel),
            cancel,
        )?;
        git_probe(
            git.verify_worktree_paths_cancellable(&checkout.path, &locations.bare.path, cancel),
            cancel,
        )?;
        self.check_effect_boundary(data, pending, locations)?;
        let _checkout = matching_directory(&destination, identity)?;
        check_cancel(cancel)?;
        pending.remove(&filename(&self.id))
    }

    fn summary(&self, data_identity: &DirectoryIdentity) -> RecoveryOperation {
        let unavailable = if &self.data_identity != data_identity {
            Some(
                "Resume requires the original app-data directory. Preserve the current record for inspection.",
            )
        } else {
            CONFIRMATION_UNAVAILABLE.filter(|_| self.phase.requires_checkout_writes())
        };
        let detail = match self.phase {
            Phase::Planned => "Resume to reserve the missing checkout path.",
            Phase::Reserving => "Resume to check the interrupted checkout reservation.",
            Phase::Reserved { .. } => "Resume to publish the verified checkout reservation.",
            Phase::Attaching { .. } => {
                "Resume to recreate the checkout from its saved local branch."
            }
            Phase::CheckingOut { .. } => {
                "Resume to verify the interrupted checkout. An incomplete checkout requires separate inspection."
            }
            Phase::Verified { .. } => {
                "The recreated checkout was verified. Resume to finish recovery."
            }
        };
        RecoveryOperation {
            id: self.id.clone(),
            kind: RecoveryOperationKind::Recreate,
            workspace_id: Some(self.workspace_id.clone()),
            repository_id: Some(self.repository_id.clone()),
            destination: Some(self.destination()),
            detail: unavailable.unwrap_or(detail).into(),
            can_resume: unavailable.is_none(),
        }
    }
}

fn require_empty_reservation(checkout: &OpenDirectory) -> Result<(), WorkspaceError> {
    if !is_empty(&checkout.path)? {
        return Err(blocked(
            "The reserved checkout folder now contains files. Preserve those files and resolve the checkout separately.",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn hold_recovery_parents(locations: &Locations) -> Result<Vec<std::fs::File>, WorkspaceError> {
    use std::{fs::OpenOptions, io, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
    };

    // A handle denies delete sharing on its own directory. Keep the ancestors
    // in place too because Git is handed absolute workspace and bare paths.
    let mut guards = Vec::new();
    for directory in [&locations.workspace, &locations.storage] {
        let parents: Vec<_> = directory
            .path
            .ancestors()
            .skip(1)
            // The volume root has no name within the volume that can be
            // renamed. Windows does not support every sharing mode on roots.
            .filter(|path| path.parent().is_some_and(Path::has_root))
            .collect();
        for parent in parents.into_iter().rev() {
            let guard = OpenOptions::new()
                .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(parent)
                .and_then(|file| {
                    let metadata = file.metadata()?;
                    if !metadata.is_dir() || storage::is_link(&metadata) {
                        return Err(io::Error::other("Expected a real directory."));
                    }
                    Ok(file)
                })
                .map_err(|error| {
                    blocked(format!(
                        "Could not keep the parent folder at {} in place ({error}).",
                        parent.display()
                    ))
                })?;
            guards.push(guard);
        }
    }
    Ok(guards)
}

fn filename(id: &str) -> String {
    format!("recreate-{id}.json")
}

fn matching_directory(
    path: &Path,
    identity: &DirectoryIdentity,
) -> Result<OpenDirectory, WorkspaceError> {
    let directory = storage::open_directory(path).map_err(io_error)?;
    if &directory.identity == identity && storage::paths_equal(&directory.path, path) {
        return Ok(directory);
    }
    Err(blocked(format!(
        "The directory at {} was moved or replaced. Preserve the current files and review recovery again.",
        path.display()
    )))
}

fn find_git() -> Result<Git, WorkspaceError> {
    Git::find().ok_or_else(|| WorkspaceError::new("git_unavailable", "Git is unavailable."))
}

pub(super) fn check_cancel(cancel: &AtomicBool) -> Result<(), WorkspaceError> {
    if cancel.load(Ordering::Acquire) {
        return Err(WorkspaceError::new(
            "checkout_recovery_cancelled",
            "Checkout recovery was paused.",
        ));
    }
    Ok(())
}

fn valid_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
        && value.bytes().any(|c| c != b'0')
}

fn io_error(error: std::io::Error) -> WorkspaceError {
    WorkspaceError::new(
        "checkout_recovery_io",
        format!("Could not access checkout recovery storage ({error})."),
    )
}

fn blocked(detail: impl Into<String>) -> WorkspaceError {
    WorkspaceError::new("checkout_recovery_blocked", detail)
}

fn unverified_checkout() -> WorkspaceError {
    blocked(
        "The interrupted checkout could not be verified. Preserve the checkout and its Git metadata for separate inspection.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use std::fs;

    #[test]
    fn checking_out_retries_only_when_git_stopped_and_no_effect_was_verified() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let data = storage::open_directory(&root).unwrap();
        let identity = data.identity.clone();
        let mut record = Record {
            version: 1,
            id: uuid::Uuid::new_v4().to_string(),
            workspace_id: "fixture".to_owned(),
            repository_id: "api".to_owned(),
            registry_digest: "a".repeat(64),
            data_identity: identity.clone(),
            workspace_path: root.join("workspace"),
            workspace_identity: identity.clone(),
            storage_identity: identity.clone(),
            bare_identity: identity.clone(),
            branch: "main".to_owned(),
            head: "a".repeat(40),
            registrations: Vec::new(),
            phase: Phase::CheckingOut {
                identity: identity.clone(),
            },
        };
        let pending = BoundPending::create(&data).unwrap();
        record.save(&pending, true).unwrap();
        assert!(
            !record
                .checkpoint_checkout_retry(&pending, &identity, false, |_, _| {
                    panic!("an unconfirmed Git exit cannot authorize a retry")
                })
                .unwrap()
        );
        assert!(
            !record
                .checkpoint_checkout_retry(&pending, &identity, true, |_, _| {
                    Err(blocked("A checkout effect could not be ruled out."))
                })
                .unwrap()
        );
        assert!(matches!(
            Record::read_bound(&pending, &record.id).unwrap().phase,
            Phase::CheckingOut { .. }
        ));

        let paused_during_write = AtomicBool::new(true);
        assert!(
            record
                .checkpoint_checkout_retry(&pending, &identity, true, |record, verification| {
                    check_cancel(verification)?;
                    assert!(check_cancel(&paused_during_write).is_err());
                    record.check_checkpoint(&pending)
                })
                .unwrap()
        );
        assert!(
            matches!(Record::read_bound(&pending, &record.id).unwrap().phase, Phase::Attaching { identity: found } if found == identity)
        );
    }

    #[cfg(windows)]
    #[test]
    fn holds_the_workspace_and_bare_storage_parents_against_rename() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let workspace_parent = root.join("workspace-parent");
        let workspace = workspace_parent.join("workspace");
        let storage_parent = root.join("storage-parent");
        let storage_path = storage_parent.join("storage");
        let bare = storage_path.join("api.git");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&bare).unwrap();
        let locations = Locations {
            workspace: storage::open_directory(&workspace).unwrap(),
            storage: storage::open_directory(&storage_path).unwrap(),
            bare: storage::open_directory(&bare).unwrap(),
        };
        let guards = hold_recovery_parents(&locations).unwrap();
        drop(locations);
        for (parent, moved) in [
            (&workspace_parent, root.join("moved-workspace-parent")),
            (&storage_parent, root.join("moved-storage-parent")),
        ] {
            assert!(fs::rename(parent, moved).is_err());
        }
        drop(guards);
        fs::rename(workspace_parent, root.join("moved-workspace-parent")).unwrap();
        fs::rename(storage_parent, root.join("moved-storage-parent")).unwrap();
    }
}
