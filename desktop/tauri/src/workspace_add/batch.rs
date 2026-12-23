use super::*;
use crate::PathIssue;
use std::collections::BTreeSet;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorktreeAddBatchSelection {
    pub repository_id: String,
    pub branch: String,
}

#[derive(Debug)]
pub struct WorktreeAddBatchReview {
    plans: Vec<Plan>,
    revision: Vec<u8>,
    data_identity: DirectoryIdentity,
}

impl WorktreeAddBatchReview {
    pub fn summaries(&self) -> impl ExactSizeIterator<Item = &WorktreeAddSummary> {
        self.plans.iter().map(|plan| &plan.summary)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeAddBatchOutcome {
    status: BatchStatus,
    entries: Vec<WorktreeAddBatchEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<BatchError>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
enum BatchStatus {
    Completed,
    Stopped,
}

#[derive(Debug, Serialize)]
struct WorktreeAddBatchEntry {
    #[serde(flatten)]
    summary: WorktreeAddSummary,
    #[serde(flatten)]
    state: EntryState,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<BatchError>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
enum EntryState {
    NotStarted,
    Completed,
    AwaitingConsent {
        id: String,
        token: String,
    },
    Pending {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        registered: Option<bool>,
    },
    Failed,
    Unverified {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        registered: Option<bool>,
    },
}

#[derive(Debug, Serialize)]
struct BatchError {
    code: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    issue: Option<PathIssue>,
}

impl From<WorkspaceError> for BatchError {
    fn from(error: WorkspaceError) -> Self {
        Self {
            code: error.code().to_owned(),
            message: error.to_string(),
            issue: error.issue().cloned(),
        }
    }
}

impl WorkspaceStore {
    pub fn review_worktree_add_batch(
        &self,
        workspace_id: &str,
        entries: &[WorktreeAddBatchSelection],
    ) -> Result<WorktreeAddBatchReview, WorkspaceError> {
        if entries.len() < 2 {
            return Err(conflict(
                "Choose at least two managed repositories for this review.",
            ));
        }
        let mut ids = BTreeSet::new();
        for entry in entries {
            if !valid_repository_id(&entry.repository_id) {
                return Err(conflict("Choose repositories registered in bare storage."));
            }
            if !ids.insert(&entry.repository_id) {
                return Err(conflict(format!(
                    "Choose repository {} only once.",
                    entry.repository_id
                )));
            }
        }
        let data = storage::open_directory(self.data_dir()).map_err(storage_error)?;
        check_pending_operations(&data.path)?;
        let (mut projected, revision) =
            Registry::read_with_revision_open_allow_uninitialized(&data)?;
        let git = find_git()?;
        let mut plans = Vec::with_capacity(entries.len());
        for entry in entries {
            let plan = review(
                &data.path,
                &projected,
                &git,
                workspace_id,
                &entry.repository_id,
                &entry.branch,
                None,
            )
            .map_err(|error| error.with_context(&entry.repository_id))?;
            projected = plan.with_membership(&projected)?;
            plans.push(plan);
        }
        data.verify_location().map_err(storage_error)?;
        Ok(WorktreeAddBatchReview {
            plans,
            revision,
            data_identity: data.identity,
        })
    }

    pub fn confirm_worktree_add_batch(
        &self,
        reviewed: WorktreeAddBatchReview,
        accept_pointers: bool,
        cancel: &AtomicBool,
        progress: impl Fn(&str),
    ) -> Result<WorktreeAddBatchOutcome, WorkspaceError> {
        check_cancel(cancel)?;
        let data = storage::open_directory(self.data_dir()).map_err(storage_error)?;
        if data.identity != reviewed.data_identity {
            return Err(conflict(
                "Bearforge application data moved or was replaced after review. Review Add worktree again.",
            ));
        }
        let _lock = Registry::lock_open(&data)?;
        check_pending_operations(&data.path)?;
        let (mut registry, revision) =
            Registry::read_with_revision_open_allow_uninitialized(&data)?;
        if reviewed.revision != revision {
            return Err(stale());
        }
        let git = find_git()?;
        let mut projected = registry.clone();
        // Resolve every reviewed row before starting the first journal. The
        // projected registry checks that the whole selection can fit.
        for plan in &reviewed.plans {
            check_cancel(cancel)?;
            let id = &plan.summary.repository_id;
            progress(&format!("Checking reviewed repository {id}"));
            check_cancel(cancel)?;
            plan.revalidate(&data.path, &projected, &git, cancel)
                .and_then(|current| current.require_pointer_consent(accept_pointers))
                .map_err(|error| error.with_context(id))?;
            projected = plan.with_membership(&projected)?;
        }

        let mut outcome = WorktreeAddBatchOutcome {
            status: BatchStatus::Stopped,
            entries: reviewed
                .summaries()
                .map(|summary| WorktreeAddBatchEntry {
                    summary: summary.clone(),
                    state: EntryState::NotStarted,
                    error: None,
                })
                .collect(),
            error: None,
        };
        let total = outcome.entries.len();
        for (index, (plan, entry)) in reviewed
            .plans
            .into_iter()
            .zip(&mut outcome.entries)
            .enumerate()
        {
            if let Err(error) = check_cancel(cancel) {
                outcome.error = Some(error.into());
                return Ok(outcome);
            }
            let report = |phase: &str| {
                progress(&format!(
                    "{} ({}/{total}) — {phase}",
                    entry.summary.repository_id,
                    index + 1
                ));
            };
            report("Rechecking before Add worktree");
            let current = (|| {
                check_cancel(cancel)?;
                let current = plan.revalidate(&data.path, &registry, &git, cancel)?;
                let (_, disk_revision) =
                    Registry::read_with_revision_open_allow_uninitialized(&data)?;
                let revision = if index == 0 {
                    &reviewed.revision
                } else {
                    &registry.encoded()?
                };
                if &disk_revision != revision {
                    return Err(stale());
                }
                check_cancel(cancel)?;
                Ok(current)
            })();
            let current = match current {
                Ok(current) => current,
                Err(error) => {
                    if error.code() == "worktree_add_cancelled" {
                        outcome.error = Some(error.into());
                    } else {
                        entry.state = EntryState::Failed;
                        entry.error = Some(error.into());
                    }
                    return Ok(outcome);
                }
            };
            let mut record = current.into_record(accept_pointers);
            match record
                .save_initial_open(&data)
                .and_then(|()| execute(&data, &mut registry, &git, &mut record, cancel, &report))
            {
                Ok(WorktreeAddOutcome::Completed) => entry.state = EntryState::Completed,
                Ok(WorktreeAddOutcome::AwaitingConsent { id, token, summary }) => {
                    entry.summary = *summary;
                    entry.state = EntryState::AwaitingConsent { id, token };
                    return Ok(outcome);
                }
                Ok(WorktreeAddOutcome::Declined) => {
                    unreachable!("Add execution never declines consent")
                }
                Err(error) => {
                    entry.record_failure(&data, &record, error);
                    return Ok(outcome);
                }
            }
        }
        outcome.status = BatchStatus::Completed;
        Ok(outcome)
    }
}

impl WorktreeAddBatchEntry {
    fn record_failure(&mut self, data: &OpenDirectory, record: &Record, error: WorkspaceError) {
        let s = &self.summary;
        let registered = Registry::read_with_revision_open(data)
            .ok()
            .map(|(registry, _)| {
                registry
                    .workspaces
                    .get(&s.workspace_id)
                    .and_then(|workspace| workspace.members.get(&s.repository_id))
                    .is_some_and(|member| member.branch == s.branch)
            });
        let id = record.id.clone();
        self.state = match record.is_pending(data) {
            Ok(true) => EntryState::Pending { id, registered },
            Ok(false) if registered == Some(false) && error.code() != "operation_sync" => {
                EntryState::Failed
            }
            _ => EntryState::Unverified { id, registered },
        };
        self.error = Some(error.into());
    }
}

impl Plan {
    fn with_membership(&self, registry: &Registry) -> Result<Registry, WorkspaceError> {
        let s = &self.summary;
        registry_with_member(
            registry,
            &s.workspace_id,
            &s.repository_id,
            &self.origin,
            &self.bare_identity,
            &s.branch,
        )
    }
}
