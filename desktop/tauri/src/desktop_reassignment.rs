use crate::DesktopState;
use bearforge_tauri::{WorkspaceStore, connections::ReassignmentOptions};
use tauri::State;

async fn with_store<T: Send + 'static>(
    state: State<'_, DesktopState>,
    run: impl FnOnce(&WorkspaceStore) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || run(&store))
        .await
        .map_err(|_| "The reassignment task stopped.".to_owned())?
}

#[tauri::command]
pub(crate) async fn repository_reassignment_options(
    state: State<'_, DesktopState>,
    repository_id: String,
) -> Result<ReassignmentOptions, String> {
    with_store(state, move |s| {
        s.repository_reassignment_options(&repository_id)
    })
    .await
}

#[tauri::command]
pub(crate) async fn authorize_reassignment(
    state: State<'_, DesktopState>,
    repository_id: String,
    previous_connection_id: String,
    origin: String,
    connection_id: String,
) -> Result<(), String> {
    with_store(state, move |s| {
        s.authorize_reassignment(
            &repository_id,
            &previous_connection_id,
            &origin,
            &connection_id,
        )
    })
    .await
}

#[tauri::command]
pub(crate) async fn reassign_repository(
    state: State<'_, DesktopState>,
    repository_id: String,
    previous_connection_id: String,
    origin: String,
    connection_id: String,
) -> Result<(), String> {
    with_store(state, move |s| {
        s.reassign_repository(
            &repository_id,
            &previous_connection_id,
            &origin,
            &connection_id,
        )
    })
    .await
}
