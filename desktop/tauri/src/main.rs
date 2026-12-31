#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod desktop_clone;
mod desktop_connections;
mod desktop_import;
mod desktop_operations;
mod desktop_pull_requests;
mod desktop_reassignment;
mod desktop_recovery;
mod desktop_requests;
mod desktop_worktree;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use bearforge_tauri::{
    AdvisoryScan, AdvisoryScope, BareStorageReview, BareStorageStatus, CloneReview,
    FolderInspection, FolderReview, PathIssue, RepositoryListEntry, WorkspaceError,
    WorkspaceListEntry, WorkspaceRootReview, WorkspaceRootStatus, WorkspaceStatus, WorkspaceStore,
    WorkspaceSummary,
};
use serde::Serialize;
use tauri::{
    AppHandle, Manager, State,
    ipc::{Channel, InvokeError},
};
use tauri_plugin_dialog::DialogExt;

struct DesktopState {
    store: Arc<WorkspaceStore>,
    selection: Mutex<FolderSelection<FolderReview>>,
    storage_selection: Mutex<FolderSelection<BareStorageReview>>,
    workspace_root_selection: Mutex<FolderSelection<WorkspaceRootReview>>,
    clone_selection: Mutex<FolderSelection<CloneReview>>,
    abandon_selection: Mutex<FolderSelection<bearforge_tauri::CloneAbandonReview>>,
    archive_selection: Mutex<FolderSelection<bearforge_tauri::OperationArchiveReview>>,
    imports: Mutex<desktop_import::ImportSelections>,
    worktree_selection: Mutex<desktop_worktree::WorktreeSelection>,
    operations: Arc<desktop_operations::RunningOperations>,
    inspections: Mutex<desktop_pull_requests::PullRequestInspections>,
    status_requests: Mutex<desktop_requests::RequestSlot>,
    advisory_requests: Mutex<desktop_requests::RequestSlot>,
    backup_requests: Mutex<desktop_requests::RequestSlot>,
    repair_requests: Mutex<desktop_recovery::RepairRequests>,
}

fn selection<T>(
    slot: &Mutex<FolderSelection<T>>,
) -> Result<MutexGuard<'_, FolderSelection<T>>, String> {
    slot.lock()
        .map_err(|_| "Could not read the current folder selection.".to_owned())
}

struct FolderSelection<T> {
    generation: u64,
    review: Option<T>,
}

impl<T> Default for FolderSelection<T> {
    fn default() -> Self {
        Self {
            generation: 0,
            review: None,
        }
    }
}

#[derive(Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum FolderChoice {
    Cancelled,
    Empty {
        selection_id: String,
        folder: PathBuf,
    },
    Managed {
        workspace: ObservedWorkspace<WorkspaceSummary>,
    },
    UnmanagedNonempty,
}

impl<T> FolderSelection<T> {
    fn begin(&mut self) -> u64 {
        self.generation += 1;
        self.review = None;
        self.generation
    }

    fn take_review(&mut self, id: &str) -> Option<T> {
        if id.parse::<u64>().ok() == Some(self.generation) {
            self.review.take()
        } else {
            None
        }
    }

    fn cancel(&mut self, id: &str) {
        if id.parse::<u64>().ok() == Some(self.generation) {
            self.begin();
        }
    }
}

impl FolderSelection<FolderReview> {
    fn resolve(&mut self, generation: u64, inspected: FolderInspection) -> FolderChoice {
        if generation != self.generation {
            return FolderChoice::Cancelled;
        }
        match inspected {
            FolderInspection::Empty(review) => {
                let folder = review.folder().to_owned();
                self.review = Some(review);
                FolderChoice::Empty {
                    selection_id: generation.to_string(),
                    folder,
                }
            }
            FolderInspection::Managed(workspace) => FolderChoice::Managed {
                workspace: ObservedWorkspace {
                    workspace_observation: workspace.folder_observation(),
                    workspace: None,
                    value: workspace,
                },
            },
            FolderInspection::UnmanagedNonempty => FolderChoice::UnmanagedNonempty,
        }
    }
}

#[derive(Serialize)]
struct StorageChoice {
    token: String,
    folder: PathBuf,
}

impl<T> FolderSelection<T> {
    fn location_choice(
        &mut self,
        generation: u64,
        review: T,
        folder: impl FnOnce(&T) -> &Path,
    ) -> Option<StorageChoice> {
        if generation != self.generation {
            return None;
        }
        let folder = folder(&review).to_owned();
        self.review = Some(review);
        Some(StorageChoice {
            token: generation.to_string(),
            folder,
        })
    }
}

fn select_folder(app: &AppHandle, title: &str) -> Result<Option<PathBuf>, String> {
    app.dialog()
        .file()
        .set_title(title)
        .set_can_create_directories(false)
        .blocking_pick_folder()
        .map(|path| {
            path.into_path()
                .map_err(|_| "The selected folder has no local path.".to_owned())
        })
        .transpose()
}

#[tauri::command]
async fn choose_workspace_folder(
    app: AppHandle,
    state: State<'_, DesktopState>,
) -> Result<FolderChoice, String> {
    let generation = selection(&state.selection)?.begin();
    let store = Arc::clone(&state.store);
    let inspected = tauri::async_runtime::spawn_blocking(move || {
        select_folder(&app, "Choose a workspace folder")?
            .map(|folder| {
                store
                    .inspect_folder(&folder)
                    .map_err(|error| error.to_string())
            })
            .transpose()
    })
    .await
    .map_err(|error| error.to_string())??;

    match inspected {
        Some(folder) => Ok(selection(&state.selection)?.resolve(generation, folder)),
        None => Ok(FolderChoice::Cancelled),
    }
}

#[tauri::command]
async fn confirm_workspace_creation(
    state: State<'_, DesktopState>,
    selection_id: String,
) -> Result<WorkspaceSummary, String> {
    let review = selection(&state.selection)?
        .take_review(&selection_id)
        .ok_or("Choose the folder again to review workspace creation.")?;
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .create_workspace(review)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
fn cancel_workspace_creation(
    state: State<'_, DesktopState>,
    selection_id: String,
) -> Result<(), String> {
    selection(&state.selection)?.cancel(&selection_id);
    Ok(())
}

#[tauri::command]
async fn get_bare_storage(
    state: State<'_, DesktopState>,
) -> Result<BareStorageStatus, InvokeError> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || store.bare_storage().map_err(workspace_read_error))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn choose_bare_storage(
    app: AppHandle,
    state: State<'_, DesktopState>,
) -> Result<Option<StorageChoice>, String> {
    let generation = selection(&state.storage_selection)?.begin();
    let store = Arc::clone(&state.store);
    let reviewed = tauri::async_runtime::spawn_blocking(move || {
        select_folder(&app, "Choose a bare repository folder")?
            .map(|folder| {
                store
                    .review_bare_storage(&folder)
                    .map_err(|e| e.to_string())
            })
            .transpose()
    })
    .await
    .map_err(|e| e.to_string())??;
    let mut selection = selection(&state.storage_selection)?;
    Ok(reviewed.and_then(|review| {
        selection.location_choice(generation, review, BareStorageReview::folder)
    }))
}

#[tauri::command]
async fn confirm_bare_storage(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<BareStorageStatus, String> {
    let review = selection(&state.storage_selection)?
        .take_review(&token)
        .ok_or("Choose the bare repository folder again to review it.")?;
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .confirm_bare_storage(review)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn cancel_bare_storage(state: State<'_, DesktopState>, token: String) -> Result<(), String> {
    selection(&state.storage_selection)?.cancel(&token);
    Ok(())
}

#[tauri::command]
async fn get_workspace_root(
    state: State<'_, DesktopState>,
) -> Result<WorkspaceRootStatus, InvokeError> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store.workspace_root().map_err(workspace_root_error)
    })
    .await
    .map_err(workspace_task_error)?
}

#[tauri::command]
async fn choose_workspace_root(
    app: AppHandle,
    state: State<'_, DesktopState>,
) -> Result<Option<StorageChoice>, InvokeError> {
    let generation = selection(&state.workspace_root_selection)
        .map_err(workspace_root_selection_error)?
        .begin();
    let store = Arc::clone(&state.store);
    let reviewed = tauri::async_runtime::spawn_blocking(move || {
        select_folder(&app, "Choose a Workspace Root folder")
            .map_err(workspace_root_selection_error)?
            .map(|folder| {
                store
                    .review_workspace_root(&folder)
                    .map_err(workspace_root_error)
            })
            .transpose()
    })
    .await
    .map_err(workspace_task_error)
    .and_then(std::convert::identity);
    let mut selection =
        selection(&state.workspace_root_selection).map_err(workspace_root_selection_error)?;
    selection.resolve_workspace_root(generation, reviewed)
}

impl FolderSelection<WorkspaceRootReview> {
    fn resolve_workspace_root(
        &mut self,
        generation: u64,
        reviewed: Result<Option<WorkspaceRootReview>, InvokeError>,
    ) -> Result<Option<StorageChoice>, InvokeError> {
        if generation != self.generation {
            return Ok(None);
        }
        Ok(reviewed?.and_then(|review| {
            self.location_choice(generation, review, WorkspaceRootReview::folder)
        }))
    }
}

#[tauri::command]
async fn confirm_workspace_root(
    state: State<'_, DesktopState>,
    token: String,
) -> Result<WorkspaceRootStatus, InvokeError> {
    let review = selection(&state.workspace_root_selection)
        .map_err(workspace_root_selection_error)?
        .take_review(&token)
        .ok_or_else(|| {
            workspace_command_error(
                "stale_workspace_root_review",
                "Choose a Workspace Root again to review it.".into(),
                None,
                None,
            )
        })?;
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .confirm_workspace_root(review)
            .map_err(workspace_root_error)
    })
    .await
    .map_err(workspace_task_error)?
}

#[tauri::command]
fn cancel_workspace_root(state: State<'_, DesktopState>, token: String) -> Result<(), InvokeError> {
    selection(&state.workspace_root_selection)
        .map_err(workspace_root_selection_error)?
        .cancel(&token);
    Ok(())
}

#[tauri::command]
async fn create_named_workspace(
    state: State<'_, DesktopState>,
    name: String,
    expected_binding: String,
) -> Result<WorkspaceSummary, InvokeError> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .create_named_workspace(&name, &expected_binding)
            .map_err(|error| {
                workspace_command_error(
                    error.code(),
                    error.to_string(),
                    error.issue(),
                    error.path(),
                )
            })
    })
    .await
    .map_err(workspace_task_error)?
}

fn workspace_root_error(error: WorkspaceError) -> InvokeError {
    workspace_command_error(error.code(), error.to_string(), error.issue(), None)
}

fn workspace_root_selection_error(message: String) -> InvokeError {
    workspace_command_error("workspace_root_selection", message, None, None)
}

fn workspace_task_error(error: impl std::fmt::Display) -> InvokeError {
    workspace_command_error("workspace_task_failed", error.to_string(), None, None)
}

fn workspace_command_error(
    code: &str,
    message: String,
    issue: Option<&PathIssue>,
    path: Option<&Path>,
) -> InvokeError {
    let mut response = serde_json::json!({ "code": code, "message": message });
    if let Some(issue) = issue {
        response["issue"] = serde_json::json!({
            "asset": issue.asset,
            "kind": issue.kind,
            "path": issue.path.to_string_lossy(),
            "message": &issue.message,
        });
    }
    if let Some(path) = path {
        response["path"] = serde_json::json!(path.to_string_lossy());
    }
    response.into()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ObservedWorkspace<T> {
    #[serde(flatten)]
    value: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_observation: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<WorkspaceSummary>,
}

#[tauri::command]
async fn list_workspaces(
    state: State<'_, DesktopState>,
) -> Result<Vec<ObservedWorkspace<WorkspaceListEntry>>, InvokeError> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .list_workspaces()
            .map(|workspaces| {
                workspaces
                    .into_iter()
                    .map(|entry| ObservedWorkspace {
                        workspace_observation: entry.workspace.folder_observation(),
                        workspace: None,
                        value: entry,
                    })
                    .collect()
            })
            .map_err(workspace_read_error)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
async fn list_repository_catalog(
    state: State<'_, DesktopState>,
) -> Result<Vec<RepositoryListEntry>, InvokeError> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .list_repository_catalog()
            .map_err(workspace_read_error)
    })
    .await
    .map_err(workspace_task_error)?
}

#[tauri::command]
async fn list_repositories(
    state: State<'_, DesktopState>,
) -> Result<Vec<RepositoryListEntry>, InvokeError> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store.list_repositories().map_err(workspace_read_error)
    })
    .await
    .map_err(workspace_task_error)?
}

#[tauri::command]
async fn open_workspace(
    state: State<'_, DesktopState>,
    workspace_id: String,
) -> Result<ObservedWorkspace<WorkspaceSummary>, InvokeError> {
    let store = Arc::clone(&state.store);
    tauri::async_runtime::spawn_blocking(move || {
        store
            .open_workspace(&workspace_id)
            .map(|workspace| ObservedWorkspace {
                workspace_observation: workspace.folder_observation(),
                workspace: None,
                value: workspace,
            })
            .map_err(workspace_read_error)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn workspace_read_error(error: WorkspaceError) -> InvokeError {
    let message = error.to_string();
    match error.issue() {
        Some(issue) => {
            let mut response = serde_json::json!({
                "code": error.code(),
                "message": message,
                "issue": issue,
            });
            if let Some(sequence) = error.folder_observation() {
                response["workspaceObservation"] = serde_json::json!(sequence);
            }
            response.into()
        }
        None if error.code().starts_with("workspace_removal_")
            || matches!(
                error.code(),
                "invalid_registry" | "registry_missing" | "registry_io"
            ) =>
        {
            serde_json::json!({ "code": error.code(), "message": message }).into()
        }
        None => message.into(),
    }
}

#[tauri::command]
fn begin_workspace_status(state: State<'_, DesktopState>) -> Result<String, String> {
    Ok(status_requests(&state)?.begin())
}

#[tauri::command]
fn cancel_workspace_status(
    state: State<'_, DesktopState>,
    request_id: String,
) -> Result<(), String> {
    status_requests(&state)?.finish(&request_id);
    Ok(())
}

fn status_requests(
    state: &DesktopState,
) -> Result<MutexGuard<'_, desktop_requests::RequestSlot>, String> {
    state
        .status_requests
        .lock()
        .map_err(|_| "Could not access the current workspace inspection.".into())
}

#[tauri::command]
async fn workspace_status(
    state: State<'_, DesktopState>,
    workspace_id: String,
    request_id: String,
    on_row: Channel<WorkspaceStatusEvent>,
) -> Result<ObservedWorkspace<WorkspaceStatus>, InvokeError> {
    let flag = status_requests(&state)?
        .claim(&request_id)
        .ok_or("Workspace status inspection was canceled.")?;
    let store = Arc::clone(&state.store);
    let result = tauri::async_runtime::spawn_blocking(move || {
        store
            .workspace_status_stream(
                &workspace_id,
                &flag,
                |workspace| {
                    if on_row
                        .send(WorkspaceStatusEvent::Workspace {
                            workspace: workspace.clone(),
                            workspace_observation: workspace.folder_observation(),
                        })
                        .is_err()
                    {
                        flag.store(true, std::sync::atomic::Ordering::Release);
                    }
                },
                |row| {
                    if on_row
                        .send(WorkspaceStatusEvent::Row { row: row.clone() })
                        .is_err()
                    {
                        flag.store(true, std::sync::atomic::Ordering::Release);
                    }
                },
            )
            .map_err(workspace_read_error)
    })
    .await
    .map_err(|error| error.to_string());
    let mut requests = status_requests(&state)?;
    if !requests.is_current(&request_id) {
        return Err("Workspace status inspection was canceled.".into());
    }
    requests.finish(&request_id);
    result?.map(|mut status| {
        let workspace = status.workspace.take();
        ObservedWorkspace {
            workspace_observation: workspace
                .as_ref()
                .and_then(WorkspaceSummary::folder_observation),
            workspace,
            value: status,
        }
    })
}

#[derive(Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum WorkspaceStatusEvent {
    Workspace {
        workspace: WorkspaceSummary,
        workspace_observation: Option<u64>,
    },
    Row {
        row: bearforge_tauri::Row,
    },
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum DesktopAdvisoryScope {
    Workspace,
    Storage,
}

fn advisory_requests(
    state: &DesktopState,
) -> Result<MutexGuard<'_, desktop_requests::RequestSlot>, String> {
    state
        .advisory_requests
        .lock()
        .map_err(|_| "Could not access the current external Git inspection.".into())
}

#[tauri::command]
fn begin_advisory_scan(state: State<'_, DesktopState>) -> Result<String, String> {
    Ok(advisory_requests(&state)?.begin())
}

#[tauri::command]
fn cancel_advisory_scan(state: State<'_, DesktopState>, request_id: String) -> Result<(), String> {
    advisory_requests(&state)?.finish(&request_id);
    Ok(())
}

#[tauri::command]
async fn scan_path_advisories(
    state: State<'_, DesktopState>,
    scope: DesktopAdvisoryScope,
    workspace_id: Option<String>,
    expected_folder: PathBuf,
    request_id: String,
) -> Result<AdvisoryScan, InvokeError> {
    let flag = advisory_requests(&state)?
        .claim(&request_id)
        .ok_or("External Git inspection was canceled.")?;
    let store = Arc::clone(&state.store);
    let result = tauri::async_runtime::spawn_blocking(move || {
        let scope = match scope {
            DesktopAdvisoryScope::Workspace => AdvisoryScope::Workspace(
                workspace_id
                    .as_deref()
                    .ok_or("Open a saved workspace first.")?,
            ),
            DesktopAdvisoryScope::Storage => AdvisoryScope::Storage,
        };
        store
            .scan_path_advisories_at(scope, &expected_folder, &flag)
            .map_err(workspace_read_error)
    })
    .await
    .map_err(|error| error.to_string());
    let mut requests = advisory_requests(&state)?;
    if !requests.is_current(&request_id) {
        return Err("External Git inspection was canceled.".into());
    }
    requests.finish(&request_id);
    result?
}

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let data_dir = app.path().app_local_data_dir()?;
            app.manage(DesktopState {
                store: Arc::new(WorkspaceStore::new(data_dir)),
                selection: Mutex::default(),
                storage_selection: Mutex::default(),
                workspace_root_selection: Mutex::default(),
                clone_selection: Mutex::default(),
                abandon_selection: Mutex::default(),
                archive_selection: Mutex::default(),
                imports: Mutex::default(),
                worktree_selection: Mutex::default(),
                operations: Arc::default(),
                inspections: Mutex::default(),
                status_requests: Mutex::default(),
                advisory_requests: Mutex::default(),
                backup_requests: Mutex::default(),
                repair_requests: Mutex::default(),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            choose_workspace_folder,
            confirm_workspace_creation,
            cancel_workspace_creation,
            get_bare_storage,
            choose_bare_storage,
            confirm_bare_storage,
            cancel_bare_storage,
            get_workspace_root,
            choose_workspace_root,
            confirm_workspace_root,
            cancel_workspace_root,
            create_named_workspace,
            desktop_connections::credential_storage_limitation,
            desktop_connections::list_connections,
            desktop_connections::save_connection,
            desktop_connections::verify_connection,
            desktop_connections::replace_connection_token,
            desktop_connections::remove_connection,
            desktop_connections::authorize_repository_git,
            desktop_connections::revoke_repository_git,
            desktop_reassignment::repository_reassignment_options,
            desktop_reassignment::authorize_reassignment,
            desktop_reassignment::reassign_repository,
            desktop_import::begin_repository_discovery,
            desktop_import::cancel_repository_discovery,
            desktop_import::discover_repositories,
            desktop_import::review_repository_import,
            desktop_import::cancel_import_review,
            desktop_import::confirm_repository_import,
            desktop_import::resume_repository_import,
            desktop_import::list_import_operations,
            desktop_clone::choose_clone_source,
            desktop_clone::review_repository_clone,
            desktop_clone::review_repository_rebuild,
            desktop_clone::cancel_clone_review,
            desktop_clone::confirm_repository_clone,
            desktop_clone::clone_https_repository,
            desktop_clone::get_clone_progress,
            desktop_clone::cancel_running_clone,
            desktop_clone::list_clone_operations,
            desktop_clone::resume_repository_clone,
            desktop_clone::review_clone_abandon,
            desktop_clone::cancel_clone_abandon,
            desktop_clone::confirm_clone_abandon,
            desktop_clone::review_operation_archive,
            desktop_clone::cancel_operation_archive,
            desktop_clone::confirm_operation_archive,
            desktop_worktree::review_worktree_add,
            desktop_worktree::list_worktree_add_candidates,
            desktop_worktree::cancel_worktree_add_review,
            desktop_worktree::confirm_worktree_add,
            desktop_worktree::begin_worktree_add_batch_review,
            desktop_worktree::review_worktree_add_batch,
            desktop_worktree::cancel_worktree_add_batch_request,
            desktop_worktree::cancel_worktree_add_batch_review,
            desktop_worktree::confirm_worktree_add_batch,
            desktop_worktree::decide_worktree_pointers,
            desktop_worktree::resume_worktree_add,
            desktop_worktree::list_worktree_add_operations,
            desktop_operations::get_operation_progress,
            desktop_operations::pause_operation,
            list_workspaces,
            list_repository_catalog,
            list_repositories,
            open_workspace,
            desktop_recovery::choose_workspace_relocation,
            desktop_recovery::review_missing_checkout,
            desktop_recovery::review_checkout_release,
            desktop_recovery::review_workspace_removal,
            desktop_recovery::begin_recovery_backup_review,
            desktop_recovery::choose_recovery_backup,
            desktop_recovery::cancel_recovery_backup_review,
            desktop_recovery::cancel_recovery_review,
            desktop_recovery::begin_recovery_review,
            desktop_recovery::cancel_recovery_review_request,
            desktop_recovery::confirm_recovery_repair,
            desktop_recovery::list_recovery_operations,
            desktop_recovery::resume_recovery_repair,
            begin_workspace_status,
            cancel_workspace_status,
            workspace_status,
            begin_advisory_scan,
            cancel_advisory_scan,
            scan_path_advisories,
            desktop_pull_requests::begin_pull_request_inspection,
            desktop_pull_requests::cancel_pull_request_inspection,
            desktop_pull_requests::inspect_workspace_pull_requests,
            desktop_pull_requests::open_pull_request
        ])
        .build(tauri::generate_context!())
        .expect("failed to start the Bearforge desktop app");
    #[cfg(target_os = "linux")]
    if let Ok(data_dir) = app.path().app_local_data_dir() {
        // Webview startup otherwise creates this with the ambient umask.
        // Keep the existing startup and diagnostic paths available on error.
        let _ = WorkspaceStore::new(data_dir).prepare_data_directory();
    }
    app.run(|_, _| {});
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_review_can_only_be_taken_once_for_the_current_picker() {
        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path().canonicalize().unwrap();
        let root = base.join("root");
        std::fs::create_dir(&root).unwrap();
        let store = WorkspaceStore::new(base.join("app"));
        let mut slot = FolderSelection::default();
        let obsolete = slot.begin();
        let current = slot.begin();
        let review = || {
            store
                .review_workspace_root(&root)
                .map(Some)
                .map_err(workspace_root_error)
        };
        assert!(
            slot.resolve_workspace_root(obsolete, review())
                .unwrap()
                .is_none()
        );
        let choice = slot
            .resolve_workspace_root(current, review())
            .unwrap()
            .unwrap();
        assert_eq!(choice.folder, root);
        slot.cancel(&obsolete.to_string());
        assert!(slot.take_review(&choice.token).is_some());
        assert!(slot.take_review(&choice.token).is_none());

        let canceled = slot.begin();
        let choice = slot
            .resolve_workspace_root(canceled, review())
            .unwrap()
            .unwrap();
        slot.cancel(&choice.token);
        assert!(slot.take_review(&choice.token).is_none());
        assert!(!store.data_dir().exists());
    }

    #[test]
    fn superseded_workspace_root_picker_failures_are_discarded() {
        let mut slot = FolderSelection::default();
        let obsolete = slot.begin();
        let current = slot.begin();
        let failure = || {
            Err(workspace_root_selection_error(
                "injected picker error".into(),
            ))
        };
        assert!(
            slot.resolve_workspace_root(obsolete, failure())
                .unwrap()
                .is_none()
        );
        let error = slot
            .resolve_workspace_root(current, failure())
            .err()
            .unwrap()
            .0;
        assert_eq!(error["code"], "workspace_root_selection");
        assert_eq!(error["message"], "injected picker error");
    }

    #[test]
    fn missing_root_and_partial_registration_keep_structured_ipc_details() {
        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path().canonicalize().unwrap();
        let root = base.join("missing");
        let store = WorkspaceStore::new(base.join("app"));
        let missing = workspace_root_error(store.review_workspace_root(&root).unwrap_err()).0;
        assert_eq!(missing["code"], "workspace_root_missing");
        assert_eq!(missing["issue"]["asset"], "workspace_root");
        assert_eq!(missing["issue"]["path"], serde_json::json!(root));
        let partial = workspace_command_error(
            "workspace_folder_created",
            "Folder created. Register it with Add Existing Workspace.".into(),
            None,
            Some(&root),
        )
        .0;
        assert_eq!(partial["code"], "workspace_folder_created");
        assert_eq!(partial["path"], serde_json::json!(root));
    }

    #[cfg(unix)]
    #[test]
    fn workspace_root_command_errors_display_unrepresentable_paths() {
        use bearforge_tauri::{PathAsset, PathIssueKind};
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let fixture = tempfile::tempdir().unwrap();
        let base = fixture.path().canonicalize().unwrap();
        let root = base.join(OsStr::from_bytes(b"root-\xff"));
        let store = WorkspaceStore::new(base.join("app"));
        let refused = workspace_root_error(store.review_workspace_root(&root).unwrap_err()).0;
        assert_eq!(refused["code"], "workspace_root_unrepresentable");
        assert!(!store.data_dir().exists());

        let issue = PathIssue {
            asset: PathAsset::WorkspaceRoot,
            kind: PathIssueKind::Missing,
            path: root.clone(),
            message: "Workspace Root is missing.".into(),
        };
        let error = workspace_command_error(
            "test_error",
            issue.message.clone(),
            Some(&issue),
            Some(&root),
        )
        .0;
        assert_eq!(error["issue"]["path"], root.to_string_lossy().as_ref());
        assert_eq!(error["path"], root.to_string_lossy().as_ref());
    }

    #[test]
    fn registry_io_keeps_its_code_for_read_only_backup_review() {
        let fixture = tempfile::tempdir().unwrap();
        std::fs::create_dir(fixture.path().join("state.json")).unwrap();
        let store = WorkspaceStore::new(fixture.path().to_owned());
        let error = store.list_workspaces().unwrap_err();
        assert_eq!(workspace_read_error(error).0["code"], "registry_io");
    }

    #[test]
    fn removal_refusals_keep_their_code_and_path_over_ipc() {
        let error = WorkspaceError::new("workspace_removal_blocked", "Untracked file in api");
        let response = workspace_read_error(error).0;
        assert_eq!(response["code"], "workspace_removal_blocked");
        assert_eq!(response["message"], "Untracked file in api");
    }

    fn empty_choice() -> (tempfile::TempDir, FolderInspection) {
        let fixture = tempfile::tempdir().unwrap();
        let folder = fixture.path().join("workspace");
        std::fs::create_dir(&folder).unwrap();
        let store = WorkspaceStore::new(fixture.path().join("app-data"));
        let choice = store.inspect_folder(&folder).unwrap();
        (fixture, choice)
    }

    #[test]
    fn operation_progress_and_cancellation_belong_to_the_running_request() {
        use crate::desktop_operations::RunningOperations;
        use std::sync::atomic::Ordering;

        let tasks = Arc::new(RunningOperations::default());
        let active = tasks.start("first".into()).unwrap();
        assert!(tasks.start("second".into()).is_err());
        active.report("Cloning repository");
        assert_eq!(
            tasks.progress("first").as_deref(),
            Some("Cloning repository")
        );
        assert!(tasks.progress("second").is_none());
        tasks.cancel("other");
        assert!(!active.cancelled().load(Ordering::Relaxed));
        tasks.cancel("first");
        assert!(active.cancelled().load(Ordering::Relaxed));
        drop(active);
        assert!(tasks.progress("first").is_none());
        let next = tasks.start("second".into()).unwrap();
        tasks.cancel("first");
        assert!(!next.cancelled().load(Ordering::Relaxed));
    }

    #[test]
    fn storage_confirmations_require_the_latest_single_use_picker_token() {
        let fixture = tempfile::tempdir().unwrap();
        let store = WorkspaceStore::new(fixture.path().join("app-data"));
        let folder = fixture.path().join("bare");
        std::fs::create_dir(&folder).unwrap();
        let mut selection = FolderSelection::default();
        let old = selection.begin();
        let latest = selection.begin();
        let review = || store.review_bare_storage(&folder).unwrap();
        assert!(
            selection
                .location_choice(old, review(), BareStorageReview::folder)
                .is_none()
        );
        let choice = selection
            .location_choice(latest, review(), BareStorageReview::folder)
            .unwrap();
        selection.cancel(&old.to_string());
        assert_eq!(
            selection.take_review(&choice.token).unwrap().folder(),
            choice.folder
        );
        assert!(selection.take_review(&choice.token).is_none());
        let next = selection.begin();
        let cancelled = selection
            .location_choice(next, review(), BareStorageReview::folder)
            .unwrap();
        selection.cancel(&cancelled.token);
        assert!(selection.take_review(&cancelled.token).is_none());
    }

    #[test]
    fn cancelling_a_review_rejects_a_late_result_for_its_token() {
        let (_fixture, late) = empty_choice();
        let mut slot = FolderSelection::default();
        let id = slot.begin();
        slot.cancel(&id.to_string());
        assert!(matches!(slot.resolve(id, late), FolderChoice::Cancelled));
    }

    #[test]
    fn a_new_selection_invalidates_previous_approval_and_late_results() {
        let (_fixture, choice) = empty_choice();
        let (_second_fixture, late_choice) = empty_choice();
        let mut selection = FolderSelection::<FolderReview>::default();
        let first = selection.begin();
        assert!(matches!(
            selection.resolve(first, choice),
            FolderChoice::Empty { .. }
        ));

        selection.begin();
        assert!(selection.take_review(&first.to_string()).is_none());
        assert!(matches!(
            selection.resolve(first, late_choice),
            FolderChoice::Cancelled
        ));
    }

    #[test]
    fn confirmation_can_be_used_once() {
        let (_fixture, choice) = empty_choice();
        let mut selection = FolderSelection::<FolderReview>::default();
        let id = selection.begin();
        selection.resolve(id, choice);

        assert!(selection.take_review(&id.to_string()).is_some());
        assert!(selection.take_review(&id.to_string()).is_none());
    }

    #[test]
    fn cancellation_invalidates_only_the_matching_review() {
        let (_fixture, choice) = empty_choice();
        let mut selection = FolderSelection::<FolderReview>::default();
        let id = selection.begin();
        selection.resolve(id, choice);
        selection.cancel("unused");
        assert!(selection.review.is_some());

        selection.cancel(&id.to_string());
        assert!(selection.take_review(&id.to_string()).is_none());
    }
}
