use crate::DesktopState;
use bearforge_tauri::connections::{Connection, ConnectionStore, NewConnection};
use tauri::State;

#[tauri::command]
pub(crate) fn credential_storage_limitation() -> Option<&'static str> {
    ConnectionStore::credential_storage_limitation()
}

async fn with_store<T: Send + 'static>(
    state: State<'_, DesktopState>,
    f: impl FnOnce(ConnectionStore) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let store = ConnectionStore::new(state.store.data_dir());
    tauri::async_runtime::spawn_blocking(move || f(store))
        .await
        .map_err(|_| "The connection task stopped.".to_string())?
}
#[tauri::command]
pub(crate) async fn list_connections(
    state: State<'_, DesktopState>,
) -> Result<Vec<Connection>, String> {
    with_store(state, |s| s.list()).await
}
#[tauri::command]
pub(crate) async fn save_connection(
    state: State<'_, DesktopState>,
    input: NewConnection,
) -> Result<Connection, String> {
    with_store(state, |s| s.save(input)).await
}
#[tauri::command]
pub(crate) async fn verify_connection(
    state: State<'_, DesktopState>,
    connection_id: String,
) -> Result<Connection, String> {
    with_store(state, move |s| s.verify(&connection_id)).await
}
#[tauri::command]
pub(crate) async fn replace_connection_token(
    state: State<'_, DesktopState>,
    connection_id: String,
    token: String,
) -> Result<Connection, String> {
    with_store(state, move |store| {
        store.replace_token(&connection_id, token)
    })
    .await
}

#[tauri::command]
pub(crate) async fn remove_connection(
    state: State<'_, DesktopState>,
    connection_id: String,
) -> Result<(), String> {
    with_store(state, move |s| s.remove(&connection_id)).await
}
#[tauri::command]
pub(crate) async fn authorize_repository_git(
    state: State<'_, DesktopState>,
    connection_id: String,
    repository_url: String,
) -> Result<Connection, String> {
    with_store(state, move |s| {
        s.authorize_git(&connection_id, &repository_url)
    })
    .await
}
#[tauri::command]
pub(crate) async fn revoke_repository_git(
    state: State<'_, DesktopState>,
    connection_id: String,
    repository_url: String,
) -> Result<Connection, String> {
    with_store(state, move |s| {
        s.revoke_git(&connection_id, &repository_url)
    })
    .await
}
