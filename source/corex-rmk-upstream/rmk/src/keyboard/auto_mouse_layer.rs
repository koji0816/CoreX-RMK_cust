//! Auto mouse layer
//!
//! Subscribes to [`PointingEvent`]s coming from pointing devices (e.g. PMW3610)
//! and activates a configured layer whenever cursor motion (X/Y axis) is
//! detected.
//!
//! Multiple entries can be configured to give each pointing device its own
//! target_layer/threshold/timeout. For each event the entry whose `device_id` matches
//! the event's `device_id` is selected first; otherwise the entry with
//! `device_id == None` (if any) is used as a fallback. Events that match
//! neither are ignored.
//!
//! Action-driven options (`deactivate_on_key`, `reset_timeout_on_key`,
//! `stay_until_mouse_key`, `post_click_timeout`, `prior_idle_time`,
//! `keep_on_modifier`) are driven by [`ActionEvent`]s, published when a key
//! action resolves. Tap-hold, morse, and tap dance keys are therefore
//! classified by their final result; see [`classify_action`] for how each
//! action variant is classified.

use core::sync::atomic::{AtomicBool, Ordering};

use embassy_futures::select::{Either4, select4};
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use heapless::Vec;
use rmk_macro::processor;
use rmk_types::action::{Action, KeyboardAction};
use rmk_types::keycode::{HidKeyCode, KeyCode};
use rmk_types::modifier::ModifierCombination;

use crate::AUTO_MOUSE_LAYER_MAX_NUM;
use crate::config::AutoMouseLayerConfig;
use crate::core_traits::Runnable;
use crate::event::{
    ActionEvent, Axis, AxisValType, EventSubscriber, KeyboardEventPos, LayerChangeEvent, PointingEvent,
    SleepStateEvent, SubscribableEvent,
};
use crate::keymap::KeyMap;
use crate::processor::Processor;

static AUTO_MOUSE_LAYER_ENABLED: AtomicBool = AtomicBool::new(true);
static AUTO_MOUSE_LAYER_SUPPRESSED: AtomicBool = AtomicBool::new(false);
static AUTO_MOUSE_LAYER_CONTROL_CHANGED: Signal<crate::RawMutex, ()> = Signal::new();

/// Enable or disable automatic mouse-layer switching for all pointing devices.
///
/// Defaults to enabled. A keyboard may call this before spawning the runner to
/// restore a persisted setting, then again whenever that setting changes. This
/// affects only automatic layer switching: cursor/scroll reports and manually
/// activated layers keep their existing behavior.
///
/// Disabling prevents subsequent motion from activating a layer immediately and
/// wakes the runner to release its own holds, without waiting for more input or
/// a timeout. The runner is a singleton, as are RMK's event channels.
pub fn set_auto_mouse_layer_enabled(enabled: bool) {
    if AUTO_MOUSE_LAYER_ENABLED.swap(enabled, Ordering::AcqRel) != enabled {
        AUTO_MOUSE_LAYER_CONTROL_CHANGED.signal(());
    }
}

/// Temporarily suppress automatic mouse-layer activation and motion-driven
/// deadline extension (e.g. while a trackball gesture hold is active).
///
/// Defaults to `false`. While `true`, incoming [`PointingEvent`]s are ignored
/// without deactivating any already-active auto mouse layer.
pub fn set_auto_mouse_layer_suppressed(suppressed: bool) {
    AUTO_MOUSE_LAYER_SUPPRESSED.store(suppressed, Ordering::Release);
}

/// [`Runnable`] for the auto mouse layer task.
///
/// Always subscribes to [`PointingEvent`], [`LayerChangeEvent`], and [`SleepStateEvent`];
/// additionally subscribes to [`ActionEvent`] only when an entry sets an action-driven
/// option (`deactivate_on_key`, `reset_timeout_on_key`, `stay_until_mouse_key`,
/// `post_click_timeout`, `prior_idle_time`, or `keep_on_modifier`), so `[event.action].subs`
/// (default `0`) only needs to be raised to `1` when opting into those options.
/// If those options are set while `[event.action].subs` resolves to `0`, startup panics; raise
/// it via a `keyboard.toml` pointed to by `KEYBOARD_TOML_PATH`.
/// Construct with [`AutoMouseLayerRunner::new`] and pass to `run_all!`. If the keymap has no
/// auto mouse layer configured (or every entry's layer is out of range), [`Runnable::run`] parks
/// forever on [`core::future::pending`] so it can sit alongside the other tasks without doing anything.
#[processor(subscribe = [PointingEvent, LayerChangeEvent, SleepStateEvent])]
#[::rmk::macros::runnable_generated]
pub struct AutoMouseLayerRunner<'a, 'k> {
    keymap: &'a KeyMap<'k>,
    entries: Vec<EntryState, AUTO_MOUSE_LAYER_MAX_NUM>,
    /// `true` if any entry sets an action-driven option, so action events must be inspected.
    any_action_event_configured: bool,
    /// Currently held mouse keys and exempted modifiers (for drag / modifier-hold protection).
    held: HeldKeys,
}

impl<'a, 'k> AutoMouseLayerRunner<'a, 'k> {
    /// Build the runner from the keymap's `[behavior.auto_mouse_layer]` config.
    pub fn new(keymap: &'a KeyMap<'k>) -> Self {
        let num_layer = keymap.num_layer();
        let configs = keymap.auto_mouse_layer_configs();
        let mut entries: Vec<EntryState, AUTO_MOUSE_LAYER_MAX_NUM> = Vec::new();
        let mut any_action_event_configured = false;
        for config in configs.iter().cloned() {
            if (config.target_layer as usize) >= num_layer {
                warn!(
                    "auto_mouse_layer: configured target_layer {} is out of range (keymap has {} layers); \
                     entry for device_id {:?} will be ignored",
                    config.target_layer, num_layer, config.device_id
                );
                continue;
            }
            // threshold == 0 would short-circuit motion detection — guard against
            // a misconfigured Rust-API caller bypassing AutoMouseLayerConfig::new.
            let mut config = config;
            config.threshold = config.threshold.max(1);
            any_action_event_configured |= config.deactivate_on_key
                || config.reset_timeout_on_key
                || config.stay_until_mouse_key
                || config.post_click_timeout.is_some()
                || config.prior_idle_time.is_some()
                || config.keep_on_modifier;
            let device_id = config.device_id;
            let higher_layer_active = config.ignore_higher_layer
                && is_pointing_compatible_higher_layer(config.target_layer, keymap.get_activated_layer());
            if entries
                .push(EntryState {
                    config,
                    self_activated: false,
                    deadline: None,
                    overlap_warned: false,
                    clicked: false,
                    last_typing_key_at: None,
                    higher_layer_active,
                })
                .is_err()
            {
                warn!(
                    "auto_mouse_layer: too many entries configured (max {}); entry for device_id {:?} is dropped",
                    AUTO_MOUSE_LAYER_MAX_NUM, device_id
                );
            }
        }
        Self {
            keymap,
            entries,
            any_action_event_configured,
            held: HeldKeys::default(),
        }
    }

    async fn on_pointing_event(&mut self, event: PointingEvent) {
        // Check the latest setting even when a motion event was already queued
        // before the control wake. No await occurs between this and activation.
        if !AUTO_MOUSE_LAYER_ENABLED.load(Ordering::Acquire)
            || AUTO_MOUSE_LAYER_SUPPRESSED.load(Ordering::Acquire)
            || crate::input_device::pointing::gesture::is_suppressing_motion()
            || crate::keyboard::has_pending_pointing_hold()
        {
            return;
        }
        let Some(idx) = match_entry(&self.entries, event.device_id) else {
            return;
        };
        if !is_cursor_motion(&event, self.entries[idx].config.threshold) {
            return;
        }
        let now = Instant::now();
        if !should_handle_pointing(&self.entries[idx], self.keymap.get_activated_layer(), now) {
            return;
        }
        let target_layer = self.entries[idx].config.target_layer;
        let activated_by_us = self.keymap.activate_layer_if_inactive(target_layer);
        if pointing_step(&mut self.entries, idx, now, activated_by_us, &self.held)
            == PointingOutcome::OverlapFirstSeen
        {
            warn!(
                "auto_mouse_layer: layer {} is already active when motion was detected; \
                 the layer is likely driven by another key (MO/TG). The auto mouse layer \
                 will not be deactivated on timeout while overlap holds.",
                target_layer
            );
        }
    }

    async fn on_layer_change_event(&mut self, LayerChangeEvent(top): LayerChangeEvent) {
        // Layer turned off externally (MO/TG key etc.) — release our hold.
        // Also track higher-layer activation (e.g. Scroll L3 / Sniper L7) so
        // post_click_timeout pauses while on a higher layer and re-arms on return.
        // Physical held-key state is preserved because ActionEvent delivers paired releases.
        let keymap = self.keymap;
        layer_change_step(&mut self.entries, &self.held, top, Instant::now(), |layer| {
            keymap.is_layer_active(layer)
        });
    }

    async fn on_sleep_state_event(&mut self, SleepStateEvent(sleeping): SleepStateEvent) {
        if sleeping {
            self.release_owned_layers();
        }
    }

    async fn on_action_event(&mut self, event: ActionEvent) {
        if !self.any_action_event_configured {
            return;
        }
        let keymap = self.keymap;
        let released = action_step_with_layer_check(
            &mut self.entries,
            &mut self.held,
            event,
            Instant::now(),
            |target_layer, pos| {
                matches!(pos, KeyboardEventPos::Key(_)) && keymap.is_resolved_on_layer(pos, target_layer)
            },
        );
        for layer in released {
            self.keymap.deactivate_layer_if_active(layer);
        }
    }
}

const MAX_HELD_KEYS: usize = 8;

/// CoreX trackball gesture hold trigger (`Action::User(28)`).
/// When explicitly resolved on the AML target layer with `keep_target_layer_keys`,
/// holding/releasing it behaves like a mouse click so AML arms `post_click_timeout`
/// on release instead of staying pinned indefinitely.
const COREX_GESTURE_TRIGGER_USER_ID: u8 = 28;

/// Tracks currently held mouse keys and exempted modifiers across press/release pairs.
#[derive(Clone, Debug, Default)]
struct HeldKeys {
    mouse: Vec<KeyboardEventPos, MAX_HELD_KEYS>,
    keep_modifiers: Vec<KeyboardEventPos, MAX_HELD_KEYS>,
}

impl HeldKeys {
    fn clear(&mut self) {
        self.mouse.clear();
        self.keep_modifiers.clear();
    }

    fn press_mouse(&mut self, pos: KeyboardEventPos) {
        if !self.mouse.contains(&pos) {
            let _ = self.mouse.push(pos);
        }
    }

    fn press_keep_modifier(&mut self, pos: KeyboardEventPos) {
        if !self.keep_modifiers.contains(&pos) {
            let _ = self.keep_modifiers.push(pos);
        }
    }

    /// Remove `pos` from held tracking, returning `(was_mouse, was_keep_modifier)`.
    fn release(&mut self, pos: KeyboardEventPos) -> (bool, bool) {
        let mut was_mouse = false;
        let mut was_keep_mod = false;
        if let Some(i) = self.mouse.iter().position(|p| *p == pos) {
            self.mouse.swap_remove(i);
            was_mouse = true;
        }
        if let Some(i) = self.keep_modifiers.iter().position(|p| *p == pos) {
            self.keep_modifiers.swap_remove(i);
            was_keep_mod = true;
        }
        (was_mouse, was_keep_mod)
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.mouse.is_empty() && self.keep_modifiers.is_empty()
    }
}

/// Per-entry runtime state.
#[derive(Clone)]
struct EntryState {
    config: AutoMouseLayerConfig,
    /// `true` while this entry is holding the layer active. Multiple entries
    /// may hold the same layer simultaneously when they share `target_layer`.
    self_activated: bool,
    /// Set when the entry has an active timeout; the layer is deactivated when
    /// this time is reached unless paused by a held mouse/modifier key or pushed
    /// forward. `None` while `self_activated` means no timeout is currently armed
    /// (e.g. `stay_until_mouse_key` pre-click or suspended during drag/modifier hold).
    deadline: Option<Instant>,
    /// Whether we have already warned about the entry's layer overlapping a
    /// manually-activated layer.
    overlap_warned: bool,
    /// `true` once a mouse key has been pressed during the current activation.
    clicked: bool,
    /// Timestamp of the last typing (`NonMouse`) key press observed for this entry,
    /// used to enforce [`AutoMouseLayerConfig::prior_idle_time`].
    last_typing_key_at: Option<Instant>,
    /// `true` while `config.ignore_higher_layer` is enabled and the topmost active
    /// layer is strictly above `config.target_layer` (e.g. Scroll L3 or Sniper L7
    /// over AML L2). Pauses timeout expiry until the higher layer releases.
    higher_layer_active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyClass {
    /// Actual mouse button (`MouseBtn1..=MouseBtn8`). Tracks `held.mouse`, marks `clicked`,
    /// suspends deadline while held, and arms `post_click_timeout` on release.
    MouseClick,
    /// Mouse wheel/scroll or non-button mouse HID key (`MouseWheelUp..=MouseWheelRight`,
    /// `MouseUp..=MouseRight`, `MouseAccel0..=MouseAccel2`). Keeps AML active without
    /// marking `clicked`, entering `held.mouse`, or stamping `last_typing_key_at`.
    MouseWheel,
    /// Modifier exempted by `keep_on_modifier` (`HidKeyCode::is_modifier()`,
    /// `Action::Modifier(_)`, `Action::OneShotModifier(_)`).
    KeepModifier,
    /// Key or modifier explicitly exempted via `extra_mouse_keys` (or empty `Action::Modifier`).
    ExtraKey,
    /// Unclassifiable action (layer switches, Again/Repeat, GraveEscape, User, etc.).
    Unclassifiable,
    /// Ignored non-click encoder (`ignore_encoder == true`) or macro (`KeyboardEventPos::Macro`)
    /// event. Leaves AML untouched and never updates `last_typing_key_at`.
    Ignored,
    /// Typing / non-mouse key. Updates `last_typing_key_at` and deactivates when `deactivate_on_key`.
    NonMouse,
}

#[derive(Debug, PartialEq, Eq)]
enum PointingOutcome {
    Holding,
    OverlapFirstSeen,
    Idle,
}

impl AutoMouseLayerRunner<'_, '_> {
    fn release_owned_layers(&mut self) {
        for layer in disable_step(&mut self.entries) {
            self.keymap.deactivate_layer_if_active(layer);
        }
        self.held.clear();
    }

    fn deadline(&self) -> Option<Instant> {
        earliest_deadline(&self.entries, &self.held)
    }

    async fn on_deadline(&mut self) {
        for layer in timeout_step(&mut self.entries, Instant::now(), &self.held) {
            self.keymap.deactivate_layer_if_active(layer);
        }
    }
}

impl Runnable for AutoMouseLayerRunner<'_, '_> {
    async fn run(&mut self) -> ! {
        if self.entries.is_empty() {
            core::future::pending().await
        }
        let mut sub = <Self as Processor>::subscriber();
        assert!(
            !self.any_action_event_configured || crate::ACTION_EVENT_SUB_SIZE != 0,
            "auto_mouse_layer: action-driven options (deactivate_on_key / reset_timeout_on_key / stay_until_mouse_key / post_click_timeout / prior_idle_time / keep_on_modifier) need `[event.action] subs = 1`"
        );
        let mut action_sub = self.any_action_event_configured.then(ActionEvent::subscriber);
        loop {
            // Consume startup changes as well as any change made while handling
            // another event. Clear a prior hold even if OFF -> ON coalesced into
            // one signal, so re-enabling always starts with fresh motion.
            if AUTO_MOUSE_LAYER_CONTROL_CHANGED.try_take().is_some()
                || !AUTO_MOUSE_LAYER_ENABLED.load(Ordering::Acquire)
            {
                self.release_owned_layers();
            }
            let deadline = self.deadline();
            let deadline_fut = async {
                match deadline {
                    Some(deadline) => Timer::at(deadline).await,
                    None => core::future::pending().await,
                }
            };
            let action_fut = async {
                match action_sub.as_mut() {
                    Some(action_sub) => action_sub.next_event().await,
                    None => core::future::pending().await,
                }
            };
            // Control is polled first. A ready OFF wake therefore releases AML
            // before an already-ready motion/key event can use its old state.
            match select4(
                AUTO_MOUSE_LAYER_CONTROL_CHANGED.wait(),
                deadline_fut,
                sub.next_event(),
                action_fut,
            )
            .await
            {
                Either4::First(_) => self.release_owned_layers(),
                Either4::Second(_) => self.on_deadline().await,
                Either4::Third(event) => self.process(event).await,
                Either4::Fourth(event) => self.on_action_event(event).await,
            }
        }
    }
}

fn is_entry_paused_by_held(cfg: &AutoMouseLayerConfig, held: &HeldKeys) -> bool {
    let mouse_pauses = !held.mouse.is_empty()
        && (cfg.stay_until_mouse_key || cfg.post_click_timeout.is_some() || cfg.reset_timeout_on_key);
    let mod_pauses = !held.keep_modifiers.is_empty() && cfg.keep_on_modifier;
    mouse_pauses || mod_pauses
}

fn is_entry_paused(entry: &EntryState, held: &HeldKeys) -> bool {
    entry.higher_layer_active || is_entry_paused_by_held(&entry.config, held)
}

/// Pointing-compatible higher layers (Scroll L3, Sniper L7) that may overlay
/// AML without deactivating it, pausing and re-arming `post_click_timeout`.
fn is_pointing_compatible_higher_layer(target_layer: u8, layer: u8) -> bool {
    layer > target_layer && matches!(layer, 3 | 7)
}

fn layer_change_step(
    entries: &mut [EntryState],
    held: &HeldKeys,
    top: u8,
    now: Instant,
    is_layer_active: impl Fn(u8) -> bool,
) {
    for entry in entries.iter_mut() {
        let was_higher = entry.higher_layer_active;
        let now_higher = entry.config.ignore_higher_layer
            && is_pointing_compatible_higher_layer(entry.config.target_layer, top);
        entry.higher_layer_active = now_higher;

        if entry.self_activated && !is_layer_active(entry.config.target_layer) {
            entry.self_activated = false;
            entry.deadline = None;
            entry.clicked = false;
            trace!(
                "auto_mouse_layer: cleared tracking for layer {} (top now {})",
                entry.config.target_layer, top
            );
            continue;
        }

        if was_higher && !now_higher && entry.self_activated && !is_entry_paused_by_held(&entry.config, held) {
            if entry.clicked {
                if let Some(d) = entry
                    .config
                    .post_click_timeout
                    .or_else(|| entry.config.stay_until_mouse_key.then_some(entry.config.timeout))
                {
                    entry.deadline = Some(now + d);
                }
            } else if !entry.config.stay_until_mouse_key && entry.deadline.is_some() {
                entry.deadline = Some(now + entry.config.timeout);
            }
        }
    }
}

/// Whether `entry` should process cursor motion at `now` given the highest active layer `top_layer`.
///
/// - `ignore_higher_layer` applies unconditionally (both before and during activation) so
///   scrolling on a higher layer never arms AML underneath and never cancels an in-flight
///   `post_click_timeout` or re-arms an indefinite hold.
/// - `prior_idle_time` applies only to initial activation (`!entry.self_activated`).
fn should_handle_pointing(entry: &EntryState, top_layer: u8, now: Instant) -> bool {
    if entry.config.ignore_higher_layer && top_layer > entry.config.target_layer {
        return false;
    }
    if !entry.self_activated
        && let (Some(idle), Some(last_key)) = (entry.config.prior_idle_time, entry.last_typing_key_at)
        && now.saturating_duration_since(last_key) < idle
    {
        return false;
    }
    true
}

fn earliest_deadline(entries: &[EntryState], held: &HeldKeys) -> Option<Instant> {
    entries
        .iter()
        .filter(|e| e.self_activated && !is_entry_paused(e, held))
        .filter_map(|e| e.deadline)
        .min()
}

/// Drop all automatic holds, returning each owned layer exactly once. Entries
/// observing a layer that was already manually active never own it, so that
/// layer is deliberately absent from the result.
fn disable_step(entries: &mut [EntryState]) -> Vec<u8, AUTO_MOUSE_LAYER_MAX_NUM> {
    let mut released: Vec<u8, AUTO_MOUSE_LAYER_MAX_NUM> = Vec::new();
    for entry in entries {
        let layer = entry.config.target_layer;
        if entry.self_activated && !released.contains(&layer) {
            let _ = released.push(layer);
        }
        entry.self_activated = false;
        entry.deadline = None;
        entry.overlap_warned = false;
        entry.clicked = false;
    }
    released
}

/// Find the entry that should handle an event from `device_id`.
///
/// Exact `device_id` match wins; otherwise the first entry with
/// `device_id == None` is used as a fallback. Returns `None` if the event
/// matches neither.
fn match_entry(entries: &[EntryState], device_id: u8) -> Option<usize> {
    if let Some(i) = entries.iter().position(|e| e.config.device_id == Some(device_id)) {
        return Some(i);
    }
    entries.iter().position(|e| e.config.device_id.is_none())
}

fn layer_still_held(entries: &[EntryState], layer: u8) -> bool {
    entries
        .iter()
        .any(|e| e.self_activated && e.config.target_layer == layer)
}

/// Whether some entry other than `idx` self-holds `layer`.
fn layer_shared_with_other(entries: &[EntryState], idx: usize, layer: u8) -> bool {
    entries
        .iter()
        .enumerate()
        .any(|(i, e)| i != idx && e.self_activated && e.config.target_layer == layer)
}

fn timeout_step(entries: &mut [EntryState], now: Instant, held: &HeldKeys) -> Vec<u8, AUTO_MOUSE_LAYER_MAX_NUM> {
    let mut released: Vec<u8, AUTO_MOUSE_LAYER_MAX_NUM> = Vec::new();
    for i in 0..entries.len() {
        let expired = entries[i].self_activated
            && !is_entry_paused(&entries[i], held)
            && entries[i].deadline.is_some_and(|d| d <= now);
        if !expired {
            continue;
        }
        entries[i].self_activated = false;
        entries[i].deadline = None;
        entries[i].clicked = false;
        let layer = entries[i].config.target_layer;
        if !layer_still_held(entries, layer) {
            let _ = released.push(layer);
        }
    }
    released
}

fn pointing_step(
    entries: &mut [EntryState],
    idx: usize,
    now: Instant,
    activated_by_us: bool,
    held: &HeldKeys,
) -> PointingOutcome {
    let target_layer = entries[idx].config.target_layer;
    let shared_with_other = layer_shared_with_other(entries, idx, target_layer);
    let entry = &mut entries[idx];
    if activated_by_us || (!entry.self_activated && shared_with_other) {
        entry.self_activated = true;
        entry.overlap_warned = false;
        // If a mouse button (e.g. MouseBtn3 on base layer) was already held before
        // motion started, mark `clicked = true` so releasing it arms `post_click_timeout`.
        entry.clicked = !held.mouse.is_empty();
        entry.deadline = if entry.config.stay_until_mouse_key || is_entry_paused_by_held(&entry.config, held) {
            None
        } else {
            Some(now + entry.config.timeout)
        };
        PointingOutcome::Holding
    } else if entry.self_activated {
        if is_entry_paused_by_held(&entry.config, held) {
            if entry.config.stay_until_mouse_key
                || entry.config.post_click_timeout.is_some()
                || (!held.keep_modifiers.is_empty() && entry.config.keep_on_modifier)
            {
                entry.deadline = None;
            }
        } else if entry.config.stay_until_mouse_key {
            entry.clicked = false;
            entry.deadline = None;
        } else {
            entry.clicked = false;
            entry.deadline = Some(now + entry.config.timeout);
        }
        PointingOutcome::Idle
    } else if !entry.overlap_warned {
        entry.overlap_warned = true;
        PointingOutcome::OverlapFirstSeen
    } else {
        PointingOutcome::Idle
    }
}

/// Returns `true` for actual mouse button HID keycodes (`MouseBtn1..=MouseBtn8`).
fn is_mouse_button(hid: HidKeyCode) -> bool {
    HidKeyCode::MouseBtn1 <= hid && hid <= HidKeyCode::MouseBtn8
}

/// Classify a resolved [`Action`] for a given [`AutoMouseLayerConfig`].
///
/// Actions that emit no single keycode/modifier set (layer switches,
/// `Again`/`Repeat`, `GraveEscape`, `User`, ...) are [`KeyClass::Unclassifiable`]:
/// they never deactivate the layer and never update `last_typing_key_at`.
/// Macro triggers (`Action::TriggerMacro`) and `CapsWordToggle` are classified as
/// [`KeyClass::NonMouse`] so typing macros and CapsWord exit AML when
/// `deactivate_on_key` is enabled (while macros explicitly bound on `target_layer`
/// remain promoted by `keep_target_layer_keys`).
fn classify_action(cfg: &AutoMouseLayerConfig, action: Action) -> KeyClass {
    match action {
        // The repeated keycode is unknown here; treat as unclassifiable
        // so a repeated mouse key is not misclassified as non-mouse.
        Action::Key(KeyCode::Hid(HidKeyCode::Again)) => KeyClass::Unclassifiable,
        Action::Key(kc) => match kc {
            KeyCode::Hid(hid) if is_mouse_button(hid) => KeyClass::MouseClick,
            KeyCode::Hid(hid) if hid.is_mouse_key() => KeyClass::MouseWheel,
            KeyCode::Hid(hid) if cfg.keep_on_modifier && hid.is_modifier() => KeyClass::KeepModifier,
            _ if cfg.extra_mouse_keys.contains(&kc) => KeyClass::ExtraKey,
            _ => KeyClass::NonMouse,
        },
        Action::KeyWithModifier(hid, _) | Action::OneShotKey(hid) => {
            if is_mouse_button(hid) {
                KeyClass::MouseClick
            } else if hid.is_mouse_key() {
                KeyClass::MouseWheel
            } else if cfg.keep_on_modifier && hid.is_modifier() {
                KeyClass::KeepModifier
            } else if cfg.extra_mouse_keys.contains(&KeyCode::Hid(hid)) {
                KeyClass::ExtraKey
            } else {
                KeyClass::NonMouse
            }
        }
        // A modifier-only action (e.g. MT hold) is kept when `keep_on_modifier` is set;
        // otherwise it deactivates unless every contained modifier is covered by
        // `extra_mouse_keys` — mirroring how plain modifier keys behave.
        Action::Modifier(modifiers) => {
            if cfg.keep_on_modifier {
                KeyClass::KeepModifier
            } else {
                let covered = cfg
                    .extra_mouse_keys
                    .iter()
                    .fold(ModifierCombination::new(), |acc, kc| match kc {
                        KeyCode::Hid(hid) => acc | hid.to_hid_modifiers(),
                        _ => acc,
                    });
                if (modifiers & !covered).into_bits() == 0 {
                    KeyClass::ExtraKey
                } else {
                    KeyClass::NonMouse
                }
            }
        }
        Action::OneShotModifier(_) => {
            if cfg.keep_on_modifier {
                KeyClass::KeepModifier
            } else {
                KeyClass::Unclassifiable
            }
        }
        Action::LayerOn(layer)
        | Action::LayerToggle(layer)
        | Action::LayerToggleOnly(layer)
        | Action::LayerOnWithModifier(layer, _)
            if cfg.deactivate_on_key
                && layer != cfg.target_layer
                && !is_pointing_compatible_higher_layer(cfg.target_layer, layer) =>
        {
            KeyClass::NonMouse
        }
        Action::TriggerMacro(_) | Action::KeyboardControl(KeyboardAction::CapsWordToggle) => KeyClass::NonMouse,
        _ => KeyClass::Unclassifiable,
    }
}

/// Classify a resolved [`ActionEvent`] taking [`AutoMouseLayerConfig::ignore_encoder`]
/// and synthetic macro events ([`KeyboardEventPos::Macro`]) into account.
fn classify_event(cfg: &AutoMouseLayerConfig, pos: KeyboardEventPos, action: Action) -> KeyClass {
    let class = classify_action(cfg, action);
    if matches!(pos, KeyboardEventPos::Macro)
        || (cfg.ignore_encoder && matches!(pos, KeyboardEventPos::RotaryEncoder(_)))
    {
        match class {
            KeyClass::MouseClick => KeyClass::MouseClick,
            KeyClass::MouseWheel => KeyClass::MouseWheel,
            _ => KeyClass::Ignored,
        }
    } else {
        class
    }
}

/// Handle a key press or release [`ActionEvent`] across all entries:
/// - Records `last_typing_key_at` on `NonMouse` presses even when inactive (for `prior_idle_time`).
/// - Deactivates entries with `deactivate_on_key` on `NonMouse` presses.
/// - Tracks held mouse buttons and exempted modifiers across press/release so drags and
///   modifier-assisted clicks never expire mid-operation, arming `post_click_timeout`
///   (or fallback `timeout`) once released.
///
/// Returns the layers that no sibling still holds after this step.
#[cfg(test)]
fn action_step(
    entries: &mut [EntryState],
    held: &mut HeldKeys,
    event: ActionEvent,
    now: Instant,
) -> Vec<u8, AUTO_MOUSE_LAYER_MAX_NUM> {
    action_step_with_layer_check(entries, held, event, now, |_, _| false)
}

fn action_step_with_layer_check(
    entries: &mut [EntryState],
    held: &mut HeldKeys,
    event: ActionEvent,
    now: Instant,
    is_defined_on_target_layer: impl Fn(u8, KeyboardEventPos) -> bool,
) -> Vec<u8, AUTO_MOUSE_LAYER_MAX_NUM> {
    let mut released: Vec<u8, AUTO_MOUSE_LAYER_MAX_NUM> = Vec::new();
    let pos = event.keyboard_event.pos;
    let action = event.action;

    if event.keyboard_event.pressed {
        let mut any_mouse = false;
        let mut any_keep_mod = false;

        for i in 0..entries.len() {
            let mut class = classify_event(&entries[i].config, pos, action);
            if entries[i].self_activated
                && matches!(class, KeyClass::Unclassifiable)
                && matches!(action, Action::User(COREX_GESTURE_TRIGGER_USER_ID))
            {
                class = KeyClass::MouseClick;
            } else if entries[i].self_activated
                && entries[i].config.keep_target_layer_keys
                && is_defined_on_target_layer(entries[i].config.target_layer, pos)
                && matches!(class, KeyClass::NonMouse)
                && !matches!(
                    action,
                    Action::LayerOn(_)
                        | Action::LayerToggle(_)
                        | Action::LayerToggleOnly(_)
                        | Action::LayerOnWithModifier(_, _)
                )
            {
                class = if matches!(action, Action::Modifier(_)) {
                    KeyClass::ExtraKey
                } else {
                    KeyClass::MouseClick
                };
            }
            match class {
                KeyClass::NonMouse => {
                    entries[i].last_typing_key_at = Some(now);
                    if entries[i].self_activated {
                        if entries[i].config.deactivate_on_key {
                            entries[i].self_activated = false;
                            entries[i].deadline = None;
                            entries[i].overlap_warned = false;
                            entries[i].clicked = false;
                            let layer = entries[i].config.target_layer;
                            if !layer_still_held(entries, layer) {
                                let _ = released.push(layer);
                            }
                        } else if entries[i].config.reset_timeout_on_key
                            && !entries[i].config.stay_until_mouse_key
                            && entries[i].config.post_click_timeout.is_none()
                        {
                            let timeout = entries[i].config.timeout;
                            extend_deadline(&mut entries[i], now, timeout);
                        }
                    }
                }
                KeyClass::MouseClick => {
                    any_mouse = true;
                    if entries[i].self_activated {
                        entries[i].clicked = true;
                        if entries[i].config.stay_until_mouse_key
                            || entries[i].config.post_click_timeout.is_some()
                        {
                            entries[i].deadline = None;
                        } else if entries[i].config.reset_timeout_on_key {
                            let timeout = entries[i].config.timeout;
                            extend_deadline(&mut entries[i], now, timeout);
                        }
                    }
                }
                KeyClass::MouseWheel => {
                    if entries[i].self_activated
                        && entries[i].config.reset_timeout_on_key
                        && !entries[i].config.stay_until_mouse_key
                        && (!entries[i].clicked || entries[i].config.post_click_timeout.is_none())
                    {
                        let timeout = entries[i].config.timeout;
                        extend_deadline(&mut entries[i], now, timeout);
                    }
                }
                KeyClass::KeepModifier => {
                    any_keep_mod = true;
                    if entries[i].self_activated {
                        entries[i].deadline = None;
                    }
                }
                KeyClass::ExtraKey | KeyClass::Unclassifiable => {
                    if entries[i].self_activated
                        && entries[i].config.reset_timeout_on_key
                        && !entries[i].config.stay_until_mouse_key
                        && entries[i].config.post_click_timeout.is_none()
                    {
                        let timeout = entries[i].config.timeout;
                        extend_deadline(&mut entries[i], now, timeout);
                    }
                }
                KeyClass::Ignored => {}
            }
        }

        if any_mouse {
            held.press_mouse(pos);
        }
        if any_keep_mod {
            held.press_keep_modifier(pos);
        }
        return released;
    }

    let (was_mouse, was_keep_mod) = held.release(pos);
    if !was_mouse && !was_keep_mod {
        return released;
    }

    for entry in entries.iter_mut() {
        if !entry.self_activated {
            continue;
        }
        let relevant = (was_mouse
            && (entry.config.stay_until_mouse_key
                || entry.config.post_click_timeout.is_some()
                || entry.config.reset_timeout_on_key))
            || (was_keep_mod && entry.config.keep_on_modifier);
        if !relevant || is_entry_paused(entry, held) {
            continue;
        }
        if entry.clicked
            && let Some(d) = entry
                .config
                .post_click_timeout
                .or_else(|| entry.config.stay_until_mouse_key.then_some(entry.config.timeout))
        {
            entry.deadline = Some(now + d);
            continue;
        }
        if !entry.config.stay_until_mouse_key && entry.config.reset_timeout_on_key {
            let timeout = entry.config.timeout;
            extend_deadline(entry, now, timeout);
        } else if !entry.config.stay_until_mouse_key && entry.deadline.is_none() {
            entry.deadline = Some(now + entry.config.timeout);
        }
    }
    released
}

/// Push `entry.deadline` forward to `now + timeout` if it would extend, not shorten, the current deadline.
fn extend_deadline(entry: &mut EntryState, now: Instant, timeout: Duration) {
    let new_deadline = now + timeout;
    match entry.deadline {
        Some(current) if current >= new_deadline => {}
        _ => entry.deadline = Some(new_deadline),
    }
}

/// Only relative X/Y axis deltas count as cursor motion. Scroll-only events
/// (Z/H/V) do not activate the layer.
///
/// Absolute-position axes ([`AxisValType::Abs`], e.g. analogue joysticks) are
/// also ignored here: their `value` reports the current position rather than a
/// delta, so a stick held off-centre would keep the layer pinned on forever.
/// Absolute pointing devices need to be converted to relative deltas upstream.
fn is_cursor_motion(event: &PointingEvent, threshold: u16) -> bool {
    event.axes.iter().any(|axis| {
        matches!(axis.typ, AxisValType::Rel)
            && matches!(axis.axis, Axis::X | Axis::Y)
            && axis.value.unsigned_abs() >= threshold
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{AxisEvent, AxisValType, KeyboardEvent};

    fn axis(axis: Axis, value: i16) -> AxisEvent {
        AxisEvent {
            typ: AxisValType::Rel,
            axis,
            value,
        }
    }

    fn abs_axis(axis: Axis, value: i16) -> AxisEvent {
        AxisEvent {
            typ: AxisValType::Abs,
            axis,
            value,
        }
    }

    fn event(axes: [AxisEvent; 3]) -> PointingEvent {
        event_for(0, axes)
    }

    fn event_for(device_id: u8, axes: [AxisEvent; 3]) -> PointingEvent {
        PointingEvent { device_id, axes }
    }

    fn press_at(action: Action, row: u8, col: u8) -> ActionEvent {
        ActionEvent {
            action,
            keyboard_event: KeyboardEvent::key(row, col, true),
        }
    }

    fn release_at(action: Action, row: u8, col: u8) -> ActionEvent {
        ActionEvent {
            action,
            keyboard_event: KeyboardEvent::key(row, col, false),
        }
    }

    fn keypress_step(
        entries: &mut [EntryState],
        action: Action,
        now: Instant,
    ) -> Vec<u8, AUTO_MOUSE_LAYER_MAX_NUM> {
        let mut held = HeldKeys::default();
        action_step(entries, &mut held, press_at(action, 0, 0), now)
    }

    fn entry(device_id: Option<u8>) -> EntryState {
        EntryState {
            config: AutoMouseLayerConfig {
                device_id,
                target_layer: 0,
                timeout: embassy_time::Duration::from_millis(100),
                threshold: 1,
                deactivate_on_key: false,
                extra_mouse_keys: &[],
                reset_timeout_on_key: false,
                stay_until_mouse_key: false,
                post_click_timeout: None,
                prior_idle_time: None,
                keep_on_modifier: false,
                ignore_higher_layer: false,
                ignore_encoder: false,
                keep_target_layer_keys: false,
            },
            self_activated: false,
            deadline: None,
            overlap_warned: false,
            clicked: false,
            last_typing_key_at: None,
            higher_layer_active: false,
        }
    }

    #[test]
    fn is_cursor_motion_detects_x_or_y() {
        let zero = axis(Axis::Z, 0);
        assert!(is_cursor_motion(&event([axis(Axis::X, 5), zero, zero]), 1u16));
        assert!(is_cursor_motion(&event([zero, axis(Axis::Y, -3), zero]), 1u16));
    }

    #[test]
    fn is_cursor_motion_ignores_scroll_axes() {
        let zero = axis(Axis::X, 0);
        assert!(!is_cursor_motion(&event([zero, zero, axis(Axis::Z, 100)]), 1u16));
        assert!(!is_cursor_motion(&event([zero, zero, axis(Axis::V, 100)]), 1u16));
        assert!(!is_cursor_motion(&event([zero, zero, axis(Axis::H, 100)]), 1u16));
    }

    #[test]
    fn is_cursor_motion_applies_threshold() {
        let zero = axis(Axis::Y, 0);
        assert!(!is_cursor_motion(&event([axis(Axis::X, 2), zero, zero]), 3u16));
        assert!(is_cursor_motion(&event([axis(Axis::X, 3), zero, zero]), 3u16));
    }

    #[test]
    fn is_cursor_motion_detects_when_both_x_and_y_present() {
        // X and Y in the same event are checked independently; either one
        // crossing the threshold triggers motion.
        let zero_z = axis(Axis::Z, 0);
        assert!(is_cursor_motion(
            &event([axis(Axis::X, 4), axis(Axis::Y, 7), zero_z]),
            3u16
        ));
        // Sub-threshold X paired with above-threshold Y still triggers.
        assert!(is_cursor_motion(
            &event([axis(Axis::X, 1), axis(Axis::Y, 5), zero_z]),
            3u16
        ));
        // Both sub-threshold: deltas are NOT summed, so no motion.
        assert!(!is_cursor_motion(
            &event([axis(Axis::X, 2), axis(Axis::Y, 2), zero_z]),
            3u16
        ));
    }

    #[test]
    fn is_cursor_motion_ignores_absolute_component_when_mixed_with_relative() {
        // Above-threshold Abs X must not trigger even when paired with a
        // sub-threshold Rel Y: only Rel deltas count.
        let zero_z = axis(Axis::Z, 0);
        assert!(!is_cursor_motion(
            &event([abs_axis(Axis::X, i16::MAX), axis(Axis::Y, 1), zero_z]),
            3u16
        ));
        // ... but an above-threshold Rel Y in the same event does trigger.
        assert!(is_cursor_motion(
            &event([abs_axis(Axis::X, i16::MAX), axis(Axis::Y, 5), zero_z]),
            3u16
        ));
    }

    #[test]
    fn is_cursor_motion_ignores_absolute_axes() {
        // A joystick reporting an off-centre position via absolute X/Y must not
        // be treated as motion — otherwise the layer would stick on forever
        // while the stick is held.
        let zero = axis(Axis::Y, 0);
        assert!(!is_cursor_motion(
            &event([abs_axis(Axis::X, i16::MAX), zero, zero]),
            1u16
        ));
        assert!(!is_cursor_motion(&event([zero, abs_axis(Axis::Y, -32000), zero]), 1u16));
    }

    #[test]
    fn match_entry_prefers_exact_device_id() {
        // Order intentionally puts the fallback first to confirm the exact
        // match wins regardless of position.
        let entries = [entry(None), entry(Some(1)), entry(Some(2))];
        assert_eq!(match_entry(&entries, 1), Some(1));
        assert_eq!(match_entry(&entries, 2), Some(2));
    }

    #[test]
    fn match_entry_falls_back_to_no_device_id() {
        let entries = [entry(Some(1)), entry(None), entry(Some(2))];
        // device_id 7 is configured nowhere → fallback entry (index 1).
        assert_eq!(match_entry(&entries, 7), Some(1));
    }

    #[test]
    fn match_entry_returns_none_when_no_match_and_no_fallback() {
        let entries = [entry(Some(1)), entry(Some(2))];
        assert_eq!(match_entry(&entries, 7), None);
    }

    fn active_entry(device_id: Option<u8>, target_layer: u8) -> EntryState {
        let mut e = entry(device_id);
        e.config.target_layer = target_layer;
        e.self_activated = true;
        e
    }

    #[test]
    fn layer_still_held_true_when_any_entry_self_holds_the_layer() {
        let entries = [active_entry(Some(1), 3), entry(Some(2))];
        assert!(layer_still_held(&entries, 3));
    }

    #[test]
    fn layer_still_held_false_when_no_entry_active_on_that_layer() {
        let entries = [entry(Some(1)), active_entry(Some(2), 5)];
        assert!(!layer_still_held(&entries, 3));
    }

    #[test]
    fn layer_still_held_ignores_entries_not_self_activated() {
        let mut e = entry(Some(1));
        e.config.target_layer = 2;
        assert!(!layer_still_held(&[e], 2));
    }

    #[test]
    fn layer_shared_with_other_true_when_another_self_activated_entry_holds_same_layer() {
        let entries = [active_entry(Some(1), 2), active_entry(Some(2), 2)];
        assert!(layer_shared_with_other(&entries, 0, 2));
    }

    #[test]
    fn layer_shared_with_other_excludes_self_index() {
        let entries = [active_entry(Some(1), 2), entry(Some(2))];
        assert!(!layer_shared_with_other(&entries, 0, 2));
    }

    #[test]
    fn layer_shared_with_other_ignores_other_layers() {
        let entries = [active_entry(Some(1), 2), active_entry(Some(2), 5)];
        assert!(!layer_shared_with_other(&entries, 0, 2));
    }

    fn at(millis: u64) -> Instant {
        Instant::from_millis(millis)
    }

    fn entry_with_layer(device_id: Option<u8>, target_layer: u8) -> EntryState {
        let mut e = entry(device_id);
        e.config.target_layer = target_layer;
        e
    }

    #[test]
    fn disable_step_releases_owned_layers_once_and_clears_tracking() {
        let mut entries = [active_entry(Some(0), 2), active_entry(Some(1), 2)];
        entries[0].deadline = Some(at(100));
        entries[1].deadline = Some(at(200));
        entries[0].overlap_warned = true;

        assert_eq!(disable_step(&mut entries).as_slice(), &[2]);
        assert!(
            entries
                .iter()
                .all(|e| !e.self_activated && e.deadline.is_none() && !e.overlap_warned)
        );
        assert!(disable_step(&mut entries).is_empty(), "OFF is idempotent");
    }

    #[test]
    fn disable_step_preserves_manually_active_layer() {
        let mut entries = [entry_with_layer(Some(0), 2), active_entry(Some(1), 3)];
        let held = HeldKeys::default();
        // Motion on an already active manual layer does not acquire ownership.
        assert_eq!(
            pointing_step(&mut entries, 0, at(100), false, &held),
            PointingOutcome::OverlapFirstSeen
        );

        assert_eq!(disable_step(&mut entries).as_slice(), &[3]);
        assert!(!entries[0].overlap_warned);
        // After a later OFF/ON, new motion can acquire a genuinely inactive layer.
        assert_eq!(
            pointing_step(&mut entries, 0, at(200), true, &held),
            PointingOutcome::Holding
        );
        assert_eq!(entries[0].deadline, Some(at(300)));
    }

    static RUNNER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn runtime_control_wakes_idle_runner_gates_both_devices_and_preserves_manual_layer() {
        let _guard = RUNNER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use core::future::Future;
        use core::pin::pin;
        use core::task::{Context, Poll, Waker};
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        use std::task::Wake;

        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::event::publish_event;
        use crate::keymap::KeymapData;
        use rmk_types::action::KeyAction;

        struct CountWake(AtomicUsize);
        impl Wake for CountWake {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        // Tests touching the process-wide runner controls and global event
        // channels serialize on RUNNER_TEST_LOCK. No mock clock advancement
        // is needed: a pending runner is polled explicitly at each transition.
        AUTO_MOUSE_LAYER_ENABLED.store(true, Ordering::Release);
        AUTO_MOUSE_LAYER_SUPPRESSED.store(false, Ordering::Release);
        AUTO_MOUSE_LAYER_CONTROL_CHANGED.reset();
        crate::input_device::pointing::gesture::cancel();
        let mut behavior = BehaviorConfig::default();
        behavior
            .auto_mouse_layer
            .push(entry_with_layer(None, 2).config)
            .unwrap();
        let mut data: KeymapData<1, 1, 4> = KeymapData::new([[[KeyAction::No]]; 4]);
        let positional = PositionalConfig::default();
        let keymap = embassy_futures::block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let motion = |device| event_for(device, [axis(Axis::X, 5), axis(Axis::Y, 0), axis(Axis::Z, 0)]);

        // Persisted OFF is applied before construction, just like the keyboard
        // controller's startup path. Constructor must never reset it to ON.
        set_auto_mouse_layer_enabled(false);
        let mut runner = AutoMouseLayerRunner::new(&keymap);
        for device in [0, 1] {
            embassy_futures::block_on(runner.on_pointing_event(motion(device)));
            assert!(!keymap.is_layer_active(2));
        }

        let wakes = Arc::new(CountWake(AtomicUsize::new(0)));
        let waker = Waker::from(wakes.clone());
        let mut cx = Context::from_waker(&waker);
        let mut task = pin!(runner.run());
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        for device in [0, 1] {
            publish_event(motion(device));
            assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
            assert!(!keymap.is_layer_active(2));
        }

        let previous_wakes = wakes.0.load(Ordering::SeqCst);
        set_auto_mouse_layer_enabled(true);
        assert!(
            wakes.0.load(Ordering::SeqCst) > previous_wakes,
            "setting change wakes idle runner"
        );
        publish_event(motion(1));
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        assert!(keymap.is_layer_active(2), "ON applies on next motion");

        set_auto_mouse_layer_enabled(false);
        // No motion, key, or clock advance: the signal alone must release it.
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        assert!(!keymap.is_layer_active(2));

        keymap.activate_layer_if_inactive(2);
        set_auto_mouse_layer_enabled(true);
        publish_event(motion(0));
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        set_auto_mouse_layer_enabled(false);
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        assert!(keymap.is_layer_active(2), "already-manual layer is never AML-owned");
        keymap.deactivate_layer_if_active(2);

        set_auto_mouse_layer_enabled(true);
        publish_event(motion(0));
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        assert!(keymap.is_layer_active(2));
        set_auto_mouse_layer_enabled(false);
        set_auto_mouse_layer_enabled(true);
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        assert!(!keymap.is_layer_active(2), "coalesced OFF/ON clears stale ownership");
        publish_event(motion(1));
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        assert!(keymap.is_layer_active(2));

        // Motion is already queued when OFF arrives: it cannot reactivate AML.
        publish_event(motion(0));
        set_auto_mouse_layer_enabled(false);
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        assert!(!keymap.is_layer_active(2));
        set_auto_mouse_layer_enabled(true);
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
    }

    #[test]
    fn timeout_step_releases_layer_when_last_holder_expires() {
        let mut entries = [entry_with_layer(Some(1), 3)];
        let held = HeldKeys::default();
        entries[0].self_activated = true;
        entries[0].deadline = Some(at(100));

        let released = timeout_step(&mut entries, at(150), &held);

        assert_eq!(released.as_slice(), &[3]);
        assert!(!entries[0].self_activated);
        assert!(entries[0].deadline.is_none());
    }

    #[test]
    fn timeout_step_keeps_shared_layer_alive_while_a_sibling_still_holds_it() {
        let mut entries = [entry_with_layer(Some(1), 2), entry_with_layer(Some(2), 2)];
        let held = HeldKeys::default();
        entries[0].self_activated = true;
        entries[0].deadline = Some(at(50));
        entries[1].self_activated = true;
        entries[1].deadline = Some(at(500));

        let released = timeout_step(&mut entries, at(100), &held);

        assert!(released.is_empty());
        assert!(!entries[0].self_activated);
        assert!(entries[0].deadline.is_none());
        assert!(entries[1].self_activated);
        assert_eq!(entries[1].deadline, Some(at(500)));
    }

    #[test]
    fn timeout_step_releases_shared_layer_when_all_holders_expire_simultaneously() {
        let mut entries = [entry_with_layer(Some(1), 4), entry_with_layer(Some(2), 4)];
        let held = HeldKeys::default();
        entries[0].self_activated = true;
        entries[0].deadline = Some(at(50));
        entries[1].self_activated = true;
        entries[1].deadline = Some(at(80));

        let released = timeout_step(&mut entries, at(100), &held);

        assert_eq!(released.as_slice(), &[4]);
        assert!(!entries[0].self_activated);
        assert!(!entries[1].self_activated);
    }

    #[test]
    fn timeout_step_ignores_entries_that_are_not_self_activated() {
        let mut entries = [entry_with_layer(Some(1), 1)];
        let held = HeldKeys::default();
        entries[0].self_activated = false;
        entries[0].deadline = Some(at(10));

        let released = timeout_step(&mut entries, at(500), &held);

        assert!(released.is_empty());
    }

    #[test]
    fn pointing_step_holds_layer_when_activation_succeeds() {
        let mut entries = [entry_with_layer(Some(1), 2)];
        let held = HeldKeys::default();

        let outcome = pointing_step(&mut entries, 0, at(1000), true, &held);

        assert_eq!(outcome, PointingOutcome::Holding);
        assert!(entries[0].self_activated);
        assert_eq!(entries[0].deadline, Some(at(1000) + entries[0].config.timeout));
        assert!(!entries[0].overlap_warned);
    }

    #[test]
    fn pointing_step_piggybacks_on_a_sibling_that_already_holds_the_shared_layer() {
        let mut entries = [entry_with_layer(Some(1), 2), entry_with_layer(Some(2), 2)];
        let held = HeldKeys::default();
        entries[0].self_activated = true;
        entries[0].deadline = Some(at(500));

        let outcome = pointing_step(&mut entries, 1, at(1000), false, &held);

        assert_eq!(outcome, PointingOutcome::Holding);
        assert!(entries[1].self_activated);
        assert_eq!(entries[1].deadline, Some(at(1000) + entries[1].config.timeout));
        assert!(entries[0].self_activated);
        assert_eq!(entries[0].deadline, Some(at(500)));
    }

    #[test]
    fn pointing_step_warns_once_when_layer_is_externally_active() {
        let mut entries = [entry_with_layer(Some(1), 2)];
        let held = HeldKeys::default();

        let first = pointing_step(&mut entries, 0, at(1000), false, &held);
        assert_eq!(first, PointingOutcome::OverlapFirstSeen);
        assert!(!entries[0].self_activated);
        assert!(entries[0].deadline.is_none());
        assert!(entries[0].overlap_warned);

        let second = pointing_step(&mut entries, 0, at(1100), false, &held);
        assert_eq!(second, PointingOutcome::Idle);
    }

    #[test]
    fn pointing_step_extends_deadline_on_repeated_motion_from_holding_entry() {
        let mut entries = [entry_with_layer(Some(1), 3)];
        let held = HeldKeys::default();
        entries[0].self_activated = true;
        entries[0].deadline = Some(at(200));

        let outcome = pointing_step(&mut entries, 0, at(1000), false, &held);

        assert_eq!(outcome, PointingOutcome::Idle);
        assert!(entries[0].self_activated);
        assert_eq!(entries[0].deadline, Some(at(1000) + entries[0].config.timeout));
    }

    #[test]
    fn pointing_step_resets_overlap_warned_when_we_regain_hold() {
        let mut entries = [entry_with_layer(Some(1), 2)];
        let held = HeldKeys::default();

        let first = pointing_step(&mut entries, 0, at(1000), false, &held);
        assert_eq!(first, PointingOutcome::OverlapFirstSeen);
        assert!(entries[0].overlap_warned);

        let second = pointing_step(&mut entries, 0, at(1100), true, &held);
        assert_eq!(second, PointingOutcome::Holding);
        assert!(entries[0].self_activated);
        assert!(!entries[0].overlap_warned);
        assert_eq!(entries[0].deadline, Some(at(1100) + entries[0].config.timeout));
    }

    #[test]
    fn timeout_step_releases_multiple_distinct_layers_that_expire_together() {
        let mut entries = [entry_with_layer(Some(1), 3), entry_with_layer(Some(2), 5)];
        let held = HeldKeys::default();
        entries[0].self_activated = true;
        entries[0].deadline = Some(at(100));
        entries[1].self_activated = true;
        entries[1].deadline = Some(at(150));

        let released = timeout_step(&mut entries, at(200), &held);

        assert_eq!(released.len(), 2);
        assert!(released.contains(&3));
        assert!(released.contains(&5));
        assert!(!entries[0].self_activated);
        assert!(!entries[1].self_activated);
    }

    #[test]
    fn timeout_step_expires_entry_when_deadline_equals_now() {
        let mut entries = [entry_with_layer(Some(1), 3)];
        let held = HeldKeys::default();
        entries[0].self_activated = true;
        entries[0].deadline = Some(at(100));

        let released = timeout_step(&mut entries, at(100), &held);

        assert_eq!(released.as_slice(), &[3]);
        assert!(!entries[0].self_activated);
    }

    // ── deactivate_on_key ────────────────────────────────────────

    fn holding_entry_with_deactivate(target_layer: u8, exceptions: &'static [KeyCode]) -> EntryState {
        let mut e = entry_with_layer(Some(1), target_layer);
        e.config.deactivate_on_key = true;
        e.config.extra_mouse_keys = exceptions;
        e.self_activated = true;
        e.deadline = Some(at(1000));
        e
    }

    #[test]
    fn keypress_step_releases_layer_when_non_mouse_non_exception_key_pressed() {
        // Sample across the non-mouse HID range (letter, digit, whitespace, control, punctuation)
        // to guard against `is_mouse_key()` accidentally classifying non-mouse keys as mouse.
        let non_mouse_keys = [
            HidKeyCode::A,
            HidKeyCode::Z,
            HidKeyCode::Kc0,
            HidKeyCode::Space,
            HidKeyCode::Enter,
            HidKeyCode::Escape,
            HidKeyCode::Semicolon,
        ];
        for hid in non_mouse_keys {
            let mut entries = [holding_entry_with_deactivate(3, &[])];

            let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(hid)), at(2000));

            assert_eq!(released.as_slice(), &[3], "key {:?} should release layer", hid);
            assert!(!entries[0].self_activated, "key {:?} should clear self_activated", hid);
            assert!(entries[0].deadline.is_none(), "key {:?} should clear deadline", hid);
        }
    }

    #[test]
    fn keypress_step_keeps_layer_active_for_all_mouse_key_variants() {
        // Guards against silent divergence if HidKeyCode's mouse range (MouseUp..=MouseAccel2) is extended.
        let mouse_keys = [
            HidKeyCode::MouseUp,
            HidKeyCode::MouseDown,
            HidKeyCode::MouseLeft,
            HidKeyCode::MouseRight,
            HidKeyCode::MouseBtn1,
            HidKeyCode::MouseBtn2,
            HidKeyCode::MouseBtn3,
            HidKeyCode::MouseBtn4,
            HidKeyCode::MouseBtn5,
            HidKeyCode::MouseBtn6,
            HidKeyCode::MouseBtn7,
            HidKeyCode::MouseBtn8,
            HidKeyCode::MouseWheelUp,
            HidKeyCode::MouseWheelDown,
            HidKeyCode::MouseWheelLeft,
            HidKeyCode::MouseWheelRight,
            HidKeyCode::MouseAccel0,
            HidKeyCode::MouseAccel1,
            HidKeyCode::MouseAccel2,
        ];
        for hid in mouse_keys {
            assert!(
                hid.is_mouse_key(),
                "HidKeyCode::{:?} must be classified as a mouse key",
                hid
            );
            let mut entries = [holding_entry_with_deactivate(3, &[])];

            let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(hid)), at(2000));

            assert!(
                released.is_empty(),
                "mouse key {:?} unexpectedly released the layer",
                hid
            );
            assert!(
                entries[0].self_activated,
                "mouse key {:?} unexpectedly deactivated the entry",
                hid
            );
        }
    }

    #[test]
    fn keypress_step_keeps_layer_active_for_exception_key() {
        let mut entries = [holding_entry_with_deactivate(3, &[KeyCode::Hid(HidKeyCode::LCtrl)])];

        let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(HidKeyCode::LCtrl)), at(2000));

        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        // Exception keys do NOT extend the deadline; timeout still applies.
        assert_eq!(entries[0].deadline, Some(at(1000)));
    }

    #[test]
    fn keypress_step_releases_layer_for_consumer_and_system_control_keys() {
        use rmk_types::keycode::{ConsumerKey, SystemControlKey};
        // Non-Hid KeyCode variants are not mouse keys and (unless explicitly listed in
        // extra_mouse_keys) should trigger deactivation just like other non-mouse keys.
        let non_hid_keys = [
            KeyCode::Consumer(ConsumerKey::VolumeIncrement),
            KeyCode::Consumer(ConsumerKey::PlayPause),
            KeyCode::SystemControl(SystemControlKey::Sleep),
        ];
        for kc in non_hid_keys {
            let mut entries = [holding_entry_with_deactivate(3, &[])];

            let released = keypress_step(&mut entries, Action::Key(kc), at(2000));

            assert_eq!(released.as_slice(), &[3], "{:?} should release layer", kc);
            assert!(!entries[0].self_activated, "{:?} should clear self_activated", kc);
        }
    }

    #[test]
    fn keypress_step_ignores_entries_that_did_not_opt_in() {
        let mut entries = [entry_with_layer(Some(1), 3)];
        entries[0].self_activated = true;
        entries[0].deadline = Some(at(1000));
        // deactivate_on_key stays false, even a non-mouse key press
        // must NOT release the layer for this entry.

        let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(HidKeyCode::A)), at(2000));

        assert!(released.is_empty());
        assert!(entries[0].self_activated);
    }

    #[test]
    fn keypress_step_keeps_shared_layer_alive_when_sibling_still_holds_it() {
        let mut entries = [holding_entry_with_deactivate(4, &[]), entry_with_layer(Some(2), 4)];
        // Sibling is a plain (non-opt-in) auto-mouse entry that also self-holds
        // layer 4; releasing the opt-in entry must leave the physical layer on.
        entries[1].self_activated = true;
        entries[1].deadline = Some(at(2000));

        let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(HidKeyCode::A)), at(2000));

        assert!(released.is_empty());
        assert!(!entries[0].self_activated);
        assert!(entries[1].self_activated);
    }

    #[test]
    fn keypress_step_releases_both_opt_in_entries_sharing_a_layer() {
        // Two opt-in entries hold the same physical layer. A non-mouse keypress
        // must release both, and the layer only ends up in `released` once.
        let mut entries = [
            holding_entry_with_deactivate(4, &[]),
            holding_entry_with_deactivate(4, &[]),
        ];
        entries[1].config.device_id = Some(2);

        let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(HidKeyCode::A)), at(2000));

        assert_eq!(released.as_slice(), &[4]);
        assert!(!entries[0].self_activated);
        assert!(!entries[1].self_activated);
    }

    #[test]
    fn keypress_step_holds_shared_layer_when_a_sibling_opt_in_entry_still_holds_it() {
        // Two opt-in entries share layer 4 but only one gets triggered.
        // The second is bound to a different device_id and matches a different key.
        // We simulate this by leaving the second one active and pressing a key that
        // is in its exceptions but not the first one's.
        const CTRL: KeyCode = KeyCode::Hid(HidKeyCode::LCtrl);
        let mut entries = [
            holding_entry_with_deactivate(4, &[]),
            holding_entry_with_deactivate(4, &[CTRL]),
        ];
        entries[1].config.device_id = Some(2);

        let released = keypress_step(&mut entries, Action::Key(CTRL), at(2000));

        // First entry deactivates (LCtrl not in its exceptions), but layer 4
        // must not be released because the second entry (with LCtrl in exceptions) still holds it.
        assert!(released.is_empty());
        assert!(!entries[0].self_activated);
        assert!(entries[1].self_activated);
    }

    #[test]
    fn keypress_step_does_nothing_when_no_entry_is_self_activated() {
        // Opt-in entries exist but none are currently holding the layer.
        let mut entries = [holding_entry_with_deactivate(3, &[])];
        entries[0].self_activated = false;
        entries[0].deadline = None;

        let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(HidKeyCode::A)), at(2000));

        assert!(released.is_empty());
        assert!(!entries[0].self_activated);
    }

    #[test]
    fn keypress_step_handles_mixed_opt_in_and_non_opt_in_across_layers() {
        // 4-entry mix: two opt-in on layer 5, one non-opt-in on layer 5, one non-opt-in on layer 6.
        let mut entries: [EntryState; 4] = [
            holding_entry_with_deactivate(5, &[]),
            holding_entry_with_deactivate(5, &[]),
            entry_with_layer(Some(3), 5),
            entry_with_layer(Some(4), 6),
        ];
        entries[1].config.device_id = Some(2);
        entries[2].self_activated = true;
        entries[2].deadline = Some(at(3000));
        entries[3].self_activated = true;
        entries[3].deadline = Some(at(4000));

        let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(HidKeyCode::A)), at(2000));

        // Layer 5 stays because the non-opt-in entry still holds it; layer 6 is untouched.
        assert!(released.is_empty());
        assert!(!entries[0].self_activated);
        assert!(!entries[1].self_activated);
        assert!(entries[2].self_activated);
        assert!(entries[3].self_activated);
    }

    #[test]
    fn keypress_step_honours_full_exceptions_list() {
        // Verify contains() walks the whole slice, not just the prefix: place the
        // matching key at the very end of a long list.
        const EXCEPTIONS: &[KeyCode] = &[
            KeyCode::Hid(HidKeyCode::A),
            KeyCode::Hid(HidKeyCode::B),
            KeyCode::Hid(HidKeyCode::C),
            KeyCode::Hid(HidKeyCode::D),
            KeyCode::Hid(HidKeyCode::E),
            KeyCode::Hid(HidKeyCode::F),
            KeyCode::Hid(HidKeyCode::G),
            KeyCode::Hid(HidKeyCode::LCtrl),
        ];
        let last = *EXCEPTIONS.last().unwrap();
        let mut entries = [holding_entry_with_deactivate(3, EXCEPTIONS)];

        let released = keypress_step(&mut entries, Action::Key(last), at(2000));

        assert!(released.is_empty());
        assert!(entries[0].self_activated);
    }

    // ── unclassifiable actions ─────────────────────────────────────────────

    #[test]
    fn keypress_step_keeps_layer_active_for_non_key_actions() {
        // Target-layer/pointing-compatible layer switches, user keys, and one-shot
        // modifiers emit no keycode and must never deactivate; the timeout path handles clearing.
        for action in [
            Action::LayerOn(3),
            Action::LayerOn(7),
            Action::User(0),
            Action::KeyboardControl(KeyboardAction::ComboToggle),
            Action::OneShotModifier(ModifierCombination::LCTRL),
        ] {
            let mut entries = [holding_entry_with_deactivate(3, &[])];
            let released = keypress_step(&mut entries, action, at(2000));
            assert!(released.is_empty(), "{:?} should not release layer", action);
            assert!(
                entries[0].self_activated,
                "{:?} should not clear self_activated",
                action
            );
        }
    }

    #[test]
    fn keypress_step_deactivates_on_trigger_macro_and_caps_word_toggle() {
        for action in [
            Action::TriggerMacro(0),
            Action::KeyboardControl(KeyboardAction::CapsWordToggle),
        ] {
            let mut entries = [holding_entry_with_deactivate(3, &[])];
            let released = keypress_step(&mut entries, action, at(2000));
            assert_eq!(released.as_slice(), &[3], "{:?} should release layer", action);
            assert!(
                !entries[0].self_activated,
                "{:?} should clear self_activated",
                action
            );
        }
    }

    #[test]
    fn keypress_step_treats_repeat_style_keys_as_unclassifiable() {
        use rmk_types::keycode::SpecialKey;
        // The repeated keycode is unknown here; `Again` especially must not be
        // misclassified as a non-mouse key.
        for action in [
            Action::Key(KeyCode::Hid(HidKeyCode::Again)),
            Action::Special(SpecialKey::Repeat),
            Action::Special(SpecialKey::GraveEscape),
        ] {
            let mut entries = [holding_entry_with_deactivate(3, &[])];
            let released = keypress_step(&mut entries, action, at(2000));
            assert!(released.is_empty(), "{:?} should not release layer", action);
            assert!(
                entries[0].self_activated,
                "{:?} should not clear self_activated",
                action
            );
        }
    }

    // ── modifier-only actions (e.g. MT hold) ─────────────────────────────

    #[test]
    fn keypress_step_releases_layer_for_modifier_action_not_in_exceptions() {
        let mut entries = [holding_entry_with_deactivate(3, &[])];

        let released = keypress_step(&mut entries, Action::Modifier(ModifierCombination::LSHIFT), at(2000));

        assert_eq!(released.as_slice(), &[3]);
        assert!(!entries[0].self_activated);
    }

    #[test]
    fn keypress_step_keeps_layer_active_for_modifier_action_fully_covered_by_exceptions() {
        let mut entries = [holding_entry_with_deactivate(
            3,
            &[KeyCode::Hid(HidKeyCode::LCtrl), KeyCode::Hid(HidKeyCode::LShift)],
        )];

        let released = keypress_step(
            &mut entries,
            Action::Modifier(ModifierCombination::LCTRL | ModifierCombination::LSHIFT),
            at(2000),
        );

        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        // Like exception keys, covered modifiers do NOT extend the deadline.
        assert_eq!(entries[0].deadline, Some(at(1000)));
    }

    #[test]
    fn keypress_step_releases_layer_for_modifier_action_partially_covered_by_exceptions() {
        // LCtrl is excepted but the action also contains LShift — deactivate.
        let mut entries = [holding_entry_with_deactivate(3, &[KeyCode::Hid(HidKeyCode::LCtrl)])];

        let released = keypress_step(
            &mut entries,
            Action::Modifier(ModifierCombination::LCTRL | ModifierCombination::LSHIFT),
            at(2000),
        );

        assert_eq!(released.as_slice(), &[3]);
        assert!(!entries[0].self_activated);
    }

    #[test]
    fn keypress_step_ignores_side_mismatch_between_modifier_action_and_exceptions() {
        // Left/right variants are distinct: RCtrl is not covered by LCtrl.
        let mut entries = [holding_entry_with_deactivate(3, &[KeyCode::Hid(HidKeyCode::LCtrl)])];

        let released = keypress_step(&mut entries, Action::Modifier(ModifierCombination::RCTRL), at(2000));

        assert_eq!(released.as_slice(), &[3]);
        assert!(!entries[0].self_activated);
    }

    #[test]
    fn keypress_step_keeps_layer_active_for_empty_modifier_action() {
        let mut entries = [holding_entry_with_deactivate(3, &[])];

        let released = keypress_step(&mut entries, Action::Modifier(ModifierCombination::new()), at(2000));

        assert!(released.is_empty());
        assert!(entries[0].self_activated);
    }

    #[test]
    fn keypress_step_extends_deadline_on_covered_modifier_action_when_both_opt_in() {
        let mut e = holding_entry_with_deactivate(3, &[KeyCode::Hid(HidKeyCode::LCtrl)]);
        e.config.reset_timeout_on_key = true;
        e.config.timeout = embassy_time::Duration::from_millis(500);
        let mut entries = [e];

        let released = keypress_step(&mut entries, Action::Modifier(ModifierCombination::LCTRL), at(2000));

        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        assert_eq!(
            entries[0].deadline,
            Some(at(2000) + embassy_time::Duration::from_millis(500))
        );
    }

    // ── reset_timeout_on_key ─────────────────────────────────────────────

    fn holding_entry_with_extend(target_layer: u8, timeout_ms: u64) -> EntryState {
        let mut e = entry_with_layer(Some(1), target_layer);
        e.config.reset_timeout_on_key = true;
        e.config.timeout = embassy_time::Duration::from_millis(timeout_ms);
        e.self_activated = true;
        e.deadline = Some(at(1000));
        e
    }

    #[test]
    fn keypress_step_extends_deadline_on_any_key_when_extend_opt_in_alone() {
        // No `deactivate_on_key`: every key press must extend the deadline.
        let mut entries = [holding_entry_with_extend(3, 500)];

        let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(HidKeyCode::A)), at(2000));

        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        assert_eq!(
            entries[0].deadline,
            Some(at(2000) + embassy_time::Duration::from_millis(500))
        );
    }

    #[test]
    fn keypress_step_extends_deadline_on_mouse_key_when_extend_opt_in() {
        let mut entries = [holding_entry_with_extend(3, 500)];

        let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1)), at(2000));

        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        assert_eq!(
            entries[0].deadline,
            Some(at(2000) + embassy_time::Duration::from_millis(500))
        );
    }

    #[test]
    fn keypress_step_extends_deadline_on_composite_action_when_extend_opt_in() {
        // Unclassifiable actions leave the layer intact; extend still applies.
        let mut entries = [holding_entry_with_extend(3, 500)];

        let released = keypress_step(&mut entries, Action::LayerOn(0), at(2000));

        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        assert_eq!(
            entries[0].deadline,
            Some(at(2000) + embassy_time::Duration::from_millis(500))
        );
    }

    #[test]
    fn keypress_step_extends_deadline_on_exception_key_when_both_opt_in() {
        // deactivate_on_key=true, reset_timeout_on_key=true, LCtrl in exceptions:
        // LCtrl does NOT deactivate; deadline is extended.
        let mut e = holding_entry_with_deactivate(3, &[KeyCode::Hid(HidKeyCode::LCtrl)]);
        e.config.reset_timeout_on_key = true;
        e.config.timeout = embassy_time::Duration::from_millis(500);
        let mut entries = [e];

        let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(HidKeyCode::LCtrl)), at(2000));

        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        assert_eq!(
            entries[0].deadline,
            Some(at(2000) + embassy_time::Duration::from_millis(500))
        );
    }

    #[test]
    fn keypress_step_does_not_extend_deadline_on_deactivating_key() {
        // Both flags on: a non-mouse, non-exception key deactivates. No extension should occur
        // because the entry is torn down.
        let mut e = holding_entry_with_deactivate(3, &[]);
        e.config.reset_timeout_on_key = true;
        e.config.timeout = embassy_time::Duration::from_millis(500);
        let mut entries = [e];

        let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(HidKeyCode::A)), at(2000));

        assert_eq!(released.as_slice(), &[3]);
        assert!(!entries[0].self_activated);
        assert!(entries[0].deadline.is_none());
    }

    #[test]
    fn keypress_step_does_not_shorten_deadline_when_extending() {
        // Extending must never shorten a further-out deadline that motion set.
        let mut entries = [holding_entry_with_extend(3, 100)];
        // A pointing event pushed the deadline much further out than key-press would.
        entries[0].deadline = Some(at(10_000));

        let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(HidKeyCode::A)), at(2000));

        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        assert_eq!(entries[0].deadline, Some(at(10_000)));
    }

    #[test]
    fn keypress_step_ignores_extend_for_entries_not_self_activated() {
        let mut entries = [holding_entry_with_extend(3, 500)];
        entries[0].self_activated = false;
        entries[0].deadline = None;

        let released = keypress_step(&mut entries, Action::Key(KeyCode::Hid(HidKeyCode::A)), at(2000));

        assert!(released.is_empty());
        assert!(entries[0].deadline.is_none());
    }

    // ── Extended AML features ────────────────────────────────────────────

    fn corex_style_entry() -> EntryState {
        let config = AutoMouseLayerConfig::new(None, 2, Duration::from_millis(700), 1)
            .with_deactivate_on_key(&[])
            .with_reset_timeout_on_key()
            .with_stay_until_mouse_key()
            .with_post_click_timeout(Duration::from_millis(250))
            .with_prior_idle_time(Duration::from_millis(200))
            .with_keep_on_modifier()
            .with_ignore_higher_layer()
            .with_ignore_encoder();
        EntryState {
            config,
            self_activated: false,
            deadline: None,
            overlap_warned: false,
            clicked: false,
            last_typing_key_at: None,
            higher_layer_active: false,
        }
    }

    #[test]
    fn builder_methods_configure_extended_aml_fields() {
        let base = corex_style_entry().config;
        assert!(!base.keep_target_layer_keys);
        let cfg = base.with_keep_target_layer_keys();
        assert_eq!(cfg.target_layer, 2);
        assert_eq!(cfg.timeout, Duration::from_millis(700));
        assert!(cfg.deactivate_on_key);
        assert!(cfg.reset_timeout_on_key);
        assert!(cfg.stay_until_mouse_key);
        assert_eq!(cfg.post_click_timeout, Some(Duration::from_millis(250)));
        assert_eq!(cfg.prior_idle_time, Some(Duration::from_millis(200)));
        assert!(cfg.keep_on_modifier);
        assert!(cfg.ignore_higher_layer);
        assert!(cfg.ignore_encoder);
        assert!(cfg.keep_target_layer_keys);
    }

    #[test]
    fn stay_until_mouse_key_holds_indefinitely_until_click_then_exits_after_post_click_timeout() {
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();

        assert_eq!(
            pointing_step(&mut entries, 0, at(1000), true, &held),
            PointingOutcome::Holding
        );
        assert!(entries[0].self_activated);
        assert!(!entries[0].clicked);
        assert!(entries[0].deadline.is_none());
        assert!(earliest_deadline(&entries, &held).is_none());

        // Even 60 seconds later with no click, AML stays active.
        assert!(timeout_step(&mut entries, at(61_000), &held).is_empty());
        assert!(entries[0].self_activated);

        // Press MouseBtn1: clicked = true, deadline stays suspended while held.
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));
        assert!(action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(62_000)).is_empty());
        assert!(entries[0].clicked);
        assert!(entries[0].deadline.is_none());
        assert!(earliest_deadline(&entries, &held).is_none());

        // Release MouseBtn1: arms 250ms post_click_timeout.
        assert!(action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(62_050)).is_empty());
        assert!(held.is_empty());
        assert_eq!(entries[0].deadline, Some(at(62_300)));
        assert_eq!(earliest_deadline(&entries, &held), Some(at(62_300)));

        // Still active at +249ms; expires at +250ms.
        assert!(timeout_step(&mut entries, at(62_299), &held).is_empty());
        assert!(entries[0].self_activated);
        assert_eq!(timeout_step(&mut entries, at(62_300), &held).as_slice(), &[2]);
        assert!(!entries[0].self_activated);
        assert!(!entries[0].clicked);
        assert!(entries[0].deadline.is_none());
    }

    #[test]
    fn stay_until_mouse_key_double_click_resets_post_click_timer() {
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));

        pointing_step(&mut entries, 0, at(1000), true, &held);
        // Click 1
        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(1100));
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(1150));
        assert_eq!(entries[0].deadline, Some(at(1400)));

        // Click 2 within 250ms grace window suspends deadline while held
        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(1300));
        assert!(entries[0].deadline.is_none());
        assert!(earliest_deadline(&entries, &held).is_none());

        // Release 2 arms fresh 250ms post-click timer from release timestamp
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(1360));
        assert_eq!(entries[0].deadline, Some(at(1610)));

        assert!(timeout_step(&mut entries, at(1609), &held).is_empty());
        assert_eq!(timeout_step(&mut entries, at(1610), &held).as_slice(), &[2]);
    }

    #[test]
    fn stay_until_mouse_key_motion_during_post_click_rearms_indefinite_pre_click_hold() {
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));

        pointing_step(&mut entries, 0, at(1000), true, &held);
        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(1100));
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(1150));
        assert!(entries[0].clicked);
        assert_eq!(entries[0].deadline, Some(at(1400)));

        // Move ball during the 250ms post-click window -> re-arms indefinite pre-click hold.
        assert_eq!(
            pointing_step(&mut entries, 0, at(1250), false, &held),
            PointingOutcome::Idle
        );
        assert!(entries[0].self_activated);
        assert!(!entries[0].clicked);
        assert!(entries[0].deadline.is_none());
        assert!(timeout_step(&mut entries, at(10_000), &held).is_empty());
    }

    #[test]
    fn stay_until_mouse_key_non_mouse_key_exits_immediately() {
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();

        pointing_step(&mut entries, 0, at(1000), true, &held);
        assert!(entries[0].deadline.is_none());

        let released = action_step(
            &mut entries,
            &mut held,
            press_at(Action::Key(KeyCode::Hid(HidKeyCode::A)), 0, 1),
            at(1500),
        );
        assert_eq!(released.as_slice(), &[2]);
        assert!(!entries[0].self_activated);
        assert!(!entries[0].clicked);
        assert!(entries[0].deadline.is_none());
        assert!(held.is_empty());
    }

    #[test]
    fn stay_until_mouse_key_falls_back_to_timeout_when_post_click_timeout_is_none() {
        let mut e = entry_with_layer(None, 2);
        e.config.timeout = Duration::from_millis(700);
        e.config.stay_until_mouse_key = true;
        e.config.post_click_timeout = None;
        let mut entries = [e];
        let mut held = HeldKeys::default();
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));

        pointing_step(&mut entries, 0, at(1000), true, &held);
        assert!(entries[0].deadline.is_none());

        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(5000));
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(5100));
        assert_eq!(entries[0].deadline, Some(at(5800)));
        assert_eq!(timeout_step(&mut entries, at(5800), &held).as_slice(), &[2]);
    }

    #[test]
    fn hybrid_mode_uses_long_pre_click_timeout_and_short_post_click_timeout() {
        let mut e = entry_with_layer(None, 2);
        e.config.timeout = Duration::from_millis(3000);
        e.config.stay_until_mouse_key = false;
        e.config.post_click_timeout = Some(Duration::from_millis(250));
        e.config.reset_timeout_on_key = true;
        let mut entries = [e];
        let mut held = HeldKeys::default();
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));

        // Initial motion arms long pre-click timeout (3000ms).
        pointing_step(&mut entries, 0, at(1000), true, &held);
        assert_eq!(entries[0].deadline, Some(at(4000)));

        // Click + release switches to short post-click timeout (250ms).
        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(1500));
        assert!(entries[0].deadline.is_none());
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(1600));
        assert_eq!(entries[0].deadline, Some(at(1850)));

        // Moving during post-click grace re-arms full pre-click timeout (3000ms).
        pointing_step(&mut entries, 0, at(1700), false, &held);
        assert!(!entries[0].clicked);
        assert_eq!(entries[0].deadline, Some(at(4700)));

        // Never clicking again expires at pre-click timeout (4700ms).
        assert!(timeout_step(&mut entries, at(4699), &held).is_empty());
        assert_eq!(timeout_step(&mut entries, at(4700), &held).as_slice(), &[2]);
    }

    #[test]
    fn long_drag_keeps_aml_alive_during_motion_and_arms_post_click_timeout_on_release() {
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));

        pointing_step(&mut entries, 0, at(1000), true, &held);
        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(1100));
        assert!(entries[0].clicked);
        assert!(entries[0].deadline.is_none());

        // Dragging moves cursor for 5 seconds (well past timeout & post_click_timeout):
        // must keep `clicked == true` and never expire mid-drag.
        pointing_step(&mut entries, 0, at(2000), false, &held);
        pointing_step(&mut entries, 0, at(4000), false, &held);
        assert!(entries[0].clicked, "motion during drag must not clear clicked");
        assert!(entries[0].deadline.is_none());
        assert!(earliest_deadline(&entries, &held).is_none());
        assert!(timeout_step(&mut entries, at(6000), &held).is_empty());
        assert!(entries[0].self_activated);

        // Release ends drag and arms 250ms post_click_timeout.
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(6100));
        assert_eq!(entries[0].deadline, Some(at(6350)));
        assert_eq!(timeout_step(&mut entries, at(6350), &held).as_slice(), &[2]);
    }

    #[test]
    fn legacy_reset_timeout_on_key_protects_long_drag_until_release() {
        let mut entries = [holding_entry_with_extend(2, 500)];
        let mut held = HeldKeys::default();
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));

        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(1200));
        assert_eq!(entries[0].deadline, Some(at(1700)));
        // While held, timer is paused so a 3s drag never drops AML.
        assert!(earliest_deadline(&entries, &held).is_none());
        assert!(timeout_step(&mut entries, at(4200), &held).is_empty());
        assert!(entries[0].self_activated);

        // Release extends deadline to now + timeout (4200 + 500 = 4700).
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(4200));
        assert_eq!(earliest_deadline(&entries, &held), Some(at(4700)));
        assert_eq!(timeout_step(&mut entries, at(4700), &held).as_slice(), &[2]);
    }

    #[test]
    fn simultaneous_mouse_buttons_wait_for_all_released_before_arming_timeout() {
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));
        let btn2 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn2));

        pointing_step(&mut entries, 0, at(1000), true, &held);
        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(1100));
        action_step(&mut entries, &mut held, press_at(btn2, 1, 4), at(1150));

        // Releasing only btn2 keeps AML paused because btn1 is still held.
        action_step(&mut entries, &mut held, release_at(btn2, 1, 4), at(1200));
        assert!(entries[0].deadline.is_none());
        assert!(timeout_step(&mut entries, at(5000), &held).is_empty());

        // Releasing btn1 arms post_click_timeout.
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(5100));
        assert_eq!(entries[0].deadline, Some(at(5350)));
    }

    #[test]
    fn prior_idle_time_blocks_activation_after_typing_and_allows_after_window() {
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();

        // Typing 'A' while inactive records `last_typing_key_at`.
        action_step(
            &mut entries,
            &mut held,
            press_at(Action::Key(KeyCode::Hid(HidKeyCode::A)), 0, 1),
            at(1000),
        );
        assert_eq!(entries[0].last_typing_key_at, Some(at(1000)));

        // Within 200ms window: activation blocked.
        assert!(!should_handle_pointing(&entries[0], 0, at(1000)));
        assert!(!should_handle_pointing(&entries[0], 0, at(1199)));
        // At or after 200ms window: activation allowed.
        assert!(should_handle_pointing(&entries[0], 0, at(1200)));
        assert!(should_handle_pointing(&entries[0], 0, at(1500)));

        // Activate AML, then exit via typing 'B' -> starts a fresh cooldown window.
        pointing_step(&mut entries, 0, at(1500), true, &held);
        assert!(entries[0].self_activated);
        let released = action_step(
            &mut entries,
            &mut held,
            press_at(Action::Key(KeyCode::Hid(HidKeyCode::B)), 0, 2),
            at(1600),
        );
        assert_eq!(released.as_slice(), &[2]);
        assert!(!entries[0].self_activated);
        assert!(!should_handle_pointing(&entries[0], 0, at(1750)));
        assert!(should_handle_pointing(&entries[0], 0, at(1800)));
    }

    #[test]
    fn prior_idle_time_is_not_triggered_by_exempted_modifiers_mouse_extra_or_unclassifiable_keys() {
        let mut e = corex_style_entry();
        e.config.extra_mouse_keys = &[KeyCode::Hid(HidKeyCode::F13)];
        let mut entries = [e];
        let mut held = HeldKeys::default();

        for (col, action) in [
            (0, Action::Key(KeyCode::Hid(HidKeyCode::LShift))),
            (1, Action::Modifier(ModifierCombination::LCTRL)),
            (2, Action::OneShotModifier(ModifierCombination::LALT)),
            (3, Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1))),
            (4, Action::Key(KeyCode::Hid(HidKeyCode::F13))),
            (5, Action::LayerOn(3)),
            (6, Action::User(0)),
        ] {
            action_step(&mut entries, &mut held, press_at(action, 0, col), at(1000));
            assert_eq!(
                entries[0].last_typing_key_at, None,
                "{:?} must not update last_typing_key_at",
                action
            );
            assert!(
                should_handle_pointing(&entries[0], 0, at(1050)),
                "{:?} must not block AML activation",
                action
            );
            action_step(&mut entries, &mut held, release_at(action, 0, col), at(1020));
        }
    }

    #[test]
    fn keep_on_modifier_exempts_all_modifiers_and_pauses_deadline_while_held() {
        let all_modifiers = [
            Action::Key(KeyCode::Hid(HidKeyCode::LCtrl)),
            Action::Key(KeyCode::Hid(HidKeyCode::LShift)),
            Action::Key(KeyCode::Hid(HidKeyCode::LAlt)),
            Action::Key(KeyCode::Hid(HidKeyCode::LGui)),
            Action::Key(KeyCode::Hid(HidKeyCode::RCtrl)),
            Action::Key(KeyCode::Hid(HidKeyCode::RShift)),
            Action::Key(KeyCode::Hid(HidKeyCode::RAlt)),
            Action::Key(KeyCode::Hid(HidKeyCode::RGui)),
            Action::Modifier(ModifierCombination::LSHIFT),
            Action::OneShotModifier(ModifierCombination::LCTRL),
        ];

        for action in all_modifiers {
            let mut e = entry_with_layer(None, 2);
            e.config.timeout = Duration::from_millis(500);
            e.config.deactivate_on_key = true;
            e.config.keep_on_modifier = true;
            let mut entries = [e];
            let mut held = HeldKeys::default();

            pointing_step(&mut entries, 0, at(1000), true, &held);
            assert_eq!(entries[0].deadline, Some(at(1500)));

            // Pressing modifier keeps AML active and pauses deadline while held.
            let released = action_step(&mut entries, &mut held, press_at(action, 2, 0), at(1100));
            assert!(released.is_empty(), "{:?} must not deactivate AML", action);
            assert!(entries[0].self_activated);
            assert!(!entries[0].clicked, "{:?} must not mark clicked", action);
            assert!(entries[0].deadline.is_none());
            assert!(timeout_step(&mut entries, at(5000), &held).is_empty());

            // Releasing modifier without clicking restores timeout deadline.
            action_step(&mut entries, &mut held, release_at(action, 2, 0), at(5100));
            assert_eq!(entries[0].deadline, Some(at(5600)));
            assert_eq!(timeout_step(&mut entries, at(5600), &held).as_slice(), &[2]);
        }
    }

    #[test]
    fn keep_on_modifier_exits_on_typing_key_and_key_with_modifier_non_mouse_but_keeps_mouse() {
        // Shift + Z (separate key presses) exits AML while preserving physically held LShift until released.
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        let lshift = Action::Key(KeyCode::Hid(HidKeyCode::LShift));
        pointing_step(&mut entries, 0, at(1000), true, &held);
        action_step(&mut entries, &mut held, press_at(lshift, 2, 0), at(1100));
        let released = action_step(
            &mut entries,
            &mut held,
            press_at(Action::Key(KeyCode::Hid(HidKeyCode::Z)), 2, 1),
            at(1150),
        );
        assert_eq!(released.as_slice(), &[2]);
        assert!(!entries[0].self_activated);
        assert!(!held.is_empty(), "LShift is still physically held");
        action_step(&mut entries, &mut held, release_at(lshift, 2, 0), at(1200));
        assert!(held.is_empty());

        // KeyWithModifier(A, LSHIFT) exits AML.
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        pointing_step(&mut entries, 0, at(2000), true, &held);
        let released = action_step(
            &mut entries,
            &mut held,
            press_at(Action::KeyWithModifier(HidKeyCode::A, ModifierCombination::LSHIFT), 0, 1),
            at(2100),
        );
        assert_eq!(released.as_slice(), &[2]);
        assert!(!entries[0].self_activated);

        // KeyWithModifier(MouseBtn1, LSHIFT) keeps AML, marks clicked, and arms post_click_timeout on release.
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        let shift_click = Action::KeyWithModifier(HidKeyCode::MouseBtn1, ModifierCombination::LSHIFT);
        pointing_step(&mut entries, 0, at(3000), true, &held);
        assert!(action_step(&mut entries, &mut held, press_at(shift_click, 1, 2), at(3100)).is_empty());
        assert!(entries[0].self_activated);
        assert!(entries[0].clicked);
        assert!(entries[0].deadline.is_none());
        action_step(&mut entries, &mut held, release_at(shift_click, 1, 2), at(3150));
        assert_eq!(entries[0].deadline, Some(at(3400)));
    }

    #[test]
    fn keep_on_modifier_multi_ctrl_click_stays_alive_until_ctrl_released() {
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        let lctrl = Action::Modifier(ModifierCombination::LCTRL);
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));

        pointing_step(&mut entries, 0, at(1000), true, &held);
        // Hold LCtrl
        action_step(&mut entries, &mut held, press_at(lctrl, 3, 0), at(1100));
        // Click 1 + release while LCtrl still held
        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(1200));
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(1250));
        assert!(entries[0].self_activated);
        assert!(entries[0].clicked);
        assert!(entries[0].deadline.is_none());
        assert!(earliest_deadline(&entries, &held).is_none());

        // Move ball to second item and wait 2 seconds while still holding LCtrl
        pointing_step(&mut entries, 0, at(2000), false, &held);
        assert!(timeout_step(&mut entries, at(3500), &held).is_empty());
        assert!(entries[0].self_activated);

        // Click 2 + release while LCtrl still held
        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(3600));
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(3650));
        assert!(entries[0].deadline.is_none());

        // Release LCtrl -> now arms 250ms post_click_timeout and exits cleanly.
        action_step(&mut entries, &mut held, release_at(lctrl, 3, 0), at(3800));
        assert!(held.is_empty());
        assert_eq!(entries[0].deadline, Some(at(4050)));
        assert_eq!(timeout_step(&mut entries, at(4050), &held).as_slice(), &[2]);
    }

    #[test]
    fn keep_on_modifier_held_before_initial_motion_stays_alive_through_click() {
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        let lshift = Action::Key(KeyCode::Hid(HidKeyCode::LShift));
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));

        // Press LShift BEFORE moving trackball.
        action_step(&mut entries, &mut held, press_at(lshift, 2, 0), at(1000));
        assert!(should_handle_pointing(&entries[0], 0, at(1050)));
        pointing_step(&mut entries, 0, at(1050), true, &held);
        assert!(entries[0].self_activated);
        assert!(entries[0].deadline.is_none());

        // Click & release while still holding LShift -> stays alive.
        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(1100));
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(1150));
        assert!(entries[0].deadline.is_none());

        // Release LShift -> arms 250ms post_click_timeout.
        action_step(&mut entries, &mut held, release_at(lshift, 2, 0), at(1500));
        assert_eq!(entries[0].deadline, Some(at(1750)));
    }

    #[test]
    fn ignore_higher_layer_skips_motion_only_when_top_layer_exceeds_target() {
        let mut e = corex_style_entry(); // target_layer = 2, ignore_higher_layer = true
        assert!(should_handle_pointing(&e, 0, at(1000)));
        assert!(should_handle_pointing(&e, 1, at(1000)));
        assert!(should_handle_pointing(&e, 2, at(1000)));
        assert!(!should_handle_pointing(&e, 3, at(1000)));
        assert!(!should_handle_pointing(&e, 6, at(1000)));

        // Also blocks motion when already active (e.g. scrolling on Layer 3 during
        // post-click grace window must not cancel post_click_timeout or re-arm AML).
        e.self_activated = true;
        e.clicked = true;
        e.deadline = Some(at(1250));
        assert!(!should_handle_pointing(&e, 3, at(1100)));
        assert!(should_handle_pointing(&e, 2, at(1100)));

        // Meanwhile prior_idle_time applies only to initial activation, not active entries.
        e.last_typing_key_at = Some(at(1050));
        assert!(should_handle_pointing(&e, 2, at(1100)));
        e.self_activated = false;
        assert!(!should_handle_pointing(&e, 2, at(1100)));

        // When disabled, higher layers do not block motion.
        e.config.ignore_higher_layer = false;
        e.last_typing_key_at = None;
        assert!(should_handle_pointing(&e, 3, at(1000)));
        assert!(should_handle_pointing(&e, 6, at(1000)));
    }

    #[test]
    fn pre_motion_mouse_hold_arms_post_click_timeout_on_release() {
        // CoreX Layer 0 MouseBtn3 pressed before cursor moves (stay_until_mouse_key mode).
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        let btn3 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn3));

        action_step(&mut entries, &mut held, press_at(btn3, 0, 5), at(1000));
        assert!(!entries[0].self_activated);

        // Moving ball while holding MouseBtn3 activates AML with clicked = true and deadline suspended.
        pointing_step(&mut entries, 0, at(1100), true, &held);
        assert!(entries[0].self_activated);
        assert!(entries[0].clicked);
        assert!(entries[0].deadline.is_none());

        // Continued drag motion preserves clicked = true and suspended deadline.
        pointing_step(&mut entries, 0, at(2000), false, &held);
        assert!(entries[0].clicked);
        assert!(entries[0].deadline.is_none());

        // Releasing MouseBtn3 arms post_click_timeout (250ms) and exits cleanly.
        action_step(&mut entries, &mut held, release_at(btn3, 0, 5), at(2500));
        assert!(held.is_empty());
        assert_eq!(entries[0].deadline, Some(at(2750)));
        assert_eq!(timeout_step(&mut entries, at(2750), &held).as_slice(), &[2]);

        // Hybrid mode (stay_until_mouse_key = false, long timeout = 3000ms, short post_click_timeout = 250ms):
        // pre-motion mouse hold + drag + release must also arm short post_click_timeout (not full 3000ms).
        let mut hybrid = entry_with_layer(None, 2);
        hybrid.config.timeout = Duration::from_millis(3000);
        hybrid.config.post_click_timeout = Some(Duration::from_millis(250));
        hybrid.config.reset_timeout_on_key = true;
        let mut entries = [hybrid];
        let mut held = HeldKeys::default();

        action_step(&mut entries, &mut held, press_at(btn3, 0, 5), at(3000));
        pointing_step(&mut entries, 0, at(3100), true, &held);
        assert!(entries[0].clicked);
        assert!(entries[0].deadline.is_none());
        action_step(&mut entries, &mut held, release_at(btn3, 0, 5), at(4000));
        assert_eq!(entries[0].deadline, Some(at(4250)));
        assert_eq!(timeout_step(&mut entries, at(4250), &held).as_slice(), &[2]);
    }

    #[test]
    fn held_modifier_survives_aml_deactivation_for_subsequent_ctrl_click() {
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        let lctrl = Action::Key(KeyCode::Hid(HidKeyCode::LCtrl));
        let key_c = Action::Key(KeyCode::Hid(HidKeyCode::C));
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));

        // Activate AML, hold LCtrl, press C (Ctrl+C exits AML while LCtrl remains physically held).
        pointing_step(&mut entries, 0, at(1000), true, &held);
        action_step(&mut entries, &mut held, press_at(lctrl, 3, 0), at(1050));
        let released = action_step(&mut entries, &mut held, press_at(key_c, 2, 3), at(1100));
        assert_eq!(released.as_slice(), &[2]);
        assert!(!entries[0].self_activated);
        action_step(&mut entries, &mut held, release_at(key_c, 2, 3), at(1130));
        assert!(!held.is_empty(), "LCtrl is still physically held");

        // Wait past prior_idle_time (200ms) while keeping LCtrl held, then move ball and Ctrl+Click.
        assert!(should_handle_pointing(&entries[0], 0, at(1400)));
        pointing_step(&mut entries, 0, at(1400), true, &held);
        assert!(entries[0].self_activated);
        assert!(entries[0].deadline.is_none());

        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(1500));
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(1550));
        // LCtrl is still held -> AML must stay alive rather than exiting after 250ms.
        assert!(entries[0].deadline.is_none());
        assert!(timeout_step(&mut entries, at(3000), &held).is_empty());

        // Releasing LCtrl finally arms 250ms post_click_timeout.
        action_step(&mut entries, &mut held, release_at(lctrl, 3, 0), at(3100));
        assert!(held.is_empty());
        assert_eq!(entries[0].deadline, Some(at(3350)));
        assert_eq!(timeout_step(&mut entries, at(3350), &held).as_slice(), &[2]);
    }

    #[test]
    fn keep_on_modifier_alone_enables_action_event_subscription() {
        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::keymap::KeymapData;
        use rmk_types::action::KeyAction;

        let mut behavior = BehaviorConfig::default();
        behavior
            .auto_mouse_layer
            .push(AutoMouseLayerConfig::new(None, 2, Duration::from_millis(500), 1).with_keep_on_modifier())
            .unwrap();
        let mut data: KeymapData<1, 1, 4> = KeymapData::new([[[KeyAction::No]]; 4]);
        let positional = PositionalConfig::default();
        let keymap = embassy_futures::block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let runner = AutoMouseLayerRunner::new(&keymap);
        assert!(runner.any_action_event_configured);

        // By contrast, ignore_higher_layer, ignore_encoder, and keep_target_layer_keys alone do not require ActionEvent.
        let mut behavior_ignore = BehaviorConfig::default();
        behavior_ignore
            .auto_mouse_layer
            .push(
                AutoMouseLayerConfig::new(None, 2, Duration::from_millis(500), 1)
                    .with_ignore_higher_layer()
                    .with_ignore_encoder()
                    .with_keep_target_layer_keys(),
            )
            .unwrap();
        let mut data_ignore: KeymapData<1, 1, 4> = KeymapData::new([[[KeyAction::No]]; 4]);
        let keymap_ignore = embassy_futures::block_on(KeyMap::new(&mut data_ignore, &mut behavior_ignore, &positional));
        let runner_ignore = AutoMouseLayerRunner::new(&keymap_ignore);
        assert!(!runner_ignore.any_action_event_configured);
    }

    // ── MouseWheel vs MouseClick, ignore_encoder, suppression, sleep ────

    fn encoder_press(action: Action, id: u8) -> ActionEvent {
        use crate::input_device::rotary_encoder::Direction;
        ActionEvent {
            action,
            keyboard_event: KeyboardEvent::rotary_encoder(id, Direction::Clockwise, true),
        }
    }

    fn encoder_release(action: Action, id: u8) -> ActionEvent {
        use crate::input_device::rotary_encoder::Direction;
        ActionEvent {
            action,
            keyboard_event: KeyboardEvent::rotary_encoder(id, Direction::Clockwise, false),
        }
    }

    #[test]
    fn mouse_wheel_does_not_mark_clicked_or_arm_post_click_timeout_in_stay_until_mouse_key() {
        let wheel_keys = [
            HidKeyCode::MouseWheelUp,
            HidKeyCode::MouseWheelDown,
            HidKeyCode::MouseWheelLeft,
            HidKeyCode::MouseWheelRight,
        ];

        for wheel in wheel_keys {
            let mut entries = [corex_style_entry()];
            entries[0].config.ignore_encoder = false;
            let mut held = HeldKeys::default();
            let wheel_action = Action::Key(KeyCode::Hid(wheel));

            pointing_step(&mut entries, 0, at(1000), true, &held);
            assert!(entries[0].self_activated);
            assert!(!entries[0].clicked);
            assert!(entries[0].deadline.is_none());

            // Scrolling with right encoder (5ms press+release) must keep AML active indefinitely
            // without marking clicked, entering held.mouse, or arming 250ms post_click_timeout.
            assert!(action_step(&mut entries, &mut held, encoder_press(wheel_action, 0), at(1100)).is_empty());
            assert!(held.is_empty(), "{:?} must not enter held.mouse", wheel);
            assert!(!entries[0].clicked, "{:?} must not mark clicked", wheel);
            assert_eq!(entries[0].last_typing_key_at, None);
            assert!(entries[0].deadline.is_none());

            assert!(action_step(&mut entries, &mut held, encoder_release(wheel_action, 0), at(1105)).is_empty());
            assert!(entries[0].self_activated);
            assert!(!entries[0].clicked);
            assert!(entries[0].deadline.is_none());
            // Still active 5 seconds later — waiting for an actual mouse button click.
            assert!(timeout_step(&mut entries, at(6105), &held).is_empty());
            assert!(entries[0].self_activated);

            // Actual MouseBtn1 click still arms 250ms post_click_timeout on release.
            let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));
            action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(6200));
            assert!(entries[0].clicked);
            action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(6250));
            assert_eq!(entries[0].deadline, Some(at(6500)));
            assert_eq!(timeout_step(&mut entries, at(6500), &held).as_slice(), &[2]);
        }
    }

    #[test]
    fn mouse_wheel_extends_timeout_in_legacy_and_pre_click_hybrid_modes() {
        // Legacy mode (stay_until_mouse_key = false, reset_timeout_on_key = true): wheel extends timeout.
        let mut entries = [holding_entry_with_extend(2, 500)];
        let mut held = HeldKeys::default();
        let wheel = Action::Key(KeyCode::Hid(HidKeyCode::MouseWheelDown));

        assert!(action_step(&mut entries, &mut held, press_at(wheel, 0, 1), at(1200)).is_empty());
        assert!(held.is_empty());
        assert!(!entries[0].clicked);
        assert_eq!(entries[0].deadline, Some(at(1700)));

        // Hybrid mode (stay_until_mouse_key = false, timeout = 3000ms, post_click_timeout = 250ms):
        // Pre-click wheel extends timeout without setting clicked; post-click wheel does not overwrite 250ms grace.
        let mut hybrid = entry_with_layer(None, 2);
        hybrid.config.timeout = Duration::from_millis(3000);
        hybrid.config.post_click_timeout = Some(Duration::from_millis(250));
        hybrid.config.reset_timeout_on_key = true;
        let mut entries = [hybrid];
        let mut held = HeldKeys::default();
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));

        pointing_step(&mut entries, 0, at(1000), true, &held);
        assert_eq!(entries[0].deadline, Some(at(4000)));
        action_step(&mut entries, &mut held, encoder_press(wheel, 0), at(1500));
        action_step(&mut entries, &mut held, encoder_release(wheel, 0), at(1505));
        assert!(!entries[0].clicked);
        assert_eq!(entries[0].deadline, Some(at(4500)));

        // Click arms 250ms post-click grace; subsequent wheel tick must not replace it with 3000ms.
        action_step(&mut entries, &mut held, press_at(btn1, 1, 2), at(2000));
        action_step(&mut entries, &mut held, release_at(btn1, 1, 2), at(2050));
        assert_eq!(entries[0].deadline, Some(at(2300)));
        action_step(&mut entries, &mut held, encoder_press(wheel, 0), at(2100));
        action_step(&mut entries, &mut held, encoder_release(wheel, 0), at(2105));
        assert_eq!(entries[0].deadline, Some(at(2300)));
    }

    #[test]
    fn all_eight_mouse_buttons_behave_as_mouse_click() {
        let buttons = [
            HidKeyCode::MouseBtn1,
            HidKeyCode::MouseBtn2,
            HidKeyCode::MouseBtn3,
            HidKeyCode::MouseBtn4,
            HidKeyCode::MouseBtn5,
            HidKeyCode::MouseBtn6,
            HidKeyCode::MouseBtn7,
            HidKeyCode::MouseBtn8,
        ];
        for btn in buttons {
            let mut entries = [corex_style_entry()];
            let mut held = HeldKeys::default();
            let action = Action::Key(KeyCode::Hid(btn));

            pointing_step(&mut entries, 0, at(1000), true, &held);
            action_step(&mut entries, &mut held, press_at(action, 1, 2), at(1100));
            assert!(entries[0].clicked, "{:?} must mark clicked", btn);
            assert!(!held.is_empty(), "{:?} must enter held.mouse", btn);
            action_step(&mut entries, &mut held, release_at(action, 1, 2), at(1150));
            assert!(held.is_empty());
            assert_eq!(entries[0].deadline, Some(at(1400)), "{:?} must arm post_click_timeout", btn);
        }
    }

    #[test]
    fn ignore_encoder_exempts_non_mouse_encoder_actions_without_prior_idle_lockout() {
        use rmk_types::keycode::ConsumerKey;

        let encoder_actions = [
            Action::Key(KeyCode::Hid(HidKeyCode::AudioVolUp)),
            Action::Key(KeyCode::Hid(HidKeyCode::AudioVolDown)),
            Action::Key(KeyCode::Consumer(ConsumerKey::VolumeIncrement)),
            Action::KeyWithModifier(HidKeyCode::Equal, ModifierCombination::LCTRL),
            Action::KeyWithModifier(HidKeyCode::Z, ModifierCombination::LCTRL),
            Action::KeyWithModifier(HidKeyCode::Tab, ModifierCombination::LCTRL),
        ];

        for action in encoder_actions {
            // With ignore_encoder = true: encoder never deactivates AML and never stamps last_typing_key_at.
            let mut entries = [corex_style_entry()];
            assert!(entries[0].config.ignore_encoder);
            let mut held = HeldKeys::default();

            // While inactive: turning encoder must not trigger 200ms prior_idle_time lockout.
            assert!(action_step(&mut entries, &mut held, encoder_press(action, 1), at(1000)).is_empty());
            assert!(action_step(&mut entries, &mut held, encoder_release(action, 1), at(1005)).is_empty());
            assert_eq!(
                entries[0].last_typing_key_at, None,
                "{:?} on encoder must not stamp last_typing_key_at",
                action
            );
            assert!(should_handle_pointing(&entries[0], 0, at(1050)));

            // While active: turning encoder must keep AML active with deadline unchanged.
            pointing_step(&mut entries, 0, at(1050), true, &held);
            assert!(entries[0].self_activated);
            assert!(entries[0].deadline.is_none());
            let released = action_step(&mut entries, &mut held, encoder_press(action, 1), at(1200));
            assert!(released.is_empty(), "{:?} on encoder must not exit AML", action);
            assert!(entries[0].self_activated);
            assert!(!entries[0].clicked);
            assert!(entries[0].deadline.is_none());
            assert!(held.is_empty());
            action_step(&mut entries, &mut held, encoder_release(action, 1), at(1205));
            assert!(entries[0].self_activated);
            assert!(entries[0].deadline.is_none());

            // With ignore_encoder = false: the same encoder action exits AML and stamps last_typing_key_at.
            let mut legacy = [corex_style_entry()];
            legacy[0].config.ignore_encoder = false;
            let mut legacy_held = HeldKeys::default();
            pointing_step(&mut legacy, 0, at(2000), true, &legacy_held);
            let released = action_step(&mut legacy, &mut legacy_held, encoder_press(action, 1), at(2100));
            assert_eq!(released.as_slice(), &[2]);
            assert!(!legacy[0].self_activated);
            assert_eq!(legacy[0].last_typing_key_at, Some(at(2100)));
        }

        // MouseBtn1 bound to an encoder is STILL handled as MouseClick even when ignore_encoder = true.
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));
        pointing_step(&mut entries, 0, at(3000), true, &held);
        assert!(action_step(&mut entries, &mut held, encoder_press(btn1, 0), at(3100)).is_empty());
        assert!(entries[0].clicked);
        assert!(!held.is_empty());
        action_step(&mut entries, &mut held, encoder_release(btn1, 0), at(3105));
        assert!(held.is_empty());
        assert_eq!(entries[0].deadline, Some(at(3355)));
    }

    #[test]
    fn suppression_ignores_pointing_motion_without_deactivating_active_aml() {
        let _guard = RUNNER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::keymap::KeymapData;
        use rmk_types::action::KeyAction;

        AUTO_MOUSE_LAYER_ENABLED.store(true, Ordering::Release);
        AUTO_MOUSE_LAYER_SUPPRESSED.store(false, Ordering::Release);
        AUTO_MOUSE_LAYER_CONTROL_CHANGED.reset();
        crate::input_device::pointing::gesture::cancel();

        let mut behavior = BehaviorConfig::default();
        behavior
            .auto_mouse_layer
            .push(corex_style_entry().config)
            .unwrap();
        let mut data: KeymapData<1, 1, 4> = KeymapData::new([[[KeyAction::No]]; 4]);
        let positional = PositionalConfig::default();
        let keymap = embassy_futures::block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut runner = AutoMouseLayerRunner::new(&keymap);
        let motion = event_for(0, [axis(Axis::X, 5), axis(Axis::Y, 0), axis(Axis::Z, 0)]);

        // Suppressed while inactive: motion must not activate AML.
        set_auto_mouse_layer_suppressed(true);
        embassy_futures::block_on(runner.on_pointing_event(motion));
        assert!(!keymap.is_layer_active(2));
        assert!(!runner.entries[0].self_activated);

        // Unsuppressed: motion activates AML.
        set_auto_mouse_layer_suppressed(false);
        embassy_futures::block_on(runner.on_pointing_event(motion));
        assert!(keymap.is_layer_active(2));
        assert!(runner.entries[0].self_activated);

        // Simulate post-click grace deadline, then suppress: motion must NOT deactivate AML
        // and must NOT clear `clicked` or cancel/re-arm the post-click deadline.
        let post_click_deadline = at(50_000);
        runner.entries[0].clicked = true;
        runner.entries[0].deadline = Some(post_click_deadline);
        set_auto_mouse_layer_suppressed(true);
        embassy_futures::block_on(runner.on_pointing_event(motion));
        assert!(keymap.is_layer_active(2), "suppression must not deactivate active AML");
        assert!(runner.entries[0].self_activated);
        assert!(runner.entries[0].clicked, "suppressed motion must not clear clicked");
        assert_eq!(runner.entries[0].deadline, Some(post_click_deadline));

        // Unsuppressed again: motion re-arms indefinite pre-click hold as normal.
        set_auto_mouse_layer_suppressed(false);
        embassy_futures::block_on(runner.on_pointing_event(motion));
        assert!(!runner.entries[0].clicked);
        assert!(runner.entries[0].deadline.is_none());
    }

    #[test]
    fn sleep_state_event_releases_aml_owned_layers_and_preserves_manual_layers() {
        let _guard = RUNNER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use core::future::Future;
        use core::pin::pin;
        use core::task::{Context, Poll, Waker};
        use std::sync::Arc;
        use std::task::Wake;

        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::event::publish_event;
        use crate::keymap::KeymapData;
        use rmk_types::action::KeyAction;

        struct NoopWake;
        impl Wake for NoopWake {
            fn wake(self: Arc<Self>) {}
            fn wake_by_ref(self: &Arc<Self>) {}
        }

        AUTO_MOUSE_LAYER_ENABLED.store(true, Ordering::Release);
        AUTO_MOUSE_LAYER_SUPPRESSED.store(false, Ordering::Release);
        AUTO_MOUSE_LAYER_CONTROL_CHANGED.reset();
        crate::input_device::pointing::gesture::cancel();

        let mut behavior = BehaviorConfig::default();
        // Use stay_until_mouse_key = true with NO ActionEvent needed? Wait: stay_until_mouse_key
        // requires ACTION_EVENT_SUB_SIZE != 0 in `run()`, so test both direct handler with
        // stay_until_mouse_key AND full `run()` loop with SleepStateEvent channel delivery.
        behavior
            .auto_mouse_layer
            .push(entry_with_layer(None, 2).config)
            .unwrap();
        let mut data: KeymapData<1, 1, 4> = KeymapData::new([[[KeyAction::No]]; 4]);
        let positional = PositionalConfig::default();
        let keymap = embassy_futures::block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut runner = AutoMouseLayerRunner::new(&keymap);
        let motion = event_for(0, [axis(Axis::X, 5), axis(Axis::Y, 0), axis(Axis::Z, 0)]);

        // Direct test with stay_until_mouse_key = true (indefinite hold across sleep):
        runner.entries[0].config.stay_until_mouse_key = true;
        embassy_futures::block_on(runner.on_pointing_event(motion));
        assert!(keymap.is_layer_active(2));
        assert!(runner.entries[0].self_activated);
        assert!(runner.entries[0].deadline.is_none());
        runner.held.press_mouse(KeyboardEventPos::key_pos(1, 2));
        runner.entries[0].clicked = true;

        // Entering sleep releases AML-owned layer and clears clicked/held/deadline.
        embassy_futures::block_on(runner.on_sleep_state_event(SleepStateEvent::new(true)));
        assert!(!keymap.is_layer_active(2));
        assert!(!runner.entries[0].self_activated);
        assert!(!runner.entries[0].clicked);
        assert!(runner.entries[0].deadline.is_none());
        assert!(runner.held.is_empty());

        // Waking up does not spuriously activate Layer 2.
        embassy_futures::block_on(runner.on_sleep_state_event(SleepStateEvent::new(false)));
        assert!(!keymap.is_layer_active(2));

        // Full `run()` loop test: SleepStateEvent published through the event channel
        // deactivates an AML-owned layer and preserves a manually-activated layer.
        runner.entries[0].config.stay_until_mouse_key = false;
        let waker = Waker::from(Arc::new(NoopWake));
        let mut cx = Context::from_waker(&waker);
        let mut task = pin!(runner.run());
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);

        publish_event(motion);
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        assert!(keymap.is_layer_active(2));

        publish_event(SleepStateEvent::new(true));
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        assert!(!keymap.is_layer_active(2), "SleepStateEvent(true) must release AML-owned layer");

        publish_event(SleepStateEvent::new(false));
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        assert!(!keymap.is_layer_active(2));

        // Manually activated Layer 2 must survive SleepStateEvent(true).
        keymap.activate_layer_if_inactive(2);
        publish_event(motion);
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        publish_event(SleepStateEvent::new(true));
        assert_eq!(task.as_mut().poll(&mut cx), Poll::Pending);
        assert!(keymap.is_layer_active(2), "manual layer must not be released on sleep");
        keymap.deactivate_layer_if_active(2);
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn active_gesture_suppresses_aml_activation_and_resumes_after_release() {
        let _guard = RUNNER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use rmk_types::action::KeyAction;
        use rmk_types::connection::UsbState;

        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::input_device::pointing::gesture;
        use crate::keymap::KeymapData;

        AUTO_MOUSE_LAYER_ENABLED.store(true, Ordering::Release);
        AUTO_MOUSE_LAYER_SUPPRESSED.store(false, Ordering::Release);
        AUTO_MOUSE_LAYER_CONTROL_CHANGED.reset();
        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, Ordering::Release);
        crate::state::set_usb_state(UsbState::Configured);
        gesture::cancel();

        let mut behavior = BehaviorConfig::default();
        behavior.auto_mouse_layer.push(corex_style_entry().config).unwrap();
        let mut layers = [[[KeyAction::No; 5]; 1]; 4];
        layers[0][0] = [
            crate::k!(Up),
            crate::k!(Down),
            crate::k!(Left),
            crate::k!(Right),
            KeyAction::Single(Action::User(30)),
        ];
        let mut data: KeymapData<1, 5, 4> = KeymapData::new(layers);
        let positional = PositionalConfig::<1, 5>::default();
        let keymap = crate::test_support::test_block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        gesture::configure(gesture::Config {
            trigger_user: 28,
            cells: [(0, 0, 0), (0, 0, 1), (0, 0, 2), (0, 0, 3), (0, 0, 4)],
            sensitivity_users: [29, 30, 31],
            thresholds: [120, 80, 40],
        });

        let mut runner = AutoMouseLayerRunner::new(&keymap);
        let motion = event_for(0, [axis(Axis::X, 5), axis(Axis::Y, 0), axis(Axis::Z, 0)]);
        let trigger_press = KeyboardEvent::key(0, 0, true);
        let trigger_release = KeyboardEvent::key(0, 0, false);

        crate::test_support::test_block_on(async {
            // Start a gesture session: AML must ignore pointing motion while active.
            gesture::action(&keymap, Action::User(28), trigger_press);
            assert!(gesture::is_active());
            assert!(gesture::is_suppressing_motion());
            runner.on_pointing_event(motion).await;
            assert!(!keymap.is_layer_active(2), "active gesture must suppress AML activation");
            assert!(!runner.entries[0].self_activated);

            // Even after a flick fires while the gesture key is still held, AML remains suppressed.
            assert!(gesture::consume_motion(&keymap, 100, 0));
            assert!(gesture::is_active());
            runner.on_pointing_event(motion).await;
            assert!(!keymap.is_layer_active(2), "post-flick held gesture must keep suppressing AML");

            // Releasing the gesture key holds motion suppression for 60ms so trailing
            // flick frames do not spuriously activate AML.
            gesture::release(trigger_release);
            assert!(!gesture::is_active());
            assert!(gesture::is_suppressing_motion());
            runner.on_pointing_event(motion).await;
            assert!(
                !keymap.is_layer_active(2),
                "trailing motion within post-gesture suppression window must not activate AML"
            );
            Timer::after_millis(gesture::POST_GESTURE_SUPPRESS_MS - 1).await;
            runner.on_pointing_event(motion).await;
            assert!(
                !keymap.is_layer_active(2),
                "motion at 59ms post-release must still be suppressed"
            );

            // After the 60ms window expires, motion activates AML normally.
            Timer::after_millis(1).await;
            assert!(!gesture::is_suppressing_motion());
            runner.on_pointing_event(motion).await;
            assert!(keymap.is_layer_active(2), "motion after suppression window must activate AML");
            assert!(runner.entries[0].self_activated);

            // Starting and releasing a gesture while AML is already active ignores trailing
            // motion during the 60ms window without cancelling post_click_timeout.
            let post_click_deadline = Instant::now() + Duration::from_millis(50_000);
            runner.entries[0].clicked = true;
            runner.entries[0].deadline = Some(post_click_deadline);
            gesture::action(&keymap, Action::User(28), trigger_press);
            assert!(gesture::is_active());
            assert!(gesture::consume_motion(&keymap, 100, 0));
            runner.on_pointing_event(motion).await;
            assert!(keymap.is_layer_active(2));
            assert!(runner.entries[0].clicked);
            assert_eq!(runner.entries[0].deadline, Some(post_click_deadline));

            gesture::release(trigger_release);
            assert!(gesture::is_suppressing_motion());
            runner.on_pointing_event(motion).await;
            assert!(runner.entries[0].clicked);
            assert_eq!(
                runner.entries[0].deadline,
                Some(post_click_deadline),
                "post-release suppressed motion must not cancel post_click_timeout"
            );

            // Cancelling the gesture clears post-release suppression immediately.
            gesture::cancel();
            assert!(!gesture::is_suppressing_motion());
            runner.on_pointing_event(motion).await;
            assert!(!runner.entries[0].clicked);
            assert!(runner.entries[0].deadline.is_none());
        });
    }

    #[test]
    fn mouse_btn4_and_mouse_btn5_behave_like_mouse_clicks() {
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        pointing_step(&mut entries, 0, at(1_000), true, &held);
        assert!(entries[0].self_activated);
        assert!(entries[0].deadline.is_none());

        for (col, key) in [(4u8, HidKeyCode::MouseBtn4), (2u8, HidKeyCode::MouseBtn5)] {
            let press = ActionEvent {
                keyboard_event: KeyboardEvent::key(0, col, true),
                action: Action::Key(KeyCode::Hid(key)),
            };
            let released = action_step(&mut entries, &mut held, press, at(1_500));
            assert!(released.is_empty());
            assert!(entries[0].self_activated);
            assert!(entries[0].clicked);
            assert!(entries[0].deadline.is_none());
            assert!(entries[0].last_typing_key_at.is_none());

            let rel = ActionEvent {
                keyboard_event: KeyboardEvent::key(0, col, false),
                action: Action::Key(KeyCode::Hid(key)),
            };
            action_step(&mut entries, &mut held, rel, at(1_600));
            assert!(entries[0].self_activated);
            assert_eq!(entries[0].deadline, Some(at(1_850)));

            // Re-arm for next button check
            pointing_step(&mut entries, 0, at(1_700), false, &held);
            assert!(!entries[0].clicked);
            assert!(entries[0].deadline.is_none());
        }
    }

    #[test]
    fn keep_target_layer_keys_keeps_explicit_layer_shortcuts_but_exits_on_transparent() {
        let mut entry = corex_style_entry();
        entry.config = entry.config.with_keep_target_layer_keys();
        let mut entries = [entry];
        let mut held = HeldKeys::default();
        let u_pos = KeyboardEventPos::key_pos(4, 0);
        let a_pos = KeyboardEventPos::key_pos(1, 5);
        let defined_on_l2 = |layer: u8, pos: KeyboardEventPos| layer == 2 && pos == u_pos;

        // While inactive on Layer 0, pressing U still records last_typing_key_at for prior_idle_time.
        let u_layer0_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 4, true),
            action: Action::Key(KeyCode::Hid(HidKeyCode::U)),
        };
        action_step_with_layer_check(&mut entries, &mut held, u_layer0_press, at(1_000), defined_on_l2);
        assert_eq!(entries[0].last_typing_key_at, Some(at(1_000)));
        assert!(held.is_empty());

        // Activate AML after prior_idle_time has elapsed.
        pointing_step(&mut entries, 0, at(1_500), true, &held);
        assert!(entries[0].self_activated);
        assert!(entries[0].deadline.is_none());

        // Pressing U bound on Layer 2 to a non-mouse shortcut (e.g. Cmd+[) stays in AML like a mouse click.
        let cmd_left_bracket_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 4, true),
            action: Action::KeyWithModifier(HidKeyCode::LeftBracket, ModifierCombination::LGUI),
        };
        let released =
            action_step_with_layer_check(&mut entries, &mut held, cmd_left_bracket_press, at(1_600), defined_on_l2);
        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        assert!(entries[0].clicked);
        assert!(entries[0].deadline.is_none());
        assert_eq!(entries[0].last_typing_key_at, Some(at(1_000)));

        // Releasing U arms post_click_timeout (250ms).
        let cmd_left_bracket_release = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 4, false),
            action: Action::KeyWithModifier(HidKeyCode::LeftBracket, ModifierCombination::LGUI),
        };
        action_step_with_layer_check(
            &mut entries,
            &mut held,
            cmd_left_bracket_release,
            at(1_700),
            defined_on_l2,
        );
        assert!(entries[0].self_activated);
        assert_eq!(entries[0].deadline, Some(at(1_950)));

        // Pressing a transparent key (A) still exits AML immediately.
        let a_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(5, 1, true),
            action: Action::Key(KeyCode::Hid(HidKeyCode::A)),
        };
        let released = action_step_with_layer_check(&mut entries, &mut held, a_press, at(1_800), defined_on_l2);
        assert_eq!(released.as_slice(), &[2]);
        assert!(!entries[0].self_activated);
        assert_eq!(entries[0].last_typing_key_at, Some(at(1_800)));
        assert_eq!(a_press.keyboard_event.pos, a_pos);
    }

    #[test]
    fn keep_target_layer_keys_modifier_hold_stays_unclicked_when_keep_on_modifier_false() {
        let mut entry = corex_style_entry();
        entry.config = entry.config.with_keep_target_layer_keys();
        entry.config.keep_on_modifier = false;
        let mut entries = [entry];
        let mut held = HeldKeys::default();
        let mt_pos = KeyboardEventPos::key_pos(4, 0);
        let defined_on_l2 = |layer: u8, pos: KeyboardEventPos| layer == 2 && pos == mt_pos;

        pointing_step(&mut entries, 0, at(1_000), true, &held);
        assert!(entries[0].self_activated);
        assert!(!entries[0].clicked);
        assert!(entries[0].deadline.is_none());

        // Holding an MT(LCtrl, A) bound on Layer 2 emits Action::Modifier(LCTRL).
        // With keep_on_modifier = false and keep_target_layer_keys = true, it must not
        // falsely mark clicked = true, enter held.mouse, or arm post_click_timeout on release.
        let mod_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 4, true),
            action: Action::Modifier(ModifierCombination::LCTRL),
        };
        let released = action_step_with_layer_check(&mut entries, &mut held, mod_press, at(1_100), defined_on_l2);
        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        assert!(!entries[0].clicked);
        assert!(held.is_empty());
        assert!(entries[0].last_typing_key_at.is_none());
        assert!(entries[0].deadline.is_none());

        let mod_release = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 4, false),
            action: Action::Modifier(ModifierCombination::LCTRL),
        };
        let released = action_step_with_layer_check(&mut entries, &mut held, mod_release, at(1_200), defined_on_l2);
        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        assert!(!entries[0].clicked);
        assert!(entries[0].deadline.is_none());

        // Legacy mode (stay_until_mouse_key = false): modifier hold keeps the finite deadline intact.
        let mut legacy = holding_entry_with_extend(2, 500);
        legacy.config.deactivate_on_key = true;
        legacy.config.keep_on_modifier = false;
        legacy.config.keep_target_layer_keys = true;
        let mut legacy_entries = [legacy];
        let mut legacy_held = HeldKeys::default();
        let released =
            action_step_with_layer_check(&mut legacy_entries, &mut legacy_held, mod_press, at(1_200), defined_on_l2);
        assert!(released.is_empty());
        assert!(legacy_entries[0].self_activated);
        assert!(!legacy_entries[0].clicked);
        assert_eq!(legacy_entries[0].deadline, Some(at(1_700)));
    }

    #[test]
    fn on_action_event_higher_layer_shadowing_does_not_promote_non_mouse_keys() {
        let _guard = RUNNER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use rmk_types::action::KeyAction;

        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::keymap::KeymapData;

        AUTO_MOUSE_LAYER_ENABLED.store(true, Ordering::Release);
        AUTO_MOUSE_LAYER_SUPPRESSED.store(false, Ordering::Release);
        AUTO_MOUSE_LAYER_CONTROL_CHANGED.reset();
        crate::input_device::pointing::gesture::cancel();

        let cmd_left_bracket = Action::KeyWithModifier(HidKeyCode::LeftBracket, ModifierCombination::LGUI);
        let mut layers = [[[KeyAction::Transparent; 4]; 1]; 5];
        layers[0][0] = [crate::k!(U), crate::k!(J), crate::k!(A), crate::k!(B)];
        layers[2][0] = [
            KeyAction::Single(cmd_left_bracket),
            crate::k!(MouseBtn1),
            KeyAction::Transparent,
            KeyAction::Single(Action::No),
        ];
        // Layer 3 leaves col 0 Transparent (falls through to Layer 2), shadows col 1 (MouseBtn1 on L2) with X.
        layers[3][0][1] = crate::k!(X);
        layers[3][0][2] = crate::k!(Y);
        // Layer 4 shadows col 0 (Cmd+[ on L2) with Z.
        layers[4][0][0] = crate::k!(Z);

        let mut behavior = BehaviorConfig::default();
        behavior
            .auto_mouse_layer
            .push(corex_style_entry().config.with_keep_target_layer_keys())
            .unwrap();
        let mut data: KeymapData<1, 4, 5> = KeymapData::new(layers);
        let positional = PositionalConfig::<1, 4>::default();
        let keymap = embassy_futures::block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut runner = AutoMouseLayerRunner::new(&keymap);
        let motion = event_for(0, [axis(Axis::X, 5), axis(Axis::Y, 0), axis(Axis::Z, 0)]);

        // Activate AML (Layer 2).
        embassy_futures::block_on(runner.on_pointing_event(motion));
        assert!(keymap.is_layer_active(2));
        assert!(runner.entries[0].self_activated);

        // Non-shadowed Layer 2 shortcut at (0, 0) stays in AML as MouseClick.
        let l2_shortcut_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 0, true),
            action: cmd_left_bracket,
        };
        let l2_shortcut_release = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 0, false),
            action: cmd_left_bracket,
        };
        embassy_futures::block_on(runner.on_action_event(l2_shortcut_press));
        assert!(keymap.is_layer_active(2));
        assert!(runner.entries[0].self_activated);
        assert!(runner.entries[0].clicked);
        assert!(runner.entries[0].last_typing_key_at.is_none());
        embassy_futures::block_on(runner.on_action_event(l2_shortcut_release));
        assert!(runner.entries[0].deadline.is_some());

        // Re-arm AML, then activate Layer 3 on top of Layer 2.
        embassy_futures::block_on(runner.on_pointing_event(motion));
        assert!(!runner.entries[0].clicked);
        assert!(runner.entries[0].deadline.is_none());
        keymap.activate_layer(3);

        // Col 0 is Transparent on Layer 3, so it resolves on Layer 2 and stays in AML.
        embassy_futures::block_on(runner.on_action_event(l2_shortcut_press));
        assert!(keymap.is_layer_active(2));
        assert!(runner.entries[0].self_activated);
        assert!(runner.entries[0].clicked);
        embassy_futures::block_on(runner.on_action_event(l2_shortcut_release));

        // Col 1 is shadowed on Layer 3 by X (even though Layer 2 has MouseBtn1 there):
        // must NOT promote to MouseClick and must deactivate AML.
        let l3_shadow_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 1, true),
            action: Action::Key(KeyCode::Hid(HidKeyCode::X)),
        };
        embassy_futures::block_on(runner.on_action_event(l3_shadow_press));
        assert!(!keymap.is_layer_active(2), "Layer 3 shadowed key must deactivate AML");
        assert!(!runner.entries[0].self_activated);
        assert!(!runner.entries[0].clicked);
        assert!(runner.entries[0].last_typing_key_at.is_some());

        // Deactivate Layer 3, clear prior_idle timestamp, re-activate AML, then activate Layer 4.
        keymap.deactivate_layer(3);
        runner.entries[0].last_typing_key_at = None;
        embassy_futures::block_on(runner.on_pointing_event(motion));
        assert!(keymap.is_layer_active(2));
        assert!(runner.entries[0].self_activated);
        keymap.activate_layer(4);

        // Col 0 is shadowed on Layer 4 by Z (even though Layer 2 has Cmd+[ there):
        // must NOT promote to MouseClick and must deactivate AML.
        let l4_shadow_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 0, true),
            action: Action::Key(KeyCode::Hid(HidKeyCode::Z)),
        };
        embassy_futures::block_on(runner.on_action_event(l4_shadow_press));
        assert!(!keymap.is_layer_active(2), "Layer 4 shadowed key must deactivate AML");
        assert!(!runner.entries[0].self_activated);
        assert!(!runner.entries[0].clicked);
        assert!(runner.entries[0].last_typing_key_at.is_some());

        // Deactivate Layer 4, re-activate AML: KeyAction::Single(Action::No) on Layer 2
        // at col 3 is NOT a concrete binding and must not promote a non-mouse key.
        keymap.deactivate_layer(4);
        runner.entries[0].last_typing_key_at = None;
        embassy_futures::block_on(runner.on_pointing_event(motion));
        assert!(keymap.is_layer_active(2));
        let single_no_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 3, true),
            action: Action::Key(KeyCode::Hid(HidKeyCode::B)),
        };
        embassy_futures::block_on(runner.on_action_event(single_no_press));
        assert!(!keymap.is_layer_active(2));
        assert!(!runner.entries[0].self_activated);
    }

    #[test]
    fn macro_events_never_deactivate_aml_or_stamp_last_typing_key_at() {
        let macro_event = |action: Action, pressed: bool| ActionEvent {
            action,
            keyboard_event: KeyboardEvent {
                pos: KeyboardEventPos::Macro,
                pressed,
            },
        };

        let lgui = Action::Key(KeyCode::Hid(HidKeyCode::LGui));
        let lbracket = Action::Key(KeyCode::Hid(HidKeyCode::LeftBracket));

        for keep_on_modifier in [true, false] {
            let mut entry = corex_style_entry();
            entry.config = entry.config.with_keep_target_layer_keys();
            entry.config.keep_on_modifier = keep_on_modifier;
            let mut entries = [entry];
            let mut held = HeldKeys::default();

            // While AML is inactive: Vial macro Down(LGui), Tap(LeftBracket), Up(LGui)
            // must not stamp last_typing_key_at or trigger prior_idle_time lockout.
            for (action, pressed, t) in [
                (lgui, true, 1_000),
                (lbracket, true, 1_010),
                (lbracket, false, 1_020),
                (lgui, false, 1_030),
            ] {
                assert!(action_step(&mut entries, &mut held, macro_event(action, pressed), at(t)).is_empty());
            }
            assert_eq!(entries[0].last_typing_key_at, None);
            assert!(held.is_empty());
            assert!(should_handle_pointing(&entries[0], 0, at(1_050)));

            // While AML is active: macro shortcut keeps AML active untouched.
            pointing_step(&mut entries, 0, at(1_050), true, &held);
            assert!(entries[0].self_activated);
            assert!(entries[0].deadline.is_none());

            for (action, pressed, t) in [
                (lgui, true, 1_100),
                (lbracket, true, 1_110),
                (lbracket, false, 1_120),
                (lgui, false, 1_130),
            ] {
                let released = action_step(&mut entries, &mut held, macro_event(action, pressed), at(t));
                assert!(released.is_empty(), "macro key must never deactivate AML");
            }
            assert!(entries[0].self_activated);
            assert!(!entries[0].clicked);
            assert!(entries[0].deadline.is_none());
            assert!(held.is_empty());
            assert_eq!(entries[0].last_typing_key_at, None);

            // Macro emitting MouseWheelUp preserves MouseWheel classification.
            let wheel = Action::Key(KeyCode::Hid(HidKeyCode::MouseWheelUp));
            assert!(action_step(&mut entries, &mut held, macro_event(wheel, true), at(1_200)).is_empty());
            assert!(action_step(&mut entries, &mut held, macro_event(wheel, false), at(1_210)).is_empty());
            assert!(entries[0].self_activated);
            assert!(!entries[0].clicked);
            assert!(entries[0].deadline.is_none());
            assert!(held.is_empty());

            // Macro emitting MouseBtn1 preserves MouseClick classification and arms post_click_timeout.
            let btn1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));
            assert!(action_step(&mut entries, &mut held, macro_event(btn1, true), at(1_300)).is_empty());
            assert!(entries[0].clicked);
            assert!(!held.is_empty());
            assert!(action_step(&mut entries, &mut held, macro_event(btn1, false), at(1_350)).is_empty());
            assert!(held.is_empty());
            assert_eq!(entries[0].deadline, Some(at(1_600)));
        }
    }

    #[test]
    fn keep_target_layer_keys_promotes_gesture_user28_to_mouse_click_only() {
        let mut entry = corex_style_entry();
        entry.config = entry.config.with_keep_target_layer_keys();
        let mut entries = [entry];
        let mut held = HeldKeys::default();
        let k_pos = KeyboardEventPos::key_pos(3, 1);
        let other_l2_pos = KeyboardEventPos::key_pos(4, 1);
        let defined_on_l2 =
            |layer: u8, pos: KeyboardEventPos| layer == 2 && (pos == k_pos || pos == other_l2_pos);

        pointing_step(&mut entries, 0, at(1_000), true, &held);
        assert!(entries[0].self_activated);
        assert!(!entries[0].clicked);
        assert!(entries[0].deadline.is_none());

        // Holding User(28) bound on target_layer (K) behaves as MouseClick: keeps AML active
        // while held and arms post_click_timeout on release instead of staying pinned.
        let k_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(1, 3, true),
            action: Action::User(COREX_GESTURE_TRIGGER_USER_ID),
        };
        let released =
            action_step_with_layer_check(&mut entries, &mut held, k_press, at(1_100), defined_on_l2);
        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        assert!(entries[0].clicked);
        assert!(entries[0].deadline.is_none());
        assert!(!held.is_empty());

        let k_release = ActionEvent {
            keyboard_event: KeyboardEvent::key(1, 3, false),
            action: Action::User(COREX_GESTURE_TRIGGER_USER_ID),
        };
        action_step_with_layer_check(&mut entries, &mut held, k_release, at(1_250), defined_on_l2);
        assert!(entries[0].self_activated);
        assert!(held.is_empty());
        assert_eq!(entries[0].deadline, Some(at(1_500)));
        assert_eq!(timeout_step(&mut entries, at(1_500), &held).as_slice(), &[2]);

        // Re-activate AML and verify other Action::User keys on target_layer stay Unclassifiable.
        pointing_step(&mut entries, 0, at(2_000), true, &held);
        let other_user_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(1, 4, true),
            action: Action::User(12),
        };
        let released = action_step_with_layer_check(
            &mut entries,
            &mut held,
            other_user_press,
            at(2_100),
            defined_on_l2,
        );
        assert!(released.is_empty());
        assert!(entries[0].self_activated);
        assert!(!entries[0].clicked);
        assert!(held.is_empty());
        assert!(entries[0].deadline.is_none());
    }

    #[test]
    fn trigger_macro_and_caps_word_deactivate_aml_unless_target_layer_macro_kept() {
        let mut entry = corex_style_entry();
        entry.config = entry.config.with_keep_target_layer_keys();
        let mut entries = [entry];
        let mut held = HeldKeys::default();
        let l2_macro_pos = KeyboardEventPos::key_pos(2, 0);
        let defined_on_l2 = |layer: u8, pos: KeyboardEventPos| layer == 2 && pos == l2_macro_pos;

        // 1. TriggerMacro explicitly bound on target_layer with keep_target_layer_keys stays in AML
        // and arms post_click_timeout on release.
        pointing_step(&mut entries, 0, at(1_000), true, &held);
        let l2_macro_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 2, true),
            action: Action::TriggerMacro(0),
        };
        let l2_macro_release = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 2, false),
            action: Action::TriggerMacro(0),
        };
        assert!(action_step_with_layer_check(
            &mut entries,
            &mut held,
            l2_macro_press,
            at(1_100),
            defined_on_l2,
        )
        .is_empty());
        assert!(entries[0].self_activated);
        assert!(entries[0].clicked);
        action_step_with_layer_check(
            &mut entries,
            &mut held,
            l2_macro_release,
            at(1_150),
            defined_on_l2,
        );
        assert_eq!(entries[0].deadline, Some(at(1_400)));

        // 2. TriggerMacro NOT on target_layer (e.g. L0/L4 typing macro) deactivates AML immediately.
        let base_macro_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(0, 4, true),
            action: Action::TriggerMacro(1),
        };
        let released = action_step_with_layer_check(
            &mut entries,
            &mut held,
            base_macro_press,
            at(1_200),
            defined_on_l2,
        );
        assert_eq!(released.as_slice(), &[2]);
        assert!(!entries[0].self_activated);

        // 3. CapsWordToggle deactivates AML immediately.
        pointing_step(&mut entries, 0, at(2_000), true, &held);
        let caps_word_press = ActionEvent {
            keyboard_event: KeyboardEvent::key(1, 0, true),
            action: Action::KeyboardControl(KeyboardAction::CapsWordToggle),
        };
        let released = action_step_with_layer_check(
            &mut entries,
            &mut held,
            caps_word_press,
            at(2_100),
            defined_on_l2,
        );
        assert_eq!(released.as_slice(), &[2]);
        assert!(!entries[0].self_activated);
    }

    #[test]
    fn higher_layer_pauses_post_click_timeout_and_rearms_on_return() {
        // corex_style_entry: target_layer = 2, post_click_timeout = 250ms, ignore_higher_layer = true
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();
        let mb1 = Action::Key(KeyCode::Hid(HidKeyCode::MouseBtn1));

        // 1. Move ball -> AML activates on Layer 2.
        pointing_step(&mut entries, 0, at(1_000), true, &held);
        assert!(entries[0].self_activated);

        // 2. Click MB1 -> release arms 250ms post_click_timeout (deadline = 1_350ms).
        action_step(&mut entries, &mut held, press_at(mb1, 1, 0), at(1_050));
        action_step(&mut entries, &mut held, release_at(mb1, 1, 0), at(1_100));
        assert!(entries[0].clicked);
        assert_eq!(entries[0].deadline, Some(at(1_350)));
        assert_eq!(earliest_deadline(&entries, &held), Some(at(1_350)));

        // 3. Enter Scroll Layer 3 at t=1_200 -> pauses deadline while higher_layer_active = true.
        layer_change_step(&mut entries, &held, 3, at(1_200), |l| l == 2 || l == 3);
        assert!(entries[0].higher_layer_active);
        assert_eq!(earliest_deadline(&entries, &held), None);

        // 4. Even well past original 1_350ms deadline (e.g. scrolling for 1.5s), AML does not expire.
        assert!(timeout_step(&mut entries, at(2_700), &held).is_empty());
        assert!(entries[0].self_activated);

        // 5. Release Layer 3 back to Layer 2 at t=2_800 -> re-arms full 250ms post_click_timeout.
        layer_change_step(&mut entries, &held, 2, at(2_800), |l| l == 2);
        assert!(!entries[0].higher_layer_active);
        assert_eq!(entries[0].deadline, Some(at(3_050)));
        assert_eq!(earliest_deadline(&entries, &held), Some(at(3_050)));

        // 6. Still active before 3_050ms, expires cleanly at 3_050ms.
        assert!(timeout_step(&mut entries, at(3_049), &held).is_empty());
        assert_eq!(timeout_step(&mut entries, at(3_050), &held).as_slice(), &[2]);
        assert!(!entries[0].self_activated);
    }

    #[test]
    fn higher_layer_from_base_and_external_deactivation_do_not_activate_or_rearm_aml() {
        let mut entries = [corex_style_entry()];
        let held = HeldKeys::default();

        // Entering Layer 3 from Base (!self_activated) and returning to Base must NOT activate AML.
        layer_change_step(&mut entries, &held, 3, at(1_000), |l| l == 3);
        assert!(entries[0].higher_layer_active);
        assert!(!entries[0].self_activated);
        layer_change_step(&mut entries, &held, 0, at(2_000), |_| false);
        assert!(!entries[0].higher_layer_active);
        assert!(!entries[0].self_activated);
        assert_eq!(entries[0].deadline, None);

        // If Layer 2 was deactivated externally while on Layer 3, returning must clear tracking, not re-arm.
        pointing_step(&mut entries, 0, at(3_000), true, &held);
        entries[0].clicked = true;
        entries[0].deadline = Some(at(3_250));
        layer_change_step(&mut entries, &held, 3, at(3_100), |l| l == 2 || l == 3);
        assert!(entries[0].higher_layer_active);
        layer_change_step(&mut entries, &held, 0, at(3_500), |_| false);
        assert!(!entries[0].higher_layer_active);
        assert!(!entries[0].self_activated);
        assert!(!entries[0].clicked);
        assert_eq!(entries[0].deadline, None);
    }

    #[test]
    fn runner_on_layer_change_event_pauses_and_rearms_across_scroll_layer() {
        use rmk_types::action::KeyAction;

        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::keymap::KeymapData;
        use crate::test_support::test_block_on as block_on;

        let mut behavior = BehaviorConfig::default();
        behavior.auto_mouse_layer.push(corex_style_entry().config).unwrap();
        let layers = [[[KeyAction::No; 2]; 1]; 4];
        let mut data: KeymapData<1, 2, 4> = KeymapData::new(layers);
        let positional = PositionalConfig::<1, 2>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut runner = AutoMouseLayerRunner::new(&keymap);

        block_on(async {
            // Activate AML Layer 2 and simulate a completed click with 250ms post_click_timeout.
            assert!(keymap.activate_layer_if_inactive(2));
            runner.entries[0].self_activated = true;
            runner.entries[0].clicked = true;
            let initial_deadline = Instant::now() + Duration::from_millis(250);
            runner.entries[0].deadline = Some(initial_deadline);
            assert_eq!(runner.deadline(), Some(initial_deadline));

            // Enter Scroll Layer 3 -> runner deadline becomes None (paused).
            keymap.activate_layer(3);
            runner.on_layer_change_event(LayerChangeEvent::new(3)).await;
            assert!(runner.entries[0].higher_layer_active);
            assert_eq!(runner.deadline(), None);

            // Wait past the original 250ms deadline while on Layer 3.
            Timer::after_millis(300).await;
            runner.on_deadline().await;
            assert!(keymap.is_layer_active(2));
            assert!(runner.entries[0].self_activated);

            // Leave Layer 3 back to Layer 2 -> re-arms a fresh 250ms post_click_timeout.
            let before_return = Instant::now();
            keymap.deactivate_layer(3);
            runner.on_layer_change_event(LayerChangeEvent::new(2)).await;
            assert!(!runner.entries[0].higher_layer_active);
            let rearmed = runner.deadline().expect("must re-arm post_click_timeout on return");
            assert!(rearmed >= before_return + Duration::from_millis(250));
            assert!(keymap.is_layer_active(2));
        });
    }

    #[test]
    fn pending_pointing_hold_suppresses_aml_activation() {
        let _guard = RUNNER_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use rmk_types::action::KeyAction;

        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::keymap::KeymapData;

        struct ResetPendingHold;
        impl Drop for ResetPendingHold {
            fn drop(&mut self) {
                super::super::PENDING_POINTING_HOLD.store(false, Ordering::Release);
            }
        }
        let _reset = ResetPendingHold;

        AUTO_MOUSE_LAYER_ENABLED.store(true, Ordering::Release);
        AUTO_MOUSE_LAYER_SUPPRESSED.store(false, Ordering::Release);
        AUTO_MOUSE_LAYER_CONTROL_CHANGED.reset();
        crate::input_device::pointing::gesture::cancel();

        let mut behavior = BehaviorConfig::default();
        behavior.auto_mouse_layer.push(corex_style_entry().config).unwrap();
        let mut data: KeymapData<1, 1, 4> = KeymapData::new([[[KeyAction::No]]; 4]);
        let positional = PositionalConfig::<1, 1>::default();
        let keymap = embassy_futures::block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut runner = AutoMouseLayerRunner::new(&keymap);
        let motion = event_for(0, [axis(Axis::X, 5), axis(Axis::Y, 0), axis(Axis::Z, 0)]);

        // While a buffered LT(3|7|8) hold is pending, ball motion must NOT activate AML Layer 2.
        super::super::PENDING_POINTING_HOLD.store(true, Ordering::Release);
        embassy_futures::block_on(runner.on_pointing_event(motion));
        assert!(
            !keymap.is_layer_active(2),
            "pending pointing hold must suppress AML activation"
        );
        assert!(!runner.entries[0].self_activated);

        // Once the pending hold clears, normal motion activates AML Layer 2 again.
        super::super::PENDING_POINTING_HOLD.store(false, Ordering::Release);
        embassy_futures::block_on(runner.on_pointing_event(motion));
        assert!(keymap.is_layer_active(2));
        assert!(runner.entries[0].self_activated);
    }

    #[test]
    fn layer_switches_deactivate_aml_except_target_and_pointing_higher_layers() {
        let deactivating_actions = [
            Action::LayerOn(0),
            Action::LayerOn(1),
            Action::LayerOn(4),
            Action::LayerOn(5),
            Action::LayerOn(6),
            Action::LayerOn(8),
            Action::LayerToggle(1),
            Action::LayerToggle(4),
            Action::LayerToggleOnly(6),
            Action::LayerOnWithModifier(8, ModifierCombination::LSHIFT),
        ];
        for action in deactivating_actions {
            let mut entry = corex_style_entry();
            entry.config = entry.config.with_keep_target_layer_keys();
            let mut entries = [entry];
            let mut held = HeldKeys::default();
            pointing_step(&mut entries, 0, at(1_000), true, &held);
            assert!(entries[0].self_activated);

            // Even if defined on target_layer, a non-pointing layer switch must deactivate AML.
            let released = action_step_with_layer_check(
                &mut entries,
                &mut held,
                press_at(action, 0, 0),
                at(1_100),
                |_, _| true,
            );
            assert_eq!(released.as_slice(), &[2], "{:?} must deactivate AML", action);
            assert!(!entries[0].self_activated);
        }

        // Target layer (2) and pointing-compatible higher layers (Scroll 3, Sniper 7) keep AML active.
        for action in [
            Action::LayerOn(2),
            Action::LayerOn(3),
            Action::LayerOn(7),
            Action::LayerToggle(3),
            Action::LayerToggleOnly(7),
            Action::LayerOnWithModifier(3, ModifierCombination::LCTRL),
        ] {
            let mut entries = [corex_style_entry()];
            let mut held = HeldKeys::default();
            pointing_step(&mut entries, 0, at(1_000), true, &held);
            let released = action_step(&mut entries, &mut held, press_at(action, 0, 0), at(1_100));
            assert!(released.is_empty(), "{:?} must keep AML active", action);
            assert!(entries[0].self_activated);
            assert_eq!(entries[0].last_typing_key_at, None);
        }
    }

    #[test]
    fn layer_change_step_pauses_only_for_scroll_l3_and_sniper_l7_not_caret_or_other_layers() {
        let mut entries = [corex_style_entry()];
        let held = HeldKeys::default();

        // Activate AML and arm post_click_timeout (deadline = 1_250).
        pointing_step(&mut entries, 0, at(1_000), true, &held);
        entries[0].clicked = true;
        entries[0].deadline = Some(at(1_250));

        // Sniper L7 pauses and re-arms post_click_timeout on return.
        layer_change_step(&mut entries, &held, 7, at(1_100), |l| l == 2 || l == 7);
        assert!(entries[0].higher_layer_active);
        assert_eq!(earliest_deadline(&entries, &held), None);
        assert!(timeout_step(&mut entries, at(1_500), &held).is_empty());

        layer_change_step(&mut entries, &held, 2, at(1_600), |l| l == 2);
        assert!(!entries[0].higher_layer_active);
        assert_eq!(entries[0].deadline, Some(at(1_850)));

        // Non-pointing higher layers (L4, L6, L8 Caret) must NOT pause or re-arm AML.
        for top in [4u8, 6, 8] {
            entries[0].deadline = Some(at(2_000));
            layer_change_step(&mut entries, &held, top, at(1_900), |l| l == 2 || l == top);
            assert!(
                !entries[0].higher_layer_active,
                "layer {} must not set higher_layer_active",
                top
            );
            assert_eq!(earliest_deadline(&entries, &held), Some(at(2_000)));
            layer_change_step(&mut entries, &held, 2, at(1_950), |l| l == 2);
            assert_eq!(
                entries[0].deadline,
                Some(at(2_000)),
                "returning from layer {} must not re-arm deadline",
                top
            );
        }
        assert_eq!(timeout_step(&mut entries, at(2_000), &held).as_slice(), &[2]);
        assert!(!entries[0].self_activated);
    }

    #[test]
    fn user28_resolved_on_base_layer_still_promotes_to_mouse_click_when_aml_active() {
        // corex_style_entry has keep_target_layer_keys = false, simulating User(28) on Layer 0 with `_` on L2.
        let mut entries = [corex_style_entry()];
        let mut held = HeldKeys::default();

        // While AML is inactive, pressing User(28) stays Unclassifiable (does not stamp last_typing_key_at).
        let press = press_at(Action::User(COREX_GESTURE_TRIGGER_USER_ID), 1, 3);
        let rel = release_at(Action::User(COREX_GESTURE_TRIGGER_USER_ID), 1, 3);
        action_step(&mut entries, &mut held, press, at(500));
        action_step(&mut entries, &mut held, rel, at(550));
        assert_eq!(entries[0].last_typing_key_at, None);
        assert!(held.is_empty());

        // While AML is active, pressing User(28) even when NOT defined on target_layer promotes to MouseClick.
        pointing_step(&mut entries, 0, at(1_000), true, &held);
        assert!(entries[0].self_activated);
        assert!(action_step(&mut entries, &mut held, press, at(1_100)).is_empty());
        assert!(entries[0].clicked);
        assert!(!held.is_empty());

        // Releasing User(28) arms post_click_timeout (250ms) so AML exits cleanly.
        action_step(&mut entries, &mut held, rel, at(1_200));
        assert!(held.is_empty());
        assert_eq!(entries[0].deadline, Some(at(1_450)));
        assert_eq!(timeout_step(&mut entries, at(1_450), &held).as_slice(), &[2]);
        assert!(!entries[0].self_activated);
    }
}
