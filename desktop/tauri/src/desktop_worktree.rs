use bearforge_tauri::{
    WorktreeAddBatchOutcome, WorktreeAddBatchReview, WorktreeAddBatchSelection,
    WorktreeAddCandidates, WorktreeAddOperation, WorktreeAddOutcome, WorktreeAddReview,
    WorktreeAddSummary,
};
use serde::Serialize;
use std::sync::MutexGuard;
use tauri::{State, ipc::InvokeError};

use crate::{
    DesktopState, FolderSelection, desktop_requests::RequestSlot, workspace_command_error,
    workspace_task_error,
};

#[tauri::command]
pub(crate) async fn list_worktree_add_candidates(
    state: State<'_, DesktopState>,
    workspace_id: String,
) -> Result<WorktreeAddCandidates, InvokeError> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store
            .list_worktree_add_candidates(&workspace_id)
            .map_err(|error| {
                workspace_command_error(error.code(), error.to_string(), error.issue(), None)
            })
    })
    .await
    .map_err(workspace_task_error)?
}

enum WorktreeReview {
    Single(Box<WorktreeAddReview>),
    Batch(WorktreeAddBatchReview),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewKind {
    Single,
    Batch,
}

impl WorktreeReview {
    fn kind(&self) -> ReviewKind {
        match self {
            Self::Single(_) => ReviewKind::Single,
            Self::Batch(_) => ReviewKind::Batch,
        }
    }
}

#[derive(Default)]
pub(crate) struct WorktreeSelection {
    selection: FolderSelection<WorktreeReview>,
    batch_requests: RequestSlot,
}

impl WorktreeSelection {
    fn begin_single(&mut self) -> u64 {
        self.batch_requests.cancel_current();
        self.selection.begin()
    }

    fn begin_batch(&mut self) -> String {
        self.selection.begin();
        self.batch_requests.begin()
    }

    fn take_review(&mut self, token: &str, kind: ReviewKind) -> Option<WorktreeReview> {
        if self.selection.review.as_ref()?.kind() != kind {
            return None;
        }
        self.selection.take_review(token)
    }
}

fn worktree_selection(state: &DesktopState) -> Result<MutexGuard<'_, WorktreeSelection>, String> {
    state
        .worktree_selection
        .lock()
        .map_err(|_| "Could not read the current worktree review.".to_owned())
}

#[derive(Serialize)]
pub(crate) struct ReviewedWorktree {
    token: String,
    #[serde(flatten)]
    summary: WorktreeAddSummary,
}

#[tauri::command]
pub(crate) async fn review_worktree_add(
    state: State<'_, DesktopState>,
    workspace_id: String,
    repository_id: String,
    branch: String,
    offline: Option<bool>,
) -> Result<ReviewedWorktree, String> {
    let generation = worktree_selection(&state)?.begin_single();
    let store = state.store.clone();
    let review = tauri::async_runtime::spawn_blocking(move || {
        store.review_worktree_add_with_mode(
            &workspace_id,
            &repository_id,
            &branch,
            offline.unwrap_or(false),
            &std::sync::atomic::AtomicBool::new(false),
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    let result = ReviewedWorktree {
        token: generation.to_string(),
        summary: review.summary().clone(),
    };
    let mut slot = worktree_selection(&state)?;
    if slot.selection.generation != generation {
        return Err("A newer worktree review is open. Review the branch again.".into());
    }
    slot.selection.review = Some(WorktreeReview::Single(Box::new(review)));
    Ok(result)
}

#[tauri::command]
pub(crate) fn cancel_worktree_add_review(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<(), String> {
    worktree_selection(&state)?.take_review(&token, ReviewKind::Single);
    Ok(())
}

#[tauri::command]
pub(crate) async fn confirm_worktree_add(
    state: State<'_, DesktopState>,
    token: String,
    accept_pointers: Option<bool>,
    request_id: String,
) -> Result<WorktreeAddOutcome, String> {
    let run = state.operations.start(request_id)?;
    let Some(WorktreeReview::Single(review)) =
        worktree_selection(&state)?.take_review(&token, ReviewKind::Single)
    else {
        return Err("Review the workspace, repository and branch again.".into());
    };
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.confirm_worktree_add_with_consent(
            *review,
            accept_pointers == Some(true),
            run.cancelled(),
            |phase| run.report(phase),
        )
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[derive(Serialize)]
pub(crate) struct ReviewedWorktreeBatch {
    token: String,
    entries: Vec<WorktreeAddSummary>,
}

fn batch_review_error(message: impl Into<String>) -> InvokeError {
    workspace_command_error("worktree_add_review", message.into(), None, None)
}

#[tauri::command]
pub(crate) fn begin_worktree_add_batch_review(
    state: State<'_, DesktopState>,
) -> Result<String, InvokeError> {
    Ok(worktree_selection(&state)
        .map_err(batch_review_error)?
        .begin_batch())
}

#[tauri::command]
pub(crate) fn cancel_worktree_add_batch_request(
    state: State<'_, DesktopState>,
    request_id: String,
) -> Result<(), InvokeError> {
    worktree_selection(&state)
        .map_err(batch_review_error)?
        .batch_requests
        .finish(&request_id);
    Ok(())
}

#[tauri::command]
pub(crate) async fn review_worktree_add_batch(
    state: State<'_, DesktopState>,
    workspace_id: String,
    entries: Vec<WorktreeAddBatchSelection>,
    request_id: String,
    offline: Option<bool>,
) -> Result<ReviewedWorktreeBatch, InvokeError> {
    let (generation, cancel) = {
        let mut slot = worktree_selection(&state).map_err(batch_review_error)?;
        let cancel = slot.batch_requests.claim(&request_id).ok_or_else(|| {
            batch_review_error("This worktree review is no longer active. Start a new review.")
        })?;
        (slot.selection.generation, cancel)
    };
    let store = state.store.clone();
    let reviewed = tauri::async_runtime::spawn_blocking(move || {
        let review = store.review_worktree_add_batch_with_mode(
            &workspace_id,
            &entries,
            offline.unwrap_or(false),
            &cancel,
        )?;
        let result = ReviewedWorktreeBatch {
            token: generation.to_string(),
            entries: review.summaries().cloned().collect(),
        };
        Ok::<_, bearforge_tauri::WorkspaceError>((review, result))
    })
    .await;
    let mut slot = worktree_selection(&state).map_err(batch_review_error)?;
    if !slot.batch_requests.is_current(&request_id) {
        return Err(batch_review_error(
            "This worktree review is no longer active. Start a new review.",
        ));
    }
    slot.batch_requests.finish(&request_id);
    let (review, result) = reviewed.map_err(workspace_task_error)?.map_err(|error| {
        workspace_command_error(error.code(), error.to_string(), error.issue(), None)
    })?;
    slot.selection.review = Some(WorktreeReview::Batch(review));
    Ok(result)
}

#[tauri::command]
pub(crate) fn cancel_worktree_add_batch_review(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<(), InvokeError> {
    worktree_selection(&state)
        .map_err(batch_review_error)?
        .take_review(&token, ReviewKind::Batch);
    Ok(())
}

#[tauri::command]
pub(crate) async fn confirm_worktree_add_batch(
    state: State<'_, DesktopState>,
    token: String,
    accept_pointers: Option<bool>,
    request_id: String,
) -> Result<WorktreeAddBatchOutcome, InvokeError> {
    let run = state
        .operations
        .start(request_id)
        .map_err(batch_review_error)?;
    let Some(WorktreeReview::Batch(review)) = worktree_selection(&state)
        .map_err(batch_review_error)?
        .take_review(&token, ReviewKind::Batch)
    else {
        return Err(batch_review_error(
            "Review the workspace, repositories and branches again.",
        ));
    };
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.confirm_worktree_add_batch(
            review,
            accept_pointers == Some(true),
            run.cancelled(),
            |phase| run.report(phase),
        )
    })
    .await
    .map_err(workspace_task_error)?
    .map_err(|error| workspace_command_error(error.code(), error.to_string(), error.issue(), None))
}

#[tauri::command]
pub(crate) async fn list_worktree_add_operations(
    state: State<'_, DesktopState>,
) -> Result<Vec<WorktreeAddOperation>, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.list_worktree_add_operations())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn resume_worktree_add(
    state: State<'_, DesktopState>,
    id: String,
    request_id: String,
) -> Result<WorktreeAddOutcome, String> {
    let run = state.operations.start(request_id)?;
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.resume_worktree_add(&id, run.cancelled(), |phase| run.report(phase))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn decide_worktree_pointers(
    state: State<'_, DesktopState>,
    id: String,
    token: String,
    accept: bool,
    request_id: String,
) -> Result<WorktreeAddOutcome, String> {
    let run = state.operations.start(request_id)?;
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.decide_worktree_pointers(&id, &token, accept, run.cancelled(), |phase| {
            run.report(phase)
        })
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn later_worktree_reviews_cancel_only_their_predecessors() {
        let mut slot = WorktreeSelection::default();
        let first = slot.begin_batch();
        let first_flag = slot.batch_requests.claim(&first).unwrap();
        let second = slot.begin_batch();
        assert!(first_flag.load(Ordering::Acquire));

        slot.batch_requests.finish(&first);
        let second_flag = slot.batch_requests.claim(&second).unwrap();
        assert!(!second_flag.load(Ordering::Acquire));

        slot.begin_single();
        assert!(second_flag.load(Ordering::Acquire));
        let abandoned = slot.begin_batch();
        slot.batch_requests.finish(&abandoned);
        assert!(slot.batch_requests.claim(&abandoned).is_none());
    }
}
