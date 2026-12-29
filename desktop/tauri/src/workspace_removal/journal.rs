use std::{
    ffi::OsStr,
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
};

use serde::{Deserialize, Serialize};

use crate::{
    RecoveryOperation, RecoveryOperationKind, WorkspaceError, WorkspaceStore,
    git::RemovalEvidence,
    operation_file::BoundPending,
    recovery_operation::{fingerprint, pending_ids},
    state::{Registry, valid_uuid},
    storage::{self, DirectoryIdentity, OpenDirectory},
};

use super::{
    WorkspaceRemovalReview, blocked, check_cancel,
    inspection::{Repository, check_entries, layout},
    io_error, stale, verified_folder,
};

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    // In Ready, exactly this many verified checkouts are gone. Only the
    // effect named by an in-flight checkpoint can have an unknown outcome.
    Ready(usize),
    RemovingCheckout(usize),
    RemovingFolder,
    Publishing,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    id: String,
    workspace_id: String,
    data_path: PathBuf,
    data_identity: DirectoryIdentity,
    folder: PathBuf,
    workspace_identity: DirectoryIdentity,
    parent_identity: DirectoryIdentity,
    before: String,
    after: String,
    // In registry BTreeMap order. Reconstruct every path and branch from
    // the exact prior registry, never from a renderer or journal path list.
    members: Vec<RemovalEvidence>,
    phase: Phase,
}

pub(super) fn start(
    data: &OpenDirectory,
    registry: Registry,
    review: WorkspaceRemovalReview,
    cancel: &AtomicBool,
    progress: &impl Fn(&str),
) -> Result<(), WorkspaceError> {
    review.verify_before(data)?;
    let mut after = registry.clone();
    after
        .workspaces
        .remove(&review.workspace_id)
        .ok_or_else(stale)?;
    let mut record = Record {
        version: 1,
        id: uuid::Uuid::new_v4().to_string(),
        workspace_id: review.workspace_id,
        data_path: review.data_path,
        data_identity: review.data_identity,
        folder: review.folder,
        workspace_identity: review.workspace_identity,
        parent_identity: review.parent_identity.ok_or_else(stale)?,
        before: review.revision,
        after: fingerprint(&after.encoded()?),
        members: review
            .members
            .into_iter()
            .map(|row| row.evidence.ok_or_else(stale))
            .collect::<Result<_, _>>()?,
        phase: Phase::Ready(0),
    };
    record.validate(&record.id)?;
    check_cancel(cancel)?;
    let pending = BoundPending::create(data)?;
    pending.save(&filename(&record.id), &record, true)?;
    record.apply(&pending, registry, cancel, progress)
}

impl WorkspaceStore {
    pub fn list_workspace_removals(&self) -> Result<Vec<RecoveryOperation>, WorkspaceError> {
        let ids = pending_ids(self.data_dir(), RecoveryOperationKind::Remove)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let data = storage::open_directory(self.data_dir()).map_err(io_error)?;
        let pending = BoundPending::open(&data)?;
        Ok(ids.into_iter().map(|id| {
            let mut operation = RecoveryOperation {
                id, kind: RecoveryOperationKind::Remove,
                workspace_id: None, repository_id: None, destination: None,
                can_resume: false, detail: String::new(),
            };
            match Record::read(&pending, &operation.id) {
                Ok(record) => {
                    operation.can_resume = record.matches_data(&data);
                    operation.detail = if operation.can_resume {
                        let completed = match record.phase {
                            Phase::Ready(n) | Phase::RemovingCheckout(n) => n,
                            _ => record.members.len(),
                        };
                        format!("Finish deleting the workspace folder. Verified {completed} of {} worktree removals.", record.members.len())
                    } else {
                        "Restore the original application data to resume workspace deletion.".into()
                    };
                    operation.workspace_id = Some(record.workspace_id);
                    operation.destination = Some(record.folder);
                }
                Err(error) => operation.detail = error.to_string(),
            }
            operation
        }).collect())
    }

    pub fn resume_workspace_removal(
        &self,
        id: &str,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        check_cancel(cancel)?;
        if !valid_uuid(id) {
            return Err(invalid_record());
        }
        let data = storage::open_directory(self.data_dir()).map_err(io_error)?;
        let pending = BoundPending::open(&data)?;
        let mut record = Record::read(&pending, id)?;
        if !record.matches_data(&data) {
            return Err(stale());
        }
        let _lock = Registry::lock_open(&data)?;
        pending.sync_for_replay(&filename(id))?;
        if !pending.has_exact_checkpoint(&filename(id))? {
            return Err(stale());
        }
        let (registry, bytes) = Registry::read_with_revision_open(&data)?;
        let revision = fingerprint(&bytes);
        if revision != record.before && revision != record.after {
            return Err(stale());
        }
        record.apply(&pending, registry, cancel, &progress)
    }
}

impl Record {
    fn validate(&self, id: &str) -> Result<(), WorkspaceError> {
        let safe = |path: &Path| {
            path.is_absolute() && !path.components().any(|part| part == Component::ParentDir)
        };
        let digest = |s: &str| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit());
        if self.version != 1
            || self.id != id
            || !valid_uuid(id)
            || self.workspace_id.is_empty()
            || !safe(&self.data_path)
            || !safe(&self.folder)
            || self.folder.file_name().is_none()
            || !digest(&self.before)
            || !digest(&self.after)
            || self.before == self.after
            || self.members.iter().any(|e| !e.is_valid())
            || matches!(self.phase, Phase::Ready(n) if n > self.members.len())
            || matches!(self.phase, Phase::RemovingCheckout(n) if n >= self.members.len())
        {
            return Err(invalid_record());
        }
        Ok(())
    }

    fn read(pending: &BoundPending<'_>, id: &str) -> Result<Self, WorkspaceError> {
        let record: Self = pending.read_record(&filename(id))?;
        record.validate(id)?;
        Ok(record)
    }

    fn matches_data(&self, data: &OpenDirectory) -> bool {
        self.data_path == data.path && self.data_identity == data.identity
    }

    fn require_revision(
        &self,
        pending: &BoundPending<'_>,
        expected: &str,
    ) -> Result<(), WorkspaceError> {
        if !self.matches_data(pending.data())
            || !pending.has_exact_checkpoint(&filename(&self.id))?
            || fingerprint(&Registry::read_revision_open(pending.data())?) != expected
        {
            return Err(stale());
        }
        Ok(())
    }

    fn checkpoint(
        &mut self,
        pending: &BoundPending<'_>,
        phase: Phase,
    ) -> Result<(), WorkspaceError> {
        self.phase = phase;
        pending.save(&filename(&self.id), self, false)
    }

    fn apply(
        &mut self,
        pending: &BoundPending<'_>,
        registry: Registry,
        cancel: &AtomicBool,
        progress: &impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        let data = pending.data();
        if !self.matches_data(data) {
            return Err(stale());
        }
        // Publication may have succeeded before a sync or checkpoint cleanup
        // failed. A new occupant of the old path must then be left alone.
        if self.phase == Phase::Publishing && !registry.workspaces.contains_key(&self.workspace_id)
        {
            return self.finalize(pending, cancel, progress);
        }
        self.require_revision(pending, &self.before)?;
        let saved = registry
            .workspaces
            .get(&self.workspace_id)
            .ok_or_else(stale)?;
        if saved.folder != self.folder
            || saved.identity != self.workspace_identity
            || saved.members.len() != self.members.len()
            || saved
                .members
                .keys()
                .zip(&self.members)
                .any(|(id, evidence)| {
                    registry.repository_identity(id) != Some(&evidence.bare_identity)
                })
        {
            return Err(stale());
        }
        let mut updated = registry.clone();
        updated.workspaces.remove(&self.workspace_id);
        if fingerprint(&updated.encoded()?) != self.after {
            return Err(stale());
        }
        let parent =
            storage::open_directory(self.folder.parent().ok_or_else(stale)?).map_err(io_error)?;
        if parent.identity != self.parent_identity {
            return Err(stale());
        }
        let run = Run {
            registry: &registry,
            pending,
            parent,
            cancel,
        };
        while let Phase::Ready(index) | Phase::RemovingCheckout(index) = self.phase {
            check_cancel(cancel)?;
            if index == self.members.len() {
                let workspace = self.open_folder(&run)?;
                self.verify_layout(&run, &workspace, index)?;
                self.checkpoint(pending, Phase::RemovingFolder)?;
                break;
            }
            let (id, member) = saved.members.iter().nth(index).ok_or_else(stale)?;
            progress(&format!("Removing checkout {id}"));
            check_cancel(cancel)?;
            let workspace = self.open_folder(&run)?;
            let present = workspace.has_entry(OsStr::new(id)).map_err(io_error)?;
            workspace.verify_location().map_err(io_error)?;
            if matches!(self.phase, Phase::Ready(_)) {
                self.verify_layout(&run, &workspace, index)?;
                self.checkpoint(pending, Phase::RemovingCheckout(index))?;
            }
            let path = self.folder.join(id);
            let result = self.remove_checkout(&run, &workspace, index, present, id, &member.branch);
            if let Err(error) = result {
                check_cancel(cancel)?;
                return Err(error.with_context(&path.display().to_string()));
            }
            self.checkpoint(pending, Phase::Ready(index + 1))?;
        }
        if self.phase == Phase::RemovingFolder {
            progress("Removing the empty workspace folder");
            check_cancel(cancel)?;
            if self.folder_present(&run)? {
                let workspace = self.open_folder(&run)?;
                self.verify_layout(&run, &workspace, self.members.len())?;
                // The kernel enforces emptiness. Never recursively remove the
                // workspace or an unexpected entry added during the operation.
                #[cfg(unix)]
                run.parent
                    .remove_owned_empty_child(self.leaf()?, &workspace)
                    .map_err(io_error)?;
                #[cfg(windows)]
                {
                    drop(workspace);
                    storage::remove_empty_directory(&self.folder, &self.workspace_identity)
                        .map_err(io_error)?;
                }
            }
            sync(&run.parent)?;
            self.verify_absence(&run)?;
            self.checkpoint(pending, Phase::Publishing)?;
        }
        progress("Removing the workspace from Bearforge");
        updated.publish_open_rechecked(
            data,
            || self.verify_absence(&run),
            || self.verify_absence(&run),
        )?;
        self.finalize(pending, cancel, progress)
    }

    fn remove_checkout(
        &self,
        run: &Run<'_>,
        workspace: &OpenDirectory,
        index: usize,
        present: bool,
        id: &str,
        branch: &str,
    ) -> Result<(), WorkspaceError> {
        let repo = Repository::open(run.registry, id, run.cancel).map_err(blocked)?;
        let path = self.folder.join(id);
        let evidence = &self.members[index];
        if present {
            // A retry is allowed only after the Git adapter has proved the
            // entire original checkout and registration are still intact.
            repo.git
                .remove_worktree(
                    &repo.bare,
                    &path,
                    branch,
                    evidence,
                    run.cancel,
                    |at_spawn| {
                        let checked = if at_spawn {
                            let remaining = run.registry.workspaces[&self.workspace_id]
                                .members
                                .keys()
                                .skip(index)
                                .map(String::as_str)
                                .collect();
                            let blockers = check_entries(workspace, &remaining, run.cancel)
                                .map_err(|e| e.to_string())?;
                            if let Some(reason) = blockers.into_iter().next() {
                                return Err(reason);
                            }
                            self.verify_binding(run, workspace)
                        } else {
                            self.verify_layout(run, workspace, index)
                        };
                        checked.map_err(|e| e.to_string())?;
                        if !repo.current() {
                            return Err(stale().to_string());
                        }
                        Ok(())
                    },
                )
                .map_err(blocked)?;
        }
        // Finish verification and sync even when Pause arrived during Git.
        repo.git
            .verify_removed(&repo.bare, &path, branch, evidence, &AtomicBool::new(false))
            .map_err(blocked)?;
        if !repo.current() || workspace.has_entry(OsStr::new(id)).map_err(io_error)? {
            return Err(stale());
        }
        sync(workspace)
    }

    fn leaf(&self) -> Result<&OsStr, WorkspaceError> {
        self.folder.file_name().ok_or_else(invalid_record)
    }

    fn folder_present(&self, run: &Run<'_>) -> Result<bool, WorkspaceError> {
        let present = run.parent.has_entry(self.leaf()?);
        run.parent.verify_location().map_err(io_error)?;
        present.map_err(io_error)
    }

    fn open_folder(&self, run: &Run<'_>) -> Result<OpenDirectory, WorkspaceError> {
        let workspace = verified_folder(&self.folder, &self.workspace_identity)?;
        let child = run.parent.open_child(self.leaf()?);
        run.parent.verify_location().map_err(io_error)?;
        if child.map_err(io_error)?.identity != workspace.identity {
            return Err(stale());
        }
        #[cfg(unix)]
        if !run.parent.owner_controls_names().map_err(io_error)?
            || !workspace.owner_controls_names().map_err(io_error)?
        {
            return Err(blocked(
                "The workspace or parent no longer protects its entries against replacement.",
            ));
        }
        Ok(workspace)
    }

    fn verify_layout(
        &self,
        run: &Run<'_>,
        workspace: &OpenDirectory,
        completed: usize,
    ) -> Result<(), WorkspaceError> {
        let blockers = layout(
            run.registry,
            run.pending.data(),
            &self.workspace_id,
            workspace,
            completed,
            run.cancel,
        )?;
        if let Some(message) = blockers.into_iter().next() {
            return Err(blocked(message));
        }
        self.verify_binding(run, workspace)
    }

    fn verify_binding(
        &self,
        run: &Run<'_>,
        workspace: &OpenDirectory,
    ) -> Result<(), WorkspaceError> {
        self.require_revision(run.pending, &self.before)?;
        run.parent.verify_location().map_err(io_error)?;
        workspace.verify_location().map_err(io_error)?;
        check_cancel(run.cancel)
    }

    fn verify_absence(&self, run: &Run<'_>) -> Result<(), WorkspaceError> {
        self.require_revision(run.pending, &self.before)?;
        if self.folder_present(run)? {
            return Err(blocked(format!(
                "The workspace path is occupied again. Preserve {} for inspection.",
                self.folder.display()
            )));
        }
        check_cancel(run.cancel)
    }

    fn finalize(
        &self,
        pending: &BoundPending<'_>,
        cancel: &AtomicBool,
        progress: &impl Fn(&str),
    ) -> Result<(), WorkspaceError> {
        progress("Finalizing workspace deletion");
        check_cancel(cancel)?;
        self.require_revision(pending, &self.after)?;
        pending.remove(&filename(&self.id))
    }
}

struct Run<'a> {
    registry: &'a Registry,
    pending: &'a BoundPending<'a>,
    parent: OpenDirectory,
    cancel: &'a AtomicBool,
}

fn sync(directory: &OpenDirectory) -> Result<(), WorkspaceError> {
    directory.verify_location().map_err(io_error)?;
    #[cfg(windows)]
    directory
        .open_flush_handle()
        .and_then(|file| file.sync_all())
        .map_err(io_error)?;
    #[cfg(unix)]
    directory.sync_entries().map_err(io_error)?;
    Ok(())
}

fn filename(id: &str) -> String {
    format!("remove-{id}.json")
}

fn invalid_record() -> WorkspaceError {
    WorkspaceError::new(
        "workspace_removal_record",
        "The workspace deletion record is invalid. Keep it for inspection.",
    )
}
