//! Host checks of the production CoreX controller and RMK report path.
//! USB uses an in-memory transport; RMK's host-test flash task acknowledges writes.
#![allow(dead_code)]

#[path = "../../source/corex-rmk-pair/right/src/pairing_keys.rs"]
mod pairing_keys;

#[path = "../../source/corex-rmk-pair/right/src/gesture_config_raytac.rs"]
mod gesture_config;
#[path = "../../source/corex-rmk-pair/right/src/paw_wire.rs"]
mod paw_wire;
#[cfg(test)]
mod paw_protocol_tests;
#[cfg(not(feature = "ydx-port1"))]
#[path = "../../source/corex-rmk-pair/right/src/pointing_mode.rs"]
mod pointing_mode;
#[cfg(feature = "ydx-port1")]
#[path = "../../source/corex-rmk-pair/right/src/trackpoint_mode.rs"]
mod pointing_mode;
#[cfg(feature = "ydx-port1")]
#[path = "../../source/corex-rmk-pair/right/src/ydx_wire.rs"]
mod ydx_wire;
#[path = "../../source/corex-rmk-pair/right/src/tuning.rs"]
mod tuning;
#[path = "../../source/corex-rmk-pair/right/src/tuning_values.rs"]
mod tuning_values;

#[path = "../../source/corex-rmk-pair/right/src/iqs_p8/settings.rs"]
mod p8_settings;
#[path = "../../source/corex-rmk-pair/right/src/iqs_p8/motion.rs"]
mod p8_motion;
#[path = "../../source/corex-rmk-pair/right/src/iqs_p8/profile.rs"]
mod p8_profile;
#[path = "../../source/corex-rmk-pair/right/src/iqs_p8/tap.rs"]
mod p8_tap;
#[path = "../../source/corex-rmk-pair/right/src/iqs_p8/scroll.rs"]
mod p8_scroll;

#[cfg(test)]
mod ports {
    use super::pointing_mode::{PointingModeController, PointingModeControllerProcessorEventEnum};
    use core::convert::Infallible;
    use embassy_futures::select::select;
    use embassy_time::{Duration, Timer};
    use embedded_io_async::{ErrorType, Read, Write};
    use rmk::channel::USB_REPORT_CHANNEL;
    use rmk::config::{BehaviorConfig, PositionalConfig, RmkConfig};
    use rmk::core_traits::Runnable;
    use rmk::event::{Axis, AxisEvent, AxisValType, KeyboardEvent, PointingEvent};
    use rmk::hid::Report;
    use rmk::host::HostService;
    use rmk::keyboard::Keyboard;
    use rmk::keymap::{KeyMap, KeymapData};
    use rmk::processor::Processor;
    use rmk::test_support::test_block_on as block_on;
    use rmk::types::action::{Action, KeyAction};
    use rmk::types::connection::UsbState;
    use rmk::types::keycode::{HidKeyCode, KeyCode};

    struct Fixture {
        data: KeymapData<8, 7, 9>,
        behavior: BehaviorConfig,
        positions: PositionalConfig<8, 7>,
    }

    impl Fixture {
        fn new() -> Self {
            rmk::test_support::reset_connection_status();
            rmk::state::set_usb_state(UsbState::Configured);
            USB_REPORT_CHANNEL.clear();
            let mut keys = [[[KeyAction::No; 7]; 8]; 9];
            keys[0][0][0] = KeyAction::Single(Action::LayerOn(3));
            keys[0][0][1] = KeyAction::Single(Action::User(28));
            keys[3][0][1] = KeyAction::Transparent;
            keys[0][0][2] = KeyAction::Single(Action::LayerOn(7));
            keys[0][0][3] = KeyAction::Single(Action::LayerOn(8));
            keys[0][0][4] = rmk::lt!(3, I);
            keys[0][0][6] = KeyAction::Single(Action::User(8)); // cursor 1/5
            keys[0][3][6] = KeyAction::Single(Action::User(15)); // scroll 1/20
            keys[0][1][6] = KeyAction::Single(Action::User(27)); // AML off
            keys[0][1][0] = rmk::k!(MouseBtn1);
            keys[0][1][1] = rmk::k!(MouseBtn2);
            #[cfg(feature = "ydx-port1")]
            { keys[0][4][6] = KeyAction::Single(Action::User(8));
              keys[0][5][6] = KeyAction::Single(Action::User(15)); }
            keys[5][3][6] = KeyAction::Single(Action::Key(KeyCode::Hid(HidKeyCode::A)));
            keys[6][1][6] = KeyAction::Single(Action::User(30)); // gesture threshold 80
            Self {
                data: KeymapData::new(keys),
                behavior: BehaviorConfig::default(),
                positions: PositionalConfig::default(),
            }
        }

        fn keymap(&mut self) -> KeyMap<'_> {
            block_on(KeyMap::new(
                &mut self.data,
                &mut self.behavior,
                &self.positions,
            ))
        }
    }

    async fn motion<const N: usize>(
        controller: &mut PointingModeController<'_, N>,
        id: u8,
        x: i16,
        y: i16,
    ) {
        controller
            .process(PointingModeControllerProcessorEventEnum::Pointing(
                PointingEvent {
                    device_id: id,
                    axes: [
                        AxisEvent {
                            typ: AxisValType::Rel,
                            axis: Axis::X,
                            value: x,
                        },
                        AxisEvent {
                            typ: AxisValType::Rel,
                            axis: Axis::Y,
                            value: y,
                        },
                        AxisEvent {
                            typ: AxisValType::Rel,
                            axis: Axis::Z,
                            value: 0,
                        },
                    ],
                },
            ))
            .await;
    }

    fn mouse() -> (i16, i16, i16, i16) {
        let Report::MouseReport(report) = USB_REPORT_CHANNEL.try_receive().expect("mouse report")
        else {
            panic!("unexpected non-mouse report");
        };
        (report.x, report.y, report.wheel, report.pan)
    }

    fn no_report() {
        assert!(
            USB_REPORT_CHANNEL.try_receive().is_err(),
            "unexpected HID output"
        );
    }

    // Exercise a real Vial setting change; no production tuning logic is copied.
    struct Request {
        bytes: [u8; 32],
        offset: usize,
    }
    impl ErrorType for Request {
        type Error = Infallible;
    }
    impl Read for Request {
        async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Infallible> {
            let count = buf.len().min(self.bytes.len() - self.offset);
            buf[..count].copy_from_slice(&self.bytes[self.offset..self.offset + count]);
            self.offset += count;
            Ok(count)
        }
    }
    #[derive(Default)]
    struct Reply(Vec<u8>);
    impl ErrorType for Reply {
        type Error = Infallible;
    }
    impl Write for Reply {
        async fn write(&mut self, bytes: &[u8]) -> Result<usize, Infallible> {
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        async fn flush(&mut self) -> Result<(), Infallible> {
            Ok(())
        }
    }
    async fn cursor_setting<'a>(keymap: &'a KeyMap<'a>, user: u8) {
        setting(keymap, 0, user).await;
    }
    async fn setting<'a>(keymap: &'a KeyMap<'a>, layer: u8, user: u8) {
        let service = HostService::new(keymap, &RmkConfig::default());
        let mut request = Request {
            bytes: [0; 32],
            offset: 0,
        };
        request.bytes[..6].copy_from_slice(&[5, layer, 0, 6, 0x7e, user]);
        let mut reply = Reply::default();
        select(
            service.run_session(&mut request, &mut reply),
            rmk::test_support::drain_flash_channel(),
        )
        .await;
        assert_eq!(&reply.0[..6], &request.bytes[..6]);
        assert_eq!(
            keymap.action_at_pos(layer as usize, 0, 6),
            KeyAction::Single(Action::User(user))
        );
    }

    #[test]
    fn expanded_combo_slots_are_reported_and_all_round_trip_over_vial() {
        assert_eq!(rmk::types::constants::COMBO_MAX_NUM, 32);
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        block_on(async {
            let service = HostService::new(&keymap, &RmkConfig::default());
            async fn command(service: &HostService<'_>, bytes: &[u8]) -> Vec<u8> {
                let mut request = Request { bytes: [0;32], offset:0 };
                request.bytes[..bytes.len()].copy_from_slice(bytes);
                let mut reply = Reply::default();
                select(service.run_session(&mut request, &mut reply), rmk::test_support::drain_flash_channel()).await;
                reply.0
            }
            let counts = command(&service, &[0xfe,0x0d,0]).await;
            assert_eq!(counts[1],32);
            for slot in 0..32u8 {
                let result = command(&service, &[0xfe,0x0d,4,slot,4,0,5,0,0,0,0,0,40+slot,0]).await;
                assert_eq!(result[0],0);
            }
            for slot in 0..32u8 {
                let result = command(&service, &[0xfe,0x0d,3,slot]).await;
                assert_eq!(&result[..11], &[0,4,0,5,0,0,0,0,0,40+slot,0]);
            }
        });
    }

    #[test]
    fn both_ports_output_once_and_unknown_ids_are_ignored() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            for id in [0, 1] {
                motion(&mut controller, id, 10, -15).await;
                assert_eq!(mouse(), (-2, 3, 0, 0));
                no_report();
            }
            for id in [2, 255] {
                motion(&mut controller, id, 100, 100).await;
            }
            no_report();
        });
    }

    #[test]
    fn cursor_fractions_do_not_transfer_between_ports() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            motion(&mut controller, 0, 4, 0).await;
            motion(&mut controller, 1, 1, 0).await;
            no_report();
            motion(&mut controller, 0, 1, 0).await;
            assert_eq!(mouse(), (-1, 0, 0, 0));
            motion(&mut controller, 1, 4, 0).await;
            assert_eq!(mouse(), (-1, 0, 0, 0));
            no_report();
        });
    }

    #[test]
    fn scroll_fractions_are_independent_and_mode_changes_reach_both_ports() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut keyboard = Keyboard::new(&keymap);
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            keyboard.process_inner(KeyboardEvent::key(0, 0, true)).await;
            assert_eq!(keymap.active_layer(), 3);
            USB_REPORT_CHANNEL.clear();
            // Feed <=10 counts/poll (1.0x scroll precision plateau) to verify exact remainders.
            motion(&mut controller, 0, 0, 10).await;
            motion(&mut controller, 0, 0, 9).await;
            motion(&mut controller, 1, 0, 1).await;
            no_report();
            motion(&mut controller, 0, 0, 1).await;
            assert_eq!(mouse(), (0, 0, -1, 0));
            motion(&mut controller, 1, 0, 10).await;
            motion(&mut controller, 1, 0, 9).await;
            assert_eq!(mouse(), (0, 0, -1, 0));
            keyboard
                .process_inner(KeyboardEvent::key(0, 0, false))
                .await;
            assert_eq!(keymap.active_layer(), 0);
            USB_REPORT_CHANNEL.clear();
            for id in [0, 1] {
                motion(&mut controller, id, 5, 0).await;
                assert_eq!(mouse(), (-1, 0, 0, 0));
            }
            no_report();
        });
    }

    #[test]
    fn vial_scroll_direction_flips_each_axis_on_both_ports_only_in_scroll_mode() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut keyboard = Keyboard::new(&keymap);
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            keyboard.process_inner(KeyboardEvent::key(0, 0, true)).await;
            USB_REPORT_CHANNEL.clear();
            for (user, wheel, pan) in [(28,-1,1),(29,-1,-1),(30,1,1),(31,1,-1)] {
                setting(&keymap, 4, user).await;
                for port in [0,1] {
                    motion(&mut controller, port, 0, 10).await;
                    motion(&mut controller, port, 0, 10).await;
                    assert_eq!(mouse(), (0,0,wheel,0));
                    Timer::after(Duration::from_millis(400)).await;
                    motion(&mut controller, port, 10, 0).await;
                    motion(&mut controller, port, 10, 0).await;
                    assert_eq!(mouse(), (0,0,0,pan));
                    Timer::after(Duration::from_millis(400)).await;
                }
            }
            keyboard.process_inner(KeyboardEvent::key(0,0,false)).await;
            USB_REPORT_CHANNEL.clear();
            motion(&mut controller, 0, 5, 0).await;
            assert_eq!(mouse(), (-1,0,0,0));
        });
    }

    #[test]
    #[cfg(not(feature = "ydx-port1"))]
    fn a_vial_gain_change_discards_old_fractions_on_both_ports() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            for id in [0, 1] {
                motion(&mut controller, id, 4, 0).await;
            }
            no_report();
            cursor_setting(&keymap, 9).await; // cursor 2/5
            for id in [0, 1] {
                motion(&mut controller, id, 1, 0).await;
            }
            no_report();
            for id in [0, 1] {
                motion(&mut controller, id, 2, 0).await;
                assert_eq!(mouse(), (-1, 0, 0, 0));
            }
            no_report();
        });
    }

    #[test]
    #[cfg(feature = "ydx-port1")]
    fn ydx_wire_report_preserves_native_axes_through_real_hid_output() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            let report=crate::ydx_wire::decode(&[7,0,1,0,10,241,0]).unwrap();
            let (x,y)=report.controller_axes();
            motion(&mut controller,1,x,y).await;
            assert_eq!(mouse(),(2,-3,0,0));
            no_report();
        });
    }

    #[test]
    #[cfg(feature = "ydx-port1")]
    fn trackpoint_vial_gain_keeps_ball_gain_and_its_pending_fraction() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            motion(&mut controller, 0, 4, 0).await;
            motion(&mut controller, 1, 4, 0).await;
            no_report();
            trackpoint_setting(&keymap, 4, 13).await; // YDX 8/5, PAW remains 1/5
            motion(&mut controller, 1, 1, 0).await;
            assert_eq!(mouse(), (-1, 0, 0, 0)); // no stale YDX fraction
            motion(&mut controller, 0, 1, 0).await;
            assert_eq!(mouse(), (-1, 0, 0, 0)); // PAW fraction survived
            cursor_setting(&keymap, 9).await; // PAW 2/5, YDX stays 8/5
            motion(&mut controller, 0, 5, 0).await;
            assert_eq!(mouse(), (-2, 0, 0, 0));
            motion(&mut controller, 1, 5, 0).await;
            assert_eq!(mouse(), (-8, 0, 0, 0));
            no_report();
        });
    }

    #[test]
    #[cfg(feature = "ydx-port1")]
    fn trackpoint_scroll_can_be_disabled_without_disabling_ball_scroll() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut keyboard = Keyboard::new(&keymap);
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            keyboard.process_inner(KeyboardEvent::key(0, 0, true)).await;
            USB_REPORT_CHANNEL.clear();
            trackpoint_setting(&keymap, 5, 14).await;
            motion(&mut controller, 1, 120, 120).await;
            no_report();
            motion(&mut controller, 0, 0, 10).await;
            motion(&mut controller, 0, 0, 10).await;
            assert_eq!(mouse(), (0, 0, -1, 0));
            trackpoint_setting(&keymap, 5, 18).await; // YDX divisor 80, PAW divisor 20
            for _ in 0..8 {
                motion(&mut controller, 1, 0, 10).await;
            }
            assert_eq!(mouse(), (0, 0, -1, 0));
            motion(&mut controller, 0, 0, 10).await;
            motion(&mut controller, 0, 0, 10).await;
            assert_eq!(mouse(), (0, 0, -1, 0));
            no_report();
        });
    }

    #[test]
    #[cfg(feature = "ydx-port1")]
    fn trackpoint_blank_settings_use_defaults_without_rewriting_saved_values() {
        let mut fixture = Fixture::new();
        fixture.data = KeymapData::new([[[KeyAction::No; 7]; 8]; 9]);
        let keymap = fixture.keymap();
        assert_eq!(crate::tuning::read_device(&keymap, 1), crate::tuning_values::Tuning::default());
        assert_eq!(keymap.action_at_pos(0, 4, 6), KeyAction::No);
        assert_eq!(keymap.action_at_pos(0, 5, 6), KeyAction::No);
    }

    #[cfg(feature = "ydx-port1")]
    async fn trackpoint_setting<'a>(keymap: &'a KeyMap<'a>, row: u8, user: u8) {
        let service = HostService::new(keymap, &RmkConfig::default());
        let mut request = Request {
            bytes: [0; 32],
            offset: 0,
        };
        request.bytes[..6].copy_from_slice(&[5, 0, row, 6, 0x7e, user]);
        let mut reply = Reply::default();
        select(
            service.run_session(&mut request, &mut reply),
            rmk::test_support::drain_flash_channel(),
        )
        .await;
        assert_eq!(&reply.0[..6], &request.bytes[..6]);
        assert_eq!(
            keymap.action_at_pos(0, row, 6),
            KeyAction::Single(Action::User(user))
        );
    }

    #[test]
    fn single_sensor_configuration_preserves_port_zero_and_rejects_port_one() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut controller = PointingModeController::<1>::new(&keymap);
        block_on(async {
            motion(&mut controller, 1, 100, 100).await;
            no_report();
            motion(&mut controller, 0, 5, -10).await;
            assert_eq!(mouse(), (-1, 2, 0, 0));
            no_report();
        });
    }

    #[test]
    fn either_port_can_fire_the_shared_gesture_but_only_once_per_hold() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut keyboard = Keyboard::new(&keymap);
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            for first in [1, 0] {
                keyboard.process_inner(KeyboardEvent::key(0, 1, true)).await;
                USB_REPORT_CHANNEL.clear();
                motion(&mut controller, first, 80, 0).await;
                motion(&mut controller, 1 - first, 80, 0).await;
                // The real keyboard task consumes the shortcut queue and emits HID.
                select(keyboard.run(), Timer::after(Duration::from_millis(50))).await;
                let mut presses = 0;
                let mut releases = 0;
                while let Ok(report) = USB_REPORT_CHANNEL.try_receive() {
                    let Report::KeyboardReport(report) = report else {
                        panic!("gesture leaked cursor output");
                    };
                    if report.keycodes.contains(&(HidKeyCode::A as u8)) {
                        presses += 1;
                    }
                    if report.keycodes.iter().all(|key| *key == 0) {
                        releases += 1;
                    }
                }
                assert_eq!((presses, releases), (1, 1));
                keyboard
                    .process_inner(KeyboardEvent::key(0, 1, false))
                    .await;
            }
        });
    }

    #[test]
    fn gesture_suppression_clears_scroll_state_and_blocks_trailing_motion() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut keyboard = Keyboard::new(&keymap);
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            // Enter Scroll mode (layer 3) and accumulate 19/20 scroll counts.
            keyboard.process_inner(KeyboardEvent::key(0, 0, true)).await;
            assert_eq!(keymap.active_layer(), 3);
            USB_REPORT_CHANNEL.clear();
            motion(&mut controller, 0, 0, 10).await;
            motion(&mut controller, 0, 0, 9).await;
            no_report();

            // Hold gesture trigger and flick: consumes motion and calls reset_state().
            keyboard.process_inner(KeyboardEvent::key(0, 1, true)).await;
            motion(&mut controller, 0, 80, 0).await;
            // Release trigger and immediately feed trailing flick motion: must be suppressed.
            keyboard.process_inner(KeyboardEvent::key(0, 1, false)).await;
            motion(&mut controller, 0, 0, 20).await;
            no_report();

            // Drain the queued gesture shortcut and confirm no mouse report leaked.
            select(keyboard.run(), Timer::after(Duration::from_millis(50))).await;
            let mut saw_press = false;
            while let Ok(report) = USB_REPORT_CHANNEL.try_receive() {
                let Report::KeyboardReport(report) = report else {
                    panic!("post-gesture trailing motion leaked mouse output");
                };
                if report.keycodes.contains(&(HidKeyCode::A as u8)) {
                    saw_press = true;
                }
            }
            assert!(saw_press, "expected gesture shortcut key press");

            // After the post-gesture suppression window expires, the old 19-count scroll
            // remainder must be gone: +1 stays silent, and +19 more emits one wheel tick.
            Timer::after(Duration::from_millis(500)).await;
            motion(&mut controller, 0, 0, 1).await;
            no_report();
            motion(&mut controller, 0, 0, 10).await;
            motion(&mut controller, 0, 0, 9).await;
            assert_eq!(mouse(), (0, 0, -1, 0));
            no_report();

            keyboard.process_inner(KeyboardEvent::key(0, 0, false)).await;
        });
    }
    #[test]
    fn p8_keys_emit_paired_keyboard_and_media_reports() {
        let mut fixture=Fixture::new(); let keymap=fixture.keymap(); let mut keyboard=Keyboard::new(&keymap);
        block_on(async {
            for (code,expected) in [(0xa9,0xe9),(0xaa,0xea),(0x52,0x52),(0x014f,0x4f)] {
                assert!(rmk::input_device::pointing::trackpad::queue_key(code));
                select(keyboard.run(),Timer::after_millis(35)).await;
                let press=USB_REPORT_CHANNEL.try_receive().unwrap();
                let release=USB_REPORT_CHANNEL.try_receive().unwrap();
                match (press,release) {
                    (Report::MediaKeyboardReport(p),Report::MediaKeyboardReport(r)) => {assert_eq!({p.usage_id},expected);assert_eq!({r.usage_id},0);},
                    (Report::KeyboardReport(p),Report::KeyboardReport(r)) => {assert!(p.keycodes.contains(&(expected as u8)));assert_eq!(p.modifier,if code==0x014f{1}else{0});assert_eq!(r.keycodes,[0;6]);assert_eq!(r.modifier,0);},
                    _=>panic!("wrong paired report type"),
                }
                no_report();
            }
        });
    }
    #[test]
    fn p8_pending_keys_are_cancelled_on_setting_change_and_usb_reconnect() {
        let mut fixture=Fixture::new();let keymap=fixture.keymap();let mut keyboard=Keyboard::new(&keymap);
        block_on(async {
            for reconnect in [false,true] {
                assert!(rmk::input_device::pointing::trackpad::queue_key(0xa9));
                if reconnect {rmk::state::set_usb_state(UsbState::Disabled);rmk::state::set_usb_state(UsbState::Configured);USB_REPORT_CHANNEL.clear();} else {rmk::input_device::pointing::trackpad::changed();}
                select(keyboard.run(),Timer::after_millis(35)).await;no_report();
            }
            for code in [0,0x5221,0x7700,0x7c00,0xd1] {assert!(!rmk::input_device::pointing::trackpad::queue_key(code));}
        });
    }
    #[test]
    fn p8_clicks_pair_edges_preserve_held_buttons_and_never_repeat_motion() {
        let mut fixture=Fixture::new();let keymap=fixture.keymap();let mut keyboard=Keyboard::new(&keymap);
        block_on(async {
            for (button,mask) in [(1,1),(2,2)] {
                assert!(rmk::input_device::pointing::trackpad::queue_click(button));
                select(keyboard.run(),Timer::after_millis(35)).await;
                for expected in [mask,0] {
                    let Report::MouseReport(r)=USB_REPORT_CHANNEL.try_receive().unwrap() else {panic!("not mouse");};
                    assert_eq!(r.buttons,expected);assert_eq!((r.x,r.y,r.wheel,r.pan),(0,0,0,0));
                }
                no_report();
            }
            keyboard.process_inner(KeyboardEvent::key(1,0,true)).await;
            USB_REPORT_CHANNEL.clear();
            assert!(rmk::input_device::pointing::trackpad::queue_click(2));
            select(keyboard.run(),Timer::after_millis(35)).await;
            for expected in [3,1] {let Report::MouseReport(r)=USB_REPORT_CHANNEL.try_receive().unwrap() else {panic!("not mouse");};assert_eq!(r.buttons,expected);}
            assert!(rmk::input_device::pointing::trackpad::queue_click(1));
            select(keyboard.run(),Timer::after_millis(35)).await;no_report();
            keyboard.process_inner(KeyboardEvent::key(1,0,false)).await;
            let Report::MouseReport(r)=USB_REPORT_CHANNEL.try_receive().unwrap() else {panic!("not mouse");};assert_eq!(r.buttons,0);
        });
    }
    #[test]
    fn p8_click_queue_is_cancelled_and_pressed_click_always_releases() {
        let mut fixture=Fixture::new();let keymap=fixture.keymap();let mut keyboard=Keyboard::new(&keymap);
        block_on(async {
            assert!(!rmk::input_device::pointing::trackpad::queue_click(3));
            for reconnect in [false,true] {
                assert!(rmk::input_device::pointing::trackpad::queue_click(2));
                if reconnect {rmk::state::set_usb_state(UsbState::Disabled);rmk::state::set_usb_state(UsbState::Configured);USB_REPORT_CHANNEL.clear();} else {rmk::input_device::pointing::trackpad::changed();}
                select(keyboard.run(),Timer::after_millis(35)).await;no_report();
            }
            assert!(rmk::input_device::pointing::trackpad::queue_click(1));
            select(keyboard.run(),async {
                let Report::MouseReport(r)=USB_REPORT_CHANNEL.receive().await else {panic!("not mouse");};assert_eq!(r.buttons,1);
                rmk::input_device::pointing::trackpad::changed();
                let Report::MouseReport(r)=USB_REPORT_CHANNEL.receive().await else {panic!("not mouse");};assert_eq!(r.buttons,0);
            }).await;
        });
    }
    #[test]
    fn p8_two_finger_scroll_emits_wheel_pan_without_cursor_or_lift_click() {
        use rmk::input_device::pointing::{PointingProcessor,PointingProcessorConfig,PointingProcessorProcessorEventEnum,PointingMode,ScrollConfig};
        let mut fixture=Fixture::new();let keymap=fixture.keymap();let mut keyboard=Keyboard::new(&keymap);
        block_on(keyboard.process_inner(KeyboardEvent::key(1,0,true)));USB_REPORT_CHANNEL.clear();
        let mut processor=PointingProcessor::new(&keymap,PointingProcessorConfig{device_id:1,..Default::default()});
        processor.set_pointing_mode(PointingMode::Scroll(ScrollConfig{multiplier_x:1,divisor_x:1,multiplier_y:1,divisor_y:1,invert_x:false,invert_y:false,..Default::default()}));
        let mut scroll=super::p8_scroll::Scroll::default();let mut tap=super::p8_tap::Taps::default();tap.restart(true);
        let frame=|delta:u16,count:u8|{
            let mut raw=[0;36];for i in 0..3{raw[16+i*8..20+i*8].fill(255);}
            raw[14]=count;raw[15]=3;
            for i in 0..usize::from(count){raw[16+i*8..18+i*8].copy_from_slice(&(100+delta).to_le_bytes());raw[18+i*8..20+i*8].copy_from_slice(&(300+i as u16*500+delta).to_le_bytes());}raw
        };
        let first=frame(0,2);tap.update(&first,10,768,2304);assert_eq!(scroll.update(&first,768,2304,[48;2],[false,true]),[0;2]);
        let moved=frame(48,2);assert_eq!(tap.update(&moved,60,768,2304),None);
        let out=scroll.update(&moved,768,2304,[48;2],[false,true]);assert_eq!(out,[1,1]);tap.reject_click();
        block_on(async {
            processor.process(PointingProcessorProcessorEventEnum::Pointing(PointingEvent{device_id:1,axes:[AxisEvent{typ:AxisValType::Rel,axis:Axis::X,value:out[0]},AxisEvent{typ:AxisValType::Rel,axis:Axis::Y,value:out[1]},AxisEvent{typ:AxisValType::Rel,axis:Axis::Z,value:0}]})).await;
        });
        let Report::MouseReport(report)=USB_REPORT_CHANNEL.try_receive().unwrap() else {panic!("not mouse");};
        assert_eq!((report.x,report.y,report.wheel,report.pan,report.buttons),(0,0,-1,1,1));
        let merged=frame(48,1);
        assert_eq!(tap.update(&merged,80,768,2304),None);assert!(tap.suppress_cursor());
        assert_eq!(scroll.update(&merged,768,2304,[48;2],[false,true]),[0;2]);
        let mut moved_merged=frame(96,1);
        moved_merged[2..4].copy_from_slice(&48i16.to_le_bytes());
        let out=scroll.update(&moved_merged,768,2304,[48;2],[false,true]);
        assert!(scroll.active());assert_eq!(out,[0,1]);
        block_on(processor.process(PointingProcessorProcessorEventEnum::Pointing(PointingEvent{device_id:1,axes:[AxisEvent{typ:AxisValType::Rel,axis:Axis::X,value:out[0]},AxisEvent{typ:AxisValType::Rel,axis:Axis::Y,value:out[1]},AxisEvent{typ:AxisValType::Rel,axis:Axis::Z,value:0}]})));
        let Report::MouseReport(report)=USB_REPORT_CHANNEL.try_receive().unwrap() else {panic!("not mouse");};
        assert_eq!((report.x,report.y,report.wheel,report.pan,report.buttons),(0,0,-1,0,1));
        assert_eq!(tap.update(&frame(48,0),100,768,2304),None);assert!(!tap.suppress_cursor());no_report();
    }
    #[test]
    fn p8_apply_ack_reports_sensor_values_not_merely_keymap_echo() {
        let mut fixture=Fixture::new();let keymap=fixture.keymap();
        block_on(async {
            let values=super::p8_settings::DEFAULT_CODES;
            rmk::input_device::pointing::trackpad::status(2,values);
            let service=HostService::new(&keymap,&RmkConfig::default());
            let mut request=Request{bytes:[0;32],offset:0};request.bytes[..4].copy_from_slice(&[8,0x43,0x50,1]);
            let mut reply=Reply::default();
            select(service.run_session(&mut request,&mut reply),rmk::test_support::drain_flash_channel()).await;
            assert_eq!(&reply.0[..6],&[8,0x43,0x50,1,2,9]);
            for i in 0..9 {assert_eq!(&reply.0[8+i*2..10+i*2],&values[i].to_be_bytes());}
        });
    }

    #[test]
    fn cursor_velocity_acceleration_ramps_fast_flicks_over_vial_base_gain() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            // Fine aiming at Vial 1/5 gain stays exact 1.0x.
            motion(&mut controller, 0, 5, 0).await;
            assert_eq!(mouse(), (-1, 0, 0, 0));
            // Fast flick hits 2.125x cap: 80 * 1 * 136 / 320 = 34.
            motion(&mut controller, 0, 80, 0).await;
            assert_eq!(mouse(), (-34, 0, 0, 0));
            // Raising Vial base sensitivity to 4/5 (User11) scales the curve proportionally.
            cursor_setting(&keymap, 11).await;
            motion(&mut controller, 0, 80, 0).await;
            assert_eq!(mouse(), (-136, 0, 0, 0));
            no_report();
        });
    }

    #[test]
    fn layer_3_scroll_axis_lock_suppresses_minor_cross_axis_drift() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut keyboard = Keyboard::new(&keymap);
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            keyboard.process_inner(KeyboardEvent::key(0, 0, true)).await;
            assert_eq!(keymap.active_layer(), 3);
            USB_REPORT_CHANNEL.clear();
            // 20 frames of (1, 5) total 20 counts of minor X drift across 100 counts of Y;
            // axis lock must emit 5 clean vertical wheel ticks with zero horizontal pan.
            for _ in 0..5 {
                for _ in 0..4 {
                    motion(&mut controller, 0, 1, 5).await;
                }
                assert_eq!(mouse(), (0, 0, -1, 0));
            }
            no_report();
        });
    }

    #[test]
    fn layer_7_sniper_mode_divides_linear_cursor_motion_and_restores_cursor() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut keyboard = Keyboard::new(&keymap);
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            keyboard.process_inner(KeyboardEvent::key(0, 2, true)).await;
            assert_eq!(keymap.active_layer(), 7);
            USB_REPORT_CHANNEL.clear();
            // At Vial 1/5 gain and Sniper divisor 3: three 5-count ticks emit 1 cursor step.
            motion(&mut controller, 0, 5, 0).await;
            motion(&mut controller, 0, 5, 0).await;
            no_report();
            motion(&mut controller, 0, 5, 0).await;
            assert_eq!(mouse(), (-1, 0, 0, 0));
            // Sniper stays strictly linear (no fast-flick boost): 75 * (1/5) / 3 = 5.
            motion(&mut controller, 0, 75, 0).await;
            assert_eq!(mouse(), (-5, 0, 0, 0));
            // Leave a fractional Sniper remainder, then exit Layer 7 -> must not leak into Cursor.
            motion(&mut controller, 0, 10, 0).await;
            no_report();
            keyboard.process_inner(KeyboardEvent::key(0, 2, false)).await;
            assert_eq!(keymap.active_layer(), 0);
            USB_REPORT_CHANNEL.clear();
            motion(&mut controller, 0, 5, 0).await;
            assert_eq!(mouse(), (-1, 0, 0, 0));
            no_report();
        });
    }

    #[test]
    fn layer_8_caret_mode_emits_arrow_keys_matching_cursor_orientation() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut keyboard = Keyboard::new(&keymap);
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            keyboard.process_inner(KeyboardEvent::key(0, 3, true)).await;
            assert_eq!(keymap.active_layer(), 8);
            // With CARET_THRESHOLD = 40, a 25-count nudge stays below threshold (previously 20).
            USB_REPORT_CHANNEL.clear();
            motion(&mut controller, 0, 0, 25).await;
            select(keyboard.run(), Timer::after(Duration::from_millis(20))).await;
            no_report();
            motion(&mut controller, 0, 0, -25).await;
            no_report();
            // Use 41 then -42 on each axis so the +1 remainder left by the first tap
            // (41 - 40 = +1) is exceeded in the opposite direction (+1 - 42 = -41, |-41| > 40).
            for (dx, dy, expected) in [
                (0, 41, HidKeyCode::Up),
                (0, -42, HidKeyCode::Down),
                (41, 0, HidKeyCode::Left),
                (-42, 0, HidKeyCode::Right),
            ] {
                USB_REPORT_CHANNEL.clear();
                motion(&mut controller, 0, dx, dy).await;
                let mut reports = Vec::new();
                while let Ok(report) = USB_REPORT_CHANNEL.try_receive() {
                    reports.push(report);
                }
                if reports.is_empty() {
                    select(keyboard.run(), Timer::after(Duration::from_millis(50))).await;
                    while let Ok(report) = USB_REPORT_CHANNEL.try_receive() {
                        reports.push(report);
                    }
                }
                let mut saw_press = false;
                let mut saw_release = false;
                for report in reports {
                    let Report::KeyboardReport(report) = report else {
                        panic!("caret mode leaked non-keyboard report");
                    };
                    if report.keycodes.contains(&(expected as u8)) {
                        saw_press = true;
                    } else if report.keycodes.iter().all(|key| *key == 0) {
                        saw_release = true;
                    }
                }
                assert!(saw_press && saw_release, "missing caret tap for {expected:?}");
            }
            keyboard.process_inner(KeyboardEvent::key(0, 3, false)).await;
            assert_eq!(keymap.active_layer(), 0);
            USB_REPORT_CHANNEL.clear();
            motion(&mut controller, 0, 5, 0).await;
            assert_eq!(mouse(), (-1, 0, 0, 0));
            no_report();
        });
    }

    #[test]
    fn pointing_motion_resolves_pending_scroll_layer_hold_immediately() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut keyboard = Keyboard::new(&keymap);
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            // Press LT(3, I) at (0, 4): Layer 3 is pending until hold_timeout (200ms) or ball motion.
            keyboard.process_inner(KeyboardEvent::key(0, 4, true)).await;
            assert_eq!(keymap.active_layer(), 0);
            assert!(rmk::keyboard::has_pending_pointing_hold());
            USB_REPORT_CHANNEL.clear();

            // Minor bump (< 8 raw counts) is suppressed without cursor jump or hold wake.
            motion(&mut controller, 0, 3, 2).await;
            no_report();
            assert_eq!(keymap.active_layer(), 0);

            // Reaching >= 8 cumulative raw counts signals instant hold wake, still without cursor jump.
            motion(&mut controller, 0, 0, 4).await;
            no_report();
            select(keyboard.run(), Timer::after(Duration::from_millis(20))).await;
            assert_eq!(keymap.active_layer(), 3);
            assert!(!rmk::keyboard::has_pending_pointing_hold());

            // Subsequent ball motion immediately emits scroll wheel ticks (Layer 3), not cursor motion.
            motion(&mut controller, 0, 0, 10).await;
            motion(&mut controller, 0, 0, 10).await;
            assert_eq!(mouse(), (0, 0, -1, 0));

            // Releasing LT(3, I) exits Layer 3 without typing 'I'.
            keyboard.process_inner(KeyboardEvent::key(0, 4, false)).await;
            assert_eq!(keymap.active_layer(), 0);
            no_report();
        });
    }

    #[test]
    fn pending_hold_travel_resets_across_separate_taps() {
        let mut fixture = Fixture::new();
        let keymap = fixture.keymap();
        let mut keyboard = Keyboard::new(&keymap);
        let mut controller = PointingModeController::<2>::new(&keymap);
        block_on(async {
            // Tap 1 of LT(3, I) at (0, 4): accumulate 5 counts of incidental jitter (< 8).
            keyboard.process_inner(KeyboardEvent::key(0, 4, true)).await;
            assert!(rmk::keyboard::has_pending_pointing_hold());
            let gen1 = rmk::keyboard::pending_pointing_hold_generation();
            USB_REPORT_CHANNEL.clear();
            motion(&mut controller, 0, 5, 0).await;
            no_report();
            assert_eq!(keymap.active_layer(), 0);

            // Release LT(3, I) as a normal tap (no LayerChangeEvent and no ball motion while released).
            keyboard.process_inner(KeyboardEvent::key(0, 4, false)).await;
            assert!(!rmk::keyboard::has_pending_pointing_hold());
            USB_REPORT_CHANNEL.clear();
            Timer::after(Duration::from_millis(200)).await;

            // Tap 2 of LT(3, I): generation must advance and reset pending_hold_travel to 0,
            // so 4 counts of jitter (which would sum to 5 + 4 = 9 >= 8 if leaked) must NOT wake hold.
            keyboard.process_inner(KeyboardEvent::key(0, 4, true)).await;
            assert!(rmk::keyboard::has_pending_pointing_hold());
            assert_ne!(rmk::keyboard::pending_pointing_hold_generation(), gen1);
            motion(&mut controller, 0, 4, 0).await;
            no_report();
            select(keyboard.run(), Timer::after(Duration::from_millis(20))).await;
            assert_eq!(
                keymap.active_layer(),
                0,
                "residual jitter from prior tap must not trigger hold on next tap"
            );
            assert!(rmk::keyboard::has_pending_pointing_hold());

            // 4 more counts within the same hold reaches 4 + 4 = 8 and resolves to Layer 3.
            motion(&mut controller, 0, 4, 0).await;
            select(keyboard.run(), Timer::after(Duration::from_millis(20))).await;
            assert_eq!(keymap.active_layer(), 3);
            assert!(!rmk::keyboard::has_pending_pointing_hold());

            keyboard.process_inner(KeyboardEvent::key(0, 4, false)).await;
            assert_eq!(keymap.active_layer(), 0);
        });
    }

}
