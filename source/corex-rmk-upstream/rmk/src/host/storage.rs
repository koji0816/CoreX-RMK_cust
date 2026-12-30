use embassy_time::Duration;
use embedded_storage_async::nor_flash::NorFlash as AsyncNorFlash;
use rmk_types::constants::MACRO_CHUNK_SIZE;
use rmk_types::morse::MorseProfile;

use crate::keyboard::combo::Combo;
use crate::storage::{Storage, StorageKey, StorageValue, print_storage_error};

/// Merge a persisted `MorseProfile` with the compiled-in defaults so any `None`
/// (unset/legacy) field inherits the new firmware default while explicit values
/// — including `Some(0)` for user-disabled `quick_tap_timeout` — are preserved.
fn merge_morse_profile(stored: MorseProfile, defaults: MorseProfile) -> MorseProfile {
    MorseProfile::new(
        stored.unilateral_tap().or_else(|| defaults.unilateral_tap()),
        stored.mode().or_else(|| defaults.mode()),
        stored.hold_timeout_ms().or_else(|| defaults.hold_timeout_ms()),
        stored.gap_timeout_ms().or_else(|| defaults.gap_timeout_ms()),
    )
    .with_enable_flow_tap(stored.enable_flow_tap().or_else(|| defaults.enable_flow_tap()))
    .with_quick_tap_timeout_ms(stored.quick_tap_timeout_ms().or_else(|| defaults.quick_tap_timeout_ms()))
}

impl<F: AsyncNorFlash, const ROW: usize, const COL: usize, const NUM_LAYER: usize, const NUM_ENCODER: usize>
    Storage<F, ROW, COL, NUM_LAYER, NUM_ENCODER>
{
    pub(crate) async fn read_keymap(
        &mut self,
        data: &mut crate::keymap::KeymapData<ROW, COL, NUM_LAYER, NUM_ENCODER>,
        behavior: &mut crate::config::BehaviorConfig,
    ) -> Result<(), ()> {
        // Use fetch_all_items to speed up the keymap reading
        let mut key_iterator = self
            .flash
            .fetch_all_items(&mut self.buffer)
            .await
            .map_err(|e| print_storage_error::<F>(e))?;

        // Read all keymap keys and encoder configs
        while let Some((key, value)) = key_iterator
            .next::<StorageValue>(&mut self.buffer)
            .await
            .map_err(|e| print_storage_error::<F>(e))?
        {
            match (key, value) {
                (StorageKey::Keymap { layer, row, col }, StorageValue::KeyAction(action)) => {
                    let layer = layer as usize;
                    let row = row as usize;
                    let col = col as usize;
                    if layer < NUM_LAYER && row < ROW && col < COL {
                        data.keymap[layer][row][col] = action;
                    }
                }
                (StorageKey::Encoder { layer, idx }, StorageValue::EncoderAction(action)) => {
                    let idx = idx as usize;
                    let layer = layer as usize;
                    if layer < NUM_LAYER && idx < NUM_ENCODER {
                        data.encoder_map[layer][idx] = action;
                    }
                }
                // Restore the default (base) layer set via a `PDF` key
                (StorageKey::DefaultLayer, StorageValue::DefaultLayer(layer)) => behavior.default_layer = layer,
                // Restore the VIA/Vial layout options selection
                (StorageKey::LayoutOption, StorageValue::LayoutOption(option)) => data.layout_option = option,
                (StorageKey::MacroChunk(idx), StorageValue::MacroChunk(bytes)) => {
                    if let Some(chunk) = data.macros.as_chunks_mut::<MACRO_CHUNK_SIZE>().0.get_mut(idx as usize) {
                        *chunk = bytes;
                        data.macros_stored = true;
                    }
                }
                (StorageKey::BehaviorConfig, StorageValue::BehaviorConfig(c)) => {
                    behavior.morse.prior_idle_time = Duration::from_millis(c.prior_idle_time as u64);
                    behavior.morse.default_profile =
                        merge_morse_profile(c.morse_default_profile, behavior.morse.default_profile);
                    behavior.combo.timeout = Duration::from_millis(c.combo_timeout as u64);
                    behavior.one_shot.timeout = Duration::from_millis(c.one_shot_timeout as u64);
                    behavior.tap.tap_interval = c.tap_interval;
                    behavior.tap.tap_capslock_interval = c.tap_capslock_interval;
                }
                (StorageKey::Combo(idx), StorageValue::Combo(config)) => {
                    if let Some(slot) = behavior.combo.combos.get_mut(idx as usize) {
                        *slot = Some(Combo::new(config));
                    }
                }
                (StorageKey::Fork(idx), StorageValue::Fork(fork)) => {
                    if let Some(slot) = behavior.fork.forks.get_mut(idx as usize) {
                        *slot = fork;
                    }
                }
                (StorageKey::Morse(idx), StorageValue::Morse(morse)) => {
                    if let Some(slot) = behavior.morse.morses.get_mut(idx as usize) {
                        *slot = morse;
                    }
                }
                _ => continue,
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use rmk_types::action::Action;
    use rmk_types::keycode::{HidKeyCode, KeyCode};
    use rmk_types::morse::{HOLD, Morse, MorseMode, MorsePattern, MorseProfile, TAP};
    use sequential_storage::map::Value;

    use super::*;

    #[cfg(all(feature = "_ble", feature = "split"))]
    #[test]
    fn seven_to_ten_layers_preserves_settings_and_extended_tap_dances() {
        use crate::config::{BehaviorConfig, StorageConfig};
        use crate::keymap::{KeymapData, fill_vec};
        use crate::storage::{StorageItem, async_flash_wrapper};
        use crate::test_support::{InMemoryFlash, test_block_on};
        use rmk_types::action::{EncoderAction, KeyAction};

        test_block_on(async {
            let flash = InMemoryFlash::<131072, 4096, 4>::new();
            let cfg = StorageConfig { start_addr: 0, num_sectors: 32,
                clear_storage: false, clear_layout: false };
            let mut old = Storage::<_, 8, 7, 7, 2>::new(async_flash_wrapper(flash.clone()), &cfg).await;
            let mut old_data = KeymapData::new_with_encoder(
                [[[crate::k!(A); 7]; 8]; 7],
                [[EncoderAction::new(crate::k!(AudioVolUp), crate::k!(AudioVolDown)); 2]; 7]);
            let mut old_behavior = BehaviorConfig::default();
            old_behavior.morse.morses.resize(8, Morse::default()).unwrap();
            let _ = old_behavior.morse.morses[7].put(TAP, Action::LayerOn(6));
            old.write_layout(&mut old_data, &old_behavior).await;
            old.put(StorageItem::ActiveBleProfile(2)).await.unwrap();
            old.put(StorageItem::PeerAddress(crate::split::ble::PeerAddress::new(0, true, [7;6]))).await.unwrap();
            old.put(StorageItem::BondInfo(crate::ble::profile::ProfileInfo::default())).await.unwrap();
            drop(old);

            let mut current = Storage::<_, 8, 7, 10, 2>::new(async_flash_wrapper(flash.clone()), &cfg).await;
            let mut data = KeymapData::new_with_encoder(
                [[[KeyAction::Transparent; 7]; 8]; 10],
                [[EncoderAction::new(KeyAction::No, KeyAction::No); 2]; 10]);
            let mut behavior = BehaviorConfig::default();
            fill_vec(&mut behavior.morse.morses);
            current.read_keymap(&mut data, &mut behavior).await.unwrap();
            assert_eq!(data.keymap[..7], old_data.keymap);
            assert!(data.keymap[7..].iter().flatten().flatten().all(|a| *a == KeyAction::Transparent));
            assert_eq!(data.encoder_map[..7], old_data.encoder_map);
            assert_eq!(behavior.morse.morses[7].get(TAP), Some(Action::LayerOn(6)));
            for key in [StorageKey::ActiveBleProfile, StorageKey::PeerAddress(0), StorageKey::BondInfo(0)] {
                assert!(current.fetch(key).await.unwrap().is_some());
            }

            // Run with the candidate TOML to exercise slot 31, not just the old eight slots.
            let last = crate::MORSE_MAX_NUM - 1;
            let mut dance = Morse::default();
            let _ = dance.put(TAP, Action::LayerOn(9));
            current.put(StorageItem::Morse { idx: last as u8, morse: dance }).await.unwrap();
            current.put(StorageItem::Keymap { layer: 9, row: 7, col: 5, action: crate::k!(F12) }).await.unwrap();
            drop(current);
            let mut rebooted = Storage::<_, 8, 7, 10, 2>::new(async_flash_wrapper(flash), &cfg).await;
            rebooted.read_keymap(&mut data, &mut behavior).await.unwrap();
            assert_eq!(data.keymap[9][7][5], crate::k!(F12));
            assert_eq!(behavior.morse.morses[last].get(TAP), Some(Action::LayerOn(9)));
        });
    }

    /// Every shape of `Morse` a host can write has to survive the round trip:
    /// Vial's four fixed actions, a partly filled table, and raw morse patterns.
    #[test]
    fn morse_round_trips_through_a_storage_value() {
        let key = |k| Action::Key(KeyCode::Hid(k));

        let vial = Morse::new_from_vial(
            key(HidKeyCode::A),
            key(HidKeyCode::B),
            key(HidKeyCode::C),
            key(HidKeyCode::D),
            MorseProfile::new(Some(true), Some(MorseMode::PermissiveHold), Some(190), Some(180)),
        );

        let mut partial = Morse::default();
        _ = partial.put(TAP, key(HidKeyCode::A));
        _ = partial.put(HOLD, key(HidKeyCode::B));

        let mut patterns = Morse {
            profile: MorseProfile::new(Some(false), Some(MorseMode::HoldOnOtherPress), Some(210), Some(220)),
            actions: heapless::LinearMap::default(),
        };
        for (pattern, k) in [
            (0b1_01, HidKeyCode::A),
            (0b1_1000, HidKeyCode::B),
            (0b1_1010, HidKeyCode::C),
        ] {
            patterns.actions.insert(MorsePattern::from_u16(pattern), key(k)).ok();
        }

        for morse in [vial, partial, patterns] {
            let mut buffer = [0u8; 64];
            let size = Value::serialize_into(&StorageValue::Morse(morse.clone()), &mut buffer).unwrap();
            let StorageValue::Morse(decoded) = StorageValue::deserialize_from(&buffer[..size]).unwrap().0 else {
                panic!("decoded as another variant");
            };
            assert_eq!(decoded.actions, morse.actions);
            assert_eq!(decoded.profile, morse.profile);
        }
    }

    #[test]
    fn behavior_config_restore_merges_unset_fields_and_preserves_explicit_zero_quick_tap() {
        use crate::config::{BehaviorConfig, StorageConfig};
        use crate::keymap::KeymapData;
        use crate::storage::{StorageItem, async_flash_wrapper};
        use crate::test_support::{InMemoryFlash, test_block_on};
        use rmk_types::action::KeyAction;

        test_block_on(async {
            let flash = InMemoryFlash::<65536, 4096, 4>::new();
            let cfg = StorageConfig {
                start_addr: 0,
                num_sectors: 16,
                clear_storage: false,
                clear_layout: false,
            };
            let mut storage = Storage::<_, 1, 1, 1, 0>::new(async_flash_wrapper(flash.clone()), &cfg).await;

            // 1. Legacy flash record with quick_tap_timeout_ms = None (bit 45 unset)
            let legacy_profile = MorseProfile::new(Some(true), Some(MorseMode::PermissiveHold), Some(180), Some(190));
            assert_eq!(legacy_profile.quick_tap_timeout_ms(), None);
            let mut stored_behavior = BehaviorConfig::default();
            stored_behavior.morse.default_profile = legacy_profile;
            storage
                .put(StorageItem::BehaviorConfig((&stored_behavior).into()))
                .await
                .unwrap();

            // Restoring into new firmware whose compiled-in default sets quick_tap_timeout = 150ms
            // and enable_flow_tap = Some(false) must inherit those unset fields while keeping stored ones.
            let mut data = KeymapData::new([[[KeyAction::No]]]);
            let mut restored = BehaviorConfig::default();
            restored.morse.default_profile = MorseProfile::new(
                Some(false),
                Some(MorseMode::Normal),
                Some(200),
                Some(200),
            )
            .with_enable_flow_tap(Some(false))
            .with_quick_tap_timeout_ms(Some(150));

            storage.read_keymap(&mut data, &mut restored).await.unwrap();
            assert_eq!(restored.morse.default_profile.unilateral_tap(), Some(true));
            assert_eq!(restored.morse.default_profile.mode(), Some(MorseMode::PermissiveHold));
            assert_eq!(restored.morse.default_profile.hold_timeout_ms(), Some(180));
            assert_eq!(restored.morse.default_profile.gap_timeout_ms(), Some(190));
            assert_eq!(restored.morse.default_profile.enable_flow_tap(), Some(false));
            assert_eq!(restored.morse.default_profile.quick_tap_timeout_ms(), Some(150));

            // 2. Explicit user-disabled quick_tap_timeout = Some(0) must NOT be overwritten by 150ms!
            stored_behavior.morse.default_profile = legacy_profile.with_quick_tap_timeout_ms(Some(0));
            storage
                .put(StorageItem::BehaviorConfig((&stored_behavior).into()))
                .await
                .unwrap();

            let mut restored_disabled = BehaviorConfig::default();
            restored_disabled.morse.default_profile =
                MorseProfile::const_default().with_quick_tap_timeout_ms(Some(150));
            storage.read_keymap(&mut data, &mut restored_disabled).await.unwrap();
            assert_eq!(restored_disabled.morse.default_profile.quick_tap_timeout_ms(), Some(0));
        });
    }
}
