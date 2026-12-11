use crate::{DesktopState, FolderSelection, desktop_requests::RequestSlot};
use bearforge_tauri::{
    Discovery, ImportCandidate, ImportResult, ImportReview, ImportRow, ImportSelection,
};
use serde::Serialize;
use std::sync::{Arc, MutexGuard};
use tauri::State;

#[derive(Default)]
pub(crate) struct ImportSelections {
    requests: RequestSlot,
    discovery: Option<(String, Arc<Discovery>)>,
    review: FolderSelection<ImportReview>,
}

impl ImportSelections {
    fn begin_discovery(&mut self) -> String {
        self.review.begin();
        self.discovery = None;
        self.requests.begin()
    }

    fn cancel_discovery(&mut self, id: &str) {
        self.requests.finish(id);
        if self
            .discovery
            .as_ref()
            .is_some_and(|(token, _)| token == id)
        {
            self.discovery = None;
            self.review.begin();
        }
    }

    fn begin_review(&mut self, token: &str) -> Result<(Arc<Discovery>, u64), String> {
        let found = self
            .discovery
            .as_ref()
            .filter(|(id, _)| id == token)
            .map(|(_, discovery)| Arc::clone(discovery))
            .ok_or("Run discovery again before reviewing an import.")?;
        Ok((found, self.review.begin()))
    }
}

fn selection_state(state: &DesktopState) -> Result<MutexGuard<'_, ImportSelections>, String> {
    state
        .imports
        .lock()
        .map_err(|_| "The import selection is unavailable.".into())
}

#[derive(Serialize)]
pub(crate) struct Discovered {
    token: String,
    rows: Vec<ImportCandidate>,
}

#[derive(Serialize)]
pub(crate) struct Reviewed {
    token: String,
    rows: Vec<ImportRow>,
}

#[tauri::command]
pub(crate) fn begin_repository_discovery(state: State<'_, DesktopState>) -> Result<String, String> {
    Ok(selection_state(&state)?.begin_discovery())
}

#[tauri::command]
pub(crate) fn cancel_repository_discovery(
    state: State<'_, DesktopState>,
    request_id: String,
) -> Result<(), String> {
    selection_state(&state)?.cancel_discovery(&request_id);
    Ok(())
}

#[tauri::command]
pub(crate) async fn discover_repositories(
    state: State<'_, DesktopState>,
    connection_id: String,
    request_id: Option<String>,
) -> Result<Discovered, String> {
    let (id, flag) = {
        let mut guard = selection_state(&state)?;
        let id = request_id.unwrap_or_else(|| guard.begin_discovery());
        let flag = guard
            .requests
            .token(&id)
            .ok_or("Repository discovery was canceled.")?;
        (id, flag)
    };
    let store = state.store.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        store.discover_for_import_with_cancel(&connection_id, &flag)
    })
    .await;
    let mut guard = selection_state(&state)?;
    if guard.requests.token(&id).is_none() {
        return Err("Repository discovery was canceled.".into());
    }
    guard.requests.finish(&id);
    let discovery = result
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let rows = discovery.rows.clone();
    guard.discovery = Some((id.clone(), Arc::new(discovery)));
    Ok(Discovered { token: id, rows })
}

#[tauri::command]
pub(crate) async fn review_repository_import(
    state: State<'_, DesktopState>,
    discovery_token: String,
    selections: Vec<ImportSelection>,
) -> Result<Reviewed, String> {
    let (discovery, generation) = selection_state(&state)?.begin_review(&discovery_token)?;
    let store = state.store.clone();
    let review =
        tauri::async_runtime::spawn_blocking(move || store.review_import(&discovery, &selections))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
    let mut guard = selection_state(&state)?;
    let slot = &mut guard.review;
    if slot.generation != generation {
        return Err("A newer import review is open.".into());
    }
    let result = Reviewed {
        token: generation.to_string(),
        rows: review.rows.clone(),
    };
    slot.review = Some(review);
    Ok(result)
}

#[tauri::command]
pub(crate) fn cancel_import_review(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<(), String> {
    selection_state(&state)?.review.cancel(&token);
    Ok(())
}

#[tauri::command]
pub(crate) async fn confirm_repository_import(
    state: State<'_, DesktopState>,
    token: String,
    request_id: String,
) -> Result<ImportResult, String> {
    let run = state.operations.start(request_id)?;
    let review = selection_state(&state)?
        .review
        .take_review(&token)
        .ok_or("Review the import again before cloning.")?;
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.confirm_import(review, run.cancelled(), |p| run.report(p))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn resume_repository_import(
    state: State<'_, DesktopState>,
    id: String,
    request_id: String,
) -> Result<ImportResult, String> {
    let run = state.operations.start(request_id)?;
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.resume_import(&id, run.cancelled(), |p| run.report(p))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn list_import_operations(
    state: State<'_, DesktopState>,
) -> Result<Vec<ImportResult>, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.list_import_operations())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn new_discovery_expires_even_an_in_flight_review() {
        let mut selections = ImportSelections::default();
        let first = selections.begin_discovery();
        let old_review = selections.review.begin();
        let next = selections.begin_discovery();
        assert_ne!(selections.review.generation, old_review);
        assert!(selections.begin_review(&first).is_err());
        assert!(selections.begin_review(&next).is_err());
    }
}
