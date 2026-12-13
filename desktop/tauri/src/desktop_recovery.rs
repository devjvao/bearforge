use std::sync::{
    Arc, MutexGuard,
    atomic::{AtomicBool, Ordering},
};

use bearforge_tauri::{
    CheckoutRecoveryReview, RecoveryBackupReview, RecoveryOperation, RecoveryOperationKind,
    WorkspaceRelocationReview,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State, ipc::InvokeError};
use tauri_plugin_dialog::DialogExt;

use crate::{DesktopState, desktop_requests::RequestSlot, select_folder, workspace_read_error};

const BACKUP_CANCELED: &str = "The backup review was canceled.";
const REPAIR_CANCELED: &str = "The recovery review was canceled or replaced.";

enum RepairReview {
    Relocate(WorkspaceRelocationReview),
    Recreate(CheckoutRecoveryReview),
}

#[derive(Default)]
pub(crate) struct RepairRequests {
    requests: RequestSlot,
    review: Option<(String, RepairReview)>,
}

fn repair_requests(state: &DesktopState) -> Result<MutexGuard<'_, RepairRequests>, String> {
    state
        .repair_requests
        .lock()
        .map_err(|_| "Could not access the current recovery review.".into())
}

#[tauri::command]
pub(crate) fn begin_recovery_review(state: State<'_, DesktopState>) -> Result<String, String> {
    let mut repair = repair_requests(&state)?;
    repair.review = None;
    Ok(repair.requests.begin())
}

#[tauri::command]
pub(crate) fn cancel_recovery_review_request(
    state: State<'_, DesktopState>,
    request_id: String,
) -> Result<(), String> {
    let mut repair = repair_requests(&state)?;
    repair.requests.finish(&request_id);
    if repair
        .review
        .as_ref()
        .is_some_and(|(id, _)| id == &request_id)
    {
        repair.review = None;
    }
    Ok(())
}

fn claim_repair(state: &DesktopState, id: &str) -> Result<Arc<AtomicBool>, InvokeError> {
    repair_requests(state)?
        .requests
        .claim(id)
        .ok_or_else(|| REPAIR_CANCELED.into())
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
    request_id: String,
    result: Result<Option<RepairReview>, InvokeError>,
) -> Result<Option<RepairChoice>, InvokeError> {
    let mut slot = repair_requests(state)?;
    if !slot.requests.is_current(&request_id) {
        return Err(REPAIR_CANCELED.into());
    }
    slot.requests.finish(&request_id);
    let Some(review) = result? else {
        return Ok(None);
    };
    let (summary, can_confirm) = match &review {
        RepairReview::Relocate(review) => (serde_json::to_value(review), review.can_confirm()),
        RepairReview::Recreate(review) => {
            (serde_json::to_value(review.summary()), review.can_confirm())
        }
    };
    let mut summary = summary.map_err(|_| "Could not display the recovery review.")?;
    summary["canConfirm"] = can_confirm.into();
    let token = can_confirm.then(|| request_id.clone());
    if can_confirm {
        slot.review = Some((request_id, review));
    }
    Ok(Some(RepairChoice {
        review: summary,
        token,
    }))
}

#[tauri::command]
pub(crate) async fn choose_workspace_relocation(
    app: AppHandle,
    state: State<'_, DesktopState>,
    workspace_id: String,
    request_id: String,
) -> Result<Option<RepairChoice>, InvokeError> {
    let cancel = claim_repair(&state, &request_id)?;
    let store = state.store.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        check_review_cancel(&cancel, REPAIR_CANCELED)?;
        let selected = select_folder(&app, "Locate the original workspace folder")?;
        check_review_cancel(&cancel, REPAIR_CANCELED)?;
        selected
            .map(|folder| {
                store
                    .review_workspace_relocation_cancellable(&workspace_id, &folder, &cancel)
                    .map(RepairReview::Relocate)
                    .map_err(workspace_read_error)
            })
            .transpose()
    })
    .await
    .map_err(|error| error.to_string().into())
    .and_then(|result| result);
    resolve_review(&state, request_id, result)
}

#[tauri::command]
pub(crate) async fn review_missing_checkout(
    state: State<'_, DesktopState>,
    workspace_id: String,
    repository_id: String,
    request_id: String,
) -> Result<RepairChoice, InvokeError> {
    let cancel = claim_repair(&state, &request_id)?;
    let store = state.store.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        store
            .review_checkout_recovery_cancellable(&workspace_id, &repository_id, &cancel)
            .map(|review| Some(RepairReview::Recreate(review)))
            .map_err(workspace_read_error)
    })
    .await
    .map_err(|error| error.to_string().into())
    .and_then(|result| result);
    resolve_review(&state, request_id, result)?.ok_or_else(|| REPAIR_CANCELED.into())
}

#[tauri::command]
pub(crate) fn cancel_recovery_review(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<(), String> {
    let mut repair = repair_requests(&state)?;
    if repair.review.as_ref().is_some_and(|(id, _)| id == &token) {
        repair.review = None;
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn confirm_recovery_repair(
    state: State<'_, DesktopState>,
    token: String,
    request_id: String,
) -> Result<(), InvokeError> {
    let run = state.operations.start(request_id)?;
    let review = {
        let mut repair = repair_requests(&state)?;
        if !repair.review.as_ref().is_some_and(|(id, _)| id == &token) {
            return Err("Review the recovery repair again before confirming.".into());
        }
        repair.review.take().expect("matching review").1
    };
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

fn check_review_cancel(cancel: &AtomicBool, message: &str) -> Result<(), InvokeError> {
    if cancel.load(Ordering::Acquire) {
        return Err(message.into());
    }
    Ok(())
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
        .claim(&request_id)
        .ok_or(BACKUP_CANCELED)?;
    let store = state.store.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        check_review_cancel(&cancel, BACKUP_CANCELED)?;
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
        check_review_cancel(&cancel, BACKUP_CANCELED)?;
        let Some(path) = path else {
            return Ok(None);
        };
        if path.to_str().is_none() {
            return Err(
                "Choose the backup from a path with a UTF-8 name so its location can be displayed."
                    .into(),
            );
        }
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
    if !requests.is_current(&request_id) {
        return Err(BACKUP_CANCELED.into());
    }
    requests.finish(&request_id);
    result?
}
