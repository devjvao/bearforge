use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
pub(crate) struct RequestSlot {
    generation: u64,
    active: Option<Request>,
}

struct Request {
    cancel: Arc<AtomicBool>,
    claimed: bool,
}

impl RequestSlot {
    pub(crate) fn begin(&mut self) -> String {
        if let Some(previous) = self.active.take() {
            previous.cancel.store(true, Ordering::Release);
        }
        self.generation += 1;
        self.active = Some(Request {
            cancel: Arc::new(AtomicBool::new(false)),
            claimed: false,
        });
        self.generation.to_string()
    }

    pub(crate) fn claim(&mut self, id: &str) -> Option<Arc<AtomicBool>> {
        if !self.is_current(id) {
            return None;
        }
        let request = self.active.as_mut()?;
        if std::mem::replace(&mut request.claimed, true) {
            return None;
        }
        Some(Arc::clone(&request.cancel))
    }

    pub(crate) fn is_current(&self, id: &str) -> bool {
        self.active.is_some() && id.parse::<u64>().ok() == Some(self.generation)
    }

    pub(crate) fn finish(&mut self, id: &str) {
        if id.parse::<u64>().ok() == Some(self.generation)
            && let Some(flag) = self.active.take()
        {
            flag.cancel.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delayed_cancellation_only_stops_its_own_inspection() {
        let mut active = RequestSlot::default();
        let old_id = active.begin();
        let old_flag = active.claim(&old_id).unwrap();
        let new_id = active.begin();
        let new_flag = active.claim(&new_id).unwrap();
        assert!(old_flag.load(Ordering::Acquire));
        assert!(!active.is_current(&old_id));
        active.finish(&old_id);
        assert!(!new_flag.load(Ordering::Acquire));
        active.finish(&new_id);
        assert!(new_flag.load(Ordering::Acquire));
        assert!(!active.is_current(&new_id));
    }

    #[test]
    fn only_one_worker_can_claim_a_request() {
        let mut active = RequestSlot::default();
        let old_id = active.begin();
        let request_id = active.begin();
        assert!(active.claim(&old_id).is_none());
        let cancel = active.claim(&request_id).unwrap();
        assert!(active.claim(&request_id).is_none());
        assert!(active.is_current(&request_id));
        active.finish(&request_id);
        assert!(cancel.load(Ordering::Acquire));
        assert!(!active.is_current(&request_id));
    }
}
