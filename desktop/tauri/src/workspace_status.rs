use std::{
    fs,
    io::ErrorKind,
    path::Path,
    sync::{
        Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::sync_channel,
    },
    thread,
    time::Duration,
};

use serde::Serialize;

use crate::{
    WorkspaceError, WorkspaceMember, WorkspaceStore, WorkspaceSummary, bare_storage,
    git::{Git, Observation},
    path_issue::{PathAsset, PathIssue, PathIssueKind},
    state::Registry,
    storage::{self, OpenDirectory},
};

const STATUS_WORKERS: usize = 4;
const GIT_UNAVAILABLE: &str = "Git is not available on PATH.";
static STATUS_SLOTS: StatusSlots = StatusSlots {
    active: Mutex::new(0),
    released: Condvar::new(),
};

struct StatusSlots {
    active: Mutex<usize>,
    released: Condvar,
}

struct StatusPermit<'a>(&'a StatusSlots);

impl StatusSlots {
    fn acquire(&self, cancel: &AtomicBool) -> Option<StatusPermit<'_>> {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        while !cancel.load(Ordering::Acquire) {
            if *active < STATUS_WORKERS {
                *active += 1;
                return Some(StatusPermit(self));
            }
            // Cancellation is also checked while all slots belong to other scans.
            (active, _) = self
                .released
                .wait_timeout(active, Duration::from_millis(25))
                .unwrap_or_else(PoisonError::into_inner);
        }
        None
    }
}

impl Drop for StatusPermit<'_> {
    fn drop(&mut self) {
        *self.0.active.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        self.0.released.notify_one();
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceStatus {
    pub rows: Vec<Row>,
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage_issue: Option<PathIssue>,
    #[serde(skip)]
    pub workspace: Option<WorkspaceSummary>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub id: String,
    pub folder: String,
    pub expected_branch: String,
    pub branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checkout_observation_started: Option<u64>,
    pub detached: bool,
    pub head: String,
    pub status: RowStatus,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<PathIssue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RowStatus {
    Clean,
    Dirty,
    Missing,
    Drift,
    Error,
    Unavailable,
}

impl WorkspaceStore {
    pub fn workspace_status(&self, id: &str) -> Result<WorkspaceStatus, WorkspaceError> {
        self.workspace_status_with_cancel(id, &AtomicBool::new(false), |_| {})
    }

    pub fn workspace_status_with_cancel(
        &self,
        id: &str,
        cancel: &AtomicBool,
        observe: impl FnMut(&Row),
    ) -> Result<WorkspaceStatus, WorkspaceError> {
        self.workspace_status_stream(id, cancel, |_| {}, observe)
    }

    pub fn workspace_status_stream(
        &self,
        id: &str,
        cancel: &AtomicBool,
        observe_workspace: impl FnOnce(&WorkspaceSummary),
        mut observe: impl FnMut(&Row),
    ) -> Result<WorkspaceStatus, WorkspaceError> {
        check_cancel(cancel)?;
        let (registry, workspace, members, _workspace_directory) =
            self.observe_workspace_folders(|sequence| {
                check_cancel(cancel)?;
                let registry = Registry::read(self.data_dir())?;
                let (workspace, members, directory) =
                    Self::members_with_directory_in_registry(&registry, id)
                        .map_err(|error| error.with_folder_observation(sequence))?;
                Ok::<_, WorkspaceError>((
                    registry,
                    workspace.with_folder_observation(sequence),
                    members,
                    directory,
                ))
            })?;
        check_cancel(cancel)?;
        observe_workspace(&workspace);
        check_cancel(cancel)?;
        if members.is_empty() {
            return Ok(WorkspaceStatus {
                rows: Vec::new(),
                warnings: Vec::new(),
                storage_issue: None,
                workspace: Some(workspace),
            });
        }

        let repos = match registry
            .bare_storage
            .as_ref()
            .map(|s| s.observe())
            .transpose()
        {
            Ok(Some(directory)) => directory,
            Ok(None) => {
                return WorkspaceStatus::storage_unavailable(
                    workspace,
                    members,
                    "Choose a bare repository folder under Storage in Settings.".to_owned(),
                    None,
                    cancel,
                    &mut observe,
                );
            }
            Err(issue) => {
                return WorkspaceStatus::storage_unavailable(
                    workspace,
                    members,
                    issue.message.clone(),
                    Some(issue),
                    cancel,
                    &mut observe,
                );
            }
        };
        let git = Git::find();
        let rows = inspect_members(
            &members,
            cancel,
            &STATUS_SLOTS,
            |member| {
                let mut row = Row::for_member(&workspace.folder, member);
                let checkout = workspace.folder.join(&member.repository);
                match inspect(
                    &registry,
                    &member.repository,
                    &repos,
                    &checkout,
                    git.as_ref(),
                    cancel,
                ) {
                    Ok((observation, started)) => {
                        row.checkout_observation_started = Some(started);
                        row.observe(observation, &checkout);
                    }
                    Err((status, issue)) => {
                        row.status = status;
                        row.detail = issue.as_ref().map_or_else(
                            || GIT_UNAVAILABLE.to_owned(),
                            |issue| issue.message.clone(),
                        );
                        row.issue = issue;
                    }
                }
                row
            },
            &mut observe,
        )?;
        let mut status = WorkspaceStatus::from_inspected_rows(rows, git.is_some());
        status.workspace = Some(workspace);
        Ok(status)
    }
}

impl WorkspaceStatus {
    fn from_inspected_rows(rows: Vec<Row>, git_available: bool) -> Self {
        let storage_issue = rows
            .iter()
            .filter_map(|row| row.issue.as_ref())
            .find(|issue| issue.asset == PathAsset::Storage)
            .cloned();
        let warnings = storage_issue
            .iter()
            .map(|issue| issue.message.clone())
            .chain((!git_available).then(|| GIT_UNAVAILABLE.to_owned()))
            .collect();
        Self {
            rows,
            warnings,
            storage_issue,
            workspace: None,
        }
    }

    fn storage_unavailable(
        workspace: WorkspaceSummary,
        members: Vec<WorkspaceMember>,
        reason: String,
        storage_issue: Option<PathIssue>,
        cancel: &AtomicBool,
        observe: &mut impl FnMut(&Row),
    ) -> Result<Self, WorkspaceError> {
        let mut rows = Vec::with_capacity(members.len());
        for member in members {
            check_cancel(cancel)?;
            let mut row = Row::for_member(&workspace.folder, &member);
            row.status = RowStatus::Unavailable;
            row.detail = reason.clone();
            row.issue = storage_issue.clone();
            observe(&row);
            rows.push(row);
        }
        check_cancel(cancel)?;
        Ok(Self {
            rows,
            warnings: vec![reason],
            storage_issue,
            workspace: Some(workspace),
        })
    }
}

fn inspect_members<T: Sync>(
    members: &[T],
    cancel: &AtomicBool,
    slots: &StatusSlots,
    inspect: impl Fn(&T) -> Row + Sync,
    observe: &mut impl FnMut(&Row),
) -> Result<Vec<Row>, WorkspaceError> {
    let workers = members.len().min(STATUS_WORKERS);
    let next = AtomicUsize::new(0);
    let mut rows = vec![None; members.len()];
    thread::scope(|scope| {
        let (sender, receiver) = sync_channel(workers);
        for _ in 0..workers {
            let sender = sender.clone();
            let inspect = &inspect;
            let next = &next;
            scope.spawn(move || {
                while !cancel.load(Ordering::Acquire) {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(member) = members.get(index) else {
                        break;
                    };
                    let Some(permit) = slots.acquire(cancel) else {
                        break;
                    };
                    let row = inspect(member);
                    drop(permit);
                    if sender.send((index, row)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        for (index, row) in receiver {
            if !cancel.load(Ordering::Acquire) {
                observe(&row);
                rows[index] = Some(row);
            }
        }
    });
    check_cancel(cancel)?;
    Ok(rows.into_iter().map(Option::unwrap).collect())
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), WorkspaceError> {
    if cancel.load(Ordering::Acquire) {
        return Err(WorkspaceError::new(
            "workspace_status_cancelled",
            "Workspace status inspection was canceled.",
        ));
    }
    Ok(())
}

fn inspect(
    registry: &Registry,
    repository: &str,
    repos: &OpenDirectory,
    checkout: &Path,
    git: Option<&Git>,
    cancel: &AtomicBool,
) -> Result<(Observation, u64), (RowStatus, Option<PathIssue>)> {
    let bare = bare_storage::observe_repository(registry, repos, repository).map_err(|issue| {
        let status = if issue.asset == PathAsset::Storage {
            RowStatus::Unavailable
        } else {
            RowStatus::Error
        };
        (status, Some(issue))
    })?;
    bare_storage::verify_repository_metadata(&bare)
        .map_err(|issue| (RowStatus::Error, Some(issue)))?;
    let issue = |kind, message| Some(PathIssue::new(PathAsset::Checkout, kind, checkout, message));
    let failure = |kind, message| (RowStatus::Error, issue(kind, message));
    let checkout_directory = match storage::open_directory(checkout) {
        Ok(directory) => directory,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let registration =
                git.map(|git| git.missing_worktree_is_registered(&bare.path, checkout, cancel));
            let (kind, message) = match registration {
                Some(Ok(true)) => (
                    PathIssueKind::StaleRegistration,
                    "The mapped checkout folder is missing, but Git still registers this path. Restore the original checkout and check again.".into(),
                ),
                Some(Ok(false)) => (
                    PathIssueKind::Missing,
                    "The mapped checkout folder is missing. Restore the original checkout and check again.".into(),
                ),
                Some(Err(reason)) => (
                    PathIssueKind::RegistrationUnverified,
                    format!("The mapped checkout folder is missing and its Git registration is unverified. {reason}"),
                ),
                None => (
                    PathIssueKind::RegistrationUnverified,
                    "The mapped checkout folder is missing. Install Git to check its registration.".into(),
                ),
            };
            return Err((RowStatus::Missing, issue(kind, message)));
        }
        Err(error) => {
            let (kind, message) = match PathIssueKind::from_directory_error(&error) {
                PathIssueKind::Replaced => (
                    PathIssueKind::CheckoutOccupied,
                    "The mapped checkout path is occupied by a file or filesystem link.".into(),
                ),
                _ => (
                    PathIssueKind::Inaccessible,
                    format!("Could not inspect the mapped checkout folder: {error}"),
                ),
            };
            return Err(failure(kind, message));
        }
    };
    let checkout = &checkout_directory.path;

    let link = fs::symlink_metadata(checkout.join(".git")).map_err(|error| {
        let kind = if error.kind() == ErrorKind::NotFound {
            PathIssueKind::InvalidGit
        } else {
            PathIssueKind::Inaccessible
        };
        failure(
            kind,
            format!("Could not inspect the checkout's Git link: {error}"),
        )
    })?;
    if link.is_dir() && !storage::is_link(&link) {
        return Err(failure(
            PathIssueKind::CheckoutOccupied,
            "The mapped checkout path contains its own .git directory. A managed checkout requires a linked worktree.".into(),
        ));
    }
    if !link.is_file() || storage::is_link(&link) {
        return Err(failure(
            PathIssueKind::InvalidGit,
            "The checkout's Git link must be a regular file.".into(),
        ));
    }
    let git = git.ok_or((RowStatus::Unavailable, None))?;
    git.verify_worktree(checkout, &bare.path, cancel)
        .map_err(|message| failure(PathIssueKind::InvalidGit, message))?;
    git.status_with_observation(checkout, cancel)
        .map_err(|message| failure(PathIssueKind::StatusUnavailable, message))
}

impl Row {
    fn for_member(workspace: &Path, member: &WorkspaceMember) -> Self {
        Row {
            id: member.repository.clone(),
            folder: workspace
                .join(&member.repository)
                .to_string_lossy()
                .into_owned(),
            expected_branch: member.branch.clone(),
            branch: String::new(),
            checkout_observation_started: None,
            detached: false,
            head: String::new(),
            status: RowStatus::Error,
            detail: String::new(),
            issue: None,
            ahead: None,
            behind: None,
        }
    }

    fn observe(&mut self, state: Observation, checkout: &Path) {
        self.branch = state.branch;
        self.detached = state.detached;
        self.head = state.head;
        self.ahead = state.ahead;
        self.behind = state.behind;
        let changes = match state.changes {
            0 => String::new(),
            1 => "1 local change.".to_owned(),
            count => format!("{count} local changes."),
        };
        if state.detached || self.branch != self.expected_branch {
            self.status = RowStatus::Drift;
            let actual = if state.detached {
                "HEAD is detached".to_owned()
            } else {
                format!("checked out {}", self.branch)
            };
            self.detail = format!("Expected {}, {actual}.", self.expected_branch);
            if !changes.is_empty() {
                self.detail.push(' ');
                self.detail.push_str(&changes);
            }
            self.issue = Some(PathIssue::new(
                PathAsset::Checkout,
                PathIssueKind::BranchChanged,
                checkout,
                self.detail.clone(),
            ));
        } else if changes.is_empty() {
            self.status = RowStatus::Clean;
            self.detail = "Working tree is clean.".to_owned();
        } else {
            self.status = RowStatus::Dirty;
            self.detail = changes;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::RecvTimeoutError;

    fn row(id: &str) -> Row {
        Row::for_member(
            Path::new("workspace"),
            &WorkspaceMember {
                repository: id.into(),
                branch: "main".into(),
            },
        )
    }

    fn slots() -> StatusSlots {
        StatusSlots {
            active: Mutex::new(0),
            released: Condvar::new(),
        }
    }

    #[test]
    fn a_workers_storage_issue_is_also_reported_for_the_workspace() {
        let issue = PathIssue::new(
            PathAsset::Storage,
            PathIssueKind::Replaced,
            Path::new("storage"),
            "The storage folder was replaced during inspection.",
        );
        let mut unavailable = row("affected");
        unavailable.status = RowStatus::Unavailable;
        unavailable.issue = Some(issue.clone());
        let status = WorkspaceStatus::from_inspected_rows(vec![row("first"), unavailable], true);
        assert_eq!(status.storage_issue.as_ref(), Some(&issue));
        assert_eq!(status.warnings, [issue.message]);
    }

    #[test]
    fn worker_completion_streams_before_a_slow_row_and_the_final_snapshot_stays_ordered() {
        let (release, slow) = sync_channel(1);
        let slow = Mutex::new(slow);
        let mut completed = Vec::new();
        let rows = inspect_members(
            &["slow", "fast"],
            &AtomicBool::new(false),
            &slots(),
            |id| {
                if *id == "slow" {
                    slow.lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                }
                row(id)
            },
            &mut |row| {
                completed.push(row.id.clone());
                if row.id == "fast" {
                    release.send(()).unwrap();
                }
            },
        )
        .unwrap();
        assert_eq!(completed, ["fast", "slow"]);
        assert_eq!([rows[0].id.as_str(), rows[1].id.as_str()], ["slow", "fast"]);
    }

    #[test]
    fn canceling_a_scan_waiting_on_other_scans_does_not_start_its_member() {
        let slots = slots();
        let other_scan = AtomicBool::new(false);
        let _busy: Vec<_> = (0..STATUS_WORKERS)
            .map(|_| slots.acquire(&other_scan).unwrap())
            .collect();
        let cancel = AtomicBool::new(false);
        let (started, member) = sync_channel(1);
        thread::scope(|scope| {
            let waiting = scope.spawn(|| {
                inspect_members(
                    &["waiting"],
                    &cancel,
                    &slots,
                    |id| {
                        started.send(()).unwrap();
                        row(id)
                    },
                    &mut |_| {},
                )
            });
            assert_eq!(
                member.recv_timeout(Duration::from_millis(100)),
                Err(RecvTimeoutError::Timeout)
            );
            cancel.store(true, Ordering::Release);
            let error = waiting
                .join()
                .unwrap()
                .err()
                .expect("the waiting scan was canceled");
            assert_eq!(error.code(), "workspace_status_cancelled");
            assert!(member.try_recv().is_err());
        });
    }
}
