use std::sync::{MutexGuard, atomic::Ordering};

use bearforge_tauri::{
    CheckoutRecoveryReview, RecoveryBackupReview, RecoveryOperation, RecoveryOperationKind,
    WorkspaceRelocationReview,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State, ipc::InvokeError};
use tauri_plugin_dialog::DialogExt;

use crate::{
    DesktopState, desktop_requests::RequestSlot, select_folder, selection, workspace_read_error,
};

const BACKUP_CANCELED: &str = "The backup review was canceled.";

pub(crate) enum RepairReview {
    Relocate(WorkspaceRelocationReview),
    Recreate(CheckoutRecoveryReview),
}

#[derive(Serialize)]
pub(crate) struct RepairChoice {
    #[serde(flatten)]
    review: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
}

fn resolve_review(
    state: &DesktopState,
    generation: u64,
    review: RepairReview,
) -> Result<RepairChoice, InvokeError> {
    let (summary, can_confirm) = match &review {
        RepairReview::Relocate(review) => (serde_json::to_value(review), review.can_confirm()),
        RepairReview::Recreate(review) => {
            (serde_json::to_value(review.summary()), review.can_confirm())
        }
    };
    let mut summary = summary.map_err(|_| "Could not display the recovery review.")?;
    summary["canConfirm"] = can_confirm.into();
    let mut slot = selection(&state.repair_selection)?;
    if slot.generation != generation {
        return Err("The recovery review was replaced. Review the repair again.".into());
    }
    if can_confirm {
        slot.review = Some(review);
    }
    Ok(RepairChoice {
        review: summary,
        token: can_confirm.then(|| generation.to_string()),
    })
}

#[tauri::command]
pub(crate) async fn choose_workspace_relocation(
    app: AppHandle,
    state: State<'_, DesktopState>,
    workspace_id: String,
) -> Result<Option<RepairChoice>, InvokeError> {
    let generation = selection(&state.repair_selection)?.begin();
    let store = state.store.clone();
    let review = tauri::async_runtime::spawn_blocking(move || {
        select_folder(&app, "Locate the original workspace folder")?
            .map(|folder| {
                store
                    .review_workspace_relocation(&workspace_id, &folder)
                    .map_err(workspace_read_error)
            })
            .transpose()
    })
    .await
    .map_err(|error| error.to_string())??;
    review
        .map(|review| resolve_review(&state, generation, RepairReview::Relocate(review)))
        .transpose()
}

#[tauri::command]
pub(crate) async fn review_missing_checkout(
    state: State<'_, DesktopState>,
    workspace_id: String,
    repository_id: String,
) -> Result<RepairChoice, InvokeError> {
    let generation = selection(&state.repair_selection)?.begin();
    let store = state.store.clone();
    let review = tauri::async_runtime::spawn_blocking(move || {
        store
            .review_checkout_recovery(&workspace_id, &repository_id)
            .map_err(workspace_read_error)
    })
    .await
    .map_err(|error| error.to_string())??;
    resolve_review(&state, generation, RepairReview::Recreate(review))
}

#[tauri::command]
pub(crate) fn cancel_recovery_review(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<(), String> {
    selection(&state.repair_selection)?.cancel(&token);
    Ok(())
}

#[tauri::command]
pub(crate) async fn confirm_recovery_repair(
    state: State<'_, DesktopState>,
    token: String,
    request_id: String,
) -> Result<(), InvokeError> {
    let run = state.operations.start(request_id)?;
    let review = selection(&state.repair_selection)?
        .take_review(&token)
        .ok_or("Review the recovery repair again before confirming.")?;
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let progress = |phase: &str| run.report(phase);
        match review {
            RepairReview::Relocate(review) => {
                store.confirm_workspace_relocation(review, run.cancelled(), progress)
            }
            RepairReview::Recreate(review) => {
                store.confirm_checkout_recovery(review, run.cancelled(), progress)
            }
        }
        .map_err(workspace_read_error)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn list_recovery_operations(
    state: State<'_, DesktopState>,
) -> Result<Vec<RecoveryOperation>, InvokeError> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut operations = store
            .list_workspace_relocations()
            .map_err(workspace_read_error)?;
        operations.extend(
            store
                .list_checkout_recoveries()
                .map_err(workspace_read_error)?,
        );
        Ok(operations)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(crate) async fn resume_recovery_repair(
    state: State<'_, DesktopState>,
    kind: RecoveryOperationKind,
    id: String,
    request_id: String,
) -> Result<(), InvokeError> {
    let run = state.operations.start(request_id)?;
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let progress = |phase: &str| run.report(phase);
        match kind {
            RecoveryOperationKind::Relocate => {
                store.resume_workspace_relocation(&id, run.cancelled(), progress)
            }
            RecoveryOperationKind::Recreate => {
                store.resume_checkout_recovery(&id, run.cancelled(), progress)
            }
        }
        .map_err(workspace_read_error)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BackupScope {
    Repository,
    Storage,
    Registry,
}

fn backup_requests(state: &DesktopState) -> Result<MutexGuard<'_, RequestSlot>, String> {
    state
        .backup_requests
        .lock()
        .map_err(|_| "Could not access the current backup review.".into())
}

#[tauri::command]
pub(crate) fn begin_recovery_backup_review(
    state: State<'_, DesktopState>,
) -> Result<String, String> {
    Ok(backup_requests(&state)?.begin())
}

#[tauri::command]
pub(crate) fn cancel_recovery_backup_review(
    state: State<'_, DesktopState>,
    request_id: String,
) -> Result<(), String> {
    backup_requests(&state)?.finish(&request_id);
    Ok(())
}

#[tauri::command]
pub(crate) async fn choose_recovery_backup(
    app: AppHandle,
    state: State<'_, DesktopState>,
    scope: BackupScope,
    repository_id: Option<String>,
    request_id: String,
) -> Result<Option<RecoveryBackupReview>, InvokeError> {
    let cancel = backup_requests(&state)?
        .token(&request_id)
        .ok_or(BACKUP_CANCELED)?;
    let store = state.store.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        if cancel.load(Ordering::Acquire) {
            return Err(BACKUP_CANCELED.into());
        }
        let path = match scope {
            BackupScope::Repository => select_folder(&app, "Choose a bare repository backup")?,
            BackupScope::Storage => select_folder(&app, "Choose a bare storage backup")?,
            BackupScope::Registry => app
                .dialog()
                .file()
                .set_title("Choose a workspace registry backup")
                .blocking_pick_file()
                .map(|path| {
                    path.into_path()
                        .map_err(|_| "The selected backup has no local path.")
                })
                .transpose()?,
        };
        if cancel.load(Ordering::Acquire) {
            return Err(BACKUP_CANCELED.into());
        }
        let Some(path) = path else {
            return Ok(None);
        };
        match scope {
            BackupScope::Repository => store.review_repository_backup_with_cancel(
                repository_id
                    .as_deref()
                    .ok_or("Choose a saved repository first.")?,
                &path,
                &cancel,
            ),
            BackupScope::Storage => store.review_storage_backup_with_cancel(&path, &cancel),
            BackupScope::Registry => store.review_registry_backup_with_cancel(&path, &cancel),
        }
        .map(Some)
        .map_err(workspace_read_error)
    })
    .await
    .map_err(|error| error.to_string());
    let mut requests = backup_requests(&state)?;
    if requests.token(&request_id).is_none() {
        return Err(BACKUP_CANCELED.into());
    }
    requests.finish(&request_id);
    result?
}
