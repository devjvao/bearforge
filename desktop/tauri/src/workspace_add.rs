mod batch;
mod journal;

pub use batch::{
    WorktreeAddBatchEntry, WorktreeAddBatchEntryState, WorktreeAddBatchError,
    WorktreeAddBatchOutcome, WorktreeAddBatchReview, WorktreeAddBatchSelection,
    WorktreeAddBatchStatus,
};
pub(crate) use journal::{Reservation, archive_entries, pending_advisory_checkout};

use crate::{
    WorkspaceError, WorkspaceStore,
    advisories::{Advisory, AdvisoryKind, inspect_workspace_child},
    bare_storage::{StorageBinding, check_pending_operations},
    connections::{ConnectionStore, GitGrantBinding},
    git::{BranchTracking, Git, ReviewedOriginBranch},
    operation_file::BoundPending,
    state::{MemberRecord, Registry, storage_error, valid_repository_id, valid_uuid},
    storage::{self, DirectoryIdentity, OpenDirectory},
    workspace::is_empty,
};
use journal::{Phase, Record};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BranchSource {
    Local,
    Origin,
    #[serde(rename = "newLocal")]
    NewLocal,
}

impl BranchSource {
    fn prepares_branch(self) -> bool {
        self != Self::Local
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorktreeAddSummary {
    pub workspace_id: String,
    pub repository_id: String,
    pub branch: String,
    pub branch_source: BranchSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_commit: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub offline: bool,
    pub commit: String,
    pub destination: PathBuf,
    pub workspace_folder: PathBuf,
    #[serde(default)]
    pub pointer_checkout: PointerCheckout,
}

#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum PointerCheckout {
    #[default]
    None,
    Deferred,
    Pointers {
        count: usize,
        paths: Vec<String>,
        fingerprint: String,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum WorktreeAddOutcome {
    Completed,
    AwaitingConsent {
        id: String,
        token: String,
        summary: Box<WorktreeAddSummary>,
    },
    Declined,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    summary: WorktreeAddSummary,
    storage: StorageBinding,
    workspace_identity: DirectoryIdentity,
    bare_identity: DirectoryIdentity,
    origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grant: Option<GitGrantBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tracking: Option<BranchTracking>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checked_origin: Option<String>,
}

#[derive(Debug)]
pub struct WorktreeAddReview {
    plan: Plan,
    revision: Vec<u8>,
}

impl WorktreeAddReview {
    pub fn summary(&self) -> &WorktreeAddSummary {
        &self.plan.summary
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeAddOperation {
    pub id: String,
    pub workspace_id: String,
    pub repository_id: String,
    pub branch: String,
    pub destination: PathBuf,
    pub detail: String,
    pub can_resume: bool,
    pub can_archive: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registered: Option<bool>,
}

struct AddRegistry {
    registry: Registry,
    revision: Vec<u8>,
}

impl AddRegistry {
    fn read(data: &OpenDirectory) -> Result<Self, WorkspaceError> {
        let (registry, revision) = Registry::read_with_revision_open_allow_uninitialized(data)?;
        Ok(Self { registry, revision })
    }
}

fn require_registry_revision(data: &OpenDirectory, revision: &[u8]) -> Result<(), WorkspaceError> {
    if Registry::read_revision_open(data)? != revision {
        return Err(stale());
    }
    Ok(())
}

pub(crate) fn operation_filename(name: &str) -> bool {
    name.strip_prefix("add-")
        .and_then(|n| n.strip_suffix(".json"))
        .is_some_and(valid_uuid)
}

struct Locations {
    workspace: OpenDirectory,
    bare: OpenDirectory,
    _storage: OpenDirectory,
}

impl WorkspaceStore {
    pub fn review_worktree_add(
        &self,
        workspace_id: &str,
        repository_id: &str,
        branch: &str,
    ) -> Result<WorktreeAddReview, WorkspaceError> {
        self.review_worktree_add_cancellable(
            workspace_id,
            repository_id,
            branch,
            &AtomicBool::new(false),
        )
    }

    pub fn review_worktree_add_cancellable(
        &self,
        workspace_id: &str,
        repository_id: &str,
        branch: &str,
        cancel: &AtomicBool,
    ) -> Result<WorktreeAddReview, WorkspaceError> {
        self.review_worktree_add_with_mode(workspace_id, repository_id, branch, false, cancel)
    }

    pub fn review_worktree_add_with_mode(
        &self,
        workspace_id: &str,
        repository_id: &str,
        branch: &str,
        offline: bool,
        cancel: &AtomicBool,
    ) -> Result<WorktreeAddReview, WorkspaceError> {
        check_pending_operations(self.data_dir())?;
        let (registry, revision) = Registry::read_with_revision(self.data_dir())?;
        let git = find_git()?;
        let plan = review(
            self.data_dir(),
            &registry,
            &git,
            workspace_id,
            repository_id,
            branch,
            ReviewChecks {
                expected: None,
                cancel,
                origin: if offline {
                    OriginReview::Offline
                } else {
                    OriginReview::Advertise
                },
            },
        )?;
        check_membership_capacity(&registry, std::slice::from_ref(&plan))?;
        Ok(WorktreeAddReview { plan, revision })
    }

    pub fn confirm_worktree_add(
        &self,
        reviewed: WorktreeAddReview,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<WorktreeAddOutcome, WorkspaceError> {
        self.confirm_worktree_add_with_consent(reviewed, false, cancel, progress)
    }

    pub fn confirm_worktree_add_with_consent(
        &self,
        reviewed: WorktreeAddReview,
        accept_pointers: bool,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<WorktreeAddOutcome, WorkspaceError> {
        check_cancel(cancel)?;
        let data = storage::open_directory(self.data_dir()).map_err(storage_error)?;
        let _lock = Registry::lock_open(&data)?;
        check_pending_operations(&data.path)?;
        let mut catalog = AddRegistry::read(&data)?;
        if reviewed.revision != catalog.revision {
            return Err(stale());
        }
        let git = find_git()?;
        let current = reviewed.plan.revalidate(
            &data.path,
            &catalog.registry,
            &git,
            cancel,
            OriginReview::Advertise,
        )?;
        current.require_pointer_consent(accept_pointers)?;
        check_cancel(cancel)?;
        require_registry_revision(&data, &catalog.revision)?;
        let pending = BoundPending::create(&data)?;
        let mut record = current.into_record(accept_pointers);
        record.save_initial(&pending)?;
        execute(&pending, &mut catalog, &git, &mut record, cancel, &progress)
    }

    pub fn list_worktree_add_operations(
        &self,
    ) -> Result<Vec<WorktreeAddOperation>, WorkspaceError> {
        journal::list(self.data_dir())
    }

    pub fn resume_worktree_add(
        &self,
        id: &str,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<WorktreeAddOutcome, WorkspaceError> {
        check_cancel(cancel)?;
        let data = storage::open_directory(self.data_dir()).map_err(storage_error)?;
        let _lock = Registry::lock_open(&data)?;
        let pending = BoundPending::open(&data)?;
        let mut record = Record::for_resume(&pending, id)?;
        if let Some(waiting) = record.pending_decision() {
            return Ok(waiting);
        }
        let mut catalog = AddRegistry::read(&data)?;
        execute(
            &pending,
            &mut catalog,
            &find_git()?,
            &mut record,
            cancel,
            &progress,
        )
    }

    pub fn decide_worktree_pointers(
        &self,
        id: &str,
        token: &str,
        accept: bool,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<WorktreeAddOutcome, WorkspaceError> {
        check_cancel(cancel)?;
        let data = storage::open_directory(self.data_dir()).map_err(storage_error)?;
        let _lock = Registry::lock_open(&data)?;
        let pending = BoundPending::open(&data)?;
        let mut record = Record::for_resume(&pending, id)?;
        if record.pointer_decision.as_deref() != Some(token) || !valid_uuid(token) {
            return Err(conflict(
                "Resume this Add to review the current Git LFS warning.",
            ));
        }
        let mut catalog = AddRegistry::read(&data)?;
        let git = find_git()?;
        let locations = record.plan.locations(&catalog.registry, &git, cancel)?;
        let bare = &locations.bare.path;
        if !accept {
            record.verify_checkpoint(&pending)?;
            let s = &record.plan.summary;
            let unapplied = match s.branch_source {
                BranchSource::Origin => git.release_unapplied_add(bare, id, &s.commit),
                BranchSource::NewLocal => git.release_unapplied_local_add(bare, id, &s.commit),
                BranchSource::Local => Ok(true),
            }
            .map_err(git_error)?;
            if !unapplied {
                // A legacy Add may have created its branch before learning
                // about LFS. Preserve the pinned branch and every existing file.
                require_tip(&git, bare, s, &AtomicBool::new(false))?;
                record.finish_branch_refs(&git, bare, Some(&s.branch))?;
            }
            record.remove(&pending)?;
            return Ok(WorktreeAddOutcome::Declined);
        }
        record.pointer_decision = None;
        record.pointers_accepted = true;
        record.save(&pending)?;
        execute(&pending, &mut catalog, &git, &mut record, cancel, &progress)
    }
}

#[derive(Clone, Copy)]
enum OriginReview {
    Offline,
    Advertise,
    RecheckDuringApply,
}

struct ReviewChecks<'a> {
    expected: Option<&'a Plan>,
    cancel: &'a AtomicBool,
    origin: OriginReview,
}

fn review(
    data: &Path,
    registry: &Registry,
    git: &Git,
    workspace_id: &str,
    repository_id: &str,
    branch: &str,
    checks: ReviewChecks<'_>,
) -> Result<Plan, WorkspaceError> {
    let ReviewChecks {
        expected,
        cancel,
        origin: origin_review,
    } = checks;
    check_cancel(cancel)?;
    if !valid_repository_id(repository_id) {
        return Err(conflict("Choose a repository registered in bare storage."));
    }
    review_git(git.validate_add_branch_cancellable(branch, cancel), cancel)?;
    let origin = registry
        .repository_origin(repository_id)
        .ok_or_else(|| conflict("This repository is no longer registered."))?;
    let workspace = registry
        .workspaces
        .get(workspace_id)
        .ok_or_else(|| conflict("The selected workspace is no longer registered."))?;
    if workspace.members.contains_key(repository_id) {
        return Err(conflict("The workspace already contains this repository."));
    }
    check_reservations(registry, workspace_id, repository_id, branch)?;
    let storage = registry
        .bare_storage
        .as_ref()
        .ok_or_else(|| conflict("Choose a bare repository folder under Storage in Settings."))?;
    let storage_root = storage.open()?;
    let selected = matching(&workspace.folder, &workspace.identity, "workspace")?;
    let bare = open_managed_bare(&storage_root, repository_id)?;
    registry.verify_repository_identity(repository_id, &bare.identity)?;
    if let Err(error) = git.verify_managed_origin_cancellable(&bare.path, origin, cancel) {
        check_cancel(cancel)?;
        if expected.is_none() && git.managed_origin_matches_at(&bare, origin, cancel) == Ok(false) {
            return Err(git_error(format!(
                "Origin changed for the managed bare repository at {}. Restore the saved origin before reviewing Add worktree again.",
                bare.path.display()
            )));
        }
        check_cancel(cancel)?;
        return Err(git_error(error));
    }
    review_git(git.validate_checkout_config_at(&bare, cancel), cancel)?;
    let destination = selected.path.join(repository_id);
    if exists(&destination)? {
        let advisory = if expected.is_none() {
            occupied_checkout_advisory(
                registry,
                &selected,
                &storage_root,
                &destination,
                git,
                cancel,
            )
        } else {
            None
        };
        check_cancel(cancel)?;
        return Err(occupied_checkout(&destination, advisory.as_ref()));
    }
    review_git(
        git.require_branch_available_cancellable(&bare.path, branch, &destination, cancel),
        cancel,
    )?;
    let local = review_git(
        git.local_branch_tip_cancellable(&bare.path, branch, cancel),
        cancel,
    )?;
    let offline = matches!(origin_review, OriginReview::Offline)
        || expected.is_some_and(|p| p.summary.offline);
    let mut tracking = None;
    let mut checked_origin = None;
    let (branch_source, commit, grant) = if offline {
        let tip = local.ok_or_else(|| {
            conflict("Local-only Add requires an existing local branch. Clear Local branches only to check origin.")
        })?;
        (BranchSource::Local, tip, None)
    } else {
        let before = review_git(
            git.branch_tracking(&bare.path, branch, local.clone(), cancel),
            cancel,
        )?;
        let grant = registry
            .repository_connection_id(repository_id)
            .map(|id| ConnectionStore::new(data).binding_for(id, origin))
            .transpose()
            .map_err(git_error)?;
        if expected.is_some_and(|plan| plan.grant != grant) {
            return Err(stale());
        }
        let advertised = match (origin_review, expected) {
            (OriginReview::RecheckDuringApply, Some(plan))
                if plan.summary.branch_source == BranchSource::Origin =>
            {
                // Applying this row verifies the live origin tip as part of pinning it.
                Some(plan.summary.commit.clone())
            }
            _ => review_git(
                git.with_grant(data, grant.as_ref())
                    .origin_branch_tip(origin, branch, cancel),
                cancel,
            )?,
        };
        checked_origin = advertised.clone();
        let (source, tip) = match (local, advertised) {
            (Some(_), Some(_)) if !before.configured() => {
                return Err(conflict(
                    "The local branch has no matching upstream. Choose Local branches only to preserve it or configure its same-name upstream before reviewing again.",
                ));
            }
            (Some(old), Some(oid))
                if old != oid
                    && review_git(
                        git.commit_available_cancellable(&bare.path, &oid, cancel),
                        cancel,
                    )? =>
            {
                if review_git(
                    git.is_commit_ancestor_cancellable(&bare.path, &oid, &old, cancel),
                    cancel,
                )? {
                    (BranchSource::Local, old)
                } else if review_git(
                    git.is_commit_ancestor_cancellable(&bare.path, &old, &oid, cancel),
                    cancel,
                )? {
                    (BranchSource::Origin, oid)
                } else {
                    return Err(conflict(
                        "The local branch and origin have diverged. Choose Local branches only to keep the local commit or reconcile the histories first.",
                    ));
                }
            }
            (Some(old), Some(oid))
                if old == oid && before.complete() && before.cached.as_deref() == Some(&oid) =>
            {
                (BranchSource::Local, old)
            }
            (_, Some(oid)) => (BranchSource::Origin, oid),
            (Some(_), None) if before.configured() => {
                return Err(conflict(
                    "The tracked branch is missing on origin. Choose Local branches only to keep the local commit.",
                ));
            }
            (Some(old), None) => (BranchSource::Local, old),
            (None, None) => (
                BranchSource::NewLocal,
                review_git(git.new_branch_base(&bare.path, branch, cancel), cancel)?,
            ),
        };
        if source != BranchSource::NewLocal {
            tracking = Some(before);
        }
        (source, tip, grant)
    };
    let commit_available = branch_source != BranchSource::Origin
        || review_git(
            git.commit_available_cancellable(&bare.path, &commit, cancel),
            cancel,
        )?;
    if commit_available
        && let Some(message) = review_git(
            git.checkout_path_conflict_cancellable(
                &bare.path,
                &selected.path,
                &commit,
                false,
                cancel,
            ),
            cancel,
        )?
    {
        return Err(conflict(message));
    }
    let pointer_checkout = if !commit_available {
        PointerCheckout::Deferred
    } else {
        review_git(
            git.pointer_checkout_cancellable(&bare.path, &commit, cancel),
            cancel,
        )?
    };
    check_cancel(cancel)?;
    Ok(Plan {
        summary: WorktreeAddSummary {
            workspace_id: workspace_id.to_owned(),
            workspace_folder: selected.path,
            repository_id: repository_id.to_owned(),
            branch: branch.to_owned(),
            branch_source,
            previous_commit: tracking
                .as_ref()
                .and_then(|t| t.previous.clone())
                .filter(|_| branch_source == BranchSource::Origin),
            offline,
            commit,
            destination,
            pointer_checkout,
        },
        workspace_identity: selected.identity,
        bare_identity: bare.identity,
        storage: storage.clone(),
        origin: origin.to_owned(),
        grant,
        tracking,
        checked_origin,
    })
}

impl Plan {
    fn check_upstream(
        &self,
        git: &Git,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), WorkspaceError> {
        if let Some(before) = &self.tracking {
            let s = &self.summary;
            if s.branch_source == BranchSource::Origin {
                review_git(
                    git.verify_tracking(bare, &s.branch, &s.commit, cancel),
                    cancel,
                )?;
            } else if &review_git(
                git.branch_tracking(bare, &s.branch, Some(s.commit.clone()), cancel),
                cancel,
            )? != before
            {
                return Err(stale());
            }
        }
        Ok(())
    }

    fn register_in(&self, registry: &mut Registry) -> Result<(), WorkspaceError> {
        let s = &self.summary;
        let connection = registry
            .repository_connection_id(&s.repository_id)
            .map(str::to_owned);
        // Older records gain their verified physical identity with their first membership.
        registry.register_repository(
            s.repository_id.clone(),
            self.origin.clone(),
            self.bare_identity.clone(),
            connection,
        );
        registry
            .workspaces
            .get_mut(&s.workspace_id)
            .ok_or_else(stale)?
            .members
            .insert(
                s.repository_id.clone(),
                MemberRecord {
                    branch: s.branch.clone(),
                },
            );
        Ok(())
    }

    fn revalidate(
        &self,
        data: &Path,
        registry: &Registry,
        git: &Git,
        cancel: &AtomicBool,
        origin: OriginReview,
    ) -> Result<Self, WorkspaceError> {
        let s = &self.summary;
        let current = review(
            data,
            registry,
            git,
            &s.workspace_id,
            &s.repository_id,
            &s.branch,
            ReviewChecks {
                expected: Some(self),
                cancel,
                origin,
            },
        )?;
        if current != *self {
            return Err(stale());
        }
        Ok(current)
    }

    fn require_pointer_consent(&self, accept_pointers: bool) -> Result<(), WorkspaceError> {
        if matches!(
            self.summary.pointer_checkout,
            PointerCheckout::Pointers { .. }
        ) && !accept_pointers
        {
            return Err(conflict(
                "Review and accept the Git LFS pointer files before adding this worktree.",
            ));
        }
        Ok(())
    }

    fn into_record(mut self, accept_pointers: bool) -> Record {
        // Creating and recovering a new local branch use the pinned local commit.
        if self.summary.branch_source != BranchSource::Origin {
            self.grant = None;
        }
        let pointers_accepted = accept_pointers
            && matches!(
                self.summary.pointer_checkout,
                PointerCheckout::Pointers { .. }
            );
        let mut record = Record::new(self);
        record.pointers_accepted = pointers_accepted;
        record
    }

    fn locations(
        &self,
        registry: &Registry,
        git: &Git,
        cancel: &AtomicBool,
    ) -> Result<Locations, WorkspaceError> {
        check_cancel(cancel)?;
        let s = &self.summary;
        let workspace = registry
            .workspaces
            .get(&s.workspace_id)
            .ok_or_else(|| conflict("The saved workspace is no longer registered."))?;
        if workspace.identity != self.workspace_identity
            || !storage::paths_equal(&s.workspace_folder, &workspace.folder)
            || registry.bare_storage.as_ref() != Some(&self.storage)
            || registry.repository_origin(&s.repository_id) != Some(self.origin.as_str())
            || (s.branch_source == BranchSource::Origin
                && registry.repository_connection_id(&s.repository_id)
                    != self
                        .grant
                        .as_ref()
                        .map(|grant| grant.connection_id.as_str()))
            || !storage::paths_equal(&s.destination, &workspace.folder.join(&s.repository_id))
        {
            return Err(stale());
        }
        check_reservations(registry, &s.workspace_id, &s.repository_id, &s.branch)?;
        let selected = matching(&workspace.folder, &workspace.identity, "workspace")?;
        let store = self.storage.open()?;
        let bare = open_managed_bare(&store, &s.repository_id)?;
        if bare.identity != self.bare_identity {
            return Err(conflict(
                "The bare repository directory was moved or replaced. Restore the original folder before continuing.",
            ));
        }
        registry.verify_repository_identity(&s.repository_id, &bare.identity)?;
        review_git(
            git.verify_managed_origin_cancellable(&bare.path, &self.origin, cancel),
            cancel,
        )?;
        Ok(Locations {
            workspace: selected,
            bare,
            _storage: store,
        })
    }
}

fn execute(
    pending: &BoundPending<'_>,
    catalog: &mut AddRegistry,
    git: &Git,
    record: &mut Record,
    cancel: &AtomicBool,
    progress: &impl Fn(&str),
) -> Result<WorktreeAddOutcome, WorkspaceError> {
    let result = apply(pending, catalog, git, record, cancel, progress);
    if result.as_ref().is_err_and(|e| e.code() == "operation_sync") {
        return result;
    }
    if let Err(error) = &result
        && !cancel.load(Ordering::Acquire)
    {
        if record.verify_checkpoint(pending).is_err() {
            return result;
        }
        let registry = &catalog.registry;
        let collision = error.code() == "checkout_paths";
        let releasable = match &record.phase {
            Phase::Attaching { identity } => {
                release_failed_checkout(registry, git, record, Some(identity))?
            }
            Phase::BranchReady if collision => {
                release_failed_checkout(registry, git, record, None)?
            }
            Phase::Verified { identity } if collision => {
                release_failed_checkout(registry, git, record, Some(identity))?
            }
            _ => false,
        };
        if releasable {
            record.remove(pending)?;
            record.checkout_released = true;
            return result;
        }
        if collision
            && matches!(
                record.phase,
                Phase::Attaching { .. } | Phase::Verified { .. }
            )
        {
            return Err(conflict(format!(
                "{error} Preserve any files at the reserved destination. For a registered checkout, move it aside with git worktree move, then resume Add worktree."
            )));
        }
        // A reviewed tip can disappear after the journal is created. Do not
        // leave a stale plan blocking a fresh review when nothing was applied.
        let no_effect = match record.phase {
            Phase::Planned => true,
            Phase::BranchReady if record.plan.summary.branch_source == BranchSource::Local => true,
            Phase::PreparingBranch => record
                .plan
                .locations(registry, git, &AtomicBool::new(false))
                .is_ok_and(|locations| {
                    let s = &record.plan.summary;
                    match s.branch_source {
                        BranchSource::NewLocal => {
                            git.release_unapplied_local_add(
                                &locations.bare.path,
                                &record.id,
                                &s.commit,
                            ) == Ok(true)
                        }
                        BranchSource::Origin => {
                            git.release_unapplied_add(&locations.bare.path, &record.id, &s.commit)
                                == Ok(true)
                        }
                        BranchSource::Local => true,
                    }
                }),
            _ => false,
        };
        if no_effect {
            record.remove(pending)?;
        }
    }
    result
}

// Git may remove the directory on failure or leave the original reservation
// empty. A partial checkout, a registration or a replacement still needs recovery.
fn release_failed_checkout(
    registry: &Registry,
    git: &Git,
    record: &Record,
    identity: Option<&DirectoryIdentity>,
) -> Result<bool, WorkspaceError> {
    let plan = &record.plan;
    let locations = plan.locations(registry, git, &AtomicBool::new(false))?;
    let s = &plan.summary;
    let bare = &locations.bare.path;
    if registry.workspaces[&s.workspace_id]
        .members
        .contains_key(&s.repository_id)
        || git
            .worktree_registered_at(bare, &s.destination)
            .map_err(git_error)?
    {
        return Ok(false);
    }
    if s.branch_source.prepares_branch() {
        // Keep the branch this operation already created. Its commit must
        // still be anchored before we release the private operation refs.
        require_tip(git, bare, s, &AtomicBool::new(false))?;
    }
    if exists(&s.destination)? {
        let Some(identity) = identity else {
            return Ok(false);
        };
        let owned = matching(&s.destination, identity, "reserved checkout")?;
        if !is_empty(&owned.path)? {
            return Ok(false);
        }
        #[cfg(windows)]
        {
            drop(owned);
            storage::remove_empty_directory(&s.destination, identity).map_err(io_error)?;
        }
        // Unix rename/rmdir operate on a name; a concurrent replacement
        // between the identity check and removal could affect another directory.
        #[cfg(not(windows))]
        return Err(conflict(format!(
            "An empty checkout reservation remains at {}. To release it, move the empty directory aside, then resume Add worktree.",
            owned.path.display()
        )));
    }
    record.finish_branch_refs(git, bare, Some(&s.branch))?;
    Ok(true)
}

fn apply(
    pending: &BoundPending<'_>,
    catalog: &mut AddRegistry,
    git: &Git,
    record: &mut Record,
    cancel: &AtomicBool,
    progress: &impl Fn(&str),
) -> Result<WorktreeAddOutcome, WorkspaceError> {
    let data = pending.data();
    let registry = &mut catalog.registry;
    let plan = record.plan.clone();
    let s = &plan.summary;
    review_git(
        git.validate_add_branch_cancellable(&s.branch, cancel),
        cancel,
    )?;
    let locations = plan.locations(registry, git, cancel)?;
    let bare = &locations.bare.path;
    // Initial confirmation must still match the review even after recording
    // verification. A subsequent resume can prove the user advanced the branch.
    let verified_on_entry = matches!(&record.phase, Phase::Verified { .. });
    let already_registered = registry.workspaces[&s.workspace_id]
        .members
        .get(&s.repository_id);
    if already_registered.is_some_and(|member| member.branch != s.branch || !verified_on_entry) {
        return Err(conflict(
            "The workspace membership conflicts with this pending operation.",
        ));
    }
    if matches!(record.phase, Phase::Planned | Phase::PreparingBranch) {
        progress("Preparing branch");
        check_cancel(cancel)?;
        record.verify_checkpoint(pending)?;
        let current = plan.locations(registry, git, cancel)?;
        review_git(
            git.validate_checkout_config_at(&current.bare, cancel),
            cancel,
        )?;
        require_vacant(&s.destination)?;
        review_git(
            git.require_branch_available_cancellable(bare, &s.branch, &s.destination, cancel),
            cancel,
        )?;
        if s.branch_source.prepares_branch() && matches!(record.phase, Phase::Planned) {
            if review_git(
                git.local_branch_tip_cancellable(bare, &s.branch, cancel),
                cancel,
            )? != s.previous_commit
            {
                return Err(stale());
            }
            record.advance(pending, Phase::PreparingBranch)?;
        }
        if s.branch_source == BranchSource::Origin {
            review_git(
                git.with_grant(&data.path, plan.grant.as_ref())
                    .pin_origin_branch(
                        bare,
                        ReviewedOriginBranch {
                            origin: &plan.origin,
                            name: &s.branch,
                            commit: &s.commit,
                        },
                        plan.tracking.as_ref(),
                        &record.id,
                        cancel,
                    ),
                cancel,
            )?;
        }
        if let Some(waiting) = record.check_pointers(pending, git, bare, cancel)? {
            return Ok(waiting);
        }
        record.verify_checkpoint(pending)?;
        match s.branch_source {
            BranchSource::Local => Ok(()),
            BranchSource::NewLocal => git.prepare_local_branch(
                bare,
                &locations.workspace.path,
                &s.branch,
                &s.commit,
                &record.id,
                cancel,
            ),
            BranchSource::Origin => git.create_pinned_origin_branch(
                bare,
                &s.destination,
                ReviewedOriginBranch {
                    origin: &plan.origin,
                    name: &s.branch,
                    commit: &s.commit,
                },
                plan.tracking.as_ref(),
                &record.id,
                cancel,
            ),
        }
        .map_err(git_error)?;
        require_tip(git, bare, s, &AtomicBool::new(false))?;
        record.advance(pending, Phase::BranchReady)?;
    } else {
        // Older journals may have already created the branch or reserved a
        // directory. Consent is required while a checkout still needs writing.
        let needs_checkout = match &record.phase {
            Phase::BranchReady | Phase::Reserved { .. } => true,
            Phase::Attaching { identity } if exists(&s.destination)? => {
                is_empty(&matching(&s.destination, identity, "checkout")?.path)?
            }
            _ => false,
        };
        if needs_checkout
            && let Some(waiting) = record.check_pointers(pending, git, bare, cancel)?
        {
            return Ok(waiting);
        }
    }
    let check_tree = || {
        if let Some(message) = review_git(
            git.checkout_path_conflict_cancellable(
                bare,
                &locations.workspace.path,
                &s.commit,
                true,
                cancel,
            ),
            cancel,
        )? {
            return Err(WorkspaceError::new("checkout_paths", message));
        }
        Ok(())
    };
    // Publish a pending reservation first, so recovery can release the journal
    // using the durable destination and directory identity.
    let recovering_reservation = matches!(record.phase, Phase::Reserved { .. });
    if already_registered.is_none() && !recovering_reservation {
        check_tree()?;
    }
    if matches!(record.phase, Phase::BranchReady) {
        progress("Creating linked worktree");
        check_cancel(cancel)?;
        plan.locations(registry, git, cancel)?;
        require_vacant(&s.destination)?;
        require_tip(git, bare, s, cancel)?;
        plan.check_upstream(git, bare, cancel)?;
        review_git(
            git.require_branch_available_cancellable(bare, &s.branch, &s.destination, cancel),
            cancel,
        )?;
        record.reserve(pending, &locations.workspace.path)?;
    }
    if let Phase::Reserved { reservation } = &record.phase {
        record.verify_checkpoint(pending)?;
        let checkout = reservation.publish(&locations.workspace.path, &s.destination)?;
        storage::sync_directory(&locations.workspace.path).map_err(io_error)?;
        record.advance(
            pending,
            Phase::Attaching {
                identity: checkout.identity.clone(),
            },
        )?;
    }
    if recovering_reservation {
        check_tree()?;
    }
    if let Phase::Attaching { identity } = &record.phase {
        let checkout = matching(&s.destination, identity, "checkout")?;
        if is_empty(&checkout.path)? {
            require_tip(git, bare, s, cancel)?;
            plan.check_upstream(git, bare, cancel)?;
            review_git(
                git.require_branch_available_cancellable(bare, &s.branch, &checkout.path, cancel),
                cancel,
            )?;
            check_cancel(cancel)?;
            progress("Checking out files");
            record.verify_checkpoint(pending)?;
            // Interrupting checkout can leave a half-populated index and working
            // tree. Finish this command and journal its verified effect before
            // honoring Pause. Git's process timeout still applies.
            git.add_linked_worktree(bare, &checkout.path, &s.branch, &AtomicBool::new(false))
                .map_err(git_error)?;
        }
        progress("Verifying linked worktree");
        check_checkout(git, bare, &checkout.path, s, CheckoutTip::Reviewed)?;
        record.advance(
            pending,
            Phase::Verified {
                identity: checkout.identity.clone(),
            },
        )?;
        check_cancel(cancel)?;
    }
    let Phase::Verified { identity } = &record.phase else {
        return Err(conflict("Unrecognized Add worktree phase."));
    };
    let checkout = matching(&s.destination, identity, "checkout")?;
    if already_registered.is_none() {
        progress("Registering workspace member");
        check_cancel(cancel)?;
        data.verify_location().map_err(storage_error)?;
        let mut next = registry.clone();
        plan.register_in(&mut next)?;
        let verify_for_publication = || {
            let current = plan.locations(registry, git, cancel)?;
            plan.check_upstream(git, &current.bare.path, cancel)?;
            let current_checkout = matching(&s.destination, &checkout.identity, "checkout")?;
            let tip = if verified_on_entry {
                CheckoutTip::ReviewedOrDescendant
            } else {
                CheckoutTip::Reviewed
            };
            check_checkout(git, &current.bare.path, &current_checkout.path, s, tip)?;
            Ok((current, current_checkout))
        };
        let result = next.publish_open_rechecked(data, verify_for_publication, || {
            record.verify_checkpoint(pending)?;
            require_registry_revision(data, &catalog.revision)
        });
        catalog.revision = match result {
            Ok(revision) => revision,
            Err(error) if error.code() == "registry_capacity" => {
                // Old versions could leave a complete linked worktree waiting for a membership
                // that can never fit. Preserve it, including any later edits or private history.
                // Encoding can fail before publish calls the checkout verifier.
                record.verify_checkpoint(pending)?;
                require_registry_revision(data, &catalog.revision)?;
                let _verified = verify_for_publication()?;
                if s.branch_source.prepares_branch()
                    && git
                        .local_branch_tip(bare, &s.branch)
                        .map_err(git_error)?
                        .as_ref()
                        == Some(&s.commit)
                {
                    record.finish_branch_refs(git, bare, Some(&s.branch))?;
                }
                record.remove(pending)?;
                return Err(WorkspaceError::new(
                    "registry_capacity",
                    format!(
                        "Linked worktree preserved at {}. Workspace membership could not fit within the catalog's 2 MiB limit.",
                        checkout.path.display()
                    ),
                ));
            }
            Err(error) => return Err(error),
        };
        *registry = next;
    } else {
        // The user may have committed in the linked worktree since publication.
        check_checkout(git, bare, &checkout.path, s, CheckoutTip::Any)?;
    }
    progress("Finishing operation");
    check_cancel(cancel)?;
    record.verify_checkpoint(pending)?;
    if s.branch_source.prepares_branch() {
        plan.locations(registry, git, cancel)?;
        record.finish_branch_refs(git, bare, None)?;
    }
    record.remove(pending)?;
    Ok(WorktreeAddOutcome::Completed)
}

impl Record {
    fn pending_decision(&self) -> Option<WorktreeAddOutcome> {
        self.pointer_decision
            .as_ref()
            .map(|token| WorktreeAddOutcome::AwaitingConsent {
                id: self.id.clone(),
                token: token.clone(),
                summary: Box::new(self.plan.summary.clone()),
            })
    }

    fn check_pointers(
        &mut self,
        pending: &BoundPending<'_>,
        git: &Git,
        bare: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<WorktreeAddOutcome>, WorkspaceError> {
        let observed = review_git(
            git.pointer_checkout_cancellable(bare, &self.plan.summary.commit, cancel),
            cancel,
        )?;
        if !matches!(observed, PointerCheckout::Pointers { .. })
            || (self.pointers_accepted && self.plan.summary.pointer_checkout == observed)
        {
            return Ok(None);
        }
        self.plan.summary.pointer_checkout = observed;
        self.pointers_accepted = false;
        self.pointer_decision = Some(Uuid::new_v4().to_string());
        self.save(pending)?;
        Ok(self.pending_decision())
    }

    fn finish_branch_refs(
        &self,
        git: &Git,
        bare: &Path,
        pinned_branch: Option<&str>,
    ) -> Result<(), WorkspaceError> {
        let s = &self.plan.summary;
        match s.branch_source {
            BranchSource::Local => Ok(()),
            BranchSource::NewLocal => {
                git.finish_local_add_ref(bare, &self.id, &s.commit, pinned_branch)
            }
            BranchSource::Origin => git.finish_add_ref(bare, &self.id, &s.commit, pinned_branch),
        }
        .map_err(git_error)
    }
}

fn check_membership_capacity(registry: &Registry, plans: &[Plan]) -> Result<(), WorkspaceError> {
    let mut projected = registry.clone();
    for plan in plans {
        plan.register_in(&mut projected)?;
    }
    projected.encoded().map(drop)
}

enum CheckoutTip {
    Reviewed,
    ReviewedOrDescendant,
    Any,
}

fn check_checkout(
    git: &Git,
    bare: &Path,
    checkout: &Path,
    s: &WorktreeAddSummary,
    tip: CheckoutTip,
) -> Result<(), WorkspaceError> {
    let observed = git
        .verify_added_worktree(bare, checkout, &s.branch)
        .map_err(git_error)?;
    if observed == s.commit || matches!(tip, CheckoutTip::Any) {
        return Ok(());
    }
    if matches!(tip, CheckoutTip::ReviewedOrDescendant) {
        if git
            .is_commit_ancestor(bare, &s.commit, &observed)
            .map_err(git_error)?
        {
            return Ok(());
        }
        return Err(conflict(
            "The reviewed commit could not be found in the checked-out branch's local history.",
        ));
    }
    Err(stale())
}

fn require_tip(
    git: &Git,
    bare: &Path,
    s: &WorktreeAddSummary,
    cancel: &AtomicBool,
) -> Result<(), WorkspaceError> {
    if review_git(
        git.local_branch_tip_cancellable(bare, &s.branch, cancel),
        cancel,
    )?
    .as_ref()
        != Some(&s.commit)
    {
        return Err(stale());
    }
    Ok(())
}

fn check_reservations(
    registry: &Registry,
    workspace: &str,
    repository: &str,
    branch: &str,
) -> Result<(), WorkspaceError> {
    if registry.workspaces.iter().any(|(id, w)| {
        id != workspace
            && w.members
                .get(repository)
                .is_some_and(|m| m.branch == branch)
    }) {
        return Err(conflict(
            "Another workspace has already reserved this branch.",
        ));
    }
    Ok(())
}

fn matching(
    path: &Path,
    identity: &DirectoryIdentity,
    label: &str,
) -> Result<OpenDirectory, WorkspaceError> {
    let opened = storage::open_directory(path).map_err(io_error)?;
    if &opened.identity != identity || !storage::paths_equal(&opened.path, path) {
        return Err(conflict(format!(
            "The {label} directory was moved or replaced. Restore the original folder before continuing."
        )));
    }
    Ok(opened)
}

fn open_managed_bare(
    storage_root: &OpenDirectory,
    id: &str,
) -> Result<OpenDirectory, WorkspaceError> {
    let name = format!("{id}.git");
    let child = storage_root.open_child(OsStr::new(&name));
    storage_root.verify_location().map_err(|_| conflict("The bare storage folder moved or was replaced. Restore the original folder before continuing."))?;
    let child = child.map_err(io_error)?;
    if !storage::paths_equal(&child.path, &storage_root.path.join(name)) {
        return Err(conflict(
            "The managed bare repository path changed during inspection.",
        ));
    }
    Ok(child)
}

fn exists(path: &Path) -> Result<bool, WorkspaceError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(e)),
    }
}

fn require_vacant(path: &Path) -> Result<(), WorkspaceError> {
    if exists(path)? {
        return Err(occupied_checkout(path, None));
    }
    Ok(())
}

fn occupied_checkout_advisory(
    registry: &Registry,
    workspace: &OpenDirectory,
    storage_root: &OpenDirectory,
    destination: &Path,
    git: &Git,
    cancel: &AtomicBool,
) -> Option<Advisory> {
    let checkout = storage::open_directory(destination).ok()?;
    if registry.workspaces.values().any(|workspace| {
        workspace.identity == checkout.identity
            || storage::paths_equal(&workspace.folder, destination)
    }) {
        return None;
    }
    inspect_workspace_child(
        registry,
        workspace,
        Some(storage_root),
        &checkout,
        git,
        cancel,
    )
    .ok()?
}

fn occupied_checkout(path: &Path, advisory: Option<&Advisory>) -> WorkspaceError {
    let next_step =
        "Move the existing folder or choose another workspace before adding this repository.";
    let detail = match advisory {
        Some(item) if item.kind == AdvisoryKind::UnmanagedClone => format!(
            "Unmanaged Git clone at {}. {next_step} To copy it into managed storage, use Clone → Local folder.",
            item.path.display()
        ),
        Some(item) if item.kind == AdvisoryKind::UnmanagedLinkedWorktree => {
            let branch = item.branch.as_deref().unwrap_or("detached HEAD");
            format!(
                "Unmanaged linked worktree at {} ({branch}). Review the existing linked worktree or choose another workspace before adding this repository.",
                item.path.display()
            )
        }
        _ => format!(
            "Managed checkout path occupied at {}. {next_step}",
            path.display()
        ),
    };
    conflict(detail)
}

fn find_git() -> Result<Git, WorkspaceError> {
    Git::find().ok_or_else(|| WorkspaceError::new("git_unavailable", "Git is unavailable on PATH."))
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), WorkspaceError> {
    if cancel.load(Ordering::Acquire) {
        return Err(WorkspaceError::new(
            "worktree_add_cancelled",
            "Add worktree was paused. Check Operations and recovery for pending work.",
        ));
    }
    Ok(())
}

fn stale() -> WorkspaceError {
    conflict(
        "The workspace, repository, or branch changed after review. Review Add worktree again.",
    )
}
fn conflict(message: impl Into<String>) -> WorkspaceError {
    WorkspaceError::new("worktree_add_conflict", message)
}
fn git_error(message: String) -> WorkspaceError {
    WorkspaceError::new("worktree_add_git", message)
}
fn review_git<T>(result: Result<T, String>, cancel: &AtomicBool) -> Result<T, WorkspaceError> {
    check_cancel(cancel)?;
    result.map_err(git_error)
}
fn io_error(error: impl fmt::Display) -> WorkspaceError {
    WorkspaceError::new(
        "worktree_add_io",
        format!("Could not access the worktree or operation record ({error})."),
    )
}
