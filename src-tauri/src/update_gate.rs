//! Game registration and exit reservation are called under the same
//! AppState::running lock. The atomic bit outlives that short critical section
//! during verification, helper startup and the asynchronous exit.
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
pub(crate) struct UpdateGate(AtomicBool);

impl UpdateGate {
    pub(crate) fn exiting(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub(crate) fn reserve(&self, no_games: bool) -> Option<Reservation<'_>> {
        (no_games && self.0.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok())
            .then(|| Reservation { gate: self, committed: false })
    }
}

pub(crate) struct Reservation<'a> {
    gate: &'a UpdateGate,
    committed: bool,
}
impl Reservation<'_> {
    pub(crate) fn commit(mut self) {
        self.committed = true;
    }
}
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.committed { self.gate.0.store(false, Ordering::Release); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn game_or_preparation_prevents_exit() {
        let gate = UpdateGate::default();
        assert!(gate.reserve(false).is_none());
        assert!(!gate.exiting());
    }
    #[test]
    fn cancelling_or_failing_an_install_unblocks_launches() {
        let gate = UpdateGate::default();
        let working = gate.reserve(true).unwrap();
        assert!(gate.exiting());
        assert!(gate.reserve(true).is_none());
        assert!(gate.exiting());
        drop(working);
        assert!(!gate.exiting());
        assert!(gate.reserve(true).is_some());
    }
    #[test]
    fn successful_handoff_blocks_all_launches_until_exit() {
        let gate = UpdateGate::default();
        gate.reserve(true).unwrap().commit();
        assert!(gate.reserve(true).is_none());
        assert!(gate.exiting());
    }
}
