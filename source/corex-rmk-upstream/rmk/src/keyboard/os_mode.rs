//! Connection-linked automatic Windows / Mac OS mode switching.
//!
//! Default configuration is passthrough (`OsMode::Windows`, `ble_mac_profile_mask = 0`)
//! until explicitly configured via [`configure`], keeping upstream RMK behavior and tests
//! completely unchanged unless a board opts in.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use rmk_types::connection::{ConnectionStatus, ConnectionType, UsbState};
use rmk_types::keycode::HidKeyCode;
use rmk_types::modifier::ModifierCombination;

/// Active host operating system mode for HID modifier / shortcut translation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum OsMode {
    Windows,
    Mac,
}

static USB_IS_MAC: AtomicBool = AtomicBool::new(false);
static BLE_MAC_PROFILE_MASK: AtomicU8 = AtomicU8::new(0);

const OVERRIDE_AUTO: u8 = 0;
const OVERRIDE_MAC: u8 = 1;
const OVERRIDE_WIN: u8 = 2;

/// Per-slot manual OS mode override:
/// - Indices `0..8`: BLE profiles `0..7`
/// - Index `8`: USB transport
/// Values: `0 = Auto`, `1 = ForceMac`, `2 = ForceWin`.
static SLOT_OVERRIDE: [AtomicU8; 9] = [
    AtomicU8::new(OVERRIDE_AUTO),
    AtomicU8::new(OVERRIDE_AUTO),
    AtomicU8::new(OVERRIDE_AUTO),
    AtomicU8::new(OVERRIDE_AUTO),
    AtomicU8::new(OVERRIDE_AUTO),
    AtomicU8::new(OVERRIDE_AUTO),
    AtomicU8::new(OVERRIDE_AUTO),
    AtomicU8::new(OVERRIDE_AUTO),
    AtomicU8::new(OVERRIDE_AUTO),
];

/// Map a [`ConnectionStatus`] snapshot to its override slot index:
/// `0..8` for BLE profiles `0..7`, `8` for USB.
///
/// When neither transport is active (`decide_active() == None`) and USB is
/// physically disabled (unplugged), target the active BLE profile instead of
/// falling back to `preferred == Usb` so manual overrides during BLE reconnect
/// do not clobber the USB slot.
fn slot_index(status: ConnectionStatus) -> Option<usize> {
    let transport = match status.decide_active() {
        Some(t) => t,
        None if status.usb == UsbState::Disabled => ConnectionType::Ble,
        None => status.preferred,
    };
    match transport {
        ConnectionType::Usb => Some(8),
        ConnectionType::Ble => {
            let profile = status.ble.profile as usize;
            if profile < 8 { Some(profile) } else { None }
        }
    }
}

/// Configure which transports/BLE profiles use [`OsMode::Mac`].
///
/// - `usb`: OS mode when USB is the active (or preferred fallback) transport.
/// - `ble_mac_profile_mask`: bitmask where bit `i` (`1 << i`) marks BLE profile `i` as Mac.
pub fn configure(usb: OsMode, ble_mac_profile_mask: u8) {
    USB_IS_MAC.store(usb == OsMode::Mac, Ordering::Release);
    BLE_MAC_PROFILE_MASK.store(ble_mac_profile_mask, Ordering::Release);
}

/// Clear all per-slot manual OS mode overrides back to automatic detection.
pub fn reset_overrides() {
    for slot in &SLOT_OVERRIDE {
        slot.store(OVERRIDE_AUTO, Ordering::Release);
    }
}

/// Reset configuration back to default passthrough (`OsMode::Windows`, mask `0`)
/// and clear all per-slot manual overrides.
pub fn reset_config() {
    configure(OsMode::Windows, 0);
    reset_overrides();
}

/// Toggle the effective OS mode for the currently active connection slot
/// (USB or active BLE profile) and return the resulting [`OsMode`].
pub fn toggle_current_slot() -> OsMode {
    let status = crate::state::current_connection_status();
    let next = match current_os_mode_for_status(status) {
        OsMode::Mac => OsMode::Windows,
        OsMode::Windows => OsMode::Mac,
    };
    if let Some(idx) = slot_index(status) {
        let code = match next {
            OsMode::Mac => OVERRIDE_MAC,
            OsMode::Windows => OVERRIDE_WIN,
        };
        SLOT_OVERRIDE[idx].store(code, Ordering::Release);
    }
    next
}

/// Force the currently active connection slot to [`OsMode::Mac`].
pub fn set_current_slot_mac() {
    let status = crate::state::current_connection_status();
    if let Some(idx) = slot_index(status) {
        SLOT_OVERRIDE[idx].store(OVERRIDE_MAC, Ordering::Release);
    }
}

/// Force the currently active connection slot to [`OsMode::Windows`].
pub fn set_current_slot_win() {
    let status = crate::state::current_connection_status();
    if let Some(idx) = slot_index(status) {
        SLOT_OVERRIDE[idx].store(OVERRIDE_WIN, Ordering::Release);
    }
}

/// Pure helper resolving the effective [`OsMode`] from a [`ConnectionStatus`] snapshot.
pub fn resolve_os_mode(status: ConnectionStatus, usb_is_mac: bool, ble_mac_profile_mask: u8) -> OsMode {
    match status.decide_active().unwrap_or(status.preferred) {
        ConnectionType::Usb => {
            if usb_is_mac {
                OsMode::Mac
            } else {
                OsMode::Windows
            }
        }
        ConnectionType::Ble => {
            let bit = 1u8.checked_shl(status.ble.profile as u32).unwrap_or(0);
            if (ble_mac_profile_mask & bit) != 0 {
                OsMode::Mac
            } else {
                OsMode::Windows
            }
        }
    }
}

fn current_os_mode_for_status(status: ConnectionStatus) -> OsMode {
    if let Some(idx) = slot_index(status) {
        match SLOT_OVERRIDE[idx].load(Ordering::Acquire) {
            OVERRIDE_MAC => return OsMode::Mac,
            OVERRIDE_WIN => return OsMode::Windows,
            _ => {}
        }
    }
    let usb_is_mac = USB_IS_MAC.load(Ordering::Acquire);
    let ble_mask = BLE_MAC_PROFILE_MASK.load(Ordering::Acquire);
    resolve_os_mode(status, usb_is_mac, ble_mask)
}

/// Return the [`OsMode`] corresponding to the current connection status,
/// honoring any per-slot manual override before falling back to automatic detection.
pub fn current_os_mode() -> OsMode {
    current_os_mode_for_status(crate::state::current_connection_status())
}

/// Swap `LCtrl <-> LGui` and `RCtrl <-> RGui`, preserving Shift and Alt bits.
pub const fn swap_ctrl_gui(mods: ModifierCombination) -> ModifierCombination {
    let l_ctrl = mods.left_ctrl();
    let l_gui = mods.left_gui();
    let r_ctrl = mods.right_ctrl();
    let r_gui = mods.right_gui();
    mods.with_left_ctrl(l_gui)
        .with_left_gui(l_ctrl)
        .with_right_ctrl(r_gui)
        .with_right_gui(r_ctrl)
}

/// Translate standalone modifiers for an explicit [`OsMode`].
pub const fn translate_modifiers_for_mode(mode: OsMode, mods: ModifierCombination) -> ModifierCombination {
    match mode {
        OsMode::Windows => mods,
        OsMode::Mac => swap_ctrl_gui(mods),
    }
}

/// Translate standalone modifiers (e.g. one-shot modifiers) for [`current_os_mode`].
pub fn translate_modifiers(mods: ModifierCombination) -> ModifierCombination {
    translate_modifiers_for_mode(current_os_mode(), mods)
}

/// Translate a `(HidKeyCode, ModifierCombination)` pair for an explicit [`OsMode`],
/// taking already-held (post-translation) physical modifiers into account.
pub fn translate_hid_for_mode_with_held(
    mode: OsMode,
    key: HidKeyCode,
    mods: ModifierCombination,
    held_translated_mods: ModifierCombination,
) -> (HidKeyCode, ModifierCombination) {
    if mode == OsMode::Windows {
        return (key, mods);
    }

    // Normalize pure modifiers so modifier keycodes and Modifier actions follow the same path.
    if key == HidKeyCode::No || key.is_modifier() {
        let eff = mods | key.to_hid_modifiers();
        return (HidKeyCode::No, swap_ctrl_gui(eff));
    }

    // 0. Plain-key / shift-only translations that apply even when `mods` has no Ctrl/Alt/Gui:
    //    - Browser / Finder Back & Forward: WwwBack -> Cmd+[, WwwForward -> Cmd+].
    //    - Line navigation: Home / Shift+Home -> Cmd(+Shift)+Left, End / Shift+End -> Cmd(+Shift)+Right.
    //    - Document navigation: LCtrl(+Shift)+Home -> Cmd(+Shift)+Up, LCtrl(+Shift)+End -> Cmd(+Shift)+Down.
    if mods.into_bits() == 0 {
        match key {
            HidKeyCode::WwwBack => return (HidKeyCode::LeftBracket, ModifierCombination::LGUI),
            HidKeyCode::WwwForward => return (HidKeyCode::RightBracket, ModifierCombination::LGUI),
            _ => {}
        }
    }

    let no_non_shift_mods = !mods.left_ctrl()
        && !mods.left_alt()
        && !mods.left_gui()
        && !mods.right_ctrl()
        && !mods.right_alt()
        && !mods.right_gui();
    let lctrl_and_optional_shift = mods.left_ctrl()
        && !mods.left_alt()
        && !mods.left_gui()
        && !mods.right_ctrl()
        && !mods.right_alt()
        && !mods.right_gui();

    if matches!(key, HidKeyCode::Home | HidKeyCode::End) {
        if no_non_shift_mods {
            let held_alt_or_ctrl = held_translated_mods.left_alt()
                || held_translated_mods.right_alt()
                || held_translated_mods.left_ctrl()
                || held_translated_mods.right_ctrl();
            if held_alt_or_ctrl || (held_translated_mods.right_gui() && !held_translated_mods.left_gui()) {
                return (key, mods);
            }
            if held_translated_mods.left_gui() {
                // Physical LCtrl (already translated to LGui in Mac mode) + Home/End -> Cmd+Up/Down.
                let target = if key == HidKeyCode::Home {
                    HidKeyCode::Up
                } else {
                    HidKeyCode::Down
                };
                return (target, mods);
            }
            let target = if key == HidKeyCode::Home {
                HidKeyCode::Left
            } else {
                HidKeyCode::Right
            };
            return (target, mods.with_left_gui(true));
        }
        if lctrl_and_optional_shift {
            let target = if key == HidKeyCode::Home {
                HidKeyCode::Up
            } else {
                HidKeyCode::Down
            };
            return (target, mods.with_left_ctrl(false).with_left_gui(true));
        }
    }

    // Plain non-modifier keys (A, LANG1, LANG2, Space, Enter, etc.) pass through unchanged.
    if mods.into_bits() == 0 {
        return (key, mods);
    }

    // 1. Word navigation / word delete:
    //    LCtrl(+Shift)+Left/Right/Backspace/Delete -> LAlt(+Shift)+same key.
    if matches!(
        key,
        HidKeyCode::Left | HidKeyCode::Right | HidKeyCode::Backspace | HidKeyCode::Delete
    ) && lctrl_and_optional_shift
    {
        return (key, mods.with_left_ctrl(false).with_left_alt(true));
    }

    // 2. Preserve C(Tab) / C+S(Tab) for browser/IDE tab switching instead of swapping to Cmd+Tab.
    if key == HidKeyCode::Tab && lctrl_and_optional_shift {
        return (key, mods);
    }

    // 3. Range Screenshot: Win+Shift+S -> Cmd+Shift+4.
    if key == HidKeyCode::S && mods == ModifierCombination::new().with_left_gui(true).with_left_shift(true) {
        return (HidKeyCode::Kc4, mods);
    }

    // 4. Redo: Ctrl+Y -> Cmd+Shift+Z.
    if key == HidKeyCode::Y && mods == ModifierCombination::new().with_left_ctrl(true) {
        return (
            HidKeyCode::Z,
            ModifierCombination::new().with_left_gui(true).with_left_shift(true),
        );
    }

    // 5. File Manager / Finder search: Win+E -> Cmd+Opt+Space.
    if key == HidKeyCode::E && mods == ModifierCombination::new().with_left_gui(true) {
        return (
            HidKeyCode::Space,
            ModifierCombination::new().with_left_gui(true).with_left_alt(true),
        );
    }

    // 6. Close / Quit app: LAlt+F4 -> Cmd+Q.
    if key == HidKeyCode::F4 && mods == ModifierCombination::LALT {
        return (HidKeyCode::Q, ModifierCombination::LGUI);
    }

    // 7. Lock screen: LGui+L -> Ctrl+Cmd+Q.
    if key == HidKeyCode::L && mods == ModifierCombination::LGUI {
        return (
            HidKeyCode::Q,
            ModifierCombination::LCTRL | ModifierCombination::LGUI,
        );
    }

    // 8. General KeyWithModifier: swap Ctrl <-> Gui (Shift/Alt preserved).
    (key, swap_ctrl_gui(mods))
}

/// Translate a `(HidKeyCode, ModifierCombination)` pair for an explicit [`OsMode`].
pub fn translate_hid_for_mode(
    mode: OsMode,
    key: HidKeyCode,
    mods: ModifierCombination,
) -> (HidKeyCode, ModifierCombination) {
    translate_hid_for_mode_with_held(mode, key, mods, ModifierCombination::new())
}

/// Translate a `(HidKeyCode, ModifierCombination)` pair for [`current_os_mode`],
/// accounting for already-held (post-translation) physical modifiers.
pub fn translate_hid_with_held(
    key: HidKeyCode,
    mods: ModifierCombination,
    held_translated_mods: ModifierCombination,
) -> (HidKeyCode, ModifierCombination) {
    translate_hid_for_mode_with_held(current_os_mode(), key, mods, held_translated_mods)
}

/// Translate a `(HidKeyCode, ModifierCombination)` pair for [`current_os_mode`].
pub fn translate_hid(key: HidKeyCode, mods: ModifierCombination) -> (HidKeyCode, ModifierCombination) {
    translate_hid_with_held(key, mods, ModifierCombination::new())
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, OnceLock};

    use rmk_types::ble::{BleState, BleStatus};
    use rmk_types::connection::{ConnectionStatus, ConnectionType, UsbState};
    use rmk_types::keycode::HidKeyCode;
    use rmk_types::modifier::ModifierCombination;

    use super::*;

    fn status(usb: UsbState, ble_profile: u8, ble_state: BleState, preferred: ConnectionType) -> ConnectionStatus {
        ConnectionStatus {
            usb,
            ble: BleStatus {
                profile: ble_profile,
                state: ble_state,
            },
            preferred,
        }
    }

    fn config_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    struct ConfigResetGuard;
    impl Drop for ConfigResetGuard {
        fn drop(&mut self) {
            reset_config();
        }
    }

    #[test]
    fn resolve_os_mode_default_passthrough_is_always_windows() {
        for usb in [
            UsbState::Disabled,
            UsbState::Enabled,
            UsbState::Configured,
            UsbState::Suspended,
        ] {
            for ble_state in [BleState::Inactive, BleState::Advertising, BleState::Connected] {
                for preferred in [ConnectionType::Usb, ConnectionType::Ble] {
                    for profile in 0..=8 {
                        let s = status(usb, profile, ble_state, preferred);
                        assert_eq!(resolve_os_mode(s, false, 0), OsMode::Windows);
                    }
                }
            }
        }
    }

    #[test]
    fn resolve_os_mode_corex_usb_and_ble1_mac_others_windows() {
        let mask = 1u8 << 0; // BLE profile 0 (BLE 1 / U0) is Mac

        // USB only (Configured or Suspended) -> Mac
        assert_eq!(
            resolve_os_mode(
                status(UsbState::Configured, 1, BleState::Inactive, ConnectionType::Ble),
                true,
                mask,
            ),
            OsMode::Mac
        );
        assert_eq!(
            resolve_os_mode(
                status(UsbState::Suspended, 2, BleState::Advertising, ConnectionType::Ble),
                true,
                mask,
            ),
            OsMode::Mac
        );

        // BLE only: profile 0 -> Mac, profiles 1..=7 and out-of-range (>=8) -> Windows
        assert_eq!(
            resolve_os_mode(
                status(UsbState::Disabled, 0, BleState::Connected, ConnectionType::Usb),
                true,
                mask,
            ),
            OsMode::Mac
        );
        for profile in [1u8, 2, 3, 4, 5, 6, 7, 8, 255] {
            assert_eq!(
                resolve_os_mode(
                    status(UsbState::Disabled, profile, BleState::Connected, ConnectionType::Usb),
                    true,
                    mask,
                ),
                OsMode::Windows,
                "profile {profile} should be Windows"
            );
        }

        // Both USB and BLE connected -> tie-broken by preferred
        assert_eq!(
            resolve_os_mode(
                status(UsbState::Configured, 1, BleState::Connected, ConnectionType::Usb),
                true,
                mask,
            ),
            OsMode::Mac
        );
        assert_eq!(
            resolve_os_mode(
                status(UsbState::Configured, 1, BleState::Connected, ConnectionType::Ble),
                true,
                mask,
            ),
            OsMode::Windows
        );
        assert_eq!(
            resolve_os_mode(
                status(UsbState::Configured, 0, BleState::Connected, ConnectionType::Ble),
                true,
                mask,
            ),
            OsMode::Mac
        );

        // Neither ready -> falls back to preferred
        assert_eq!(
            resolve_os_mode(
                status(UsbState::Disabled, 1, BleState::Inactive, ConnectionType::Usb),
                true,
                mask,
            ),
            OsMode::Mac
        );
        assert_eq!(
            resolve_os_mode(
                status(UsbState::Disabled, 1, BleState::Inactive, ConnectionType::Ble),
                true,
                mask,
            ),
            OsMode::Windows
        );
        assert_eq!(
            resolve_os_mode(
                status(UsbState::Disabled, 0, BleState::Advertising, ConnectionType::Ble),
                true,
                mask,
            ),
            OsMode::Mac
        );
    }

    #[test]
    fn translate_modifiers_windows_is_identity_and_mac_swaps_ctrl_gui() {
        for bits in 0u8..=u8::MAX {
            let m = ModifierCombination::from_bits(bits);
            assert_eq!(translate_modifiers_for_mode(OsMode::Windows, m), m);
            let swapped = translate_modifiers_for_mode(OsMode::Mac, m);
            assert_eq!(swapped.left_ctrl(), m.left_gui());
            assert_eq!(swapped.left_gui(), m.left_ctrl());
            assert_eq!(swapped.right_ctrl(), m.right_gui());
            assert_eq!(swapped.right_gui(), m.right_ctrl());
            assert_eq!(swapped.left_shift(), m.left_shift());
            assert_eq!(swapped.right_shift(), m.right_shift());
            assert_eq!(swapped.left_alt(), m.left_alt());
            assert_eq!(swapped.right_alt(), m.right_alt());
            // Involution
            assert_eq!(translate_modifiers_for_mode(OsMode::Mac, swapped), m);
        }
    }

    #[test]
    fn translate_hid_windows_passes_everything_through_unchanged() {
        let cases = [
            (HidKeyCode::No, ModifierCombination::new()),
            (HidKeyCode::LCtrl, ModifierCombination::new()),
            (HidKeyCode::LGui, ModifierCombination::new()),
            (HidKeyCode::A, ModifierCombination::new()),
            (HidKeyCode::Left, ModifierCombination::LCTRL),
            (HidKeyCode::S, ModifierCombination::LGUI | ModifierCombination::LSHIFT),
            (HidKeyCode::Y, ModifierCombination::LCTRL),
            (HidKeyCode::E, ModifierCombination::LGUI),
            (HidKeyCode::C, ModifierCombination::LCTRL),
        ];
        for (key, mods) in cases {
            assert_eq!(translate_hid_for_mode(OsMode::Windows, key, mods), (key, mods));
        }
    }

    #[test]
    fn translate_hid_mac_plain_keys_unchanged() {
        let empty = ModifierCombination::new();
        for key in [
            HidKeyCode::A,
            HidKeyCode::Space,
            HidKeyCode::Enter,
            HidKeyCode::Language1,
            HidKeyCode::Language2,
            HidKeyCode::Left,
            HidKeyCode::Right,
            HidKeyCode::Backspace,
            HidKeyCode::Delete,
            HidKeyCode::S,
            HidKeyCode::Y,
            HidKeyCode::E,
        ] {
            assert_eq!(translate_hid_for_mode(OsMode::Mac, key, empty), (key, empty));
        }
    }

    #[test]
    fn translate_hid_mac_pure_modifiers_normalized_and_swapped() {
        let empty = ModifierCombination::new();
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::No, empty),
            (HidKeyCode::No, empty)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::LCtrl, empty),
            (HidKeyCode::No, ModifierCombination::LGUI)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::LGui, empty),
            (HidKeyCode::No, ModifierCombination::LCTRL)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::RCtrl, empty),
            (HidKeyCode::No, ModifierCombination::RGUI)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::RGui, empty),
            (HidKeyCode::No, ModifierCombination::RCTRL)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::LShift, empty),
            (HidKeyCode::No, ModifierCombination::LSHIFT)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::LAlt, empty),
            (HidKeyCode::No, ModifierCombination::LALT)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::LCtrl, ModifierCombination::LSHIFT),
            (HidKeyCode::No, ModifierCombination::LGUI | ModifierCombination::LSHIFT)
        );
        assert_eq!(
            translate_hid_for_mode(
                OsMode::Mac,
                HidKeyCode::No,
                ModifierCombination::LCTRL | ModifierCombination::LALT
            ),
            (HidKeyCode::No, ModifierCombination::LGUI | ModifierCombination::LALT)
        );
    }

    #[test]
    fn translate_hid_mac_word_nav_and_delete() {
        for key in [
            HidKeyCode::Left,
            HidKeyCode::Right,
            HidKeyCode::Backspace,
            HidKeyCode::Delete,
        ] {
            // LCtrl + key -> LAlt + key
            assert_eq!(
                translate_hid_for_mode(OsMode::Mac, key, ModifierCombination::LCTRL),
                (key, ModifierCombination::LALT)
            );
            // LCtrl + LShift + key -> LAlt + LShift + key
            assert_eq!(
                translate_hid_for_mode(
                    OsMode::Mac,
                    key,
                    ModifierCombination::LCTRL | ModifierCombination::LSHIFT
                ),
                (key, ModifierCombination::LALT | ModifierCombination::LSHIFT)
            );
            // LCtrl + RShift + key -> LAlt + RShift + key
            assert_eq!(
                translate_hid_for_mode(
                    OsMode::Mac,
                    key,
                    ModifierCombination::LCTRL | ModifierCombination::RSHIFT
                ),
                (key, ModifierCombination::LALT | ModifierCombination::RSHIFT)
            );
            // LCtrl + LAlt + key -> NOT word nav, falls through to swap -> LGui + LAlt + key
            assert_eq!(
                translate_hid_for_mode(
                    OsMode::Mac,
                    key,
                    ModifierCombination::LCTRL | ModifierCombination::LALT
                ),
                (key, ModifierCombination::LGUI | ModifierCombination::LALT)
            );
            // RCtrl + key -> NOT word nav, falls through to swap -> RGui + key
            assert_eq!(
                translate_hid_for_mode(OsMode::Mac, key, ModifierCombination::RCTRL),
                (key, ModifierCombination::RGUI)
            );
            // LGui + key -> NOT word nav, falls through to swap -> LCtrl + key
            assert_eq!(
                translate_hid_for_mode(OsMode::Mac, key, ModifierCombination::LGUI),
                (key, ModifierCombination::LCTRL)
            );
        }

        // Up/Down are not word nav -> general swap
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::Up, ModifierCombination::LCTRL),
            (HidKeyCode::Up, ModifierCombination::LGUI)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::Down, ModifierCombination::LCTRL),
            (HidKeyCode::Down, ModifierCombination::LGUI)
        );
    }

    #[test]
    fn translate_hid_mac_special_cross_os_shortcuts() {
        // Range screenshot: Win+Shift+S -> Cmd+Shift+4
        assert_eq!(
            translate_hid_for_mode(
                OsMode::Mac,
                HidKeyCode::S,
                ModifierCombination::LGUI | ModifierCombination::LSHIFT
            ),
            (
                HidKeyCode::Kc4,
                ModifierCombination::LGUI | ModifierCombination::LSHIFT
            )
        );
        // Non-exact screenshot combos fall through to general swap
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::S, ModifierCombination::LGUI),
            (HidKeyCode::S, ModifierCombination::LCTRL)
        );
        assert_eq!(
            translate_hid_for_mode(
                OsMode::Mac,
                HidKeyCode::S,
                ModifierCombination::LGUI | ModifierCombination::LSHIFT | ModifierCombination::LALT
            ),
            (
                HidKeyCode::S,
                ModifierCombination::LCTRL | ModifierCombination::LSHIFT | ModifierCombination::LALT
            )
        );

        // Redo: Ctrl+Y -> Cmd+Shift+Z
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::Y, ModifierCombination::LCTRL),
            (
                HidKeyCode::Z,
                ModifierCombination::LGUI | ModifierCombination::LSHIFT
            )
        );
        assert_eq!(
            translate_hid_for_mode(
                OsMode::Mac,
                HidKeyCode::Y,
                ModifierCombination::LCTRL | ModifierCombination::LSHIFT
            ),
            (
                HidKeyCode::Y,
                ModifierCombination::LGUI | ModifierCombination::LSHIFT
            )
        );

        // File Manager / Finder search: Win+E -> Cmd+Opt+Space
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::E, ModifierCombination::LGUI),
            (
                HidKeyCode::Space,
                ModifierCombination::LGUI | ModifierCombination::LALT
            )
        );
        assert_eq!(
            translate_hid_for_mode(
                OsMode::Mac,
                HidKeyCode::E,
                ModifierCombination::LGUI | ModifierCombination::LSHIFT
            ),
            (
                HidKeyCode::E,
                ModifierCombination::LCTRL | ModifierCombination::LSHIFT
            )
        );
    }

    #[test]
    fn translate_hid_mac_general_shortcuts_and_shift_symbols() {
        for key in [
            HidKeyCode::C,
            HidKeyCode::V,
            HidKeyCode::Z,
            HidKeyCode::X,
            HidKeyCode::A,
            HidKeyCode::S,
            HidKeyCode::W,
            HidKeyCode::T,
            HidKeyCode::F,
            HidKeyCode::Minus,
            HidKeyCode::Equal,
        ] {
            assert_eq!(
                translate_hid_for_mode(OsMode::Mac, key, ModifierCombination::LCTRL),
                (key, ModifierCombination::LGUI)
            );
        }

        // Shift-only and Alt-only shortcuts remain untouched
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::Kc1, ModifierCombination::LSHIFT),
            (HidKeyCode::Kc1, ModifierCombination::LSHIFT)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::Tab, ModifierCombination::LALT),
            (HidKeyCode::Tab, ModifierCombination::LALT)
        );
    }

    #[test]
    fn configure_and_current_os_mode_tracks_connection_status() {
        let _lock = config_lock().lock().unwrap();
        let _reset = ConfigResetGuard;
        reset_config();
        crate::state::CONNECTION_STATUS.lock(|c| c.set(ConnectionStatus::default()));

        // Default config is always Windows passthrough
        crate::state::set_usb_state(UsbState::Configured);
        assert_eq!(current_os_mode(), OsMode::Windows);
        assert_eq!(
            translate_hid(HidKeyCode::C, ModifierCombination::LCTRL),
            (HidKeyCode::C, ModifierCombination::LCTRL)
        );

        // Configure CoreX mapping: USB = Mac, BLE profile 0 = Mac, BLE profiles 1.. = Windows
        configure(OsMode::Mac, 1 << 0);
        assert_eq!(current_os_mode(), OsMode::Mac);
        assert_eq!(
            translate_hid(HidKeyCode::C, ModifierCombination::LCTRL),
            (HidKeyCode::C, ModifierCombination::LGUI)
        );
        assert_eq!(
            translate_modifiers(ModifierCombination::LCTRL),
            ModifierCombination::LGUI
        );

        // Switch to BLE profile 1 (Windows)
        crate::state::set_usb_state(UsbState::Disabled);
        crate::state::set_ble_profile(1);
        crate::state::set_ble_state(BleState::Connected);
        assert_eq!(current_os_mode(), OsMode::Windows);
        assert_eq!(
            translate_hid(HidKeyCode::C, ModifierCombination::LCTRL),
            (HidKeyCode::C, ModifierCombination::LCTRL)
        );

        // Switch to BLE profile 0 (Mac)
        crate::state::set_ble_profile(0);
        crate::state::set_ble_state(BleState::Connected);
        assert_eq!(current_os_mode(), OsMode::Mac);
        assert_eq!(
            translate_hid(HidKeyCode::Y, ModifierCombination::LCTRL),
            (
                HidKeyCode::Z,
                ModifierCombination::LGUI | ModifierCombination::LSHIFT
            )
        );

        // Reset restores Windows passthrough
        reset_config();
        assert_eq!(current_os_mode(), OsMode::Windows);
        crate::state::CONNECTION_STATUS.lock(|c| c.set(ConnectionStatus::default()));
    }

    #[test]
    fn translate_hid_mac_cross_os_polish_rules() {
        let empty = ModifierCombination::new();

        // Preserve C(Tab) / C+S(Tab) in Mac mode
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::Tab, ModifierCombination::LCTRL),
            (HidKeyCode::Tab, ModifierCombination::LCTRL)
        );
        assert_eq!(
            translate_hid_for_mode(
                OsMode::Mac,
                HidKeyCode::Tab,
                ModifierCombination::LCTRL | ModifierCombination::LSHIFT
            ),
            (HidKeyCode::Tab, ModifierCombination::LCTRL | ModifierCombination::LSHIFT)
        );
        assert_eq!(
            translate_hid_for_mode(
                OsMode::Mac,
                HidKeyCode::Tab,
                ModifierCombination::LCTRL | ModifierCombination::RSHIFT
            ),
            (HidKeyCode::Tab, ModifierCombination::LCTRL | ModifierCombination::RSHIFT)
        );
        // Plain Tab remains unchanged; LCtrl+LAlt+Tab falls through to general swap
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::Tab, empty),
            (HidKeyCode::Tab, empty)
        );
        assert_eq!(
            translate_hid_for_mode(
                OsMode::Mac,
                HidKeyCode::Tab,
                ModifierCombination::LCTRL | ModifierCombination::LALT
            ),
            (HidKeyCode::Tab, ModifierCombination::LGUI | ModifierCombination::LALT)
        );

        // Home / End -> Cmd(+Shift)+Left / Right
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::Home, empty),
            (HidKeyCode::Left, ModifierCombination::LGUI)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::Home, ModifierCombination::LSHIFT),
            (HidKeyCode::Left, ModifierCombination::LGUI | ModifierCombination::LSHIFT)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::Home, ModifierCombination::RSHIFT),
            (HidKeyCode::Left, ModifierCombination::LGUI | ModifierCombination::RSHIFT)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::End, empty),
            (HidKeyCode::Right, ModifierCombination::LGUI)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::End, ModifierCombination::LSHIFT),
            (HidKeyCode::Right, ModifierCombination::LGUI | ModifierCombination::LSHIFT)
        );

        // LCtrl(+Shift)+Home / End -> Cmd(+Shift)+Up / Down
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::Home, ModifierCombination::LCTRL),
            (HidKeyCode::Up, ModifierCombination::LGUI)
        );
        assert_eq!(
            translate_hid_for_mode(
                OsMode::Mac,
                HidKeyCode::Home,
                ModifierCombination::LCTRL | ModifierCombination::LSHIFT
            ),
            (HidKeyCode::Up, ModifierCombination::LGUI | ModifierCombination::LSHIFT)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::End, ModifierCombination::LCTRL),
            (HidKeyCode::Down, ModifierCombination::LGUI)
        );
        assert_eq!(
            translate_hid_for_mode(
                OsMode::Mac,
                HidKeyCode::End,
                ModifierCombination::LCTRL | ModifierCombination::LSHIFT
            ),
            (HidKeyCode::Down, ModifierCombination::LGUI | ModifierCombination::LSHIFT)
        );

        // Alt+Home falls through to general swap (not line/doc nav)
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::Home, ModifierCombination::LALT),
            (HidKeyCode::Home, ModifierCombination::LALT)
        );

        // LAlt+F4 -> Cmd+Q
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::F4, ModifierCombination::LALT),
            (HidKeyCode::Q, ModifierCombination::LGUI)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::F4, empty),
            (HidKeyCode::F4, empty)
        );
        assert_eq!(
            translate_hid_for_mode(
                OsMode::Mac,
                HidKeyCode::F4,
                ModifierCombination::LALT | ModifierCombination::LSHIFT
            ),
            (HidKeyCode::F4, ModifierCombination::LALT | ModifierCombination::LSHIFT)
        );

        // LGui+L -> Ctrl+Cmd+Q
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::L, ModifierCombination::LGUI),
            (HidKeyCode::Q, ModifierCombination::LCTRL | ModifierCombination::LGUI)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::L, ModifierCombination::LCTRL),
            (HidKeyCode::L, ModifierCombination::LGUI)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::L, empty),
            (HidKeyCode::L, empty)
        );

        // WwwBack / WwwForward -> Cmd+[ / Cmd+]
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::WwwBack, empty),
            (HidKeyCode::LeftBracket, ModifierCombination::LGUI)
        );
        assert_eq!(
            translate_hid_for_mode(OsMode::Mac, HidKeyCode::WwwForward, empty),
            (HidKeyCode::RightBracket, ModifierCombination::LGUI)
        );

        // Windows mode leaves all of them untouched
        for (k, m) in [
            (HidKeyCode::Tab, ModifierCombination::LCTRL),
            (HidKeyCode::Home, empty),
            (HidKeyCode::End, ModifierCombination::LCTRL),
            (HidKeyCode::F4, ModifierCombination::LALT),
            (HidKeyCode::L, ModifierCombination::LGUI),
            (HidKeyCode::WwwBack, empty),
            (HidKeyCode::WwwForward, empty),
        ] {
            assert_eq!(translate_hid_for_mode(OsMode::Windows, k, m), (k, m));
        }
    }

    #[test]
    fn per_slot_manual_overrides_are_isolated_and_reset_clears_them() {
        let _lock = config_lock().lock().unwrap();
        let _reset = ConfigResetGuard;
        reset_config();
        crate::state::CONNECTION_STATUS.lock(|c| c.set(ConnectionStatus::default()));

        // Auto config: USB = Mac, BLE 0 = Mac, BLE 1..7 = Windows
        configure(OsMode::Mac, 1 << 0);

        // USB starts as Mac; toggle flips USB to Windows without affecting BLE 0
        crate::state::set_usb_state(UsbState::Configured);
        assert_eq!(current_os_mode(), OsMode::Mac);
        assert_eq!(toggle_current_slot(), OsMode::Windows);
        assert_eq!(current_os_mode(), OsMode::Windows);

        // BLE 0 is unaffected (still Auto -> Mac)
        crate::state::set_usb_state(UsbState::Disabled);
        crate::state::set_ble_profile(0);
        crate::state::set_ble_state(BleState::Connected);
        assert_eq!(current_os_mode(), OsMode::Mac);

        // BLE 2 starts as Auto -> Windows; set_current_slot_mac forces it to Mac
        crate::state::set_ble_profile(2);
        crate::state::set_ble_state(BleState::Connected);
        assert_eq!(current_os_mode(), OsMode::Windows);
        set_current_slot_mac();
        assert_eq!(current_os_mode(), OsMode::Mac);

        // BLE 1 remains Auto -> Windows
        crate::state::set_ble_profile(1);
        crate::state::set_ble_state(BleState::Connected);
        assert_eq!(current_os_mode(), OsMode::Windows);

        // Returning to USB remembers ForceWin; set_current_slot_mac flips it back
        crate::state::set_usb_state(UsbState::Configured);
        crate::state::set_preferred_connection(ConnectionType::Usb);
        assert_eq!(current_os_mode(), OsMode::Windows);
        set_current_slot_mac();
        assert_eq!(current_os_mode(), OsMode::Mac);
        set_current_slot_win();
        assert_eq!(current_os_mode(), OsMode::Windows);

        // reset_overrides restores Auto resolution (USB -> Mac, BLE 2 -> Windows)
        reset_overrides();
        assert_eq!(current_os_mode(), OsMode::Mac);
        crate::state::set_usb_state(UsbState::Disabled);
        crate::state::set_ble_profile(2);
        crate::state::set_ble_state(BleState::Connected);
        assert_eq!(current_os_mode(), OsMode::Windows);

        // reset_config also clears overrides
        set_current_slot_mac();
        assert_eq!(current_os_mode(), OsMode::Mac);
        reset_config();
        assert_eq!(current_os_mode(), OsMode::Windows);
        crate::state::CONNECTION_STATUS.lock(|c| c.set(ConnectionStatus::default()));
    }

    #[test]
    fn translate_hid_with_held_mac_home_end_respects_physical_modifiers() {
        let empty = ModifierCombination::new();

        // Physical LCtrl held (already translated to LGui) -> Home/End become Up/Down (Cmd+Up/Down)
        assert_eq!(
            translate_hid_for_mode_with_held(OsMode::Mac, HidKeyCode::Home, empty, ModifierCombination::LGUI),
            (HidKeyCode::Up, empty)
        );
        assert_eq!(
            translate_hid_for_mode_with_held(OsMode::Mac, HidKeyCode::End, empty, ModifierCombination::LGUI),
            (HidKeyCode::Down, empty)
        );
        assert_eq!(
            translate_hid_for_mode_with_held(
                OsMode::Mac,
                HidKeyCode::Home,
                empty,
                ModifierCombination::LGUI | ModifierCombination::LSHIFT
            ),
            (HidKeyCode::Up, empty)
        );
        assert_eq!(
            translate_hid_for_mode_with_held(
                OsMode::Mac,
                HidKeyCode::End,
                ModifierCombination::LSHIFT,
                ModifierCombination::LGUI
            ),
            (HidKeyCode::Down, ModifierCombination::LSHIFT)
        );

        // Physical LAlt/RAlt or LGui->LCtrl/RGui->RCtrl held -> Home/End left untouched (no Cmd+Left!)
        for held in [
            ModifierCombination::LALT,
            ModifierCombination::RALT,
            ModifierCombination::LCTRL,
            ModifierCombination::RCTRL,
            ModifierCombination::LGUI | ModifierCombination::LALT,
            ModifierCombination::LGUI | ModifierCombination::LCTRL,
            ModifierCombination::RGUI,
        ] {
            assert_eq!(
                translate_hid_for_mode_with_held(OsMode::Mac, HidKeyCode::Home, empty, held),
                (HidKeyCode::Home, empty),
                "Home with held {:?} should stay untouched",
                held
            );
            assert_eq!(
                translate_hid_for_mode_with_held(OsMode::Mac, HidKeyCode::End, empty, held),
                (HidKeyCode::End, empty),
                "End with held {:?} should stay untouched",
                held
            );
        }

        // Physical Shift only (no non-shift mods held) -> still converts Home/End to Cmd+Left/Right
        assert_eq!(
            translate_hid_for_mode_with_held(OsMode::Mac, HidKeyCode::Home, empty, ModifierCombination::LSHIFT),
            (HidKeyCode::Left, ModifierCombination::LGUI)
        );
        assert_eq!(
            translate_hid_for_mode_with_held(OsMode::Mac, HidKeyCode::End, empty, ModifierCombination::RSHIFT),
            (HidKeyCode::Right, ModifierCombination::LGUI)
        );

        // Windows mode always passes through untouched
        assert_eq!(
            translate_hid_for_mode_with_held(OsMode::Windows, HidKeyCode::Home, empty, ModifierCombination::LGUI),
            (HidKeyCode::Home, empty)
        );
    }

    #[test]
    fn slot_override_targets_ble_profile_when_disconnected_and_usb_disabled() {
        let _lock = config_lock().lock().unwrap();
        let _reset = ConfigResetGuard;
        reset_config();
        crate::state::CONNECTION_STATUS.lock(|c| c.set(ConnectionStatus::default()));

        // Auto config: USB = Mac, BLE 0 = Mac, BLE 1..7 = Windows.
        // Default preferred = Usb, USB is unplugged (Disabled), BLE profile 1 is reconnecting (Inactive).
        configure(OsMode::Mac, 1 << 0);
        crate::state::set_usb_state(UsbState::Disabled);
        crate::state::set_preferred_connection(ConnectionType::Usb);
        crate::state::set_ble_profile(1);
        crate::state::set_ble_state(BleState::Inactive);

        assert_eq!(slot_index(crate::state::current_connection_status()), Some(1));

        // Forcing Win / Mac / toggling while BLE profile 1 reconnects must write BLE slot 1, NEVER USB slot 8!
        set_current_slot_win();
        assert_eq!(SLOT_OVERRIDE[1].load(Ordering::Acquire), OVERRIDE_WIN);
        assert_eq!(SLOT_OVERRIDE[8].load(Ordering::Acquire), OVERRIDE_AUTO);

        // Toggling from ForceWin flips slot 1 to ForceMac, still leaving USB slot 8 untouched.
        assert_eq!(toggle_current_slot(), OsMode::Mac);
        assert_eq!(SLOT_OVERRIDE[1].load(Ordering::Acquire), OVERRIDE_MAC);
        assert_eq!(SLOT_OVERRIDE[8].load(Ordering::Acquire), OVERRIDE_AUTO);

        // Connecting USB later still uses USB's Auto mode (Mac), uncorrupted by BLE reconnect overrides.
        crate::state::set_usb_state(UsbState::Configured);
        assert_eq!(current_os_mode(), OsMode::Mac);

        reset_config();
        crate::state::CONNECTION_STATUS.lock(|c| c.set(ConnectionStatus::default()));
    }
}
