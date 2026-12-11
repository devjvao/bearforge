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
    WorkspaceError, WorkspaceMember, WorkspaceStore,
    git::{Git, Observation},
    state::Registry,
    storage,
};

const STATUS_WORKERS: usize = 4;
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
pub struct WorkspaceStatus {
    pub rows: Vec<Row>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Serialize)]
pub struct Row {
    pub id: String,
    pub folder: String,
    pub branch: String,
    pub head: String,
    pub status: RowStatus,
    pub detail: String,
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
        mut observe: impl FnMut(&Row),
    ) -> Result<WorkspaceStatus, WorkspaceError> {
        check_cancel(cancel)?;
        let registry = Registry::read(self.data_dir())?;
        let (workspace, members) = Self::members_in_registry(&registry, id)?;
        check_cancel(cancel)?;
        if members.is_empty() {
            return Ok(WorkspaceStatus {
                rows: Vec::new(),
                warnings: Vec::new(),
            });
        }

        let repos = match registry.bare_storage.as_ref().map(|s| s.open()).transpose() {
            Ok(Some(directory)) => directory,
            Ok(None) => {
                return WorkspaceStatus::storage_unavailable(
                    &workspace.folder,
                    members,
                    "Choose a bare repository folder under Storage in Settings.".to_owned(),
                    cancel,
                    &mut observe,
                );
            }
            Err(error) => {
                return WorkspaceStatus::storage_unavailable(
                    &workspace.folder,
                    members,
                    error.to_string(),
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
                let bare = repos.path.join(format!("{}.git", member.repository));
                match inspect(
                    &registry,
                    &member.repository,
                    &bare,
                    &checkout,
                    git.as_ref(),
                    cancel,
                ) {
                    Ok(observation) => row.observe(observation, &member.branch),
                    Err((status, detail)) => {
                        row.status = status;
                        row.detail = detail;
                    }
                }
                row
            },
            &mut observe,
        )?;
        let warnings = git
            .is_none()
            .then(|| "Git is not available on PATH.".to_owned())
            .into_iter()
            .collect();
        Ok(WorkspaceStatus { rows, warnings })
    }
}

impl WorkspaceStatus {
    fn storage_unavailable(
        folder: &Path,
        members: Vec<WorkspaceMember>,
        reason: String,
        cancel: &AtomicBool,
        observe: &mut impl FnMut(&Row),
    ) -> Result<Self, WorkspaceError> {
        let mut rows = Vec::with_capacity(members.len());
        for member in members {
            check_cancel(cancel)?;
            let mut row = Row::for_member(folder, &member);
            row.status = RowStatus::Unavailable;
            row.detail = reason.clone();
            observe(&row);
            rows.push(row);
        }
        check_cancel(cancel)?;
        Ok(Self {
            rows,
            warnings: vec![reason],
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
    bare: &Path,
    checkout: &Path,
    git: Option<&Git>,
    cancel: &AtomicBool,
) -> Result<Observation, (RowStatus, String)> {
    let failure = |message| (RowStatus::Error, message);
    let bare = storage::open_directory(bare)
        .map_err(|_| failure("The managed bare repository is missing or replaced.".into()))?;
    registry
        .verify_repository_identity(repository, &bare.identity)
        .map_err(|e| failure(e.to_string()))?;
    if !is_real_directory(checkout).map_err(failure)? {
        return Err((
            RowStatus::Missing,
            "The mapped checkout folder is missing.".to_owned(),
        ));
    }

    let link = fs::symlink_metadata(checkout.join(".git")).map_err(|error| {
        failure(format!(
            "Could not inspect the checkout's Git link: {error}"
        ))
    })?;
    if !link.is_file() || crate::storage::is_link(&link) {
        return Err(failure(
            "The checkout's Git link is not a regular file.".to_owned(),
        ));
    }
    let git = git.ok_or_else(|| {
        (
            RowStatus::Unavailable,
            "Git is not available on PATH.".to_owned(),
        )
    })?;
    git.verify_worktree(checkout, &bare.path, cancel)
        .map_err(failure)?;
    git.status(checkout, cancel).map_err(failure)
}

fn is_real_directory(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !crate::storage::is_link(&metadata) => Ok(true),
        Ok(_) => Err(format!("{} is not a real directory.", path.display())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("Could not inspect {}: {error}", path.display())),
    }
}

impl Row {
    fn for_member(workspace: &Path, member: &WorkspaceMember) -> Self {
        Row {
            id: member.repository.clone(),
            folder: workspace
                .join(&member.repository)
                .to_string_lossy()
                .into_owned(),
            branch: String::new(),
            head: String::new(),
            status: RowStatus::Error,
            detail: String::new(),
            ahead: None,
            behind: None,
        }
    }

    fn observe(&mut self, state: Observation, expected: &str) {
        self.branch = state.branch;
        self.head = state.head;
        self.ahead = state.ahead;
        self.behind = state.behind;
        let changes = match state.changes {
            0 => String::new(),
            1 => "1 local change.".to_owned(),
            count => format!("{count} local changes."),
        };
        if state.detached || self.branch != expected {
            self.status = RowStatus::Drift;
            let actual = if state.detached {
                "HEAD is detached".to_owned()
            } else {
                format!("checked out {}", self.branch)
            };
            self.detail = format!("Expected {expected}, {actual}.");
            if !changes.is_empty() {
                self.detail.push(' ');
                self.detail.push_str(&changes);
            }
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
