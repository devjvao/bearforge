use std::path::PathBuf;

use bearforge_tauri::{CloneOperation, CloneReview, CloneSourceKind, HttpsCloneOutcome};
use serde::Serialize;
use tauri::{AppHandle, State};

use crate::{DesktopState, select_folder, selection};

#[derive(Serialize)]
pub(crate) struct ReviewedArchive {
    token: String,
    #[serde(flatten)]
    details: bearforge_tauri::OperationArchiveSummary,
}

#[tauri::command]
pub(crate) async fn review_operation_archive(
    state: State<'_, DesktopState>,
    kind: bearforge_tauri::ArchiveKind,
    id: String,
) -> Result<ReviewedArchive, String> {
    let generation = selection(&state.archive_selection)?.begin();
    let store = state.store.clone();
    let review =
        tauri::async_runtime::spawn_blocking(move || store.review_operation_archive(kind, &id))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
    let mut slot = selection(&state.archive_selection)?;
    if slot.generation != generation {
        return Err("A newer archive review is open.".into());
    }
    let result = ReviewedArchive {
        token: generation.to_string(),
        details: review.summary().clone(),
    };
    slot.review = Some(review);
    Ok(result)
}

#[tauri::command]
pub(crate) fn cancel_operation_archive(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<(), String> {
    selection(&state.archive_selection)?.cancel(&token);
    Ok(())
}

#[tauri::command]
pub(crate) async fn confirm_operation_archive(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<PathBuf, String> {
    let run = state.operations.start(format!("archive-{token}"))?;
    let review = selection(&state.archive_selection)?
        .take_review(&token)
        .ok_or("Review the pending operation again before archiving.")?;
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _run = run;
        store.confirm_operation_archive(review)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[derive(Serialize)]
pub(crate) struct ReviewedAbandon {
    token: String,
    #[serde(flatten)]
    details: bearforge_tauri::CloneAbandonDetails,
}

#[tauri::command]
pub(crate) async fn review_clone_abandon(
    state: State<'_, DesktopState>,
    id: String,
) -> Result<ReviewedAbandon, String> {
    let generation = selection(&state.abandon_selection)?.begin();
    let store = state.store.clone();
    let review = tauri::async_runtime::spawn_blocking(move || store.review_clone_abandon(&id))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let mut slot = selection(&state.abandon_selection)?;
    if slot.generation != generation {
        return Err("A newer clone review is open.".into());
    }
    let result = ReviewedAbandon {
        token: generation.to_string(),
        details: review.details(),
    };
    slot.review = Some(review);
    Ok(result)
}

#[tauri::command]
pub(crate) fn cancel_clone_abandon(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<(), String> {
    selection(&state.abandon_selection)?.cancel(&token);
    Ok(())
}

#[tauri::command]
pub(crate) async fn confirm_clone_abandon(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<Vec<PathBuf>, String> {
    let run = state.operations.start(format!("abandon-{token}"))?;
    let review = selection(&state.abandon_selection)?
        .take_review(&token)
        .ok_or("Review the pending clone again before abandoning it.")?;
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _run = run;
        store.confirm_clone_abandon(review)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReviewedClone {
    token: String,
    rebuild: bool,
    repository_id: String,
    source: String,
    source_kind: CloneSourceKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    connection_id: Option<String>,
    destination: PathBuf,
}

#[tauri::command]
pub(crate) async fn choose_clone_source(app: AppHandle) -> Result<Option<PathBuf>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        select_folder(&app, "Choose a local Git repository")
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn review_repository_clone(
    state: State<'_, DesktopState>,
    source: String,
    source_kind: Option<CloneSourceKind>,
    connection_id: Option<String>,
    repository_id: String,
) -> Result<ReviewedClone, String> {
    let generation = selection(&state.clone_selection)?.begin();
    let store = state.store.clone();
    let review: CloneReview = tauri::async_runtime::spawn_blocking(move || {
        match (source_kind.unwrap_or(CloneSourceKind::Local), connection_id) {
            (CloneSourceKind::Remote, Some(id)) => {
                store.review_connected_clone(&source, &repository_id, &id)
            }
            (CloneSourceKind::Remote, None) => store.review_remote_clone(&source, &repository_id),
            (CloneSourceKind::Local, Some(_)) => Err(bearforge_tauri::WorkspaceError::new(
                "clone_conflict",
                "A saved Git connection requires an HTTPS repository URL.",
            )),
            (CloneSourceKind::Local, None) => {
                store.review_clone(std::path::Path::new(&source), &repository_id)
            }
        }
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    finish_clone_review(&state, generation, review)
}

#[tauri::command]
pub(crate) async fn review_repository_rebuild(
    state: State<'_, DesktopState>,
    repository_id: String,
) -> Result<ReviewedClone, String> {
    let generation = selection(&state.clone_selection)?.begin();
    let store = state.store.clone();
    let review = tauri::async_runtime::spawn_blocking(move || {
        store.review_repository_rebuild(&repository_id)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    finish_clone_review(&state, generation, review)
}

fn finish_clone_review(
    state: &DesktopState,
    generation: u64,
    review: CloneReview,
) -> Result<ReviewedClone, String> {
    let mut slot = selection(&state.clone_selection)?;
    if slot.generation != generation {
        return Err("A newer clone review is open. Review the repository again.".into());
    }
    let result = ReviewedClone {
        token: generation.to_string(),
        rebuild: review.is_rebuild(),
        source: review.source().into_owned(),
        source_kind: review.source_kind(),
        connection_id: review.connection_id().map(str::to_owned),
        destination: review.destination().to_owned(),
        repository_id: review.repository_id().to_owned(),
    };
    slot.review = Some(review);
    Ok(result)
}

#[tauri::command]
pub(crate) fn cancel_clone_review(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<(), String> {
    selection(&state.clone_selection)?.cancel(&token);
    Ok(())
}

#[tauri::command]
pub(crate) async fn confirm_repository_clone(
    state: State<'_, DesktopState>,
    token: String,
    request_id: String,
) -> Result<(), String> {
    let run = state.operations.start(request_id)?;
    let review = selection(&state.clone_selection)?
        .take_review(&token)
        .ok_or("Review the repository again before cloning.")?;
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.confirm_clone(review, run.cancelled(), |phase| run.report(phase))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn clone_https_repository(
    state: State<'_, DesktopState>,
    token: String,
    request_id: String,
    connection_id: Option<String>,
) -> Result<HttpsCloneOutcome, String> {
    let run = state.operations.start(request_id)?;
    let mut review = selection(&state.clone_selection)?
        .take_review(&token)
        .ok_or("Review the repository again before cloning.")?;
    let store = state.store.clone();
    let (result, review) = tauri::async_runtime::spawn_blocking(move || {
        let result = store.clone_https(
            &mut review,
            connection_id.as_deref(),
            run.cancelled(),
            |phase| run.report(phase),
        );
        (result, review)
    })
    .await
    .map_err(|_| "The HTTPS clone task stopped.".to_owned())?;
    let outcome = result.map_err(|e| e.to_string())?;
    if matches!(outcome, HttpsCloneOutcome::AccountRequired { .. }) {
        // Resume the same reviewed destination after the user picks or adds an
        // account. Closing the dialog or reviewing another URL expires this token.
        let mut slot = selection(&state.clone_selection)?;
        if token.parse::<u64>().ok() != Some(slot.generation) {
            return Err("The clone was canceled or a newer clone is open.".into());
        }
        slot.review = Some(review);
    }
    Ok(outcome)
}

#[tauri::command]
pub(crate) fn get_clone_progress(
    state: State<'_, DesktopState>,
    request_id: String,
) -> Option<String> {
    state.operations.progress(&request_id)
}

#[tauri::command]
pub(crate) fn cancel_running_clone(state: State<'_, DesktopState>, request_id: String) {
    state.operations.cancel(&request_id);
}

#[tauri::command]
pub(crate) async fn list_clone_operations(
    state: State<'_, DesktopState>,
) -> Result<Vec<CloneOperation>, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.list_clone_operations())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn resume_repository_clone(
    state: State<'_, DesktopState>,
    id: String,
    request_id: String,
) -> Result<(), String> {
    let run = state.operations.start(request_id)?;
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.resume_clone(&id, run.cancelled(), |phase| run.report(phase))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}
