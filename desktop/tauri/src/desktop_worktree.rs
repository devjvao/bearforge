use bearforge_tauri::{WorktreeAddOperation, WorktreeAddSummary};
use serde::Serialize;
use tauri::State;

use crate::{DesktopState, selection};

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
    slot.review = Some(review);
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
    request_id: String,
) -> Result<(), String> {
    let run = state.operations.start(request_id)?;
    let review = selection(&state.worktree_selection)?
        .take_review(&token)
        .ok_or("Review the workspace, repository and branch again.")?;
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.confirm_worktree_add(review, run.cancelled(), |phase| run.report(phase))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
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
) -> Result<(), String> {
    let run = state.operations.start(request_id)?;
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.resume_worktree_add(&id, run.cancelled(), |phase| run.report(phase))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}
