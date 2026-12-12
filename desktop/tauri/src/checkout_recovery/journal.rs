use super::{
    CheckoutRecoveryReview, Git, OpenDirectory, Path, PathBuf, RecoveryRegistration, Registry,
    WorkspaceError, WorkspaceStore, checkout_constraints, git_error, observe_repository,
    recovery_path_exists, stale_review, storage, valid_repository_id,
};
use crate::{
    RecoveryOperation, RecoveryOperationKind,
    bare_storage::check_pending_operations,
    operation_file,
    recovery_operation::{fingerprint, pending_ids},
    state::valid_uuid,
    storage::DirectoryIdentity,
    workspace::is_empty,
    workspace_add::Reservation,
};
use serde::{Deserialize, Serialize};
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
    Reserved { reservation: Reservation },
    Attaching { identity: DirectoryIdentity },
    CheckingOut { identity: DirectoryIdentity },
    Verified { identity: DirectoryIdentity },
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
        if !review.can_confirm() {
            return Err(blocked(
                "Resolve the recovery blockers and review the checkout again.",
            ));
        }
        let data = storage::open_directory(self.data_dir()).map_err(io_error)?;
        if data.identity != review.snapshot.data {
            return Err(stale_review());
        }
        let _lock = Registry::lock(&data.path)?;
        self.recheck_checkout_recovery(&review)?;
        let git = find_git()?;
        let mut record = Record::new(review)?;
        let locations = record.locations(&data)?;
        record.check_unattached_git(&git, &locations, cancel)?;
        if recovery_path_exists(&record.destination())? {
            return Err(stale_review());
        }
        record.locations(&data)?;
        check_pending_operations(&data.path)?;
        check_cancel(cancel)?;
        record.save(&data.path, true)?;
        record.apply(&data, &git, cancel, &progress)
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
        let _lock = Registry::lock(&data.path)?;
        let file = operation_file::only_pending(&data.path, &filename(id))?;
        let mut record = Record::read(&file, id)?;
        record.apply(&data, &find_git()?, cancel, &progress)
    }

    pub fn list_checkout_recoveries(&self) -> Result<Vec<RecoveryOperation>, WorkspaceError> {
        let mut operations = Vec::new();
        for id in pending_ids(self.data_dir(), RecoveryOperationKind::Recreate)? {
            let path = self
                .data_dir()
                .join("operations/pending")
                .join(filename(&id));
            operations.push(match Record::read(&path, &id) {
                Ok(record) => record.summary(),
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

    fn read(path: &Path, id: &str) -> Result<Self, WorkspaceError> {
        let record: Self = operation_file::read(path)?;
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

    fn save(&self, data: &Path, initial: bool) -> Result<(), WorkspaceError> {
        operation_file::save(data, &filename(&self.id), self, initial)
    }

    fn advance(&mut self, data: &Path, phase: Phase) -> Result<(), WorkspaceError> {
        self.check_checkpoint(data)?;
        self.phase = phase;
        self.save(data, false)
    }

    fn destination(&self) -> PathBuf {
        self.workspace_path.join(&self.repository_id)
    }

    fn reservation_prefix(&self) -> String {
        format!(".bearforge-recreate-{}-", self.id)
    }

    fn check_checkpoint(&self, data: &Path) -> Result<(), WorkspaceError> {
        let current = operation_file::inspect_only_pending(data, &filename(&self.id))?;
        if Self::read(&current, &self.id)? != *self {
            return Err(blocked(
                "The checkout recovery record changed. Preserve the current record for inspection.",
            ));
        }
        Ok(())
    }

    fn locations(&self, data: &OpenDirectory) -> Result<Locations, WorkspaceError> {
        matching_directory(&data.path, &self.data_identity)?;
        let (registry, revision) = Registry::read_with_revision(&data.path)?;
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
        locations: &Locations,
    ) -> Result<(), WorkspaceError> {
        matching_directory(&data.path, &self.data_identity)?;
        matching_directory(&locations.workspace.path, &self.workspace_identity)?;
        matching_directory(&locations.storage.path, &self.storage_identity)?;
        matching_directory(&locations.bare.path, &self.bare_identity)?;
        if fingerprint(&Registry::read_with_revision(&data.path)?.1) != self.registry_digest
            || recovery_path_exists(&locations.bare.path.join(".git"))?
        {
            return Err(stale_review());
        }
        self.check_checkpoint(&data.path)
    }

    fn check_tip(&self, git: &Git, bare: &Path, cancel: &AtomicBool) -> Result<(), WorkspaceError> {
        if !git
            .is_standalone_repository(bare, true, cancel)
            .map_err(git_error)?
            || git
                .recovery_local_branch_tip(bare, &self.branch, cancel)
                .map_err(git_error)?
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
        let bare = &locations.bare.path;
        let destination = self.destination();
        self.check_tip(git, bare, cancel)?;
        let current = git
            .recovery_registrations(bare, cancel)
            .map_err(git_error)?;
        for registration in &current {
            if Git::same_advisory_path(&registration.path, &destination).map_err(git_error)?
                || registration.branch.as_deref() == Some(self.branch.as_str())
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
                && Git::recovery_branch_reserved_by_operation(bare, &self.branch)
                    .map_err(git_error)?)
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
        require_clean: bool,
    ) -> Result<(), WorkspaceError> {
        let bare = &locations.bare.path;
        let checkout = matching_directory(&self.destination(), identity)?;
        self.check_tip(git, bare, cancel)?;
        let mut existing = Vec::new();
        let mut found = false;
        for record in git
            .recovery_registrations(bare, cancel)
            .map_err(git_error)?
        {
            if Git::same_advisory_path(&record.path, &checkout.path).map_err(git_error)? {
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
            || existing != self.registrations
            || git
                .verified_recovery_branch(&checkout.path, bare, cancel)
                .map_err(git_error)?
                .as_deref()
                != Some(self.branch.as_str())
        {
            return Err(unverified_checkout());
        }
        if require_clean {
            // An interrupted command may have written metadata but only some
            // working files. Preserve it unless the read-only check proves a
            // complete checkout of the reviewed commit.
            let status = git.status(&checkout.path, cancel).map_err(git_error)?;
            if status.changes != 0
                || status.detached
                || status.head != self.head
                || status.branch != self.branch
            {
                return Err(unverified_checkout());
            }
        }
        matching_directory(&checkout.path, identity)?;
        Ok(())
    }

    fn apply(
        &mut self,
        data: &OpenDirectory,
        git: &Git,
        cancel: &AtomicBool,
        progress: &impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        let destination = self.destination();
        let locations = self.locations(data)?;
        if matches!(self.phase, Phase::Planned) {
            progress("Reserving checkout directory");
            check_cancel(cancel)?;
            self.check_unattached_git(git, &locations, cancel)?;
            self.check_effect_boundary(data, &locations)?;
            if recovery_path_exists(&destination)? {
                return Err(stale_review());
            }
            let reservation = Reservation::create_persistent(
                &locations.workspace.path,
                &self.reservation_prefix(),
            )?;
            self.check_effect_boundary(data, &locations)?;
            storage::sync_directory(&locations.workspace.path).map_err(io_error)?;
            self.advance(&data.path, Phase::Reserved { reservation })?;
        }
        if let Phase::Reserved { reservation } = &self.phase {
            progress("Publishing the checkout reservation");
            check_cancel(cancel)?;
            self.check_unattached_git(git, &locations, cancel)?;
            self.check_effect_boundary(data, &locations)?;
            let checkout = reservation.publish(&locations.workspace.path, &destination)?;
            storage::sync_directory(&locations.workspace.path).map_err(io_error)?;
            self.check_effect_boundary(data, &locations)?;
            self.advance(
                &data.path,
                Phase::Attaching {
                    identity: checkout.identity,
                },
            )?;
        }
        let mut attached_here = false;
        if let Phase::Attaching { identity } = &self.phase {
            progress("Checking out the saved branch");
            check_cancel(cancel)?;
            let checkout = matching_directory(&destination, identity)?;
            let bare = &locations.bare.path;
            self.check_effect_boundary(data, &locations)?;
            checkout_constraints(git, bare, &locations.workspace.path, &self.head, true)
                .map_err(git_error)?;
            self.check_unattached_git(git, &locations, cancel)?;
            if !is_empty(&checkout.path)? {
                return Err(blocked(
                    "The reserved checkout folder now contains files. Preserve those files and resolve the checkout separately.",
                ));
            }
            self.check_effect_boundary(data, &locations)?;
            check_cancel(cancel)?;
            self.advance(
                &data.path,
                Phase::CheckingOut {
                    identity: checkout.identity.clone(),
                },
            )?;
            let in_flight = AtomicBool::new(false);
            let ready = (|| {
                self.check_unattached_git(git, &locations, &in_flight)?;
                self.check_effect_boundary(data, &locations)?;
                let current = matching_directory(&checkout.path, &checkout.identity)?;
                if !is_empty(&current.path)? {
                    return Err(unverified_checkout());
                }
                Ok(())
            })();
            if let Err(error) = ready {
                // This caller knows Git has not started. Restore the resumable
                // phase only while the same app data still owns our record.
                matching_directory(&data.path, &self.data_identity)?;
                self.advance(
                    &data.path,
                    Phase::Attaching {
                        identity: checkout.identity,
                    },
                )?;
                return Err(error);
            }
            // Keep Git's ordinary bounded timeout, and honor Pause after the
            // command exits so we never pause in the middle of writing files.
            git.add_recovered_worktree(bare, &checkout.path, &self.branch, &in_flight)
                .map_err(git_error)?;
            attached_here = true;
        }
        if let Phase::CheckingOut { identity } = &self.phase {
            progress("Verifying the recreated checkout");
            check_cancel(cancel)?;
            self.verify_checkout(git, &locations, identity, cancel, !attached_here)?;
            self.check_effect_boundary(data, &locations)?;
            let checkout = matching_directory(&destination, identity)?;
            storage::sync_directory(&checkout.path).map_err(io_error)?;
            storage::sync_directory(&locations.bare.path.join("worktrees")).map_err(io_error)?;
            self.advance(
                &data.path,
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
        self.verify_checkout(git, &locations, identity, cancel, false)?;
        self.check_effect_boundary(data, &locations)?;
        let _checkout = matching_directory(&destination, identity)?;
        operation_file::remove(&data.path, &filename(&self.id))
    }

    fn summary(&self) -> RecoveryOperation {
        let detail = match self.phase {
            Phase::Planned => "Resume to reserve the missing checkout path.",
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
            detail: detail.into(),
            can_resume: true,
        }
    }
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

fn check_cancel(cancel: &AtomicBool) -> Result<(), WorkspaceError> {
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
