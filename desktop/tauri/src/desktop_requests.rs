use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
pub(crate) struct RequestSlot {
    generation: u64,
    active: Option<Arc<AtomicBool>>,
}

impl RequestSlot {
    pub(crate) fn begin(&mut self) -> String {
        if let Some(previous) = self.active.take() {
            previous.store(true, Ordering::Release);
        }
        self.generation += 1;
        self.active = Some(Arc::new(AtomicBool::new(false)));
        self.generation.to_string()
    }

    pub(crate) fn token(&self, id: &str) -> Option<Arc<AtomicBool>> {
        if id.parse::<u64>().ok() == Some(self.generation) {
            return self.active.clone();
        }
        None
    }

    pub(crate) fn finish(&mut self, id: &str) {
        if id.parse::<u64>().ok() == Some(self.generation)
            && let Some(flag) = self.active.take()
        {
            flag.store(true, Ordering::Release);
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
        let old_flag = active.token(&old_id).unwrap();
        let new_id = active.begin();
        let new_flag = active.token(&new_id).unwrap();
        assert!(old_flag.load(Ordering::Acquire));
        assert!(active.token(&old_id).is_none());
        active.finish(&old_id);
        assert!(!new_flag.load(Ordering::Acquire));
        active.finish(&new_id);
        assert!(new_flag.load(Ordering::Acquire));
        assert!(active.token(&new_id).is_none());
    }
}
