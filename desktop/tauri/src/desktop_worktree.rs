use bearforge_tauri::{
    WorktreeAddBatchOutcome, WorktreeAddBatchReview, WorktreeAddBatchSelection,
    WorktreeAddCandidates, WorktreeAddOperation, WorktreeAddOutcome, WorktreeAddReview,
    WorktreeAddSummary,
};
use serde::Serialize;
use tauri::{State, ipc::InvokeError};

use crate::{DesktopState, selection, workspace_command_error, workspace_task_error};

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

pub(crate) enum WorktreeReview {
    Single(Box<WorktreeAddReview>),
    Batch(WorktreeAddBatchReview),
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
) -> Result<ReviewedWorktree, String> {
    let generation = selection(&state.worktree_selection)?.begin();
    let store = state.store.clone();
    let review = tauri::async_runtime::spawn_blocking(move || {
        store.review_worktree_add(&workspace_id, &repository_id, &branch)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    let mut slot = selection(&state.worktree_selection)?;
    if slot.generation != generation {
        return Err("A newer worktree review is open. Review the branch again.".into());
    }
    let result = ReviewedWorktree {
        token: generation.to_string(),
        summary: review.summary().clone(),
    };
    slot.review = Some(WorktreeReview::Single(Box::new(review)));
    Ok(result)
}

#[tauri::command]
pub(crate) fn cancel_worktree_add_review(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<(), String> {
    selection(&state.worktree_selection)?.cancel(&token);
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
        selection(&state.worktree_selection)?.take_review(&token)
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
pub(crate) async fn review_worktree_add_batch(
    state: State<'_, DesktopState>,
    workspace_id: String,
    entries: Vec<WorktreeAddBatchSelection>,
) -> Result<ReviewedWorktreeBatch, InvokeError> {
    let generation = selection(&state.worktree_selection)
        .map_err(batch_review_error)?
        .begin();
    let store = state.store.clone();
    let review = tauri::async_runtime::spawn_blocking(move || {
        store.review_worktree_add_batch(&workspace_id, &entries)
    })
    .await
    .map_err(workspace_task_error)?
    .map_err(|error| {
        workspace_command_error(error.code(), error.to_string(), error.issue(), None)
    })?;
    let mut slot = selection(&state.worktree_selection).map_err(batch_review_error)?;
    if slot.generation != generation {
        return Err(batch_review_error(
            "A newer worktree review is open. Review the repositories again.",
        ));
    }
    let result = ReviewedWorktreeBatch {
        token: generation.to_string(),
        entries: review.summaries().cloned().collect(),
    };
    slot.review = Some(WorktreeReview::Batch(review));
    Ok(result)
}

#[tauri::command]
pub(crate) fn cancel_worktree_add_batch_review(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<(), InvokeError> {
    cancel_worktree_add_review(state, token).map_err(batch_review_error)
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
    let Some(WorktreeReview::Batch(review)) = selection(&state.worktree_selection)
        .map_err(batch_review_error)?
        .take_review(&token)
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
