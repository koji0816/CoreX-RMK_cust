use rmk::event::{Axis, EventSubscriber, LayerChangeEvent, PointingEvent, PointingProcessorEvent};
use rmk::input_device::pointing::{
    CaretConfig, CursorConfig, PointingMode, PointingProcessor, PointingProcessorConfig,
    PointingProcessorProcessorEventEnum, ScrollConfig, SniperConfig, gesture,
};
use rmk::keymap::KeyMap;
use rmk::macros::processor;
use rmk::processor::{PollingProcessor, Processor};
use rmk::types::keycode::HidKeyCode;

const SCROLL_LAYER: u8 = 3;
const SNIPER_LAYER: u8 = 7;
const CARET_LAYER: u8 = 8;
const SNIPER_DIVISOR: u8 = 3;
const CARET_THRESHOLD: i16 = 40;
const POINTING_HOLD_WAKE_THRESHOLD: u16 = 8;

fn mode_for_layer(layer: u8, scroll_divisor: u8, invert_x: bool, invert_y: bool) -> PointingMode {
    match layer {
        SCROLL_LAYER => PointingMode::Scroll(
            ScrollConfig {
                multiplier_x: 1,
                divisor_x: scroll_divisor,
                multiplier_y: 1,
                divisor_y: scroll_divisor,
                invert_x,
                invert_y,
                ..Default::default()
            }
            .with_axis_lock(true),
        ),
        SNIPER_LAYER => PointingMode::Sniper(SniperConfig {
            multiplier: 1,
            divisor: SNIPER_DIVISOR,
            invert_x: false,
            invert_y: false,
        }),
        CARET_LAYER => PointingMode::Caret(CaretConfig {
            disable_x: false,
            disable_y: false,
            invert_x: true,
            invert_y: true,
            threshold: CARET_THRESHOLD,
            keycode_up: HidKeyCode::Up,
            keycode_down: HidKeyCode::Down,
            keycode_left: HidKeyCode::Left,
            keycode_right: HidKeyCode::Right,
        }),
        _ => PointingMode::Cursor(CursorConfig::default()),
    }
}

#[processor(subscribe=[LayerChangeEvent, PointingEvent])]
pub struct PointingModeController<'a, const N: usize> {
    keymap: &'a KeyMap<'a>,
    #[cfg(feature="left-modules")]
    remote: crate::left_modules::Remote<'a>,
    outputs: [PointingProcessor<'a>; N],
    last: [Option<PointingMode>; N],
    aml_enabled: bool,
    scales: [crate::paw_wire::Scale; N],
    cursor_gain: [i32; N],
    pending_hold_travel: u16,
    pending_hold_gen: u32,
}

impl<const N: usize> PollingProcessor for PointingModeController<'_, N> {
    fn interval(&self) -> embassy_time::Duration {
        embassy_time::Duration::MAX
    }
    async fn update(&mut self) {
        self.refresh().await;
    }

    // RMK's registration uses this entry point; there is no periodic timer.
    async fn polling_loop(&mut self) -> ! {
        use rmk::embassy_futures::select::{Either, select};
        let mut events = Self::subscriber();
        self.refresh().await;
        loop {
            match select(rmk::keymap::wait_for_keymap_change(), events.next_event()).await {
                Either::First(()) => {
                    #[cfg(feature="left-modules")]
                    self.remote.sync();
                    gesture::cancel();
                    self.pending_hold_travel = 0;
                    self.refresh().await;
                }
                Either::Second(event) => self.process(event).await,
            }
        }
    }
}
impl<'a, const N: usize> PointingModeController<'a, N> {
    pub fn new(keymap: &'a KeyMap<'a>) -> Self {
        // Device 255 is RMK's wildcard, not a physical sensor ID.
        assert!(N > 0 && N <= 255);
        gesture::configure(crate::gesture_config::CONFIG);
        // The generated startup restores the stored keymap before this constructor.
        // Apply persisted OFF before the pointing tasks can emit motion.
        let aml_enabled = crate::tuning::aml_enabled(keymap);
        rmk::set_auto_mouse_layer_enabled(aml_enabled);
        log::info!(
            "Vial AML {} (layer 0 setting)",
            if aml_enabled { "ON" } else { "OFF" }
        );
        Self {
            keymap,
            #[cfg(feature="left-modules")]
            remote: crate::left_modules::Remote::new(keymap),
            outputs: core::array::from_fn(|device_id| {
                PointingProcessor::new(
                    keymap,
                    PointingProcessorConfig {
                        device_id: device_id as u8,
                        ..Default::default()
                    },
                )
            }),
            last: [None; N],
            aml_enabled,
            scales: core::array::from_fn(|_| Default::default()),
            cursor_gain: [0; N],
            pending_hold_travel: 0,
            pending_hold_gen: rmk::keyboard::pending_pointing_hold_generation(),
        }
    }
    fn reset_scales(&mut self) {
        for scale in &mut self.scales {
            scale.reset();
        }
    }
    fn sync_pending_hold(&mut self) {
        let generation = rmk::keyboard::pending_pointing_hold_generation();
        if self.pending_hold_gen != generation {
            self.pending_hold_gen = generation;
            self.pending_hold_travel = 0;
        }
        if !rmk::keyboard::has_pending_pointing_hold() {
            self.pending_hold_travel = 0;
        }
    }
    async fn refresh(&mut self) {
        self.sync_pending_hold();
        // Read the current layer, including a stored default layer at startup.
        #[cfg(feature="left-modules")]
        self.remote.refresh_mode();
        let layer = self.keymap.active_layer();
        let aml_enabled = crate::tuning::aml_enabled(self.keymap);
        if self.aml_enabled != aml_enabled {
            self.aml_enabled = aml_enabled;
            rmk::set_auto_mouse_layer_enabled(aml_enabled);
            log::info!(
                "Vial AML {} (layer 0 setting)",
                if aml_enabled { "ON" } else { "OFF" }
            );
        }
        let (invert_x, invert_y) = crate::tuning::scroll_inversion(self.keymap);
        for device_id in 0..N {
            let t = crate::tuning::read_device(self.keymap, device_id);
            if self.cursor_gain[device_id] != t.cursor {
                self.scales[device_id].reset();
                self.cursor_gain[device_id] = t.cursor;
            }
            let mode = mode_for_layer(layer, t.scroll, invert_x, invert_y);
            // Only apply actual changes: repeated mode events would discard remainders.
            if self.last[device_id].as_ref() != Some(&mode) {
                self.scales[device_id].reset();
                self.last[device_id] = Some(mode);
                self.outputs[device_id]
                    .on_pointing_processor_event(PointingProcessorEvent {
                        device_id: device_id as u8,
                        mode,
                    })
                    .await;
            }
        }
    }
    async fn on_layer_change_event(&mut self, _event: LayerChangeEvent) {
        self.refresh().await;
    }
    async fn on_pointing_event(&mut self, mut event: PointingEvent) {
        let device_id = usize::from(event.device_id);
        #[cfg(feature="left-modules")]
        if device_id >= 2 {
            self.remote.process(event).await;
            return;
        }
        if device_id >= N {
            return;
        }
        // All samples arrive as raw sensor counts. Decide both mode and gain
        // here, even when layer changes and motion were queued together.
        self.refresh().await;
        let raw_x = event
            .axes
            .iter()
            .find(|axis| matches!(axis.axis, Axis::X))
            .map_or(0, |axis| axis.value);
        let raw_y = event
            .axes
            .iter()
            .find(|axis| matches!(axis.axis, Axis::Y))
            .map_or(0, |axis| axis.value);
        let (gesture_x, gesture_y) = crate::paw_wire::gesture_motion(raw_x, raw_y);
        if gesture::consume_motion(self.keymap, gesture_x, gesture_y)
            || gesture::is_suppressing_motion()
        {
            self.pending_hold_travel = 0;
            self.reset_scales();
            for output in &mut self.outputs {
                output.reset_state();
            }
            return;
        }
        self.sync_pending_hold();
        if rmk::keyboard::has_pending_pointing_hold() {
            self.pending_hold_travel = self
                .pending_hold_travel
                .saturating_add(raw_x.unsigned_abs())
                .saturating_add(raw_y.unsigned_abs());
            if self.pending_hold_travel >= POINTING_HOLD_WAKE_THRESHOLD {
                self.pending_hold_travel = 0;
                rmk::keyboard::signal_pointing_hold_wake();
            }
            return;
        }
        self.pending_hold_travel = 0;
        match self.last[device_id] {
            Some(PointingMode::Scroll(_)) | Some(PointingMode::Caret(_)) => {}
            Some(PointingMode::Sniper(_)) => {
                let (x, y) = self.scales[device_id].cursor_linear_with_gain(
                    raw_x,
                    raw_y,
                    self.cursor_gain[device_id],
                    self.cursor_gain[device_id],
                );
                for axis in &mut event.axes {
                    match axis.axis {
                        Axis::X => axis.value = x,
                        Axis::Y => axis.value = y,
                        _ => {}
                    }
                }
            }
            Some(PointingMode::Cursor(_)) | None => {
                let (x, y) = self.scales[device_id].cursor_with_gain(
                    raw_x,
                    raw_y,
                    self.cursor_gain[device_id],
                    self.cursor_gain[device_id],
                );
                for axis in &mut event.axes {
                    match axis.axis {
                        Axis::X => axis.value = x,
                        Axis::Y => axis.value = y,
                        _ => {}
                    }
                }
            }
        }
        // A zero scaled sample still wakes RMK; its fraction is retained here
        // while PointingProcessor suppresses a zero cursor HID report.
        self.outputs[device_id]
            .process(PointingProcessorProcessorEventEnum::Pointing(event))
            .await;
    }
}
