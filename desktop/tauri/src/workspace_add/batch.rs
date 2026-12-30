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
    pub status: WorktreeAddBatchStatus,
    pub entries: Vec<WorktreeAddBatchEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<WorktreeAddBatchError>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum WorktreeAddBatchStatus {
    Completed,
    Stopped,
}

#[derive(Debug, Serialize)]
pub struct WorktreeAddBatchEntry {
    #[serde(flatten)]
    pub summary: WorktreeAddSummary,
    #[serde(flatten)]
    pub state: WorktreeAddBatchEntryState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<WorktreeAddBatchError>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum WorktreeAddBatchEntryState {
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
        #[serde(rename = "canResume")]
        can_resume: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        registered: Option<bool>,
    },
}

#[derive(Debug, Serialize)]
pub struct WorktreeAddBatchError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<PathIssue>,
}

impl From<WorkspaceError> for WorktreeAddBatchError {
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
        self.review_worktree_add_batch_cancellable(workspace_id, entries, &AtomicBool::new(false))
    }

    pub fn review_worktree_add_batch_cancellable(
        &self,
        workspace_id: &str,
        entries: &[WorktreeAddBatchSelection],
        cancel: &AtomicBool,
    ) -> Result<WorktreeAddBatchReview, WorkspaceError> {
        self.review_worktree_add_batch_with_mode(workspace_id, entries, false, cancel)
    }

    pub fn review_worktree_add_batch_with_mode(
        &self,
        workspace_id: &str,
        entries: &[WorktreeAddBatchSelection],
        offline: bool,
        cancel: &AtomicBool,
    ) -> Result<WorktreeAddBatchReview, WorkspaceError> {
        check_cancel(cancel)?;
        if entries.len() < 2 {
            return Err(conflict(
                "Choose at least two managed repositories for this review.",
            ));
        }
        let mut ids = BTreeSet::new();
        for entry in entries {
            check_cancel(cancel)?;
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
        let catalog = AddRegistry::read(&data)?;
        let git = find_git()?;
        let mut plans = Vec::with_capacity(entries.len());
        for entry in entries {
            let plan = review(
                &data.path,
                &catalog.registry,
                &git,
                workspace_id,
                &entry.repository_id,
                &entry.branch,
                ReviewChecks {
                    expected: None,
                    cancel,
                    origin: if offline {
                        OriginReview::Offline
                    } else {
                        OriginReview::Advertise
                    },
                },
            )
            .map_err(|error| error.with_context(&entry.repository_id))?;
            plans.push(plan);
        }
        check_membership_capacity(&catalog.registry, &plans)?;
        check_cancel(cancel)?;
        data.verify_location().map_err(storage_error)?;
        Ok(WorktreeAddBatchReview {
            plans,
            revision: catalog.revision,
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
        check_pending_operations(&data.path)?;
        let mut catalog = AddRegistry::read(&data)?;
        if reviewed.revision != catalog.revision {
            return Err(stale());
        }
        let git = find_git()?;
        // Resolve every reviewed row before starting the first journal. The
        // projected registry checks that the whole selection can fit.
        for plan in &reviewed.plans {
            check_cancel(cancel)?;
            let id = &plan.summary.repository_id;
            progress(&format!("Checking reviewed repository {id}"));
            check_cancel(cancel)?;
            plan.revalidate(
                &data.path,
                &catalog.registry,
                &git,
                cancel,
                OriginReview::Advertise,
            )
            .and_then(|current| current.require_pointer_consent(accept_pointers))
            .map_err(|error| error.with_context(id))?;
        }
        check_membership_capacity(&catalog.registry, &reviewed.plans)?;
        check_cancel(cancel)?;
        let _lock = Registry::lock_open(&data)?;
        check_pending_operations(&data.path)?;
        require_registry_revision(&data, &catalog.revision)?;

        let mut outcome = WorktreeAddBatchOutcome {
            status: WorktreeAddBatchStatus::Stopped,
            entries: reviewed
                .summaries()
                .map(|summary| WorktreeAddBatchEntry {
                    summary: summary.clone(),
                    state: WorktreeAddBatchEntryState::NotStarted,
                    error: None,
                })
                .collect(),
            error: None,
        };
        let mut pending = None;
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
            let current = (|| -> Result<Plan, WorkspaceError> {
                check_cancel(cancel)?;
                let current = plan.revalidate(
                    &data.path,
                    &catalog.registry,
                    &git,
                    cancel,
                    OriginReview::RecheckDuringApply,
                )?;
                require_registry_revision(&data, &catalog.revision)?;
                check_cancel(cancel)?;
                Ok(current)
            })();
            let current = match current {
                Ok(current) => current,
                Err(error) => {
                    if error.code() == "worktree_add_cancelled" {
                        outcome.error = Some(error.into());
                    } else {
                        entry.state = WorktreeAddBatchEntryState::Failed;
                        entry.error = Some(error.into());
                    }
                    return Ok(outcome);
                }
            };
            if pending.is_none() {
                match BoundPending::create(&data) {
                    Ok(journal) => pending = Some(journal),
                    Err(error) => {
                        entry.state = WorktreeAddBatchEntryState::Failed;
                        entry.error = Some(error.into());
                        return Ok(outcome);
                    }
                }
            }
            let journal = pending
                .as_ref()
                .expect("The operation directory was opened");
            let mut record = current.into_record(accept_pointers);
            match record
                .save_initial(journal)
                .and_then(|()| execute(journal, &mut catalog, &git, &mut record, cancel, &report))
            {
                Ok(WorktreeAddOutcome::Completed) => {
                    entry.state = WorktreeAddBatchEntryState::Completed
                }
                Ok(WorktreeAddOutcome::AwaitingConsent { id, token, summary }) => {
                    entry.summary = *summary;
                    entry.state = WorktreeAddBatchEntryState::AwaitingConsent { id, token };
                    return Ok(outcome);
                }
                Ok(WorktreeAddOutcome::Declined) => {
                    unreachable!("Add execution never declines consent")
                }
                Err(error) => {
                    entry.record_failure(journal, &record, error);
                    return Ok(outcome);
                }
            }
        }
        outcome.status = WorktreeAddBatchStatus::Completed;
        Ok(outcome)
    }
}

impl WorktreeAddBatchEntry {
    fn record_failure(
        &mut self,
        pending: &BoundPending<'_>,
        record: &Record,
        error: WorkspaceError,
    ) {
        let registered = Registry::read_with_revision_open(pending.data())
            .ok()
            .and_then(|(registry, _)| record.registration(&registry));
        let id = record.id.clone();
        self.state = match record.is_pending(pending) {
            Ok(true) => WorktreeAddBatchEntryState::Pending { id, registered },
            Ok(false)
                if registered == Some(false)
                    && record.no_checkout()
                    && error.code() != "operation_sync" =>
            {
                WorktreeAddBatchEntryState::Failed
            }
            _ => WorktreeAddBatchEntryState::Unverified {
                id,
                can_resume: false,
                registered,
            },
        };
        self.error = Some(error.into());
    }
}
