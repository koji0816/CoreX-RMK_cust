//! Connection-linked automatic Windows / Mac OS mode switching.
//!
//! Default configuration is passthrough (`OsMode::Windows`, `ble_mac_profile_mask = 0`)
//! until explicitly configured via [`configure`], keeping upstream RMK behavior and tests
//! completely unchanged unless a board opts in.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use rmk_types::connection::{ConnectionStatus, ConnectionType};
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

/// Configure which transports/BLE profiles use [`OsMode::Mac`].
///
/// - `usb`: OS mode when USB is the active (or preferred fallback) transport.
/// - `ble_mac_profile_mask`: bitmask where bit `i` (`1 << i`) marks BLE profile `i` as Mac.
pub fn configure(usb: OsMode, ble_mac_profile_mask: u8) {
    USB_IS_MAC.store(usb == OsMode::Mac, Ordering::Release);
    BLE_MAC_PROFILE_MASK.store(ble_mac_profile_mask, Ordering::Release);
}

/// Reset configuration back to default passthrough (`OsMode::Windows`, mask `0`).
pub fn reset_config() {
    configure(OsMode::Windows, 0);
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

/// Return the [`OsMode`] corresponding to the current connection status.
pub fn current_os_mode() -> OsMode {
    let status = crate::state::current_connection_status();
    let usb_is_mac = USB_IS_MAC.load(Ordering::Acquire);
    let ble_mask = BLE_MAC_PROFILE_MASK.load(Ordering::Acquire);
    resolve_os_mode(status, usb_is_mac, ble_mask)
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

/// Translate a `(HidKeyCode, ModifierCombination)` pair for an explicit [`OsMode`].
pub fn translate_hid_for_mode(
    mode: OsMode,
    key: HidKeyCode,
    mods: ModifierCombination,
) -> (HidKeyCode, ModifierCombination) {
    if mode == OsMode::Windows {
        return (key, mods);
    }

    // Normalize pure modifiers so modifier keycodes and Modifier actions follow the same path.
    if key == HidKeyCode::No || key.is_modifier() {
        let eff = mods | key.to_hid_modifiers();
        return (HidKeyCode::No, swap_ctrl_gui(eff));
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
    ) && mods.left_ctrl()
        && !mods.left_alt()
        && !mods.left_gui()
        && !mods.right_ctrl()
        && !mods.right_alt()
        && !mods.right_gui()
    {
        return (key, mods.with_left_ctrl(false).with_left_alt(true));
    }

    // 2. Range Screenshot: Win+Shift+S -> Cmd+Shift+4.
    if key == HidKeyCode::S && mods == ModifierCombination::new().with_left_gui(true).with_left_shift(true) {
        return (HidKeyCode::Kc4, mods);
    }

    // 3. Redo: Ctrl+Y -> Cmd+Shift+Z.
    if key == HidKeyCode::Y && mods == ModifierCombination::new().with_left_ctrl(true) {
        return (
            HidKeyCode::Z,
            ModifierCombination::new().with_left_gui(true).with_left_shift(true),
        );
    }

    // 4. File Manager / Finder search: Win+E -> Cmd+Opt+Space.
    if key == HidKeyCode::E && mods == ModifierCombination::new().with_left_gui(true) {
        return (
            HidKeyCode::Space,
            ModifierCombination::new().with_left_gui(true).with_left_alt(true),
        );
    }

    // 5. General KeyWithModifier: swap Ctrl <-> Gui (Shift/Alt preserved).
    (key, swap_ctrl_gui(mods))
}

/// Translate a `(HidKeyCode, ModifierCombination)` pair for [`current_os_mode`].
pub fn translate_hid(key: HidKeyCode, mods: ModifierCombination) -> (HidKeyCode, ModifierCombination) {
    translate_hid_for_mode(current_os_mode(), key, mods)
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
}
