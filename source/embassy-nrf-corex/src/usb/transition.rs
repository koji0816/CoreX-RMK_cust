//! Scoped USB workaround cleanup. Also exercised directly by host tests.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Phase { Enable, Wake }
pub(super) trait Backend {
    fn stop(&self);
    fn finish(&self, phase: Phase);
}
pub(super) struct Transition<B: Backend> {
    backend: B,
    pending: Option<Phase>,
    armed: bool,
}
impl<B: Backend> Transition<B> {
    pub(super) fn new(backend: B, phase: Phase) -> Self {
        Self { backend, pending: Some(phase), armed: true }
    }
    pub(super) fn finish_workaround(&mut self) {
        if let Some(phase) = self.pending.take() { self.backend.finish(phase); }
    }
    pub(super) fn complete(mut self) {
        self.finish_workaround();
        self.armed = false;
    }
}
impl<B: Backend> Drop for Transition<B> {
    fn drop(&mut self) {
        if self.armed {
            self.backend.stop();
            self.finish_workaround();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};
    #[derive(Clone, Default)] struct Fake(Rc<RefCell<Vec<&'static str>>>);
    impl Backend for Fake {
        fn stop(&self) { self.0.borrow_mut().push("stop"); }
        fn finish(&self, p: Phase) { self.0.borrow_mut().push(if p == Phase::Enable {"enable-post"} else {"wake-post"}); }
    }
    #[test] fn canceled_enable_stops_before_post_exactly_once() {
        let f=Fake::default();drop(Transition::new(f.clone(), Phase::Enable));
        assert_eq!(*f.0.borrow(), ["stop", "enable-post"]);
    }
    #[test] fn canceled_wake_only_completes_wake_workaround() {
        let f=Fake::default();drop(Transition::new(f.clone(), Phase::Wake));
        assert_eq!(*f.0.borrow(), ["stop", "wake-post"]);
    }
    #[test] fn canceled_power_wait_does_not_repeat_finished_workaround() {
        let f=Fake::default();let mut t=Transition::new(f.clone(), Phase::Enable);
        t.finish_workaround();drop(t);assert_eq!(*f.0.borrow(), ["enable-post", "stop"]);
    }
    #[test] fn successful_enable_does_not_stop_or_repeat_post() {
        let f=Fake::default();let mut t=Transition::new(f.clone(), Phase::Enable);
        t.finish_workaround();t.complete();assert_eq!(*f.0.borrow(), ["enable-post"]);
    }
    #[test] fn successful_wake_does_not_stop() {
        let f=Fake::default();Transition::new(f.clone(), Phase::Wake).complete();
        assert_eq!(*f.0.borrow(), ["wake-post"]);
    }
}
