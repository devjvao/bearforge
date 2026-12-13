use crate::{DesktopState, desktop_requests::RequestSlot};
use bearforge_tauri::WorkspacePullRequests;
use std::{collections::BTreeMap, sync::MutexGuard};
use tauri::State;

const CANCELED: &str = "Pull request inspection was canceled.";
const OPEN_FAILED: &str =
    "Could not open this pull request. Check your default browser and try again.";

#[derive(Default)]
pub(crate) struct PullRequestInspections {
    requests: RequestSlot,
    workspace_id: String,
    links: BTreeMap<(String, u64), String>,
}

impl PullRequestInspections {
    fn finish(&mut self, id: &str, snapshot: Option<&WorkspacePullRequests>) -> Result<(), String> {
        if !self.requests.is_current(id) {
            return Err(CANCELED.into());
        }
        self.requests.finish(id);
        if let Some(snapshot) = snapshot {
            self.workspace_id.clone_from(&snapshot.workspace_id);
            self.links.clear();
            for row in &snapshot.rows {
                for pr in &row.pull_requests {
                    self.links
                        .insert((row.repository_id.clone(), pr.number), pr.url.clone());
                }
            }
        }
        Ok(())
    }

    fn link(
        &self,
        workspace_id: &str,
        repository_id: String,
        number: u64,
    ) -> Result<String, String> {
        if workspace_id == self.workspace_id
            && let Some(url) = self.links.get(&(repository_id, number))
        {
            return Ok(url.clone());
        }
        Err("Inspect pull requests again to open this pull request.".into())
    }
}

fn inspections(state: &DesktopState) -> Result<MutexGuard<'_, PullRequestInspections>, String> {
    state
        .inspections
        .lock()
        .map_err(|_| "Could not access the current pull request inspection.".into())
}

#[tauri::command]
pub(crate) fn begin_pull_request_inspection(
    state: State<'_, DesktopState>,
) -> Result<String, String> {
    Ok(inspections(&state)?.requests.begin())
}

#[tauri::command]
pub(crate) fn cancel_pull_request_inspection(
    state: State<'_, DesktopState>,
    request_id: String,
) -> Result<(), String> {
    inspections(&state)?.requests.finish(&request_id);
    Ok(())
}

#[tauri::command]
pub(crate) async fn inspect_workspace_pull_requests(
    state: State<'_, DesktopState>,
    workspace_id: String,
    connection_id: Option<String>,
    request_id: Option<String>,
) -> Result<WorkspacePullRequests, String> {
    let (id, flag) = {
        let mut active = inspections(&state)?;
        let id = request_id.unwrap_or_else(|| active.requests.begin());
        let flag = active.requests.claim(&id).ok_or(CANCELED)?;
        (id, flag)
    };
    let store = state.store.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        store.inspect_workspace_pull_requests_with_cancel(
            &workspace_id,
            connection_id.as_deref(),
            &flag,
        )
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|result| result.map_err(|e| e.to_string()));
    inspections(&state)?.finish(&id, result.as_ref().ok())?;
    result
}

#[tauri::command]
pub(crate) async fn open_pull_request(
    state: State<'_, DesktopState>,
    workspace_id: String,
    repository_id: String,
    number: u64,
) -> Result<(), String> {
    // Only the provider adapter supplies URLs, after validating the installation and PR path.
    let url = inspections(&state)?.link(&workspace_id, repository_id, number)?;
    tauri::async_runtime::spawn_blocking(move || open_in_browser(&url))
        .await
        .map_err(|_| OPEN_FAILED)?
        .map_err(|_| OPEN_FAILED.into())
}

#[cfg(windows)]
fn open_in_browser(url: &str) -> Result<(), ()> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Foundation::RPC_E_CHANGED_MODE,
        System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        },
        UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };

    let wide_url: Vec<_> = url.encode_utf16().chain(Some(0)).collect();
    // SAFETY: initialize COM on this worker for shell extensions. A pre-existing apartment is usable.
    let com = unsafe {
        CoInitializeEx(
            null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    if com < 0 && com != RPC_E_CHANGED_MODE {
        return Err(());
    }
    // SAFETY: wide_url and the static verb are NUL-terminated and live through the call.
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            windows_sys::core::w!("open"),
            wide_url.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if com >= 0 {
        // SAFETY: balance our successful initialization on this same thread.
        unsafe { CoUninitialize() };
    }
    ((result as isize) > 32).then_some(()).ok_or(())
}

#[cfg(target_os = "macos")]
fn open_in_browser(url: &str) -> Result<(), ()> {
    use std::process::{Command, Stdio};
    let status = Command::new("/usr/bin/open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| ())?;
    status.success().then_some(()).ok_or(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_in_browser(url: &str) -> Result<(), ()> {
    gio::AppInfo::launch_default_for_uri(url, None::<&gio::AppLaunchContext>).map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bearforge_tauri::{PullRequestObservation, connections::ProviderPullRequest};

    fn observation(repository: &str, number: u64) -> PullRequestObservation {
        PullRequestObservation {
            repository_id: repository.into(),
            branch: Some("feature".into()),
            checkout_observation: Some(1),
            observed_at: 100,
            pull_requests: vec![ProviderPullRequest {
                number,
                title: "Change".into(),
                target_branch: "main".into(),
                state: "open".into(),
                url: format!("https://git.example.test/team/{repository}/pull/{number}"),
            }],
            error: None,
        }
    }

    #[test]
    fn opening_a_pr_resolves_only_the_observed_workspace_repository_and_number() {
        let snapshot = WorkspacePullRequests {
            workspace_id: "work".into(),
            rows: vec![observation("one", 10), observation("two", 10)],
        };
        let mut active = PullRequestInspections::default();
        let id = active.requests.begin();
        active.finish(&id, Some(&snapshot)).unwrap();
        for repo in ["one", "two"] {
            assert_eq!(
                active.link("work", repo.into(), 10).unwrap(),
                format!("https://git.example.test/team/{repo}/pull/10")
            );
        }
        for (workspace, repository, number) in [
            ("other", "one", 10),
            ("work", "unknown", 10),
            ("work", "one", 11),
            ("work", "https://other.example.test", 10),
        ] {
            assert!(active.link(workspace, repository.into(), number).is_err());
        }
    }

    #[test]
    fn only_a_successful_current_inspection_replaces_browser_links() {
        let old_snapshot = WorkspacePullRequests {
            workspace_id: "work".into(),
            rows: vec![observation("one", 1)],
        };
        let new_snapshot = WorkspacePullRequests {
            workspace_id: "work".into(),
            rows: vec![observation("one", 2)],
        };
        let mut active = PullRequestInspections::default();
        let id = active.requests.begin();
        active.finish(&id, Some(&old_snapshot)).unwrap();

        let stale = active.requests.begin();
        let failed = active.requests.begin();
        assert!(active.finish(&stale, Some(&new_snapshot)).is_err());
        active.finish(&failed, None).unwrap();
        let canceled = active.requests.begin();
        active.requests.finish(&canceled);
        assert!(active.finish(&canceled, Some(&new_snapshot)).is_err());
        assert!(active.link("work", "one".into(), 1).is_ok());
        assert!(active.link("work", "one".into(), 2).is_err());

        let id = active.requests.begin();
        active.finish(&id, Some(&new_snapshot)).unwrap();
        assert!(active.link("work", "one".into(), 1).is_err());
        assert!(active.link("work", "one".into(), 2).is_ok());
    }
}
