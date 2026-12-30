//! Hold-to-flick recognition and a bounded, local shortcut queue.
//!
//! Assignments live in ordinary Vial keymap cells. This module does not change
//! the storage schema or serialize virtual events over the split connection.
use core::cell::RefCell;

use embassy_sync::{blocking_mutex::Mutex, channel::Channel};
use embassy_time::{Duration, Instant};
use rmk_types::{
    action::{Action, KeyAction},
    keycode::{HidKeyCode, KeyCode},
    modifier::ModifierCombination,
};

use crate::{
    RawMutex,
    channel::OutputTarget,
    event::{KeyboardEvent, KeyboardEventPos},
    keymap::KeyMap,
};

/// Up, down, left, right; deliberately independent of physical key positions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

/// Minimum cooldown between consecutive flicks in a single gesture hold.
const REPEAT_COOLDOWN_MS: u64 = 160;
/// Minimum quiet pause (low travel or poll gap) before re-arming a repeat flick.
const QUIET_GAP_MS: u64 = 45;
/// Maximum L1 motion per frame (`|x| + |y|`) considered quiet during cooldown.
const QUIET_TRAVEL_MAX: i32 = 1;

/// Repeatable flick recognizer with quiet-gap cooldown. Slow drift and ambiguous
/// diagonals do not fire; consecutive flicks require both `>= 160ms` cooldown and
/// a `>= 45ms` quiet gap so inertia never double-fires.
#[derive(Clone, Copy, Debug)]
pub struct Recognizer {
    threshold: i32,
    x: i32,
    y: i32,
    window: Option<u64>,
    fired_at: Option<u64>,
    last_motion_ms: Option<u64>,
    quiet_since: Option<u64>,
    quiet_satisfied: bool,
}
impl Recognizer {
    pub const fn new(threshold: u16) -> Self {
        Self {
            threshold: threshold as i32,
            x: 0,
            y: 0,
            window: None,
            fired_at: None,
            last_motion_ms: None,
            quiet_since: None,
            quiet_satisfied: false,
        }
    }
    pub fn motion(&mut self, x: i16, y: i16, now_ms: u64) -> Option<Direction> {
        if let Some(fired_at_ms) = self.fired_at {
            let travel = i32::from(x).abs().saturating_add(i32::from(y).abs());
            let poll_gap = self
                .last_motion_ms
                .map_or(0, |last| now_ms.saturating_sub(last));
            self.last_motion_ms = Some(now_ms);

            let quiet_by_gap = poll_gap >= QUIET_GAP_MS;
            let quiet_by_low_travel = if travel <= QUIET_TRAVEL_MAX {
                let start = *self.quiet_since.get_or_insert(now_ms);
                now_ms.saturating_sub(start) >= QUIET_GAP_MS
            } else {
                let elapsed_quiet = self
                    .quiet_since
                    .is_some_and(|start| now_ms.saturating_sub(start) >= QUIET_GAP_MS);
                self.quiet_since = None;
                elapsed_quiet
            };
            if quiet_by_gap || quiet_by_low_travel {
                self.quiet_satisfied = true;
            }

            if now_ms.saturating_sub(fired_at_ms) >= REPEAT_COOLDOWN_MS && self.quiet_satisfied {
                self.fired_at = None;
                self.quiet_since = None;
                self.quiet_satisfied = false;
                self.x = 0;
                self.y = 0;
                if travel <= QUIET_TRAVEL_MAX {
                    self.window = None;
                    return None;
                }
                self.window = Some(now_ms);
            } else {
                return None;
            }
        } else {
            self.last_motion_ms = Some(now_ms);
        }
        if self
            .window
            .is_none_or(|start| now_ms.saturating_sub(start) > 240)
        {
            self.x = 0;
            self.y = 0;
            self.window = Some(now_ms);
        }
        self.x = self
            .x
            .saturating_add(i32::from(x))
            .clamp(-1_000_000, 1_000_000);
        self.y = self
            .y
            .saturating_add(i32::from(y))
            .clamp(-1_000_000, 1_000_000);
        let ax = self.x.abs();
        let ay = self.y.abs();
        let direction = if ax >= self.threshold && ax * 2 > ay * 3 {
            Some(if self.x < 0 {
                Direction::Left
            } else {
                Direction::Right
            })
        } else if ay >= self.threshold && ay * 2 > ax * 3 {
            Some(if self.y < 0 {
                Direction::Up
            } else {
                Direction::Down
            })
        } else {
            None
        };
        if direction.is_some() {
            self.fired_at = Some(now_ms);
            self.quiet_since = None;
            self.quiet_satisfied = false;
            self.x = 0;
            self.y = 0;
            self.window = None;
        }
        direction
    }
}

#[derive(Clone, Copy)]
pub struct Config {
    pub trigger_user: u8,
    /// (layer, row, column); up, down, left, right, then sensitivity.
    pub cells: [(u8, u8, u8); 5],
    pub sensitivity_users: [u8; 3],
    pub thresholds: [u16; 3],
}
impl Config {
    fn values(self, keymap: &KeyMap<'_>) -> [KeyAction; 5] {
        self.cells
            .map(|(layer, row, col)| keymap.action_at_pos(usize::from(layer), row, col))
    }
    fn threshold(self, setting: KeyAction) -> Option<u16> {
        let KeyAction::Single(Action::User(id)) = setting else {
            return None;
        };
        self.sensitivity_users
            .iter()
            .position(|value| *value == id)
            .map(|i| self.thresholds[i])
    }
    /// Virtual Layer 6 tap slot: `(6, 3, 6)` on Raytac/Minew (where A14 occupies
    /// row 2 col 6 and Left sits at `(5, 3, 6)`), `(6, 2, 6)` on legacy layouts.
    fn tap_cell(self) -> (u8, u8, u8) {
        if self.cells[2] == (5, 2, 6) && self.cells[4] == (6, 1, 6) {
            (6, 2, 6)
        } else {
            (6, 3, 6)
        }
    }
}

/// Duration after gesture release during which trailing flick motion is
/// suppressed so queued pointing frames do not cause cursor jumps or spurious
/// auto-mouse-layer reactivation.
pub(crate) const POST_GESTURE_SUPPRESS_MS: u64 = 60;
/// Maximum cumulative L1 travel (`|x| + |y|`) for a quick tap on `User28`.
const TAP_MAX_TRAVEL: u32 = 16;
/// Maximum hold duration (ms) for a quick tap on `User28`.
const TAP_MAX_DURATION_MS: u64 = 220;

/// Layers where an unassigned gesture tap cell falls back to `MouseBtn3`
/// (AML L2, Scroll L3, and Sniper L7).
fn is_mb3_fallback_layer(layer: u8) -> bool {
    matches!(layer, 2 | 3 | 7)
}

struct Session {
    owner: KeyboardEventPos,
    values: [KeyAction; 5],
    tap_action: Option<(HidKeyCode, ModifierCombination)>,
    recognizer: Recognizer,
    target: OutputTarget,
    started: Instant,
    moved: u32,
    any_fired: bool,
}
struct Runtime {
    config: Option<Config>,
    session: Option<Session>,
    generation: u32,
    suppress_until: Option<Instant>,
}
static RUNTIME: Mutex<RawMutex, RefCell<Runtime>> = Mutex::new(RefCell::new(Runtime {
    config: None,
    session: None,
    generation: 0,
    suppress_until: None,
}));

#[derive(Clone, Copy, Debug)]
pub(crate) struct Shortcut {
    pub key: HidKeyCode,
    pub modifiers: ModifierCombination,
    pub target: OutputTarget,
    pub generation: u32,
    pub queued: Instant,
    #[cfg(feature = "corex_p8")]
    pub trackpad: bool,
}
pub(crate) static SHORTCUTS: Channel<RawMutex, Shortcut, 8> = Channel::new();

fn is_keyboard_hid_usage(key: HidKeyCode) -> bool {
    let value = key as u16;
    (4..=0xa4).contains(&value) || (0xe0..=0xe7).contains(&value)
}

fn is_gesture_mouse_click(key: HidKeyCode) -> bool {
    matches!(
        key,
        HidKeyCode::MouseBtn1
            | HidKeyCode::MouseBtn2
            | HidKeyCode::MouseBtn3
            | HidKeyCode::MouseBtn4
            | HidKeyCode::MouseBtn5
    )
}

/// Only bounded tap actions are accepted: keyboard shortcuts, consumer/media
/// keys, and mouse button 1..=5 clicks. Layer toggles, macros, bare modifiers,
/// mouse movement/wheel keys, and tap dances are not executed.
pub fn shortcut(action: KeyAction) -> Option<(HidKeyCode, ModifierCombination)> {
    match action {
        KeyAction::Single(Action::Key(KeyCode::Hid(key))) => {
            if is_keyboard_hid_usage(key)
                || key.process_as_consumer().is_some()
                || is_gesture_mouse_click(key)
            {
                Some((key, ModifierCombination::new()))
            } else {
                None
            }
        }
        KeyAction::Single(Action::Key(KeyCode::Consumer(consumer))) => consumer
            .to_hid_keycode()
            .map(|key| (key, ModifierCombination::new())),
        KeyAction::Single(Action::KeyWithModifier(key, mods)) => {
            if is_keyboard_hid_usage(key) {
                Some((key, mods))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Install board-specific slot addresses once, after restoring the keymap.
pub fn configure(config: Config) {
    cancel();
    RUNTIME.lock(|runtime| runtime.borrow_mut().config = Some(config));
}
/// Cancels in-flight recognition, post-release suppression, and queued output,
/// e.g. on settings changes or disconnect.
pub fn cancel() {
    RUNTIME.lock(|runtime| {
        let mut runtime = runtime.borrow_mut();
        runtime.session = None;
        runtime.suppress_until = None;
        runtime.generation = runtime.generation.wrapping_add(1);
    });
}
/// Handle release before looking up its action, even if Vial remapped the held key.
pub(crate) fn release(event: KeyboardEvent) {
    if !event.pressed {
        RUNTIME.lock(|runtime| {
            let mut runtime = runtime.borrow_mut();
            if runtime
                .session
                .as_ref()
                .is_some_and(|session| session.owner == event.pos)
            {
                let generation = runtime.generation;
                let session = runtime.session.take().unwrap();
                let now = Instant::now();
                let elapsed = now.saturating_duration_since(session.started);
                let was_active = session.target.is_current() && elapsed.as_secs() < 5;
                let is_tap = was_active
                    && !session.any_fired
                    && session.moved < TAP_MAX_TRAVEL
                    && elapsed.as_millis() < TAP_MAX_DURATION_MS;
                if is_tap {
                    if let Some((key, modifiers)) = session.tap_action {
                        let _ = SHORTCUTS.try_send(Shortcut {
                            key,
                            modifiers,
                            target: session.target,
                            generation,
                            queued: now,
                            #[cfg(feature = "corex_p8")]
                            trackpad: false,
                        });
                    }
                    // No flick occurred, so skip post-gesture motion suppression.
                    runtime.suppress_until = None;
                } else {
                    runtime.suppress_until = was_active
                        .then(|| now + Duration::from_millis(POST_GESTURE_SUPPRESS_MS));
                }
            }
        });
    }
}
/// Called synchronously by the keyboard executor, including combo outputs.
pub(crate) fn action(keymap: &KeyMap<'_>, action: Action, event: KeyboardEvent) {
    release(event);
    if !event.pressed {
        return;
    }
    RUNTIME.lock(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let Some(config) = runtime.config else {
            return;
        };
        if action != Action::User(config.trigger_user) || runtime.session.is_some() {
            return;
        }
        let values = config.values(keymap);
        let Some(threshold) = config.threshold(values[4]) else {
            return;
        };
        let Some(target) = OutputTarget::capture() else {
            return;
        };
        let (tap_layer, tap_row, tap_col) = config.tap_cell();
        let tap_cell_action = keymap.action_at_pos(usize::from(tap_layer), tap_row, tap_col);
        let tap_action = if matches!(
            tap_cell_action,
            KeyAction::No
                | KeyAction::Transparent
                | KeyAction::Single(Action::No)
                | KeyAction::Tap(Action::No)
        ) {
            let active = keymap.active_layer();
            if is_mb3_fallback_layer(active) && keymap.is_layer_active(active) {
                Some((HidKeyCode::MouseBtn3, ModifierCombination::new()))
            } else {
                None
            }
        } else {
            shortcut(tap_cell_action)
        };
        runtime.suppress_until = None;
        runtime.session = Some(Session {
            owner: event.pos,
            values,
            tap_action,
            recognizer: Recognizer::new(threshold),
            target,
            started: Instant::now(),
            moved: 0,
            any_fired: false,
        });
    });
}

/// Consume sensor counts in cursor-axis directions, before cursor gain or
/// auto-mouse-layer logic. The board must apply its mounting-axis transform.
/// No await: a full output queue drops this flick instead of blocking the sensor.
pub fn consume_motion(keymap: &KeyMap<'_>, x: i16, y: i16) -> bool {
    RUNTIME.lock(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let Some(config) = runtime.config else {
            return false;
        };
        let generation = runtime.generation;
        let Some(session) = runtime.session.as_mut() else {
            return false;
        };
        if !session.target.is_current()
            || config.values(keymap) != session.values
            || session.started.elapsed().as_secs() >= 5
        {
            runtime.session = None;
            runtime.suppress_until = None;
            runtime.generation = generation.wrapping_add(1);
            return false;
        }
        session.moved = session
            .moved
            .saturating_add(u32::from(x.unsigned_abs()))
            .saturating_add(u32::from(y.unsigned_abs()));
        if let Some(direction) = session.recognizer.motion(x, y, Instant::now().as_millis()) {
            session.any_fired = true;
            if let Some((key, modifiers)) = shortcut(session.values[direction as usize]) {
                let _ = SHORTCUTS.try_send(Shortcut {
                    key,
                    modifiers,
                    target: session.target,
                    generation,
                    queued: Instant::now(),
                    #[cfg(feature = "corex_p8")]
                    trackpad: false,
                });
            }
        }
        true
    })
}
/// Whether a valid, non-expired gesture session is currently active.
pub fn is_active() -> bool {
    RUNTIME.lock(|runtime| {
        runtime
            .borrow()
            .session
            .as_ref()
            .is_some_and(|session| session.target.is_current() && session.started.elapsed().as_secs() < 5)
    })
}

fn is_within_suppression_window(suppress_until: Option<Instant>, now: Instant) -> bool {
    suppress_until.is_some_and(|until| now < until)
}

/// Whether pointing motion should currently be suppressed — either because a
/// gesture session is active or because we are within the post-release
/// suppression window (`POST_GESTURE_SUPPRESS_MS`).
pub fn is_suppressing_motion() -> bool {
    let now = Instant::now();
    RUNTIME.lock(|runtime| {
        let runtime = runtime.borrow();
        let active = runtime
            .session
            .as_ref()
            .is_some_and(|session| session.target.is_current() && session.started.elapsed().as_secs() < 5);
        active || is_within_suppression_window(runtime.suppress_until, now)
    })
}

/// Queue a synthetic key tap (e.g. from [`super::PointingMode::Caret`]) through
/// the keyboard task so currently held modifiers and keys are preserved.
pub(crate) fn queue_caret_key(key: HidKeyCode) -> bool {
    if !is_keyboard_hid_usage(key) {
        return false;
    }
    let Some(target) = OutputTarget::capture() else {
        return false;
    };
    let generation = RUNTIME.lock(|runtime| runtime.borrow().generation);
    SHORTCUTS
        .try_send(Shortcut {
            key,
            modifiers: ModifierCombination::new(),
            target,
            generation,
            queued: Instant::now(),
            #[cfg(feature = "corex_p8")]
            trackpad: false,
        })
        .is_ok()
}

pub(crate) fn is_current(request: Shortcut) -> bool {
    request.target.is_current()
        && request.queued.elapsed().as_millis() <= 250
        && {
            #[cfg(feature = "corex_p8")]
            if request.trackpad { return super::trackpad::generation() == request.generation; }
            RUNTIME.lock(|runtime| runtime.borrow().generation == request.generation)
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn four_directions_and_one_flick_per_hold() {
        for (x, y, direction) in [
            (0, -80, Direction::Up),
            (0, 80, Direction::Down),
            (-80, 0, Direction::Left),
            (80, 0, Direction::Right),
        ] {
            let mut recognizer = Recognizer::new(80);
            assert_eq!(recognizer.motion(x / 2, y / 2, 0), None);
            assert_eq!(recognizer.motion(x / 2, y / 2, 40), Some(direction));
            assert_eq!(recognizer.motion(x, y, 80), None);
        }
    }
    #[test]
    fn diagonals_jitter_and_slow_drift_do_not_fire() {
        let mut diagonal = Recognizer::new(80);
        assert_eq!(diagonal.motion(200, 200, 0), None);
        let mut drift = Recognizer::new(80);
        for time in 0..100 {
            assert_eq!(drift.motion(10, 0, time * 250), None);
        }
        let mut jitter = Recognizer::new(80);
        for _ in 0..100 {
            assert_eq!(jitter.motion(20, -20, 0), None);
            assert_eq!(jitter.motion(-20, 20, 1), None);
        }
    }
    #[test]
    fn sensitivity_has_three_meaningful_thresholds() {
        for threshold in [40, 80, 120] {
            let mut recognizer = Recognizer::new(threshold);
            assert_eq!(recognizer.motion(threshold as i16 - 1, 0, 0), None);
            assert_eq!(recognizer.motion(1, 0, 1), Some(Direction::Right));
        }
    }
    #[test]
    fn only_shortcuts_can_be_gesture_outputs() {
        use rmk_types::keycode::ConsumerKey;

        assert!(shortcut(crate::k!(A)).is_some());
        assert!(
            shortcut(KeyAction::Single(Action::KeyWithModifier(
                HidKeyCode::Left,
                ModifierCombination::new().with_left_ctrl(true)
            )))
            .is_some()
        );
        // Consumer / Media keys (both HidKeyCode alias and KeyCode::Consumer) are accepted.
        assert_eq!(
            shortcut(crate::k!(AudioVolUp)),
            Some((HidKeyCode::AudioVolUp, ModifierCombination::new()))
        );
        assert_eq!(
            shortcut(crate::k!(MediaPlayPause)),
            Some((HidKeyCode::MediaPlayPause, ModifierCombination::new()))
        );
        assert_eq!(
            shortcut(KeyAction::Single(Action::Key(KeyCode::Consumer(ConsumerKey::Mute)))),
            Some((HidKeyCode::AudioMute, ModifierCombination::new()))
        );
        // MouseBtn1..=MouseBtn5 tap clicks are accepted.
        for btn in [
            HidKeyCode::MouseBtn1,
            HidKeyCode::MouseBtn2,
            HidKeyCode::MouseBtn3,
            HidKeyCode::MouseBtn4,
            HidKeyCode::MouseBtn5,
        ] {
            assert_eq!(
                shortcut(KeyAction::Single(Action::Key(KeyCode::Hid(btn)))),
                Some((btn, ModifierCombination::new()))
            );
        }
        // Bare modifiers, higher mouse buttons, mouse movement/wheel, layers, macros, users stay blocked.
        for action in [
            KeyAction::Single(Action::Modifier(ModifierCombination::new().with_left_ctrl(true))),
            crate::k!(MouseBtn6),
            crate::k!(MouseUp),
            crate::k!(MouseWheelUp),
            KeyAction::Single(Action::KeyWithModifier(
                HidKeyCode::MouseBtn1,
                ModifierCombination::new().with_left_ctrl(true),
            )),
            crate::mo!(1),
            KeyAction::Single(Action::TriggerMacro(0)),
            KeyAction::Single(Action::User(28)),
            KeyAction::No,
        ] {
            assert!(shortcut(action).is_none());
        }
    }

    #[test]
    fn repeatable_flicks_require_cooldown_and_quiet_gap() {
        // 1. Continuous fast coasting past 160ms must never double-fire without a quiet gap.
        let mut coasting = Recognizer::new(80);
        assert_eq!(coasting.motion(80, 0, 0), Some(Direction::Right));
        for step in 1..=20 {
            assert_eq!(coasting.motion(30, 0, step * 15), None);
        }
        // Once a >= 45ms poll gap occurs after >= 160ms, a fresh flick fires.
        assert_eq!(coasting.motion(80, 0, 300 + 45), Some(Direction::Right));

        // 2. Poll gap >= 45ms before 160ms still waits for cooldown, but stays latched
        //    so a legitimate 2nd flick re-arms cleanly at >= 160ms instead of dropping.
        let mut too_soon = Recognizer::new(80);
        assert_eq!(too_soon.motion(80, 0, 0), Some(Direction::Right));
        assert_eq!(too_soon.motion(80, 0, 100), None);
        assert_eq!(too_soon.motion(80, 0, 120), None);
        assert_eq!(too_soon.motion(80, 0, 140), None);
        assert_eq!(too_soon.motion(80, 0, 160), Some(Direction::Right));

        // 3. Sustained low-travel (|x| + |y| <= 1 for >= 45ms) satisfies quiet gap.
        let mut low_travel = Recognizer::new(80);
        assert_eq!(low_travel.motion(0, -80, 10), Some(Direction::Up));
        for t in [25, 40, 55, 70, 85, 100, 115, 130, 145, 160, 170] {
            assert_eq!(low_travel.motion(0, -1, t), None);
        }
        // Cooldown (170 - 10 = 160) & quiet gap (70 - 25 = 45) satisfied -> re-armed at t=170.
        assert_eq!(low_travel.motion(0, 80, 185), Some(Direction::Down));
    }

    #[test]
    fn slow_continuous_rolling_never_auto_repeats_and_boundary_second_flicks_fire() {
        // Trace A: slow continuous rolling at (3, 0) or (2, 0) per 10ms with User31 threshold=40
        // must fire once and never auto-repeat without stopping.
        for dx in [2i16, 3] {
            let mut slow = Recognizer::new(40);
            let mut fires = 0u32;
            for step in 0..100u64 {
                if slow.motion(dx, 0, step * 10).is_some() {
                    fires += 1;
                }
            }
            assert_eq!(fires, 1, "continuous dx={} roll must fire only once", dx);
        }

        // Trace B: 2nd flick starting at t=150ms after a full 150ms stop re-arms at t=160ms.
        let mut boundary = Recognizer::new(80);
        assert_eq!(boundary.motion(80, 0, 0), Some(Direction::Right));
        assert_eq!(boundary.motion(25, 0, 150), None); // quiet gap satisfied, cooldown not yet elapsed
        assert_eq!(boundary.motion(30, 0, 160), None); // re-arms at 160ms with x=30
        assert_eq!(boundary.motion(30, 0, 170), None); // x=60
        assert_eq!(boundary.motion(25, 0, 180), Some(Direction::Right)); // x=85 >= 80

        // Trace C: combined low-travel + stop gap (180 - 130 = 50ms >= 45ms, poll_gap = 30ms < 45ms).
        let mut combined = Recognizer::new(80);
        assert_eq!(combined.motion(80, 0, 0), Some(Direction::Right));
        for t in [20, 40, 60, 80, 100, 120] {
            assert_eq!(combined.motion(10, 0, t), None);
        }
        assert_eq!(combined.motion(1, 0, 130), None); // starts quiet_since = 130
        assert_eq!(combined.motion(0, 1, 150), None); // stays quiet (travel = 1)
        assert_eq!(combined.motion(80, 0, 180), Some(Direction::Right)); // 180 - 130 = 50 >= 45
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn is_active_tracks_session_lifecycle_and_expiry() {
        use embassy_time::Timer;
        use rmk_types::connection::UsbState;

        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::keymap::KeymapData;
        use crate::test_support::test_block_on as block_on;

        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, core::sync::atomic::Ordering::Release);
        crate::state::set_usb_state(UsbState::Configured);
        cancel();

        let mut data = KeymapData::<1, 5, 1>::new([[[
            crate::k!(Up),
            crate::k!(Down),
            crate::k!(Left),
            crate::k!(Right),
            KeyAction::Single(Action::User(30)),
        ]]]);
        let mut behavior = BehaviorConfig::default();
        let positional = PositionalConfig::<1, 5>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        configure(Config {
            trigger_user: 28,
            cells: [(0, 0, 0), (0, 0, 1), (0, 0, 2), (0, 0, 3), (0, 0, 4)],
            sensitivity_users: [29, 30, 31],
            thresholds: [120, 80, 40],
        });

        block_on(async {
            assert!(!is_active());
            let press = KeyboardEvent::key(0, 0, true);
            action(&keymap, Action::User(28), press);
            assert!(is_active());

            release(KeyboardEvent { pressed: false, ..press });
            assert!(!is_active());

            // Expiry after 5 seconds deactivates the session
            action(&keymap, Action::User(28), press);
            assert!(is_active());
            Timer::after_secs(5).await;
            assert!(!is_active());
            release(KeyboardEvent { pressed: false, ..press });

            // Explicit cancel deactivates the session
            action(&keymap, Action::User(28), press);
            assert!(is_active());
            cancel();
            assert!(!is_active());
        });
    }

    #[test]
    fn post_release_suppression_window_boundaries() {
        let start = Instant::from_millis(1_000);
        let until = Some(start + Duration::from_millis(POST_GESTURE_SUPPRESS_MS));
        assert!(!is_within_suppression_window(None, start));
        assert!(is_within_suppression_window(until, start));
        assert!(is_within_suppression_window(
            until,
            start + Duration::from_millis(POST_GESTURE_SUPPRESS_MS - 1)
        ));
        assert!(!is_within_suppression_window(
            until,
            start + Duration::from_millis(POST_GESTURE_SUPPRESS_MS)
        ));
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn is_suppressing_motion_holds_for_60ms_after_release_and_clears_on_cancel() {
        use embassy_time::Timer;
        use rmk_types::connection::UsbState;

        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::keymap::KeymapData;
        use crate::test_support::test_block_on as block_on;

        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, core::sync::atomic::Ordering::Release);
        crate::state::set_usb_state(UsbState::Configured);
        cancel();

        let mut data = KeymapData::<1, 5, 1>::new([[[
            crate::k!(Up),
            crate::k!(Down),
            crate::k!(Left),
            crate::k!(Right),
            KeyAction::Single(Action::User(30)),
        ]]]);
        let mut behavior = BehaviorConfig::default();
        let positional = PositionalConfig::<1, 5>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        configure(Config {
            trigger_user: 28,
            cells: [(0, 0, 0), (0, 0, 1), (0, 0, 2), (0, 0, 3), (0, 0, 4)],
            sensitivity_users: [29, 30, 31],
            thresholds: [120, 80, 40],
        });

        block_on(async {
            let press = KeyboardEvent::key(0, 0, true);
            let rel = KeyboardEvent { pressed: false, ..press };

            assert!(!is_suppressing_motion());
            action(&keymap, Action::User(28), press);
            assert!(is_active());
            assert!(is_suppressing_motion());

            // After a flick, release ends the active session and keeps motion suppressed for 60ms.
            assert!(consume_motion(&keymap, 100, 0));
            release(rel);
            assert!(!is_active());
            assert!(is_suppressing_motion());

            Timer::after_millis(POST_GESTURE_SUPPRESS_MS - 1).await;
            assert!(is_suppressing_motion());

            Timer::after_millis(1).await;
            assert!(!is_suppressing_motion());

            // cancel() immediately clears post-release suppression as well.
            action(&keymap, Action::User(28), press);
            assert!(consume_motion(&keymap, 100, 0));
            release(rel);
            assert!(is_suppressing_motion());
            cancel();
            assert!(!is_suppressing_motion());

            // Releasing an already-expired session must not arm post-release suppression.
            action(&keymap, Action::User(28), press);
            Timer::after_secs(5).await;
            assert!(!is_active());
            release(rel);
            assert!(!is_suppressing_motion());
        });
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn tap_fires_layer6_slot_or_aml_mb3_fallback_without_post_suppress() {
        use embassy_time::Timer;
        use rmk_types::connection::UsbState;

        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::keymap::KeymapData;
        use crate::test_support::test_block_on as block_on;

        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, core::sync::atomic::Ordering::Release);
        crate::state::set_usb_state(UsbState::Configured);
        SHORTCUTS.clear();
        cancel();

        let mut layers = [[[KeyAction::No; 7]; 4]; 9];
        // Raytac/Minew gesture slots
        layers[5][0][6] = crate::k!(Up);
        layers[5][1][6] = crate::k!(Down);
        layers[5][3][6] = crate::k!(Left);
        layers[6][0][6] = crate::k!(Right);
        layers[6][1][6] = KeyAction::Single(Action::User(30));

        let mut data = KeymapData::<4, 7, 9>::new(layers);
        let mut behavior = BehaviorConfig::default();
        let positional = PositionalConfig::<4, 7>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        configure(Config {
            trigger_user: 28,
            cells: [(5, 0, 6), (5, 1, 6), (5, 3, 6), (6, 0, 6), (6, 1, 6)],
            sensitivity_users: [29, 30, 31],
            thresholds: [120, 80, 40],
        });

        block_on(async {
            let press = KeyboardEvent::key(1, 2, true);
            let rel = KeyboardEvent { pressed: false, ..press };

            // 1. Tap on Base Layer 0 with (6, 3, 6) == No: no tap action, no 60ms suppress.
            action(&keymap, Action::User(28), press);
            assert!(consume_motion(&keymap, 3, 2)); // moved = 5 < 16
            release(rel);
            assert!(SHORTCUTS.try_receive().is_err());
            assert!(!is_suppressing_motion());

            // 2. Tap while AML L2, Scroll L3, or Sniper L7 is active with (6, 3, 6) == No:
            //    falls back to MouseBtn3 with no suppress.
            for fallback_layer in [2u8, 3, 7] {
                keymap.activate_layer(fallback_layer);
                action(&keymap, Action::User(28), press);
                assert!(consume_motion(&keymap, 4, -3)); // moved = 7 < 16
                Timer::after_millis(50).await; // < 220ms
                release(rel);
                let tap = SHORTCUTS
                    .try_receive()
                    .unwrap_or_else(|_| panic!("expected MouseBtn3 tap fallback on layer {}", fallback_layer));
                assert_eq!(tap.key, HidKeyCode::MouseBtn3);
                assert_eq!(tap.modifiers, ModifierCombination::new());
                assert!(!is_suppressing_motion());
                keymap.deactivate_layer(fallback_layer);
            }

            // Non-pointing layers (e.g. L1 Numbers, L8 Caret) do NOT trigger MB3 fallback.
            for non_fallback_layer in [1u8, 8] {
                keymap.activate_layer(non_fallback_layer);
                action(&keymap, Action::User(28), press);
                release(rel);
                assert!(
                    SHORTCUTS.try_receive().is_err(),
                    "layer {} must not trigger MouseBtn3 fallback",
                    non_fallback_layer
                );
                keymap.deactivate_layer(non_fallback_layer);
            }

            // Re-activate Layer 2 for the movement/duration cancellation checks below.
            keymap.activate_layer(2);

            // 3. Movement >= 16 cancels tap and arms 60ms suppress.
            action(&keymap, Action::User(28), press);
            assert!(consume_motion(&keymap, 10, 6)); // moved = 16 >= 16
            release(rel);
            assert!(SHORTCUTS.try_receive().is_err());
            assert!(is_suppressing_motion());
            cancel();

            // 4. Hold >= 220ms cancels tap and arms 60ms suppress.
            action(&keymap, Action::User(28), press);
            Timer::after_millis(220).await;
            release(rel);
            assert!(SHORTCUTS.try_receive().is_err());
            assert!(is_suppressing_motion());
            cancel();

            // 5. Explicit Raytac virtual cell (6, 3, 6) overrides fallback on any layer.
            keymap.deactivate_layer(2);
            keymap.set_action_at(KeyboardEventPos::key_pos(6, 3), 6, crate::k!(AudioMute));
            action(&keymap, Action::User(28), press);
            release(rel);
            let tap = SHORTCUTS.try_receive().expect("expected Layer 6 (3, 6) tap action");
            assert_eq!(tap.key, HidKeyCode::AudioMute);
            assert!(!is_suppressing_motion());

            // 6. Legacy cell layout uses Layer 6 (2, 6) as tap slot.
            configure(Config {
                trigger_user: 28,
                cells: [(5, 0, 6), (5, 1, 6), (5, 2, 6), (6, 0, 6), (6, 1, 6)],
                sensitivity_users: [29, 30, 31],
                thresholds: [120, 80, 40],
            });
            keymap.set_action_at(KeyboardEventPos::key_pos(6, 2), 6, crate::k!(Space));
            action(&keymap, Action::User(28), press);
            release(rel);
            let tap = SHORTCUTS.try_receive().expect("expected legacy Layer 6 (2, 6) tap action");
            assert_eq!(tap.key, HidKeyCode::Space);
            assert!(!is_suppressing_motion());
        });
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn queue_caret_key_enqueues_shortcut_and_rejects_no() {
        use rmk_types::connection::UsbState;

        use crate::test_support::test_block_on as block_on;

        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, core::sync::atomic::Ordering::Release);
        SHORTCUTS.clear();

        block_on(async {
            // Disconnected: must not enqueue
            assert!(!queue_caret_key(HidKeyCode::Right));
            assert!(SHORTCUTS.is_empty());

            // Connected: non-keyboard HID usages are rejected, valid keyboard key is enqueued and current
            crate::state::set_usb_state(UsbState::Configured);
            for rejected in [
                HidKeyCode::No,
                HidKeyCode::ErrorRollover,
                HidKeyCode::AudioVolUp,
                HidKeyCode::MouseBtn1,
            ] {
                assert!(
                    !queue_caret_key(rejected),
                    "{:?} must not be queued into boot keyboard report",
                    rejected
                );
            }
            assert!(SHORTCUTS.is_empty());
            assert!(queue_caret_key(HidKeyCode::Right));
            let req = SHORTCUTS.try_receive().expect("expected queued caret shortcut");
            assert_eq!(req.key, HidKeyCode::Right);
            assert_eq!(req.modifiers, ModifierCombination::new());
            assert!(is_current(req));
        });
    }
}

/// P8 emits bounded taps, never held virtual keys. Keyboard shortcuts and
/// unmodified media aliases and left/right clicks are accepted; no mouse holds.
#[cfg(feature = "corex_p8")]
pub fn queue_trackpad(action: KeyAction, allow_clicks: bool) -> bool {
    let Some((key, modifiers)) = shortcut(action) else { return false; };
    if is_gesture_mouse_click(key)
        && !(allow_clicks && matches!(key, HidKeyCode::MouseBtn1 | HidKeyCode::MouseBtn2))
    {
        return false;
    }
    let Some(target) = OutputTarget::capture() else { return false; };
    SHORTCUTS.try_send(Shortcut { key, modifiers, target, generation: super::trackpad::generation(), queued: Instant::now(), trackpad: true }).is_ok()
}
