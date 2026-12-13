use crate::DesktopState;
use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicBool, Ordering},
};
use tauri::State;

#[derive(Default)]
pub(crate) struct RunningOperations(Mutex<Option<RunStatus>>);

struct RunStatus {
    id: String,
    phase: String,
    cancelled: Arc<AtomicBool>,
}

pub(crate) struct OperationRun {
    tasks: Arc<RunningOperations>,
    cancelled: Arc<AtomicBool>,
}

impl RunningOperations {
    fn slot(&self) -> MutexGuard<'_, Option<RunStatus>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn start(self: &Arc<Self>, id: String) -> Result<OperationRun, String> {
        if id.is_empty() || id.len() > 128 {
            return Err("The operation request is invalid.".into());
        }
        let mut slot = self.slot();
        if slot.is_some() {
            return Err("A repository operation is already running.".into());
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        *slot = Some(RunStatus {
            id,
            phase: "Checking the reviewed repository…".into(),
            cancelled: cancelled.clone(),
        });
        Ok(OperationRun {
            tasks: self.clone(),
            cancelled,
        })
    }

    pub(crate) fn progress(&self, id: &str) -> Option<String> {
        self.slot()
            .as_ref()
            .filter(|run| run.id == id)
            .map(|run| run.phase.clone())
    }

    pub(crate) fn cancel(&self, id: &str) -> bool {
        if let Some(run) = self.slot().as_ref().filter(|run| run.id == id) {
            run.cancelled.store(true, Ordering::Release);
            return true;
        }
        false
    }
}

impl OperationRun {
    pub(crate) fn report(&self, phase: &str) {
        if let Some(run) = self.tasks.slot().as_mut() {
            run.phase = phase.to_owned();
        }
    }

    pub(crate) fn cancelled(&self) -> &AtomicBool {
        &self.cancelled
    }
}

impl Drop for OperationRun {
    fn drop(&mut self) {
        self.tasks.slot().take();
    }
}

#[tauri::command]
pub(crate) fn get_operation_progress(
    state: State<'_, DesktopState>,
    request_id: String,
) -> Option<String> {
    state.operations.progress(&request_id)
}

#[tauri::command]
pub(crate) fn pause_operation(state: State<'_, DesktopState>, request_id: String) -> bool {
    state.operations.cancel(&request_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_reports_whether_the_operation_was_registered() {
        let operations = Arc::new(RunningOperations::default());
        assert!(!operations.cancel("repair"));
        let run = operations.start("repair".into()).unwrap();
        assert!(!operations.cancel("previous"));
        assert!(operations.cancel("repair"));
        assert!(run.cancelled().load(Ordering::Acquire));
        drop(run);
        assert!(!operations.cancel("repair"));
    }
}
