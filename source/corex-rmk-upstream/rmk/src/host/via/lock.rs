//! Vial's physical-presence challenge: five seconds of continuous key hold.

use core::cell::Cell;

use embassy_time::{Duration, Instant};

use crate::host::lock::HostLock;
use crate::keymap::KeyMap;

const HOLD_STEPS: u8 = 50;
const HOLD_STEP: Duration = Duration::from_millis(100);
// Vial normally polls every 200 ms; allow brief host/transport scheduling stalls.
const POLL_WINDOW: Duration = Duration::from_secs(2);

pub(super) struct VialLock<'a> {
    gate: HostLock<'a>,
    keymap: &'a KeyMap<'a>,
    requested: Cell<bool>,
    hold_since: Cell<Option<Instant>>,
    last_release_generation: Cell<u32>,
}

impl<'a> VialLock<'a> {
    pub fn new(keys: &'a [(u8, u8)], keymap: &'a KeyMap<'a>, insecure: bool) -> Self {
        keymap.watch_vial_unlock_keys(keys);
        Self {
            gate: HostLock::new(keys, keymap, insecure, POLL_WINDOW),
            keymap,
            requested: Cell::new(false),
            hold_since: Cell::new(None),
            last_release_generation: Cell::new(keymap.vial_unlock_release_generation()),
        }
    }

    pub fn is_unlocked(&self) -> bool {
        self.gate.is_unlocked()
    }
    pub fn is_unlocking(&self) -> bool {
        let active = self.gate.is_unlocking();
        if !active {
            self.hold_since.set(None);
        }
        active
    }

    pub fn start(&self) {
        if !self.is_unlocked() {
            self.requested.set(true);
            self.gate.unlocking();
            self.last_release_generation.set(self.keymap.vial_unlock_release_generation());
            self.hold_since.set(self.gate.all_unlock_keys_held().then(Instant::now));
        }
    }

    pub fn poll(&self) -> u8 {
        if self.is_unlocked() {
            return 0;
        }
        if !self.requested.get() {
            return HOLD_STEPS;
        }

        let active = self.is_unlocking();
        let generation = self.keymap.vial_unlock_release_generation();
        let released = self.last_release_generation.replace(generation) != generation;
        self.gate.unlocking();
        if !self.gate.all_unlock_keys_held() {
            self.hold_since.set(None);
        } else if !active || released || self.hold_since.get().is_none() {
            // On timeout restart at zero progress: Vial ignores the inactive
            // flag and never sends another Start. A previous explicit Start
            // is still required, and Lock cancels this retry permission.
            self.hold_since.set(Some(Instant::now()));
        }

        let elapsed_steps = self
            .hold_since
            .get()
            .map_or(0, |since| since.elapsed().as_millis() / HOLD_STEP.as_millis());
        let remaining = HOLD_STEPS - elapsed_steps.min(HOLD_STEPS as u64) as u8;
        if remaining == 0 {
            self.gate.unlock();
            self.requested.set(false);
            self.hold_since.set(None);
        }
        remaining
    }

    pub fn lock(&self) {
        self.gate.lock();
        self.requested.set(false);
        self.hold_since.set(None);
    }
}
