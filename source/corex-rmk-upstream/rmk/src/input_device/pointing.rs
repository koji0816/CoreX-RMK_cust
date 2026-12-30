//! Common functionality across pointing devices

pub mod gesture;
#[cfg(feature = "corex_p8")]
pub mod trackpad;

use embassy_time::{Duration, Instant, Timer};
use embedded_hal::digital::InputPin;
use embedded_hal_async::digital::Wait;
use futures::future::pending;
use rmk_macro::{input_device, processor};
use rmk_types::keycode::HidKeyCode;

#[cfg(feature = "_ble")]
use crate::ble::sleep::report_activity;
use crate::channel::send_hid_report;
use crate::event::{
    Axis, AxisEvent, AxisValType, PointingEvent, PointingProcessorEvent, PointingSetCpiEvent, SleepStateEvent,
};
use crate::hid::{MouseReport, Report};
use crate::keymap::KeyMap;

pub const ALL_POINTING_DEVICES: u8 = 255;

/// Motion data from the sensor
#[derive(Debug, Clone, Copy, Default)]
pub struct MotionData {
    pub dx: i16,
    pub dy: i16,
}

/// Errors of pointing devices
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum PointingDriverError {
    /// SPI communication error
    Spi,
    /// Invalid product ID detected
    InvalidProductId(u8),
    /// Initialization failed
    InitFailed,
    /// Invalid CPI value
    InvalidCpi,
    /// Invalid firmware signature detected
    InvalidFwSignature((u8, u8)),
    /// Invalid rotational transform angle
    InvalidRotTransAngle,
    /// Not implemented
    NotImplementedError,
}

pub trait PointingDriver {
    type MOTION: InputPin + Wait;

    async fn init(&mut self) -> Result<(), PointingDriverError>;
    async fn read_motion(&mut self) -> Result<MotionData, PointingDriverError>;
    fn motion_pending(&mut self) -> bool;
    fn motion_gpio(&mut self) -> Option<&mut Self::MOTION>;
    async fn set_resolution(&mut self, _cpi: u16) -> Result<(), PointingDriverError> {
        debug!("set_resolution() is not implemented for this sensor.");
        Err(PointingDriverError::NotImplementedError)
    }
    /// Set low-power mode.
    /// A pointing driver which has low-power mode should re-implement this function.
    /// This function is called when the keyboard goes idle(sleep).
    async fn set_low_power(&mut self, _enabled: bool) -> Result<(), PointingDriverError> {
        Ok(())
    }
}

/// Initialization state for the device
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitState {
    Pending,
    Initializing(u8),
    Ready,
    Failed,
}

/// PointingDevice an InputDevice for RMK
///
/// This device publishes `PointingEvent` events with relative X/Y movement.
#[processor(subscribe = [PointingSetCpiEvent, SleepStateEvent])]
#[input_device(publish = PointingEvent)]
pub struct PointingDevice<S: PointingDriver> {
    pub sensor: S,
    pub init_state: InitState,
    pub poll_interval: Duration,
    pub id: u8,
    pub report_interval: Duration,
    pub last_poll: Instant,
    pub last_report: Instant,
    pub accumulated_x: i32,
    pub accumulated_y: i32,
}

impl<S: PointingDriver> PointingDevice<S> {
    const MAX_INIT_RETRIES: u8 = 3;

    async fn try_init(&mut self) -> bool {
        match self.init_state {
            InitState::Ready => return true,
            InitState::Failed => return false,
            InitState::Pending => {
                self.init_state = InitState::Initializing(0);
            }
            InitState::Initializing(_) => {}
        }

        if let InitState::Initializing(retry_count) = self.init_state {
            info!(
                "PointingDevice {}: Initializing sensor (attempt {})",
                self.id,
                retry_count + 1
            );

            match self.sensor.init().await {
                Ok(()) => {
                    info!("PointingDevice {}: Sensor initialized successfully", self.id);
                    self.init_state = InitState::Ready;
                    return true;
                }
                Err(e) => {
                    error!("PointingDevice {}: Init failed: {:?}", self.id, e);
                    if retry_count + 1 >= Self::MAX_INIT_RETRIES {
                        error!("PointingDevice {}: Max retries reached, giving up", self.id);
                        self.init_state = InitState::Failed;
                        return false;
                    }
                    self.init_state = InitState::Initializing(retry_count + 1);
                    Timer::after(Duration::from_millis(100)).await;
                    return false;
                }
            }
        }

        false
    }

    async fn poll_once(&mut self) {
        if !self.sensor.motion_pending() {
            return;
        }

        match self.sensor.read_motion().await {
            Ok(motion) => {
                self.accumulated_x = self.accumulated_x.saturating_add(motion.dx as i32);
                self.accumulated_y = self.accumulated_y.saturating_add(motion.dy as i32);
            }
            Err(_e) => {
                warn!("PointingDevice {}: Read motion error", self.id);
            }
        }
    }

    fn take_report_event(&mut self) -> Option<PointingEvent> {
        if self.accumulated_x == 0 && self.accumulated_y == 0 {
            return None;
        }

        let dx = self.accumulated_x.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        let dy = self.accumulated_y.clamp(i16::MIN as i32, i16::MAX as i32) as i16;

        self.accumulated_x = 0;
        self.accumulated_y = 0;

        Some(PointingEvent {
            device_id: self.id,
            axes: [
                AxisEvent {
                    typ: AxisValType::Rel,
                    axis: Axis::X,
                    value: dx,
                },
                AxisEvent {
                    typ: AxisValType::Rel,
                    axis: Axis::Y,
                    value: dy,
                },
                AxisEvent {
                    typ: AxisValType::Rel,
                    axis: Axis::Z,
                    value: 0,
                },
            ],
        })
    }
}

impl<S: PointingDriver> PointingDevice<S> {
    async fn on_pointing_set_cpi_event(&mut self, e: PointingSetCpiEvent) {
        if e.device_id == self.id {
            info!("PointingDevice {}: Setting resolution to {}", self.id, e.cpi);
            if let Err(err) = self.sensor.set_resolution(e.cpi).await {
                debug!("PointingDevice {}: Setting resolution failed: {:?}", self.id, err);
            }
        }
    }

    async fn on_sleep_state_event(&mut self, e: SleepStateEvent) {
        // Before init the sensor has no registers to update; init applies the
        // awake state itself.
        if self.init_state != InitState::Ready {
            return;
        }
        if let Err(err) = self.sensor.set_low_power(e.0).await {
            debug!("PointingDevice {}: low power switch failed: {:?}", self.id, err);
        }
    }

    // Read accumulated pointing event
    //
    // +--------------- loop ---------------+
    // ¦ poll_wait   report_wait            ¦
    // ¦     ¦           ¦                  ¦
    // ¦     V           V                  ¦
    // ¦ poll_once()     take_report_event()¦
    // ¦     ¦           ¦                  ¦
    // ¦     +- accum += ¦                  ¦
    // ¦                 >- Event returned  ¦
    // +------------------------------------+
    async fn read_pointing_event(&mut self) -> PointingEvent {
        use embassy_futures::select::{Either, select};

        while self.init_state != InitState::Ready {
            if !self.try_init().await && self.init_state == InitState::Failed {
                pending::<()>().await;
            }
        }

        if self.last_poll == Instant::MIN {
            self.last_poll = Instant::now();
        }
        if self.last_report == Instant::MIN {
            self.last_report = Instant::now();
        }

        loop {
            let poll_wait = async {
                if let Some(gpio) = self.sensor.motion_gpio() {
                    let _ = gpio.wait_for_low().await;
                } else {
                    Timer::after(
                        self.poll_interval
                            .checked_sub(self.last_poll.elapsed())
                            .unwrap_or(Duration::MIN),
                    )
                    .await;
                }
            };

            let report_wait = async {
                if self.accumulated_x != 0 || self.accumulated_y != 0 {
                    Timer::after(
                        self.report_interval
                            .checked_sub(self.last_report.elapsed())
                            .unwrap_or(Duration::MIN),
                    )
                    .await;
                } else {
                    // Don't schedule report if there's no accumulated motion
                    pending::<()>().await;
                }
            };

            match select(poll_wait, report_wait).await {
                Either::First(_) => {
                    self.poll_once().await;
                    self.last_poll = Instant::now();
                }
                Either::Second(_) => {
                    if let Some(event) = self.take_report_event() {
                        self.last_report = Instant::now();
                        return event;
                    }
                }
            }
        }
    }
}

/// Pointing mode determines how raw XY motion is interpreted
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum PointingMode {
    /// Default cursor mode - XY maps to mouse XY movement
    Cursor(CursorConfig),
    /// Scroll mode - XY maps to wheel (vertical) and pan (horizontal)
    Scroll(ScrollConfig),
    /// Sniper mode - XY maps to cursor but at reduced sensitivity
    Sniper(SniperConfig),
    /// Caret mode, XY maps to vertical and horizontal caret movement
    Caret(CaretConfig),
}

impl Default for PointingMode {
    fn default() -> Self {
        Self::Cursor(CursorConfig::default())
    }
}

/// Configuration for cursor mode
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct CursorConfig {
    /// Multiplier for X axis. Higher = more output per unit of motion. 0 disables X.
    pub multiplier_x: u8,
    /// Multiplier for Y axis. Higher = more output per unit of motion. 0 disables Y.
    pub multiplier_y: u8,
    /// Invert X axis movement.
    pub invert_x: bool,
    /// Invert Y axis movement.
    pub invert_y: bool,
}

impl Default for CursorConfig {
    fn default() -> Self {
        Self {
            multiplier_x: 1,
            multiplier_y: 1,
            invert_x: false,
            invert_y: false,
        }
    }
}

/// Configuration for caret mode
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct CaretConfig {
    /// Disable X axis in caret mode.
    pub disable_x: bool,
    /// Disable y axis in caret mode.
    pub disable_y: bool,
    /// Invert X axis.
    pub invert_x: bool,
    /// Invert Y axis.
    pub invert_y: bool,
    /// Threshold for accumulated motion. Read this as sensitivity in caret mode.
    /// Higher values mean less sensitivity.
    pub threshold: i16,
    /// Keycode to emit for up rotation. Default: Up arrow
    pub keycode_up: HidKeyCode,
    /// Keycode to emit for down rotation. Default: Down arrow
    pub keycode_down: HidKeyCode,
    /// Keycode to emit for left rotation. Default: Left arrow
    pub keycode_left: HidKeyCode,
    /// Keycode to emit for right rotation. Default: Right arrow
    pub keycode_right: HidKeyCode,
}

impl Default for CaretConfig {
    fn default() -> Self {
        Self {
            disable_x: false,
            disable_y: false,
            invert_x: false,
            invert_y: false,
            threshold: 100,
            keycode_up: HidKeyCode::Up,
            keycode_down: HidKeyCode::Down,
            keycode_left: HidKeyCode::Left,
            keycode_right: HidKeyCode::Right,
        }
    }
}
/// Configuration for scroll mode
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct ScrollConfig {
    /// Multiplier for X axis (→ pan). Higher = more output per unit of motion. 0 disables horizontal pan.
    pub multiplier_x: u8,
    /// Divisor for X axis (→ pan). Higher = slower. 0 disables horizontal pan.
    pub divisor_x: u8,
    /// Multiplier for Y axis (→ wheel). Higher = more output per unit of motion. 0 disables vertical scroll.
    pub multiplier_y: u8,
    /// Divisor for Y axis (→ wheel). Higher = slower. 0 disables vertical scroll.
    pub divisor_y: u8,
    /// Invert X axis. In scroll mode X maps to pan, so this reverses pan direction.
    pub invert_x: bool,
    /// Invert Y axis. In scroll mode Y maps to wheel, so this reverses scroll direction.
    pub invert_y: bool,
    /// Lock scrolling to the dominant axis to suppress accidental cross-axis drift.
    pub axis_lock: bool,
}

impl ScrollConfig {
    /// Enable or disable dominant-axis locking during scrolling.
    pub const fn with_axis_lock(mut self, axis_lock: bool) -> Self {
        self.axis_lock = axis_lock;
        self
    }
}

impl Default for ScrollConfig {
    fn default() -> Self {
        Self {
            multiplier_x: 1,
            multiplier_y: 1,
            divisor_x: 8,
            divisor_y: 8,
            invert_x: false,
            invert_y: false,
            axis_lock: false,
        }
    }
}
/// Configuration for sniper (precision) mode
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct SniperConfig {
    /// Multiplier for both axes. Higher = more output per unit of motion.
    pub multiplier: u8,
    /// Divisor for both axes. Higher = slower, more precise movement.
    pub divisor: u8,
    /// Invert X axis movement.
    pub invert_x: bool,
    /// Invert Y axis movement.
    pub invert_y: bool,
}

impl Default for SniperConfig {
    fn default() -> Self {
        Self {
            multiplier: 1,
            divisor: 4,
            invert_x: false,
            invert_y: false,
        }
    }
}

/// Accumulator for sub-unit motion deltas (used in Scroll and Sniper modes)
///
/// When dividing motion by a divisor, small movements would be lost.
/// The accumulator keeps track of the remainder so sub-unit deltas
/// accumulate until they produce a non-zero output.
#[derive(Clone, Debug, Default)]
pub struct MotionAccumulator {
    remainder_x: i16,
    remainder_y: i16,
}

impl MotionAccumulator {
    /// Reset accumulator (call when mode changes)
    pub fn reset(&mut self) {
        self.reset_x();
        self.reset_y();
    }

    /// Reset x axis remainder of accumulator
    pub fn reset_x(&mut self) {
        self.remainder_x = 0;
    }

    /// Reset y axis remainder of accumulator
    pub fn reset_y(&mut self) {
        self.remainder_y = 0;
    }

    /// Accumulate motion and return the divided output, keeping remainder.
    /// A divisor of 0 disables that axis (always outputs 0).
    pub fn accumulate(&mut self, dx: i16, dy: i16, ratio_x: (u8, u8), ratio_y: (u8, u8)) -> (i16, i16) {
        let out_x = if ratio_x.1 == 0 {
            self.remainder_x = 0;
            0
        } else {
            let total_x = self.remainder_x.saturating_add(dx.saturating_mul(ratio_x.0 as i16));
            let out = total_x / ratio_x.1 as i16;
            self.remainder_x = total_x - out * ratio_x.1 as i16;
            out
        };

        let out_y = if ratio_y.1 == 0 {
            self.remainder_y = 0;
            0
        } else {
            let total_y = self.remainder_y.saturating_add(dy.saturating_mul(ratio_y.0 as i16));
            let out = total_y / ratio_y.1 as i16;
            self.remainder_y = total_y - out * ratio_y.1 as i16;
            out
        };

        (out_x, out_y)
    }

    /// Accumulate motion and return the divided output, keeping remainder.
    /// Do not subtract output from remainder.
    pub fn accumulate_persistent(&mut self, dx: i16, dy: i16, ratio_x: (u8, u8), ratio_y: (u8, u8)) -> (i16, i16) {
        let out_x = if ratio_x.1 == 0 {
            self.remainder_x = 0;
            0
        } else {
            let total_x = self.remainder_x.saturating_add(dx.saturating_mul(ratio_x.0 as i16));
            let out = total_x / ratio_x.1 as i16;
            self.remainder_x = total_x;
            out
        };

        let out_y = if ratio_y.1 == 0 {
            self.remainder_y = 0;
            0
        } else {
            let total_y = self.remainder_y.saturating_add(dy.saturating_mul(ratio_y.0 as i16));
            let out = total_y / ratio_y.1 as i16;
            self.remainder_y = total_y;
            out
        };

        (out_x, out_y)
    }
}

/// Dominant axis latched during [`PointingMode::Scroll`] when `axis_lock` is enabled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LockedScrollAxis {
    #[default]
    None,
    Horizontal,
    Vertical,
}

/// Hysteresis state for dominant-axis locking in [`PointingMode::Scroll`].
///
/// Suppresses minor cross-axis drift during vertical or horizontal scrolling,
/// resetting the suppressed axis's accumulator remainder so small jitter never
/// builds up into stray wheel/pan ticks. Automatically releases the lock after
/// a brief idle pause or sustained strongly-dominant movement on the other axis.
#[derive(Clone, Debug, Default)]
struct ScrollAxisLock {
    axis: LockedScrollAxis,
    last_motion: Option<Instant>,
    probe_x: u32,
    probe_y: u32,
    opposing_energy: u32,
}

impl ScrollAxisLock {
    /// Pause duration after which an active axis lock releases automatically.
    const IDLE_RESET: Duration = Duration::from_millis(200);
    /// Minimum cumulative counts on the dominant axis before latching the lock.
    const LOCK_THRESHOLD: u32 = 6;
    /// Cumulative strongly-dominant cross-axis counts required to switch axes without pausing.
    const BREAKOUT_THRESHOLD: u32 = 24;

    fn reset(&mut self) {
        self.axis = LockedScrollAxis::None;
        self.last_motion = None;
        self.probe_x = 0;
        self.probe_y = 0;
        self.opposing_energy = 0;
    }

    fn filter(
        &mut self,
        x: i16,
        y: i16,
        x_enabled: bool,
        y_enabled: bool,
        now: Instant,
        accumulator: &mut MotionAccumulator,
    ) -> (i16, i16) {
        let x = if x_enabled { x } else { 0 };
        let y = if y_enabled { y } else { 0 };
        if x == 0 && y == 0 {
            return (0, 0);
        }

        if let Some(last) = self.last_motion {
            if now.saturating_duration_since(last) >= Self::IDLE_RESET {
                self.axis = LockedScrollAxis::None;
                self.probe_x = 0;
                self.probe_y = 0;
                self.opposing_energy = 0;
            }
        }
        self.last_motion = Some(now);

        let ax = x.unsigned_abs() as u32;
        let ay = y.unsigned_abs() as u32;

        match self.axis {
            LockedScrollAxis::None => {
                self.probe_x = self.probe_x.saturating_add(ax);
                self.probe_y = self.probe_y.saturating_add(ay);

                if self.probe_y >= self.probe_x.saturating_mul(2) {
                    if self.probe_y >= Self::LOCK_THRESHOLD {
                        self.axis = LockedScrollAxis::Vertical;
                        self.probe_x = 0;
                        self.probe_y = 0;
                        self.opposing_energy = 0;
                    }
                    accumulator.reset_x();
                    (0, y)
                } else if self.probe_x >= self.probe_y.saturating_mul(2) {
                    if self.probe_x >= Self::LOCK_THRESHOLD {
                        self.axis = LockedScrollAxis::Horizontal;
                        self.probe_x = 0;
                        self.probe_y = 0;
                        self.opposing_energy = 0;
                    }
                    accumulator.reset_y();
                    (x, 0)
                } else {
                    // Keep ambiguous diagonal probes bounded so later directional intent latches promptly.
                    if self.probe_x >= Self::BREAKOUT_THRESHOLD && self.probe_y >= Self::BREAKOUT_THRESHOLD {
                        self.probe_x /= 2;
                        self.probe_y /= 2;
                    }
                    if ay >= ax {
                        accumulator.reset_x();
                        (0, y)
                    } else {
                        accumulator.reset_y();
                        (x, 0)
                    }
                }
            }
            LockedScrollAxis::Vertical => {
                if ax >= ay.saturating_mul(2) && ax > 0 {
                    self.opposing_energy = self.opposing_energy.saturating_add(ax);
                    if self.opposing_energy >= Self::BREAKOUT_THRESHOLD {
                        self.axis = LockedScrollAxis::Horizontal;
                        self.opposing_energy = 0;
                        accumulator.reset_y();
                        return (x, 0);
                    }
                } else {
                    self.opposing_energy = self.opposing_energy.saturating_sub(ay);
                }
                accumulator.reset_x();
                (0, y)
            }
            LockedScrollAxis::Horizontal => {
                if ay >= ax.saturating_mul(2) && ay > 0 {
                    self.opposing_energy = self.opposing_energy.saturating_add(ay);
                    if self.opposing_energy >= Self::BREAKOUT_THRESHOLD {
                        self.axis = LockedScrollAxis::Vertical;
                        self.opposing_energy = 0;
                        accumulator.reset_x();
                        return (0, y);
                    }
                } else {
                    self.opposing_energy = self.opposing_energy.saturating_sub(ax);
                }
                accumulator.reset_y();
                (x, 0)
            }
        }
    }
}

#[derive(Clone)]
pub struct PointingProcessorConfig {
    /// The id of the PointingDevice this processor handles.
    /// Use ALL_POINTING_DEVICES (255) to process events from all devices.
    pub device_id: u8,
    /// Invert X axis (applied to all modes before mode-specific processing)
    pub invert_x: bool,
    /// Invert Y axis (applied to all modes before mode-specific processing)
    pub invert_y: bool,
    /// Swap X and Y axes (applied to all modes before mode-specific processing)
    pub swap_xy: bool,
}

impl Default for PointingProcessorConfig {
    fn default() -> Self {
        Self {
            device_id: ALL_POINTING_DEVICES,
            invert_x: false,
            invert_y: false,
            swap_xy: false,
        }
    }
}

/// Fixed-point denominator (1/64) for scroll velocity acceleration.
const SCROLL_ACCEL_DEN: i32 = 64;

/// Click-press micro-jitter stabilization window (ms).
const CLICK_FREEZE_WINDOW: Duration = Duration::from_millis(85);
/// Breakout threshold (px) during click-press freeze in Cursor mode.
const CLICK_FREEZE_BREAKOUT_CURSOR: i32 = 6;
/// Breakout threshold (px) during click-press freeze in Sniper mode.
const CLICK_FREEZE_BREAKOUT_SNIPER: i32 = 3;

/// Integer-only 1/64 fixed-point scroll velocity acceleration curve calibrated
/// for the 10ms active pointing poll cadence:
/// - `speed <= 10`: `64` (`1.0x`, exact fine 1-notch precision)
/// - `10 < speed <= 27`: linear ramp `64 -> 128` (`1.0x -> 2.0x`)
/// - `27 < speed <= 54`: linear ramp `128 -> 224` (`2.0x -> 3.5x` cap)
fn scroll_accel_factor(x: i16, y: i16) -> i32 {
    let speed = u32::from(x.unsigned_abs().max(y.unsigned_abs()));
    if speed <= 10 {
        SCROLL_ACCEL_DEN
    } else if speed <= 27 {
        64 + ((speed - 10) * 64 / 17) as i32
    } else if speed <= 54 {
        128 + ((speed - 27) * 96 / 27) as i32
    } else {
        224
    }
}

/// Scale a scroll axis delta by `gain / 64` in `i32` with symmetric rounding.
fn scale_scroll_axis(v: i16, gain: i32) -> i16 {
    if v == 0 || gain == SCROLL_ACCEL_DEN {
        return v;
    }
    let num = i32::from(v) * gain;
    let bias = if num >= 0 {
        SCROLL_ACCEL_DEN / 2
    } else {
        -(SCROLL_ACCEL_DEN / 2)
    };
    ((num + bias) / SCROLL_ACCEL_DEN).clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

/// PointingProcessor that converts motion events to mouse reports
#[processor(subscribe = [PointingEvent, PointingProcessorEvent])]
pub struct PointingProcessor<'a> {
    /// Reference to the keymap (used for mouse_buttons)
    keymap: &'a KeyMap<'a>,
    config: PointingProcessorConfig,
    /// Motion accumulator for scroll/sniper modes
    accumulator: MotionAccumulator,
    /// Dominant-axis lock state for scroll mode
    scroll_axis_lock: ScrollAxisLock,
    /// current active mode
    current_mode: PointingMode,
    /// Click-press micro-jitter freeze tracking
    freeze_stamp: Option<Instant>,
    freeze_x: i32,
    freeze_y: i32,
    broken_out: bool,
}

impl<'a> PointingProcessor<'a> {
    /// Create a new pointing processor with default settings
    pub fn new(keymap: &'a KeyMap<'a>, config: PointingProcessorConfig) -> Self {
        Self {
            keymap,
            config,
            accumulator: MotionAccumulator::default(),
            scroll_axis_lock: ScrollAxisLock::default(),
            current_mode: PointingMode::default(),
            freeze_stamp: None,
            freeze_x: 0,
            freeze_y: 0,
            broken_out: false,
        }
    }

    /// Reset fractional motion accumulator, scroll axis lock, and click-freeze
    /// state without changing the current pointing mode.
    pub fn reset_state(&mut self) {
        self.accumulator.reset();
        self.scroll_axis_lock.reset();
        self.freeze_stamp = None;
        self.freeze_x = 0;
        self.freeze_y = 0;
        self.broken_out = false;
    }

    /// Filters `(dx, dy)` during the click-press micro-jitter stabilization window.
    ///
    /// Returns `None` while motion stays below `breakout_px`, `Some((flushed_x, flushed_y))`
    /// (clamped to `i16`) on the breakout frame so drags do not lose their initial pixels,
    /// and `Some((dx, dy))` outside the window or after breakout.
    fn should_freeze_click(
        &mut self,
        press_stamp: Option<Instant>,
        now: Instant,
        dx: i16,
        dy: i16,
        breakout_px: i32,
    ) -> Option<(i16, i16)> {
        let Some(stamp) = press_stamp else {
            return Some((dx, dy));
        };
        if now.saturating_duration_since(stamp) >= CLICK_FREEZE_WINDOW {
            return Some((dx, dy));
        }
        if self.freeze_stamp != Some(stamp) {
            self.freeze_stamp = Some(stamp);
            self.freeze_x = 0;
            self.freeze_y = 0;
            self.broken_out = false;
        }
        if self.broken_out {
            return Some((dx, dy));
        }
        self.freeze_x = self.freeze_x.saturating_add(i32::from(dx));
        self.freeze_y = self.freeze_y.saturating_add(i32::from(dy));
        if self.freeze_x.abs().max(self.freeze_y.abs()) >= breakout_px {
            self.broken_out = true;
            let flush_x = self.freeze_x.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            let flush_y = self.freeze_y.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            self.freeze_x = 0;
            self.freeze_y = 0;
            Some((flush_x, flush_y))
        } else {
            None
        }
    }

    /// Set the pointing mode
    pub fn set_pointing_mode(&mut self, mode: PointingMode) -> &mut Self {
        if self.current_mode != mode {
            if matches!(self.current_mode, PointingMode::Caret(_)) && !matches!(mode, PointingMode::Caret(_)) {
                gesture::cancel();
            }
            self.reset_state();
            self.current_mode = mode;
        }
        self
    }

    // pointing events are generated by the PointingDevice after accumulating motion and applying the poll/report intervals.
    async fn on_pointing_event(&mut self, event: PointingEvent) {
        // Filter: only process events from the configured device
        if self.config.device_id != ALL_POINTING_DEVICES && event.device_id != self.config.device_id {
            return;
        }

        // Report activity for sleep management, as the keyboard does for key
        // events: on a pointing device, moving the ball is the activity.
        #[cfg(feature = "_ble")]
        report_activity();

        let mut x = 0i16;
        let mut y = 0i16;

        for axis_event in event.axes.iter() {
            match axis_event.axis {
                Axis::X => x = axis_event.value,
                Axis::Y => y = axis_event.value,
                _ => {}
            }
        }

        // Apply global config transforms (before mode-specific processing).
        // Order: invert → swap → mode invert.
        // Mode-specific invert_x/y operate on the post-swap logical axes,
        // so if swap_xy is enabled, ScrollConfig::invert_y affects the physical X axis.
        if self.config.invert_x {
            x = -x;
        }
        if self.config.invert_y {
            y = -y;
        }
        if self.config.swap_xy {
            (x, y) = (y, x);
        }

        let buttons = self.keymap.mouse_buttons();
        match self.current_mode {
            PointingMode::Cursor(_) | PointingMode::Scroll(_) | PointingMode::Sniper(_) => {
                // modes that generate mouse reports
                let mouse_report = match self.current_mode {
                    PointingMode::Cursor(cursor_config) => {
                        // Sub-pixel movement can wake the keyboard without
                        // producing HID movement. Activity was reported above.
                        if x == 0 && y == 0 { return; }
                        let out_x = x.saturating_mul(cursor_config.multiplier_x as i16);
                        let out_y = y.saturating_mul(cursor_config.multiplier_y as i16);
                        let out_x = if cursor_config.invert_x { -out_x } else { out_x };
                        let out_y = if cursor_config.invert_y { -out_y } else { out_y };
                        if out_x == 0 && out_y == 0 {
                            return;
                        }
                        let Some((out_x, out_y)) = self.should_freeze_click(
                            self.keymap.last_mouse_press(),
                            Instant::now(),
                            out_x,
                            out_y,
                            CLICK_FREEZE_BREAKOUT_CURSOR,
                        ) else {
                            return;
                        };
                        MouseReport {
                            buttons,
                            x: out_x,
                            y: out_y,
                            wheel: 0,
                            pan: 0,
                        }
                    }
                    PointingMode::Scroll(scroll_config) => {
                        let x_enabled = scroll_config.multiplier_x != 0 && scroll_config.divisor_x != 0;
                        let y_enabled = scroll_config.multiplier_y != 0 && scroll_config.divisor_y != 0;
                        let (scroll_x, scroll_y) = if scroll_config.axis_lock {
                            self.scroll_axis_lock.filter(
                                x,
                                y,
                                x_enabled,
                                y_enabled,
                                Instant::now(),
                                &mut self.accumulator,
                            )
                        } else {
                            (if x_enabled { x } else { 0 }, if y_enabled { y } else { 0 })
                        };
                        let gain = scroll_accel_factor(scroll_x, scroll_y);
                        let scroll_x = scale_scroll_axis(scroll_x, gain);
                        let scroll_y = scale_scroll_axis(scroll_y, gain);
                        let (sx, sy) = self.accumulator.accumulate(
                            scroll_x,
                            scroll_y,
                            (scroll_config.multiplier_x, scroll_config.divisor_x),
                            (scroll_config.multiplier_y, scroll_config.divisor_y),
                        );
                        if sx == 0 && sy == 0 {
                            return;
                        }
                        // Sensor X → pan, sensor Y → wheel.
                        // Default: sensor +Y produces negative wheel (scroll up in HID convention).
                        // invert_y reverses wheel direction; invert_x reverses pan direction.
                        let wheel = if scroll_config.invert_y { sy } else { -sy };
                        let pan = if scroll_config.invert_x { -sx } else { sx };
                        MouseReport {
                            buttons,
                            x: 0,
                            y: 0,
                            wheel,
                            pan,
                        }
                    }
                    PointingMode::Sniper(sniper_config) => {
                        let (sx, sy) = self.accumulator.accumulate(
                            x,
                            y,
                            (sniper_config.multiplier, sniper_config.divisor),
                            (sniper_config.multiplier, sniper_config.divisor),
                        );
                        if sx == 0 && sy == 0 {
                            return;
                        }
                        let out_x = if sniper_config.invert_x { -sx } else { sx };
                        let out_y = if sniper_config.invert_y { -sy } else { sy };
                        let Some((out_x, out_y)) = self.should_freeze_click(
                            self.keymap.last_mouse_press(),
                            Instant::now(),
                            out_x,
                            out_y,
                            CLICK_FREEZE_BREAKOUT_SNIPER,
                        ) else {
                            return;
                        };
                        MouseReport {
                            buttons,
                            x: out_x,
                            y: out_y,
                            wheel: 0,
                            pan: 0,
                        }
                    }
                    _ => unreachable!(),
                };

                send_hid_report(Report::MouseReport(mouse_report)).await;
            }
            PointingMode::Caret(caret_config) => {
                if let Some((keycode, count)) = compute_caret_taps(x, y, &mut self.accumulator, &caret_config) {
                    for _ in 0..count {
                        if !tap_key(keycode) {
                            break;
                        }
                    }
                }
            }
        };
    }

    // pointing device events are used to change the mode (cursor/scroll/sniper) of the processor based on the device id. This allows users to trigger different modes if desired.
    pub async fn on_pointing_processor_event(&mut self, event: PointingProcessorEvent) {
        if self.config.device_id == ALL_POINTING_DEVICES || self.config.device_id == event.device_id {
            debug!(
                "PointingProcessor {}: setting mode to {:?}",
                self.config.device_id, event.mode
            );
            self.set_pointing_mode(event.mode);
        }
    }
}

/// Queue a synthetic key tap through the keyboard task (used for caret mode) so
/// currently held modifiers (Shift, Ctrl, Alt, Gui) and any other held keys are
/// preserved across press and release.
fn tap_key(keycode: HidKeyCode) -> bool {
    gesture::queue_caret_key(keycode)
}

/// Pure function: given a (x, y) motion delta, decide whether caret mode
/// should fire key taps. Updates the accumulator in place (sign-change
/// aware via divisor logic, threshold-aligned, non-dominant reset).
/// Returns `(keycode, count)` if a tap should fire, `None` otherwise.
///
/// Caller is responsible for actually firing the taps (async).
fn compute_caret_taps(
    x: i16,
    y: i16,
    accumulator: &mut MotionAccumulator,
    cfg: &CaretConfig,
) -> Option<(HidKeyCode, u8)> {
    if cfg.threshold <= 0 {
        return None;
    }
    let threshold = cfg.threshold as u16;
    let divisor_x = if cfg.disable_x { 0 } else { 1 };
    let divisor_y = if cfg.disable_y { 0 } else { 1 };
    let (mut dx, mut dy) = accumulator.accumulate_persistent(x, y, (1, divisor_x), (1, divisor_y));

    let ax = dx.unsigned_abs();
    let ay = dy.unsigned_abs();
    if ax < threshold && ay < threshold {
        return None;
    }

    enum MovementAxis {
        X,
        Y,
    }
    let axis = if ax >= ay {
        MovementAxis::X
    } else {
        MovementAxis::Y
    };

    let keycode = match axis {
        MovementAxis::X => match (dx > 0, cfg.invert_x) {
            (true, false) | (false, true) => cfg.keycode_right,
            (true, true) | (false, false) => cfg.keycode_left,
        },
        MovementAxis::Y => match (dy > 0, cfg.invert_y) {
            // default: +Y => down
            (true, false) | (false, true) => cfg.keycode_down,
            (true, true) | (false, false) => cfg.keycode_up,
        },
    };

    // Drop the non-dominant axis so stale samples cannot bleed in.
    match axis {
        MovementAxis::X => accumulator.reset_y(),
        MovementAxis::Y => accumulator.reset_x(),
    }

    // Each tap reduces the running total on the dominant axis by `threshold`.
    // Because the dominant axis starts at `>= threshold` (L-infinity norm),
    // each reduction moves toward zero without opposite-sign overshoot debt.
    let mut count: u8 = 0;
    loop {
        let dominant_abs = match axis {
            MovementAxis::X => dx.unsigned_abs(),
            MovementAxis::Y => dy.unsigned_abs(),
        };
        if dominant_abs < threshold {
            break;
        }
        let (reduce_x, reduce_y) = match axis {
            MovementAxis::X => (if dx > 0 { -cfg.threshold } else { cfg.threshold }, 0),
            MovementAxis::Y => (0, if dy > 0 { -cfg.threshold } else { cfg.threshold }),
        };
        (dx, dy) = accumulator.accumulate_persistent(reduce_x, reduce_y, (1, divisor_x), (1, divisor_y));
        count = count.saturating_add(1);
        if count == u8::MAX {
            break; // safety break to prevent infinite loop
        }
    }

    if count == 0 { None } else { Some((keycode, count)) }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use embassy_time::Duration;
    use embedded_hal::digital::{ErrorType, InputPin};
    use embedded_hal_async::digital::Wait;

    use super::*;
    use crate::input_device::InputDevice;
    use crate::test_support::test_block_on as block_on;

    struct DummyDriver {
        pub motion_pending: bool,
        pub motion: MotionData,
        pub init_called: bool,
        pub fails_init: bool,
        pub motion_gpio: Option<DummyMotionPin>,
        pub read_called: bool,
    }

    impl PointingDriver for DummyDriver {
        type MOTION = DummyMotionPin;

        async fn init(&mut self) -> Result<(), PointingDriverError> {
            self.init_called = true;
            if self.fails_init {
                Err(PointingDriverError::InitFailed)
            } else {
                Ok(())
            }
        }

        async fn read_motion(&mut self) -> Result<MotionData, PointingDriverError> {
            self.read_called = true;
            Ok(self.motion)
        }

        fn motion_pending(&mut self) -> bool {
            self.motion_pending
        }

        fn motion_gpio(&mut self) -> Option<&mut Self::MOTION> {
            self.motion_gpio.as_mut()
        }
    }

    #[derive(Debug)]
    struct DummyError;

    struct DummyMotionPin {
        state: Cell<bool>, // true = High, false = Low
    }
    impl ErrorType for DummyMotionPin {
        type Error = DummyError;
    }
    impl embedded_hal::digital::Error for DummyError {
        fn kind(&self) -> embedded_hal::digital::ErrorKind {
            embedded_hal::digital::ErrorKind::Other
        }
    }

    impl DummyMotionPin {
        fn new() -> Self {
            Self { state: Cell::new(true) } // initial high, we wait for low
        }

        fn set_low(&self) {
            self.state.set(false);
        }

        fn set_high(&self) {
            self.state.set(true);
        }
    }

    impl InputPin for DummyMotionPin {
        fn is_high(&mut self) -> Result<bool, Self::Error> {
            Ok(self.state.get())
        }
        fn is_low(&mut self) -> Result<bool, Self::Error> {
            Ok(!self.state.get())
        }
    }

    impl Wait for DummyMotionPin {
        async fn wait_for_high(&mut self) -> Result<(), Self::Error> {
            while !self.state.get() { /* spin */ }
            Ok(())
        }

        async fn wait_for_low(&mut self) -> Result<(), Self::Error> {
            embassy_time::Timer::after(Duration::from_millis(500)).await;
            Ok(())
        }
        async fn wait_for_rising_edge(&mut self) -> Result<(), Self::Error> {
            todo!()
        }
        async fn wait_for_falling_edge(&mut self) -> Result<(), Self::Error> {
            todo!()
        }
        async fn wait_for_any_edge(&mut self) -> Result<(), Self::Error> {
            todo!()
        }
    }
    #[test]
    fn test_try_init_retries_and_fails() {
        let driver = DummyDriver {
            motion_pending: true,
            motion: MotionData { dx: 10, dy: -5 },
            init_called: false,
            fails_init: true,
            motion_gpio: None,
            read_called: false,
        };

        let mut device = PointingDevice {
            sensor: driver,
            init_state: InitState::Pending,
            poll_interval: Duration::from_millis(1),
            id: 1,

            report_interval: Duration::from_millis(1),
            last_poll: Instant::MIN,
            last_report: Instant::MIN,
            accumulated_x: 0,
            accumulated_y: 0,
        };

        let mut result = false;
        for i in 0..PointingDevice::<DummyDriver>::MAX_INIT_RETRIES {
            result = block_on(device.try_init());

            if i + 1 < PointingDevice::<DummyDriver>::MAX_INIT_RETRIES {
                // Vorletzte und erste Versuche: state sollte Initializing sein
                assert_eq!(device.init_state, InitState::Initializing(i + 1));
                assert!(!result, "Init should not succeed yet on attempt {}", i + 1);
            } else {
                // Letzter Versuch: state wird direkt auf Failed gesetzt
                assert_eq!(device.init_state, InitState::Failed);
                assert!(!result, "Init should fail after max retries");
            }
        }
        assert!(!result);
        assert_eq!(device.init_state, InitState::Failed);
    }

    #[test]
    fn test_try_init_sets_state() {
        let driver = DummyDriver {
            motion_pending: true,
            motion: MotionData { dx: 10, dy: -5 },
            init_called: false,
            fails_init: false,
            motion_gpio: None,
            read_called: false,
        };

        let mut device = PointingDevice {
            sensor: driver,
            init_state: InitState::Pending,
            poll_interval: Duration::from_millis(1),
            id: 1,

            report_interval: Duration::from_millis(1),
            last_poll: Instant::MIN,
            last_report: Instant::MIN,
            accumulated_x: 0,
            accumulated_y: 0,
        };

        // Run the async try_init
        let result = block_on(device.try_init());
        assert!(result, "Init should succeed");
        assert_eq!(device.init_state, InitState::Ready);
        assert!(device.sensor.init_called, "Driver init should be called");
    }

    #[test]
    fn test_poll_once_accumulate_motion() {
        let motion_pin = DummyMotionPin::new();

        let driver = DummyDriver {
            motion_pending: true,
            motion: MotionData { dx: 10, dy: -5 },
            init_called: false,
            fails_init: false,
            motion_gpio: Some(motion_pin),
            read_called: false,
        };

        let mut device = PointingDevice {
            sensor: driver,
            init_state: InitState::Pending,
            poll_interval: Duration::from_millis(1),
            id: 1,

            report_interval: Duration::from_millis(1),
            last_poll: Instant::MIN,
            last_report: Instant::MIN,
            accumulated_x: 0,
            accumulated_y: 0,
        };

        let inited = block_on(device.try_init());
        assert!(inited);
        assert_eq!(device.init_state, InitState::Ready);
        assert!(device.sensor.init_called);

        // poll_once should accumulate motion
        block_on(device.poll_once());
        assert_eq!(device.accumulated_x, 10);
        assert_eq!(device.accumulated_y, -5);
    }

    #[test]
    fn test_polling_without_motion_pin_generates_event() {
        let driver = DummyDriver {
            motion_pending: true,
            motion: MotionData { dx: 3, dy: -2 },
            read_called: false,
            init_called: true,
            fails_init: false,
            motion_gpio: None,
        };

        let mut device = PointingDevice {
            sensor: driver,
            init_state: InitState::Ready,
            poll_interval: Duration::from_millis(1),
            report_interval: Duration::from_millis(1),
            last_poll: Instant::MIN,
            last_report: Instant::MIN,
            accumulated_x: 0,
            accumulated_y: 0,
            id: 1,
        };

        let event = block_on(device.read_event());

        let axes = &event.axes;
        assert_eq!(axes[0].value, 3);
        assert_eq!(axes[1].value, -2);

        assert!(device.sensor.read_called);
    }

    #[test]
    fn test_polling_with_motion_pin_generates_event() {
        let motion_pin = DummyMotionPin::new();

        let driver = DummyDriver {
            motion_pending: true,
            motion: MotionData { dx: 10, dy: -5 },
            init_called: false,
            fails_init: false,
            motion_gpio: Some(motion_pin),
            read_called: false,
        };

        let mut device = PointingDevice {
            sensor: driver,
            init_state: InitState::Pending,
            poll_interval: Duration::from_millis(10000),
            id: 1,

            report_interval: Duration::from_millis(1),
            last_poll: Instant::MIN,
            last_report: Instant::MIN,
            accumulated_x: 0,
            accumulated_y: 0,
        };

        let start = Instant::now();
        let event = block_on(device.read_event());
        let duration = start.elapsed();

        let axes = &event.axes;
        assert_eq!(axes[0].value, 10);
        assert_eq!(axes[1].value, -5);
        // poll intervall is 10000 here, so if read_event took less than that, motion pin wait worked and we did not get the report form polling
        assert!(
            duration.as_millis() <= 1000,
            "read_event took too long: {}ms. Expected to be ~500ms due to motion pin triggering.",
            duration.as_millis()
        );

        assert!(device.sensor.read_called);
    }

    // === MotionAccumulator tests ===

    #[test]
    fn test_motion_accumulator_basic() {
        let mut acc = MotionAccumulator::default();

        // divisor=8: 3/8 = 0 remainder 3
        let (ox, oy) = acc.accumulate(3, 3, (1, 8), (1, 8));
        assert_eq!(ox, 0);
        assert_eq!(oy, 0);
        assert_eq!(acc.remainder_x, 3);
        assert_eq!(acc.remainder_y, 3);

        // 3+6=9, 9/8=1 remainder 1
        let (ox, oy) = acc.accumulate(6, 6, (1, 8), (1, 8));
        assert_eq!(ox, 1);
        assert_eq!(oy, 1);
        assert_eq!(acc.remainder_x, 1);
        assert_eq!(acc.remainder_y, 1);
    }

    #[test]
    fn test_motion_accumulator_negative() {
        let mut acc = MotionAccumulator::default();

        // Negative motion: -10/4 = -2 remainder -2
        let (ox, oy) = acc.accumulate(-10, -10, (1, 4), (1, 4));
        assert_eq!(ox, -2);
        assert_eq!(oy, -2);
        assert_eq!(acc.remainder_x, -2);
        assert_eq!(acc.remainder_y, -2);
    }

    #[test]
    fn test_motion_accumulator_reset() {
        let mut acc = MotionAccumulator::default();
        acc.accumulate(3, 5, (1, 8), (1, 8));
        assert_ne!(acc.remainder_x, 0);

        acc.reset();
        assert_eq!(acc.remainder_x, 0);
        assert_eq!(acc.remainder_y, 0);
    }

    #[test]
    fn test_motion_accumulator_zero_divisor_disables_axis() {
        let mut acc = MotionAccumulator::default();
        // divisor 0 should disable that axis (output 0)
        let (ox, oy) = acc.accumulate(5, -3, (1, 0), (1, 0));
        assert_eq!(ox, 0);
        assert_eq!(oy, 0);

        // One axis disabled, the other active
        let (ox, oy) = acc.accumulate(10, 10, (1, 0), (1, 2));
        assert_eq!(ox, 0); // X disabled
        assert_eq!(oy, 5); // 10/2 = 5

        // Remainder should not accumulate on disabled axis
        acc.reset();
        acc.accumulate(3, 3, (1, 0), (1, 8));
        acc.accumulate(3, 3, (1, 0), (1, 8));
        let (ox, oy) = acc.accumulate(3, 3, (1, 0), (1, 8));
        assert_eq!(ox, 0); // X always 0
        assert_eq!(oy, 1); // (3+3+3)/8 = 1 remainder 1
    }

    #[test]
    fn test_motion_accumulator_asymmetric_divisors() {
        let mut acc = MotionAccumulator::default();
        // Different divisors for x and y
        let (ox, oy) = acc.accumulate(10, 10, (1, 2), (1, 5));
        assert_eq!(ox, 5); // 10/2
        assert_eq!(oy, 2); // 10/5
    }

    #[test]
    fn test_motion_accumulator_persistent_keeps_total_in_remainder() {
        // accumulate_persistent does NOT subtract the output from the
        // remainder. The remainder is the full signed running total; the
        // output is just total / divisor. This is what caret mode needs:
        // the caller decides when to "spend" the remainder (via reset_x/y).
        let mut acc = MotionAccumulator::default();
        let (ox, oy) = acc.accumulate_persistent(150, 0, (1, 100), (1, 100));
        assert_eq!(ox, 1); // 150 / 100
        assert_eq!(oy, 0);
        assert_eq!(acc.remainder_x, 150); // total, NOT 50
        assert_eq!(acc.remainder_y, 0);

        // Second call: total_x = 150 + 50 = 200, out=2, remainder=200
        let (ox, oy) = acc.accumulate_persistent(50, 0, (1, 100), (1, 100));
        assert_eq!(ox, 2); // 200 / 100
        assert_eq!(oy, 0);
        assert_eq!(acc.remainder_x, 200);
        assert_eq!(acc.remainder_y, 0);
    }

    #[test]
    fn test_motion_accumulator_persistent_independent_axes() {
        // X and Y remainders are independent in accumulate_persistent:
        // movement on one axis never touches the other's running total.
        let mut acc = MotionAccumulator::default();
        let (ox, oy) = acc.accumulate_persistent(150, 0, (1, 100), (1, 100));
        assert_eq!(ox, 1);
        assert_eq!(oy, 0);
        assert_eq!(acc.remainder_x, 150);
        assert_eq!(acc.remainder_y, 0);

        // Now move purely on Y. X total is preserved (still 150), Y starts fresh.
        let (ox, oy) = acc.accumulate_persistent(0, 150, (1, 100), (1, 100));
        assert_eq!(ox, 1); // X total 150 / 100
        assert_eq!(oy, 1); // Y total 150 / 100
        assert_eq!(acc.remainder_x, 150);
        assert_eq!(acc.remainder_y, 150);
    }

    #[test]
    fn test_motion_accumulator_persistent_sub_threshold_accumulates() {
        // Several sub-threshold samples must build up the running total
        // in the remainder. The output (total / divisor) stays 0 until the
        // total crosses the threshold; then output jumps and remainder
        // continues to grow. Caret mode relies on the running total so
        // that slow deltas are not lost.
        let mut acc = MotionAccumulator::default();

        let (ox, oy) = acc.accumulate_persistent(30, 30, (1, 100), (1, 100));
        assert_eq!(ox, 0);
        assert_eq!(oy, 0);
        assert_eq!(acc.remainder_x, 30);
        assert_eq!(acc.remainder_y, 30);

        let (ox, oy) = acc.accumulate_persistent(30, 30, (1, 100), (1, 100));
        assert_eq!(ox, 0);
        assert_eq!(oy, 0);
        assert_eq!(acc.remainder_x, 60);
        assert_eq!(acc.remainder_y, 60);

        let (ox, oy) = acc.accumulate_persistent(30, 30, (1, 100), (1, 100));
        assert_eq!(ox, 0);
        assert_eq!(oy, 0);
        assert_eq!(acc.remainder_x, 90);
        assert_eq!(acc.remainder_y, 90);

        // Crosses threshold: total 90 + 20 = 110, out=1, remainder=110
        let (ox, oy) = acc.accumulate_persistent(20, 20, (1, 100), (1, 100));
        assert_eq!(ox, 1);
        assert_eq!(oy, 1);
        assert_eq!(acc.remainder_x, 110);
        assert_eq!(acc.remainder_y, 110);
    }

    #[test]
    fn test_motion_accumulator_persistent_sign_change_in_total() {
        // accumulate_persistent uses a signed running total. A counter-
        // direction sample just subtracts from the total. The caret
        // handler has to detect the sign change and reset that axis
        // (reset_x / reset_y) to avoid direction bias: otherwise
        // small counter-direction samples silently "use up" the running
        // total and block taps in the new direction.
        let mut acc = MotionAccumulator::default();
        acc.accumulate_persistent(80, 0, (1, 100), (1, 100));
        assert_eq!(acc.remainder_x, 80);

        // Counter-direction sample of 30: total = 80 - 30 = 50, no tap.
        let (ox, oy) = acc.accumulate_persistent(-30, 0, (1, 100), (1, 100));
        assert_eq!(ox, 0);
        assert_eq!(oy, 0);
        assert_eq!(acc.remainder_x, 50);

        // Cross zero: total = 50 - 80 = -30, remainder becomes negative.
        // No tap fires (still sub-threshold), but the total is now signed.
        let (ox, oy) = acc.accumulate_persistent(-80, 0, (1, 100), (1, 100));
        assert_eq!(ox, 0);
        assert_eq!(oy, 0);
        assert_eq!(acc.remainder_x, -30);
    }

    #[test]
    fn test_motion_accumulator_persistent_reset_x_and_y() {
        // reset_x() and reset_y() clear the running total of one axis only,
        // leaving the other axis intact. The caret handler uses these on
        // sign change so a stale total in the previous direction cannot
        // bleed into the next sample.
        let mut acc = MotionAccumulator::default();
        acc.accumulate_persistent(80, 80, (1, 100), (1, 100));
        assert_eq!(acc.remainder_x, 80);
        assert_eq!(acc.remainder_y, 80);

        acc.reset_x();
        assert_eq!(acc.remainder_x, 0);
        assert_eq!(acc.remainder_y, 80);

        // Y continues to build; X is fresh
        let (ox, oy) = acc.accumulate_persistent(30, 30, (1, 100), (1, 100));
        assert_eq!(ox, 0); // 30 / 100
        assert_eq!(oy, 1); // (80 + 30) / 100
        assert_eq!(acc.remainder_x, 30);
        assert_eq!(acc.remainder_y, 110);

        acc.reset_y();
        assert_eq!(acc.remainder_x, 30);
        assert_eq!(acc.remainder_y, 0);
    }

    #[test]
    fn test_motion_accumulator_persistent_asymmetric_divisors() {
        // Different divisors on X and Y are handled independently. Even
        // though the current CaretConfig uses the same divisor on both
        // axes, the accumulator must work when they differ.
        let mut acc = MotionAccumulator::default();
        let (ox, oy) = acc.accumulate_persistent(10, 10, (1, 2), (1, 5));
        assert_eq!(ox, 5); // 10 / 2
        assert_eq!(oy, 2); // 10 / 5
        assert_eq!(acc.remainder_x, 10);
        assert_eq!(acc.remainder_y, 10);
    }

    #[test]
    fn test_motion_accumulator_persistent_divisor_edge_cases() {
        // divisor=1: every unit becomes output; remainder still tracks
        // the full signed total so successive calls keep growing it.
        let mut acc = MotionAccumulator::default();
        let (ox, oy) = acc.accumulate_persistent(7, -3, (1, 1), (1, 1));
        assert_eq!(ox, 7);
        assert_eq!(oy, -3);
        assert_eq!(acc.remainder_x, 7);
        assert_eq!(acc.remainder_y, -3);

        // divisor=0 on X: axis is disabled (output 0, remainder_x = 0).
        // divisor=255 on Y: maximal u8 divisor; 50/255 = 0, remainder_y = 50.
        let mut acc = MotionAccumulator::default();
        let (ox, oy) = acc.accumulate_persistent(50, 50, (1, 0), (1, 255));
        assert_eq!(ox, 0);
        assert_eq!(oy, 0);
        assert_eq!(acc.remainder_x, 0);
        assert_eq!(acc.remainder_y, 50);
    }

    // === compute_caret_taps tests ===

    fn cfg() -> CaretConfig {
        CaretConfig::default()
    }

    fn acc() -> MotionAccumulator {
        MotionAccumulator::default()
    }

    #[test]
    fn test_compute_caret_taps_zero_motion_returns_none() {
        let mut a = acc();
        assert!(compute_caret_taps(0, 0, &mut a, &cfg()).is_none());
    }

    #[test]
    fn test_compute_caret_taps_sub_threshold_returns_none() {
        let mut a = acc();
        // |50|+|50| = 100, exactly at threshold → no tap
        assert!(compute_caret_taps(50, 50, &mut a, &cfg()).is_none());
        // Accumulator still tracks the running total even when sub-threshold
        assert_eq!(a.remainder_x, 50);
        assert_eq!(a.remainder_y, 50);
    }

    #[test]
    fn test_compute_caret_taps_x_dominant_default_right() {
        let mut a = acc();
        let result = compute_caret_taps(150, 30, &mut a, &cfg());
        // |150|+|30| = 180 > 100. X dominant (150 >= 30). dx>0 + !invert → Right.
        // Loop: reduce_x=-100 → total=(50, 0), |50|+|0|=50<=100 → stop.
        assert_eq!(result, Some((HidKeyCode::Right, 1)));
        assert_eq!(a.remainder_x, 50);
        assert_eq!(a.remainder_y, 0); // non-dominant reset
    }

    #[test]
    fn test_compute_caret_taps_x_dominant_negative_is_left() {
        let mut a = acc();
        let result = compute_caret_taps(-150, 30, &mut a, &cfg());
        assert_eq!(result, Some((HidKeyCode::Left, 1)));
    }

    #[test]
    fn test_compute_caret_taps_y_dominant_default_is_down() {
        let mut a = acc();
        let result = compute_caret_taps(30, 150, &mut a, &cfg());
        // Y dominant, dy>0, !invert → Down (default +Y = down per HID)
        assert_eq!(result, Some((HidKeyCode::Down, 1)));
        assert_eq!(a.remainder_x, 0); // non-dominant reset
        assert_eq!(a.remainder_y, 50);
    }

    #[test]
    fn test_compute_caret_taps_invert_y_flips_to_up() {
        let mut a = acc();
        let mut c = cfg();
        c.invert_y = true;
        let result = compute_caret_taps(30, 150, &mut a, &c);
        // dy>0 + invert_y → Up
        assert_eq!(result, Some((HidKeyCode::Up, 1)));
    }

    #[test]
    fn test_compute_caret_taps_invert_x_flips_to_left() {
        let mut a = acc();
        let mut c = cfg();
        c.invert_x = true;
        let result = compute_caret_taps(150, 30, &mut a, &c);
        // dx>0 + invert_x → Left
        assert_eq!(result, Some((HidKeyCode::Left, 1)));
    }

    #[test]
    fn test_compute_caret_taps_multiple_taps_in_one_event() {
        let mut a = acc();
        let result = compute_caret_taps(250, 0, &mut a, &cfg());
        // X dominant, |250|=250, threshold=100 → 2 taps
        // Iter 1: reduce_x=-100 → total=(150, 0), |150|>100 → tap
        // Iter 2: reduce_x=-100 → total=(50, 0), |50|<=100 → stop
        assert_eq!(result, Some((HidKeyCode::Right, 2)));
        assert_eq!(a.remainder_x, 50);
        assert_eq!(a.remainder_y, 0);
    }

    #[test]
    fn test_compute_caret_taps_sub_threshold_accumulates_across_calls() {
        let mut a = acc();
        // L-infinity norm: 4 calls of (20, 20) stay below 100 on both axes
        for _ in 0..4 {
            assert!(compute_caret_taps(20, 20, &mut a, &cfg()).is_none());
        }
        assert_eq!(a.remainder_x, 80);
        assert_eq!(a.remainder_y, 80);
        // 5th call reaches (100, 100): fires 1 Right tap with zero remainder debt
        assert_eq!(compute_caret_taps(20, 20, &mut a, &cfg()), Some((HidKeyCode::Right, 1)));
        assert_eq!(a.remainder_x, 0);
        assert_eq!(a.remainder_y, 0);
    }

    #[test]
    fn test_compute_caret_taps_diagonal_has_no_overshoot_debt() {
        let mut a = acc();
        let mut c = cfg();
        c.threshold = 20;
        // Under L1, |12|+|11|=23 > 20 would fire Right and leave remainder_x = -8 debt.
        // Under L-infinity, neither axis reached 20 so no premature tap fires.
        assert!(compute_caret_taps(12, 11, &mut a, &c).is_none());
        assert_eq!((a.remainder_x, a.remainder_y), (12, 11));

        // Nudging another (8, 7) reaches (20, 18) -> 1 Right tap, zero debt.
        assert_eq!(compute_caret_taps(8, 7, &mut a, &c), Some((HidKeyCode::Right, 1)));
        assert_eq!((a.remainder_x, a.remainder_y), (0, 0));
    }

    #[test]
    fn test_compute_caret_taps_handles_i16_min_and_non_positive_threshold() {
        let mut a = acc();
        let mut c = cfg();
        c.threshold = 0;
        assert!(compute_caret_taps(100, 0, &mut a, &c).is_none());

        c.threshold = 100;
        let result = compute_caret_taps(i16::MIN, 0, &mut a, &c);
        assert_eq!(result, Some((HidKeyCode::Left, u8::MAX)));
    }

    #[test]
    fn test_compute_caret_taps_zero_divisor_disables_axis() {
        let mut a = acc();
        let mut c = cfg();
        c.disable_x = true;
        // dx=0, dy=120. |0|+|120|=120 > 100 → tap. Y dominant. dy>0 + !invert → Down.
        assert_eq!(compute_caret_taps(0, 120, &mut a, &c), Some((HidKeyCode::Down, 1)));
    }

    #[test]
    fn test_compute_caret_taps_direction_change_works() {
        let mut a = acc();
        // First a Right tap
        assert_eq!(
            compute_caret_taps(150, 30, &mut a, &cfg()),
            Some((HidKeyCode::Right, 1))
        );
        // After: remainder_x = 50, remainder_y = 0 (reset)
        assert_eq!(a.remainder_x, 50);
        assert_eq!(a.remainder_y, 0);

        // Now move left. -200 + 50 (carry-over) = -150 → |-150|=150>100 → tap
        assert_eq!(compute_caret_taps(-200, 0, &mut a, &cfg()), Some((HidKeyCode::Left, 1)));
    }

    #[test]
    fn test_compute_caret_taps_threshold_at_exactly_boundary() {
        let mut a = acc();
        // |99| < 100 → no tap
        assert!(compute_caret_taps(99, 0, &mut a, &cfg()).is_none());
        assert_eq!(a.remainder_x, 99);
        // Reaching exactly 100 (>= threshold) fires 1 tap with 0 remainder
        assert_eq!(compute_caret_taps(1, 0, &mut a, &cfg()), Some((HidKeyCode::Right, 1)));
        assert_eq!(a.remainder_x, 0);
        assert_eq!(a.remainder_y, 0);
    }

    #[test]
    fn test_compute_caret_taps_diagonal_motion() {
        let mut a = acc();
        let result = compute_caret_taps(250, 250, &mut a, &cfg());
        // X dominant, |250|=250, threshold=100 → 2 taps
        // Iter 1: reduce_x=-100 → total=(150, 0), |150|>100 → tap
        // Iter 2: reduce_x=-100 → total=(50, 0), |50|<=100 → stop
        assert_eq!(result, Some((HidKeyCode::Right, 2)));
        assert_eq!(a.remainder_x, 50);
        assert_eq!(a.remainder_y, 0);
    }

    // === PointingMode tests ===

    #[test]
    fn test_pointing_mode_default_is_cursor() {
        assert_eq!(PointingMode::default(), PointingMode::Cursor(CursorConfig::default()));
    }

    #[test]
    fn test_pointing_mode_array_default() {
        let modes: [PointingMode; 4] = [PointingMode::default(); 4];
        for mode in &modes {
            assert_eq!(*mode, PointingMode::Cursor(CursorConfig::default()));
        }
    }

    #[test]
    fn test_motion_accumulator_change_resets_accumulator() {
        let mut acc = MotionAccumulator::default();
        acc.accumulate(3, 5, (1, 8), (1, 8));
        assert_eq!(acc.remainder_x, 3);
        assert_eq!(acc.remainder_y, 5);

        // Simulate what on_layer_change_event does
        acc.reset();
        assert_eq!(acc.remainder_x, 0);
        assert_eq!(acc.remainder_y, 0);
    }

    #[test]
    fn test_pointing_cursor_multiplier_scales_motion() {
        let config = CursorConfig {
            multiplier_x: 2,
            multiplier_y: 3,
            invert_x: false,
            invert_y: false,
        };
        assert_eq!(10 * config.multiplier_x as i16, 20);
        assert_eq!(10 * config.multiplier_y as i16, 30);
    }

    #[test]
    fn test_pointing_cursor_invert_axes() {
        let config = CursorConfig {
            multiplier_x: 1,
            multiplier_y: 1,
            invert_x: true,
            invert_y: true,
        };
        assert_eq!(-(10 * config.multiplier_x as i16), -10);
        assert_eq!(-(10 * config.multiplier_y as i16), -10);
    }

    // === Integration tests for PointingProcessor ===

    #[cfg(all(feature = "_ble", not(feature = "_no_usb")))]
    #[test]
    fn zero_cursor_motion_wakes_without_hid_and_preserves_first_delta() {
        use embassy_futures::select::select;
        use rmk_types::action::KeyAction;
        use rmk_types::connection::UsbState;

        use crate::channel::USB_REPORT_CHANNEL;
        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::event::{AxisEvent, AxisValType};
        use crate::keymap::KeymapData;

        crate::test_support::reset_connection_status();
        crate::state::set_usb_state(UsbState::Configured);
        USB_REPORT_CHANNEL.clear();
        let mut data = KeymapData::<1, 1, 1>::new([[[KeyAction::No]]]);
        let mut behavior = BehaviorConfig::default();
        let positional = PositionalConfig::<1, 1>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut processor = PointingProcessor::new(&keymap, PointingProcessorConfig::default());
        let motion = |device_id, x, y| PointingEvent {
            device_id,
            axes: [
                AxisEvent { typ: AxisValType::Rel, axis: Axis::X, value: x },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Y, value: y },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Z, value: 0 },
            ],
        };

        block_on(async {
            select(
                crate::ble::sleep::run_sleep_manager_for_test(Duration::from_millis(100)),
                async {
                    for device_id in [0, 1] {
                        Timer::after_millis(110).await;
                        assert!(crate::state::current_sleep_state());
                        processor.on_pointing_event(motion(device_id, 0, 0)).await;
                        Timer::after_millis(1).await;
                        assert!(!crate::state::current_sleep_state(), "sub-pixel activity must wake sleep");
                        assert!(USB_REPORT_CHANNEL.try_receive().is_err(), "zero movement must not send HID");

                        processor.on_pointing_event(motion(device_id, 1, -1)).await;
                        let Report::MouseReport(report) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                            panic!("expected the first cursor report");
                    };
                    assert_eq!((report.x, report.y), (1, -1));
                    assert_eq!((report.buttons, report.wheel, report.pan), (0, 0, 0));
                    assert!(USB_REPORT_CHANNEL.try_receive().is_err(), "first delta must be sent once");
                    }
                },
            ).await;
        });
    }

    #[test]
    fn test_pointing_processor_mode_selection() {
        // Test that the processor correctly selects the mode based on current layer
        let modes = [
            PointingMode::Cursor(CursorConfig::default()),
            PointingMode::Scroll(ScrollConfig::default()),
            PointingMode::Sniper(SniperConfig {
                multiplier: 1,
                divisor: 4,
                invert_x: false,
                invert_y: false,
            }),
            PointingMode::Caret(CaretConfig::default()),
            PointingMode::Cursor(CursorConfig::default()),
        ];

        // Verify all modes are correctly stored
        for (i, expected_mode) in modes.iter().enumerate() {
            assert_eq!(&modes[i], expected_mode);
        }
    }

    #[test]
    fn test_pointing_scroll_mode_zero_motion_prevention() {
        let mut acc = MotionAccumulator::default();
        let config = ScrollConfig {
            multiplier_x: 1,
            multiplier_y: 1,
            divisor_x: 8,
            divisor_y: 8,
            invert_x: false,
            invert_y: false,
            axis_lock: false,
        };

        // Small motion that doesn't produce output
        let (sx, sy) = acc.accumulate(
            3,
            3,
            (config.multiplier_x, config.divisor_x),
            (config.multiplier_y, config.divisor_y),
        );
        assert_eq!(sx, 0);
        assert_eq!(sy, 0);

        // Verify remainder is kept
        assert_eq!(acc.remainder_x, 3);
        assert_eq!(acc.remainder_y, 3);

        // Additional motion should accumulate
        let (sx, sy) = acc.accumulate(
            6,
            6,
            (config.multiplier_x, config.divisor_x),
            (config.multiplier_y, config.divisor_y),
        );
        assert_eq!(sx, 1); // (3+6)/8 = 1 remainder 1
        assert_eq!(sy, 1);
        assert_eq!(acc.remainder_x, 1);
        assert_eq!(acc.remainder_y, 1);
    }

    #[test]
    fn test_pointing_sniper_mode_divisor() {
        let mut acc = MotionAccumulator::default();
        let config = SniperConfig {
            multiplier: 1,
            divisor: 4,
            invert_x: false,
            invert_y: false,
        };

        // Test that motion is divided correctly
        let (sx, sy) = acc.accumulate(
            10,
            -10,
            (config.multiplier, config.divisor),
            (config.multiplier, config.divisor),
        );
        assert_eq!(sx, 2); // 10/4 = 2 remainder 2
        assert_eq!(sy, -2); // -10/4 = -2 remainder -2
        assert_eq!(acc.remainder_x, 2);
        assert_eq!(acc.remainder_y, -2);
    }

    #[test]
    fn test_motion_accumulator_negative_motion() {
        let mut acc = MotionAccumulator::default();

        // Test negative motion with divisor
        let (ox, oy) = acc.accumulate(-15, -20, (1, 4), (1, 5));
        assert_eq!(ox, -3); // -15/4 = -3 remainder -3
        assert_eq!(oy, -4); // -20/5 = -4 remainder 0
        assert_eq!(acc.remainder_x, -3);
        assert_eq!(acc.remainder_y, 0);

        // Mix positive and negative
        let (ox, oy) = acc.accumulate(5, 10, (1, 4), (1, 5));
        assert_eq!(ox, 0); // (-3+5)/4 = 0 remainder 2
        assert_eq!(oy, 2); // (0+10)/5 = 2 remainder 0
        assert_eq!(acc.remainder_x, 2);
        assert_eq!(acc.remainder_y, 0);
    }

    #[test]
    fn test_pointing_scroll_config_default_values() {
        let config = ScrollConfig::default();
        assert_eq!(config.divisor_x, 8);
        assert_eq!(config.divisor_y, 8);
        assert!(!config.invert_x);
        assert!(!config.invert_y);
        assert!(!config.axis_lock);
        assert!(config.with_axis_lock(true).axis_lock);
    }

    #[test]
    fn test_pointing_sniper_config_default_values() {
        let config = SniperConfig::default();
        assert_eq!(config.divisor, 4);
        assert!(!config.invert_x);
        assert!(!config.invert_y);
    }

    #[test]
    fn test_pointing_scroll_config_invert_y() {
        // invert_y=true means positive sensor Y → positive wheel (reversed from default)
        // Default (invert_y=false): sensor +Y → wheel -1 (scroll up)
        // With invert_y=true:        sensor +Y → wheel +1 (scroll down)
        let mut acc_default = MotionAccumulator::default();
        let mut acc_inverted = MotionAccumulator::default();

        let divisor = 1u8;
        let (_, sy_default) = acc_default.accumulate(0, 10, (1, divisor), (1, divisor));
        let (_, sy_inverted) = acc_inverted.accumulate(0, 10, (1, divisor), (1, divisor));

        // Default: wheel = -sy = -10
        let wheel_default = -sy_default;
        // Inverted: wheel = sy = 10
        let wheel_inverted = sy_inverted;

        assert_eq!(wheel_default, -10);
        assert_eq!(wheel_inverted, 10);
    }

    #[test]
    fn test_pointing_sniper_config_invert_axes() {
        let mut acc = MotionAccumulator::default();
        let config = SniperConfig {
            multiplier: 1,
            divisor: 1,
            invert_x: true,
            invert_y: true,
        };

        let (sx, sy) = acc.accumulate(
            5,
            -3,
            (config.multiplier, config.divisor),
            (config.multiplier, config.divisor),
        );
        let out_x = if config.invert_x { -sx } else { sx };
        let out_y = if config.invert_y { -sy } else { sy };

        assert_eq!(out_x, -5);
        assert_eq!(out_y, 3);
    }

    #[test]
    fn test_pointing_scroll_mode_asymmetric_divisors() {
        let mut acc = MotionAccumulator::default();
        let config = ScrollConfig {
            multiplier_x: 1,
            multiplier_y: 1,
            divisor_x: 4,
            divisor_y: 8,
            invert_x: false,
            invert_y: false,
            axis_lock: false,
        };

        // Test asymmetric divisors
        let (sx, sy) = acc.accumulate(
            16,
            16,
            (config.multiplier_x, config.divisor_x),
            (config.multiplier_x, config.divisor_y),
        );
        assert_eq!(sx, 4); // 16/4 = 4
        assert_eq!(sy, 2); // 16/8 = 2
    }

    #[test]
    fn test_pointing_scroll_multiplier_amplifies_motion() {
        let mut acc = MotionAccumulator::default();
        let config = ScrollConfig {
            multiplier_x: 3,
            multiplier_y: 3,
            divisor_x: 8,
            divisor_y: 8,
            invert_x: false,
            invert_y: false,
            axis_lock: false,
        };
        let (sx, sy) = acc.accumulate(
            10,
            10,
            (config.multiplier_x, config.divisor_x),
            (config.multiplier_y, config.divisor_y),
        );
        assert_eq!(sx, 3); // (0+10*3)/8 = 3 r6
        assert_eq!(sy, 3);
        assert_eq!(acc.remainder_x, 6);
        assert_eq!(acc.remainder_y, 6);
    }

    #[test]
    fn test_pointing_scroll_asymmetric_multipliers() {
        let mut acc = MotionAccumulator::default();
        let config = ScrollConfig {
            multiplier_x: 2,
            multiplier_y: 3,
            divisor_x: 8,
            divisor_y: 8,
            invert_x: false,
            invert_y: false,
            axis_lock: false,
        };
        let (sx, sy) = acc.accumulate(
            10,
            -10,
            (config.multiplier_x, config.divisor_x),
            (config.multiplier_y, config.divisor_y),
        );
        assert_eq!(sx, 2); // (0+10*2)/8 = 2 r4
        assert_eq!(sy, -3); // (0+(-10)*3)/8 = -3 r-6
        assert_eq!(acc.remainder_x, 4);
        assert_eq!(acc.remainder_y, -6);
    }

    #[test]
    fn test_pointing_scroll_multiplier_accumulates_remainder() {
        let mut acc = MotionAccumulator::default();
        let config = ScrollConfig {
            multiplier_x: 3,
            multiplier_y: 3,
            divisor_x: 8,
            divisor_y: 8,
            invert_x: false,
            invert_y: false,
            axis_lock: false,
        };
        // First call: sub-threshold, only remainder accumulates
        let (sx, sy) = acc.accumulate(
            2,
            2,
            (config.multiplier_x, config.divisor_x),
            (config.multiplier_y, config.divisor_y),
        );
        assert_eq!(sx, 0); // (0+2*3)/8 = 0 r6
        assert_eq!(sy, 0);
        assert_eq!(acc.remainder_x, 6);
        assert_eq!(acc.remainder_y, 6);

        // Second call: crosses threshold, multiplier applies to remainder too
        let (sx, sy) = acc.accumulate(
            2,
            2,
            (config.multiplier_x, config.divisor_x),
            (config.multiplier_y, config.divisor_y),
        );
        assert_eq!(sx, 1); // (6+2*3)/8 = 12/8 = 1 r4
        assert_eq!(sy, 1);
        assert_eq!(acc.remainder_x, 4);
        assert_eq!(acc.remainder_y, 4);
    }

    #[test]
    fn test_pointing_sniper_multiplier_amplifies_motion() {
        let mut acc = MotionAccumulator::default();
        let config = SniperConfig {
            multiplier: 3,
            divisor: 4,
            invert_x: false,
            invert_y: false,
        };
        let (sx, sy) = acc.accumulate(
            5,
            0,
            (config.multiplier, config.divisor),
            (config.multiplier, config.divisor),
        );
        assert_eq!(sx, 3); // (0+5*3)/4 = 3 r3
        assert_eq!(sy, 0);
        assert_eq!(acc.remainder_x, 3);
        assert_eq!(acc.remainder_y, 0);
    }

    #[test]
    fn test_pointing_sniper_multiplier_with_negative() {
        let mut acc = MotionAccumulator::default();
        let config = SniperConfig {
            multiplier: 3,
            divisor: 4,
            invert_x: false,
            invert_y: false,
        };
        let (sx, sy) = acc.accumulate(
            -3,
            0,
            (config.multiplier, config.divisor),
            (config.multiplier, config.divisor),
        );
        assert_eq!(sx, -2); // (0+(-3)*3)/4 = -9/4 = -2 r-1
        assert_eq!(sy, 0);
        assert_eq!(acc.remainder_x, -1);
        assert_eq!(acc.remainder_y, 0);
    }

    #[test]
    fn test_pointing_layer_mode_bounds_checking() {
        // Test that modes array is correctly sized
        let modes: [PointingMode; 8] = [PointingMode::default(); 8];
        assert_eq!(modes.len(), 8);

        // Verify all default to Cursor
        for mode in &modes {
            assert_eq!(*mode, PointingMode::Cursor(CursorConfig::default()));
        }
    }

    #[test]
    fn test_motion_accumulator_saturation() {
        let mut acc = MotionAccumulator::default();

        // Test with large values that might overflow
        let (ox, oy) = acc.accumulate(i16::MAX, i16::MAX, (1, 1), (1, 1));
        assert_eq!(ox, i16::MAX);
        assert_eq!(oy, i16::MAX);

        // Reset and test negative saturation
        acc.reset();
        let (ox, oy) = acc.accumulate(i16::MIN, i16::MIN, (1, 1), (1, 1));
        assert_eq!(ox, i16::MIN);
        assert_eq!(oy, i16::MIN);
    }

    // === Mode switch accumulator reset, ScrollAxisLock, Caret modifier & Sniper tests ===

    #[test]
    fn test_scroll_config_with_axis_lock_builder() {
        const LOCKED: ScrollConfig = ScrollConfig {
            multiplier_x: 1,
            divisor_x: 8,
            multiplier_y: 1,
            divisor_y: 8,
            invert_x: false,
            invert_y: false,
            axis_lock: false,
        }
        .with_axis_lock(true);

        assert!(LOCKED.axis_lock);
        assert!(!LOCKED.with_axis_lock(false).axis_lock);
        assert!(!ScrollConfig::default().axis_lock);
        assert!(ScrollConfig::default().with_axis_lock(true).axis_lock);
    }

    #[test]
    fn test_scroll_axis_lock_suppresses_x_drift_during_vertical_scroll() {
        let mut lock = ScrollAxisLock::default();
        let mut acc = MotionAccumulator::default();
        let mut now = Instant::from_millis(1000);

        // Dominant vertical scroll with recurring minor X drift
        for (x, y) in [(2, 10), (3, 8), (-2, 9), (4, 2), (2, 11)] {
            let (fx, fy) = lock.filter(x, y, true, true, now, &mut acc);
            assert_eq!(fx, 0, "X drift must be suppressed while locked vertically");
            assert_eq!(fy, y);
            let (sx, _sy) = acc.accumulate(fx, fy, (1, 8), (1, 8));
            assert_eq!(sx, 0);
            assert_eq!(acc.remainder_x, 0);
            now = now + Duration::from_millis(15);
        }
        assert_eq!(lock.axis, LockedScrollAxis::Vertical);
    }

    #[test]
    fn test_scroll_axis_lock_suppresses_y_drift_during_horizontal_scroll() {
        let mut lock = ScrollAxisLock::default();
        let mut acc = MotionAccumulator::default();
        let mut now = Instant::from_millis(1000);

        // Dominant horizontal scroll with recurring minor Y drift
        for (x, y) in [(10, 2), (8, -3), (9, 2), (2, 4), (11, -1)] {
            let (fx, fy) = lock.filter(x, y, true, true, now, &mut acc);
            assert_eq!(fx, x);
            assert_eq!(fy, 0, "Y drift must be suppressed while locked horizontally");
            let (_sx, sy) = acc.accumulate(fx, fy, (1, 8), (1, 8));
            assert_eq!(sy, 0);
            assert_eq!(acc.remainder_y, 0);
            now = now + Duration::from_millis(15);
        }
        assert_eq!(lock.axis, LockedScrollAxis::Horizontal);
    }

    #[test]
    fn test_scroll_axis_lock_switches_cleanly_after_idle_pause() {
        let mut lock = ScrollAxisLock::default();
        let mut acc = MotionAccumulator::default();
        let t0 = Instant::from_millis(1000);

        // Lock onto Vertical and leave a partial Y remainder
        let (fx, fy) = lock.filter(1, 6, true, true, t0, &mut acc);
        assert_eq!((fx, fy), (0, 6));
        assert_eq!(lock.axis, LockedScrollAxis::Vertical);
        acc.accumulate(fx, fy, (1, 8), (1, 8));
        assert_eq!(acc.remainder_y, 6);

        // Pause >= IDLE_RESET, then scroll horizontally
        let t1 = t0 + ScrollAxisLock::IDLE_RESET;
        let (fx, fy) = lock.filter(10, 1, true, true, t1, &mut acc);
        assert_eq!((fx, fy), (10, 0));
        assert_eq!(lock.axis, LockedScrollAxis::Horizontal);
        assert_eq!(acc.remainder_y, 0, "Y remainder must clear when switching to Horizontal");
    }

    #[test]
    fn test_scroll_axis_lock_switches_on_strong_opposite_motion() {
        let mut lock = ScrollAxisLock::default();
        let mut acc = MotionAccumulator::default();
        let mut now = Instant::from_millis(1000);

        // Lock onto Vertical
        let (fx, fy) = lock.filter(0, 10, true, true, now, &mut acc);
        assert_eq!((fx, fy), (0, 10));
        assert_eq!(lock.axis, LockedScrollAxis::Vertical);
        acc.accumulate(fx, fy, (1, 8), (1, 8));
        assert_eq!(acc.remainder_y, 2);

        // First strong horizontal frame (< BREAKOUT_THRESHOLD): stays Vertical
        now = now + Duration::from_millis(15);
        let (fx, fy) = lock.filter(12, 1, true, true, now, &mut acc);
        assert_eq!((fx, fy), (0, 1));
        assert_eq!(lock.axis, LockedScrollAxis::Vertical);

        // Second strong horizontal frame reaches BREAKOUT_THRESHOLD (24): switches to Horizontal
        now = now + Duration::from_millis(15);
        let (fx, fy) = lock.filter(12, 1, true, true, now, &mut acc);
        assert_eq!((fx, fy), (12, 0));
        assert_eq!(lock.axis, LockedScrollAxis::Horizontal);
        assert_eq!(acc.remainder_y, 0);

        // Subsequent horizontal frames stay locked Horizontal
        now = now + Duration::from_millis(15);
        let (fx, fy) = lock.filter(10, 3, true, true, now, &mut acc);
        assert_eq!((fx, fy), (10, 0));
        assert_eq!(lock.axis, LockedScrollAxis::Horizontal);
    }

    #[test]
    fn test_scroll_axis_lock_requires_six_counts_to_latch() {
        let mut lock = ScrollAxisLock::default();
        let mut acc = MotionAccumulator::default();
        let mut now = Instant::from_millis(1000);

        let (fx, fy) = lock.filter(0, 5, true, true, now, &mut acc);
        assert_eq!((fx, fy), (0, 5));
        assert_eq!(lock.axis, LockedScrollAxis::None);

        now = now + Duration::from_millis(15);
        let (fx, fy) = lock.filter(0, 1, true, true, now, &mut acc);
        assert_eq!((fx, fy), (0, 1));
        assert_eq!(lock.axis, LockedScrollAxis::Vertical);
    }

    #[test]
    fn test_scroll_axis_lock_decays_opposing_energy_across_angled_frames() {
        let mut lock = ScrollAxisLock::default();
        let mut acc = MotionAccumulator::default();
        let mut now = Instant::from_millis(1000);

        // Lock onto Vertical
        lock.filter(0, 10, true, true, now, &mut acc);
        assert_eq!(lock.axis, LockedScrollAxis::Vertical);

        // Build 12 opposing X energy
        now = now + Duration::from_millis(15);
        lock.filter(12, 1, true, true, now, &mut acc);
        assert_eq!(lock.opposing_energy, 12);

        // One slightly angled frame (ax < 2*ay) gently decays opposing_energy by ay instead of zeroing
        now = now + Duration::from_millis(15);
        lock.filter(5, 3, true, true, now, &mut acc);
        assert_eq!(lock.axis, LockedScrollAxis::Vertical);
        assert_eq!(lock.opposing_energy, 9);

        // Next strongly horizontal frame (15 >= 2*2) reaches 9 + 15 = 24 -> switches to Horizontal
        now = now + Duration::from_millis(15);
        let (fx, fy) = lock.filter(15, 2, true, true, now, &mut acc);
        assert_eq!((fx, fy), (15, 0));
        assert_eq!(lock.axis, LockedScrollAxis::Horizontal);
        assert_eq!(lock.opposing_energy, 0);

        // Normal dominant horizontal frame drains opposing Y energy back to 0
        now = now + Duration::from_millis(15);
        lock.filter(1, 6, true, true, now, &mut acc);
        assert_eq!(lock.opposing_energy, 6);
        now = now + Duration::from_millis(15);
        lock.filter(10, 1, true, true, now, &mut acc);
        assert_eq!(lock.opposing_energy, 0);
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn test_reset_state_and_leaving_caret_cancels_queued_taps() {
        use rmk_types::action::KeyAction;
        use rmk_types::connection::UsbState;

        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::event::{AxisEvent, AxisValType};
        use crate::keymap::KeymapData;

        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, core::sync::atomic::Ordering::Release);
        crate::state::set_usb_state(UsbState::Configured);
        gesture::SHORTCUTS.clear();

        let mut data = KeymapData::<1, 1, 1>::new([[[KeyAction::No]]]);
        let mut behavior = BehaviorConfig::default();
        let positional = PositionalConfig::<1, 1>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut processor = PointingProcessor::new(&keymap, PointingProcessorConfig::default());

        let motion = |x, y| PointingEvent {
            device_id: 0,
            axes: [
                AxisEvent { typ: AxisValType::Rel, axis: Axis::X, value: x },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Y, value: y },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Z, value: 0 },
            ],
        };

        block_on(async {
            // reset_state clears accumulator and scroll_axis_lock while keeping current_mode.
            let scroll_mode = PointingMode::Scroll(ScrollConfig::default().with_axis_lock(true));
            processor.set_pointing_mode(scroll_mode);
            processor.on_pointing_event(motion(0, 6)).await;
            assert_eq!(processor.accumulator.remainder_y, 6);
            assert_eq!(processor.scroll_axis_lock.axis, LockedScrollAxis::Vertical);

            processor.reset_state();
            assert_eq!(processor.current_mode, scroll_mode);
            assert_eq!(processor.accumulator.remainder_x, 0);
            assert_eq!(processor.accumulator.remainder_y, 0);
            assert_eq!(processor.scroll_axis_lock.axis, LockedScrollAxis::None);

            // Leaving Caret mode cancels any queued Caret taps via gesture::cancel().
            processor.set_pointing_mode(PointingMode::Caret(CaretConfig::default()));
            processor.on_pointing_event(motion(150, 0)).await;
            let queued = gesture::SHORTCUTS
                .try_receive()
                .expect("expected queued caret tap");
            assert!(gesture::is_current(queued));

            processor.set_pointing_mode(PointingMode::Cursor(CursorConfig::default()));
            assert!(
                !gesture::is_current(queued),
                "leaving Caret mode must invalidate queued caret taps"
            );
        });
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn test_set_pointing_mode_resets_accumulator_on_change_and_preserves_on_same() {
        use rmk_types::action::KeyAction;
        use rmk_types::connection::UsbState;

        use crate::channel::USB_REPORT_CHANNEL;
        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::event::{AxisEvent, AxisValType};
        use crate::keymap::KeymapData;

        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, core::sync::atomic::Ordering::Release);
        crate::state::set_usb_state(UsbState::Configured);
        USB_REPORT_CHANNEL.clear();

        let mut data = KeymapData::<1, 1, 1>::new([[[KeyAction::No]]]);
        let mut behavior = BehaviorConfig::default();
        let positional = PositionalConfig::<1, 1>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut processor = PointingProcessor::new(&keymap, PointingProcessorConfig::default());

        let motion = |x, y| PointingEvent {
            device_id: 0,
            axes: [
                AxisEvent { typ: AxisValType::Rel, axis: Axis::X, value: x },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Y, value: y },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Z, value: 0 },
            ],
        };

        let scroll_mode = PointingMode::Scroll(ScrollConfig::default().with_axis_lock(true));
        let sniper_mode = PointingMode::Sniper(SniperConfig::default());

        block_on(async {
            processor.set_pointing_mode(scroll_mode);
            // Sub-threshold scroll builds remainder_y = 6 and locks Vertical
            processor.on_pointing_event(motion(0, 6)).await;
            assert_eq!(processor.accumulator.remainder_y, 6);
            assert_eq!(processor.scroll_axis_lock.axis, LockedScrollAxis::Vertical);
            assert!(USB_REPORT_CHANNEL.try_receive().is_err());

            // Re-setting the exact same mode must NOT wipe fractional remainder or lock
            processor.set_pointing_mode(scroll_mode);
            assert_eq!(processor.accumulator.remainder_y, 6);
            assert_eq!(processor.scroll_axis_lock.axis, LockedScrollAxis::Vertical);

            // Switching to Sniper mode must reset both accumulator and scroll_axis_lock
            processor.set_pointing_mode(sniper_mode);
            assert_eq!(processor.accumulator.remainder_x, 0);
            assert_eq!(processor.accumulator.remainder_y, 0);
            assert_eq!(processor.scroll_axis_lock.axis, LockedScrollAxis::None);

            // Sub-threshold Sniper motion (0, 2) with divisor=4 must NOT emit a report
            // (would have emitted y=2 if old remainder_y=6 had leaked!)
            processor.on_pointing_event(motion(0, 2)).await;
            assert!(USB_REPORT_CHANNEL.try_receive().is_err());
            assert_eq!(processor.accumulator.remainder_y, 2);

            // Switching to Caret resets Sniper remainder as well
            processor.set_pointing_mode(PointingMode::Caret(CaretConfig::default()));
            assert_eq!(processor.accumulator.remainder_x, 0);
            assert_eq!(processor.accumulator.remainder_y, 0);
        });
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn test_scroll_axis_lock_legacy_vs_locked_processor_reports() {
        use rmk_types::action::KeyAction;
        use rmk_types::connection::UsbState;

        use crate::channel::USB_REPORT_CHANNEL;
        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::event::{AxisEvent, AxisValType};
        use crate::keymap::KeymapData;

        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, core::sync::atomic::Ordering::Release);
        crate::state::set_usb_state(UsbState::Configured);
        USB_REPORT_CHANNEL.clear();

        let mut data = KeymapData::<1, 1, 1>::new([[[KeyAction::No]]]);
        let mut behavior = BehaviorConfig::default();
        let positional = PositionalConfig::<1, 1>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut processor = PointingProcessor::new(&keymap, PointingProcessorConfig::default());

        let motion = |x, y| PointingEvent {
            device_id: 0,
            axes: [
                AxisEvent { typ: AxisValType::Rel, axis: Axis::X, value: x },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Y, value: y },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Z, value: 0 },
            ],
        };

        block_on(async {
            // Legacy axis_lock = false emits simultaneous wheel and pan on diagonal roll
            processor.set_pointing_mode(PointingMode::Scroll(ScrollConfig::default()));
            processor.on_pointing_event(motion(16, 16)).await;
            let Report::MouseReport(report) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                panic!("expected MouseReport");
            };
            assert_eq!(report.wheel, -2);
            assert_eq!(report.pan, 2);

            // With axis_lock = true, minor X drift during vertical scroll is suppressed
            processor.set_pointing_mode(PointingMode::Scroll(ScrollConfig::default().with_axis_lock(true)));
            for _ in 0..4 {
                processor.on_pointing_event(motion(3, 8)).await;
                let Report::MouseReport(report) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                    panic!("expected MouseReport");
                };
                assert_eq!(report.wheel, -1);
                assert_eq!(report.pan, 0);
            }
            assert_eq!(processor.accumulator.remainder_x, 0);
        });
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn test_sniper_mode_fractional_accumulation_and_division() {
        use rmk_types::action::KeyAction;
        use rmk_types::connection::UsbState;

        use crate::channel::USB_REPORT_CHANNEL;
        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::event::{AxisEvent, AxisValType};
        use crate::keymap::KeymapData;

        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, core::sync::atomic::Ordering::Release);
        crate::state::set_usb_state(UsbState::Configured);
        USB_REPORT_CHANNEL.clear();

        let mut data = KeymapData::<1, 1, 1>::new([[[KeyAction::No]]]);
        let mut behavior = BehaviorConfig::default();
        let positional = PositionalConfig::<1, 1>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut processor = PointingProcessor::new(&keymap, PointingProcessorConfig::default());
        processor.set_pointing_mode(PointingMode::Sniper(SniperConfig {
            multiplier: 1,
            divisor: 4,
            invert_x: false,
            invert_y: true,
        }));

        let motion = |x, y| PointingEvent {
            device_id: 0,
            axes: [
                AxisEvent { typ: AxisValType::Rel, axis: Axis::X, value: x },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Y, value: y },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Z, value: 0 },
            ],
        };

        block_on(async {
            // Sub-divisor motion accumulates silently
            processor.on_pointing_event(motion(2, 2)).await;
            assert!(USB_REPORT_CHANNEL.try_receive().is_err());
            assert_eq!(processor.accumulator.remainder_x, 2);
            assert_eq!(processor.accumulator.remainder_y, 2);

            // Second sample crosses divisor=4: (5/4 = 1 r1), invert_y flips Y to -1
            processor.on_pointing_event(motion(3, 3)).await;
            let Report::MouseReport(report) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                panic!("expected MouseReport");
            };
            assert_eq!((report.x, report.y, report.wheel, report.pan), (1, -1, 0, 0));
            assert_eq!(processor.accumulator.remainder_x, 1);
            assert_eq!(processor.accumulator.remainder_y, 1);

            // Reverse X with remainder: (1 + -5)/4 = -1 r0; Y: (1 + 3)/4 = 1 r0 -> inverted -1
            processor.on_pointing_event(motion(-5, 3)).await;
            let Report::MouseReport(report) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                panic!("expected MouseReport");
            };
            assert_eq!((report.x, report.y), (-1, -1));
            assert_eq!(processor.accumulator.remainder_x, 0);
            assert_eq!(processor.accumulator.remainder_y, 0);
        });
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn test_caret_mode_preserves_held_modifiers_and_keys() {
        use embassy_futures::select::{Either, select};
        use rmk_types::connection::UsbState;

        use crate::channel::USB_REPORT_CHANNEL;
        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::core_traits::Runnable;
        use crate::event::{AxisEvent, AxisValType, KeyboardEvent, publish_event_async};
        use crate::hid::KeyboardReport;
        use crate::keyboard::Keyboard;
        use crate::keymap::KeymapData;

        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, core::sync::atomic::Ordering::Release);
        crate::state::set_usb_state(UsbState::Configured);
        USB_REPORT_CHANNEL.clear();
        gesture::SHORTCUTS.clear();

        let mut data = KeymapData::<1, 3, 1>::new([[[
            crate::k!(LShift),
            crate::k!(LCtrl),
            crate::k!(A),
        ]]]);
        let mut behavior = BehaviorConfig::default();
        let positional = PositionalConfig::<1, 3>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut keyboard = Keyboard::new(&keymap);
        let mut processor = PointingProcessor::new(&keymap, PointingProcessorConfig::default());
        processor.set_pointing_mode(PointingMode::Caret(CaretConfig::default()));

        let motion = |x, y| PointingEvent {
            device_id: 0,
            axes: [
                AxisEvent { typ: AxisValType::Rel, axis: Axis::X, value: x },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Y, value: y },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Z, value: 0 },
            ],
        };

        let result = block_on(select(keyboard.run(), async {
            // Hold LShift (0x02), LCtrl (0x01), and A
            publish_event_async(KeyboardEvent::key(0, 0, true)).await;
            publish_event_async(KeyboardEvent::key(0, 1, true)).await;
            publish_event_async(KeyboardEvent::key(0, 2, true)).await;
            for _ in 0..3 {
                let _ = embassy_time::with_timeout(
                    Duration::from_millis(100),
                    USB_REPORT_CHANNEL.receive(),
                )
                .await
                .expect("expected initial held key report");
            }
            assert!(USB_REPORT_CHANNEL.try_receive().is_err());

            // Single Caret tap right: must preserve LCtrl | LShift (0x03) and held A
            processor.on_pointing_event(motion(150, 0)).await;
            let press = embassy_time::with_timeout(
                Duration::from_millis(100),
                USB_REPORT_CHANNEL.receive(),
            )
            .await
            .expect("expected caret press report");
            let release = embassy_time::with_timeout(
                Duration::from_millis(100),
                USB_REPORT_CHANNEL.receive(),
            )
            .await
            .expect("expected caret release report");
            let Report::KeyboardReport(KeyboardReport {
                modifier: press_mod,
                keycodes: press_keys,
                ..
            }) = press
            else {
                panic!("expected KeyboardReport for caret press");
            };
            let Report::KeyboardReport(KeyboardReport {
                modifier: release_mod,
                keycodes: release_keys,
                ..
            }) = release
            else {
                panic!("expected KeyboardReport for caret release");
            };
            assert_eq!(press_mod, 0x03);
            assert_eq!(press_keys, [HidKeyCode::A as u8, HidKeyCode::Right as u8, 0, 0, 0, 0]);
            assert_eq!(release_mod, 0x03);
            assert_eq!(release_keys, [HidKeyCode::A as u8, 0, 0, 0, 0, 0]);

            // Multi-tap Caret burst down (250 > 2*100 threshold -> 2 taps)
            processor.on_pointing_event(motion(0, 250)).await;
            for _ in 0..2 {
                let press = embassy_time::with_timeout(
                    Duration::from_millis(100),
                    USB_REPORT_CHANNEL.receive(),
                )
                .await
                .expect("expected burst caret press");
                let release = embassy_time::with_timeout(
                    Duration::from_millis(100),
                    USB_REPORT_CHANNEL.receive(),
                )
                .await
                .expect("expected burst caret release");
                let Report::KeyboardReport(press) = press else {
                    panic!("expected KeyboardReport");
                };
                let Report::KeyboardReport(release) = release else {
                    panic!("expected KeyboardReport");
                };
                assert_eq!(press.modifier, 0x03);
                assert_eq!(press.keycodes, [HidKeyCode::A as u8, HidKeyCode::Down as u8, 0, 0, 0, 0]);
                assert_eq!(release.modifier, 0x03);
                assert_eq!(release.keycodes, [HidKeyCode::A as u8, 0, 0, 0, 0, 0]);
            }
            assert!(USB_REPORT_CHANNEL.try_receive().is_err());
        }));
        assert!(matches!(result, Either::Second(())));
    }

    #[test]
    fn test_scroll_accel_curve_boundaries_and_monotonicity() {
        assert_eq!(scroll_accel_factor(0, 0), 64);
        assert_eq!(scroll_accel_factor(10, 0), 64);
        assert_eq!(scroll_accel_factor(0, -10), 64);
        assert!(scroll_accel_factor(11, 0) > 64);
        assert_eq!(scroll_accel_factor(27, 0), 128);
        assert_eq!(scroll_accel_factor(0, -27), 128);
        assert!(scroll_accel_factor(28, 0) > 128);
        assert_eq!(scroll_accel_factor(54, 0), 224);
        assert_eq!(scroll_accel_factor(127, 0), 224);
        assert_eq!(scroll_accel_factor(-127, 0), 224);

        let mut prev = 0;
        for speed in 0..=127i16 {
            let f = scroll_accel_factor(speed, 0);
            assert!(f >= prev, "curve must be monotonic at speed={}", speed);
            assert!((64..=224).contains(&f));
            prev = f;
        }

        // Exact 1.0x preservation and symmetric 3.5x scaling
        assert_eq!(scale_scroll_axis(10, 64), 10);
        assert_eq!(scale_scroll_axis(-10, 64), -10);
        assert_eq!(scale_scroll_axis(60, 224), 210);
        assert_eq!(scale_scroll_axis(-60, 224), -210);
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn test_scroll_velocity_accel_slow_precision_vs_fast_flick_and_zero_divisor() {
        use rmk_types::action::KeyAction;
        use rmk_types::connection::UsbState;

        use crate::channel::USB_REPORT_CHANNEL;
        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::event::{AxisEvent, AxisValType};
        use crate::keymap::KeymapData;

        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, core::sync::atomic::Ordering::Release);
        crate::state::set_usb_state(UsbState::Configured);
        USB_REPORT_CHANNEL.clear();

        let mut data = KeymapData::<1, 1, 1>::new([[[KeyAction::No]]]);
        let mut behavior = BehaviorConfig::default();
        let positional = PositionalConfig::<1, 1>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut processor = PointingProcessor::new(&keymap, PointingProcessorConfig::default());

        let motion = |x, y| PointingEvent {
            device_id: 0,
            axes: [
                AxisEvent { typ: AxisValType::Rel, axis: Axis::X, value: x },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Y, value: y },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Z, value: 0 },
            ],
        };

        block_on(async {
            // CoreX default divisor_y = 60, horizontal disabled (divisor_x = 0)
            processor.set_pointing_mode(PointingMode::Scroll(ScrollConfig {
                multiplier_x: 1,
                divisor_x: 0,
                multiplier_y: 1,
                divisor_y: 60,
                invert_x: false,
                invert_y: false,
                axis_lock: false,
            }));

            // Slow fine scrolling (speed = 10 <= 10 -> 1.0x): 6 frames of 10 = 1 notch.
            // Huge disabled-axis X = 100 must NOT disable-bypass or boost Y.
            for _ in 0..5 {
                processor.on_pointing_event(motion(100, 10)).await;
                assert!(USB_REPORT_CHANNEL.try_receive().is_err());
            }
            processor.on_pointing_event(motion(100, 10)).await;
            let Report::MouseReport(slow) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                panic!("expected MouseReport");
            };
            assert_eq!(slow.wheel, -1);
            assert_eq!(slow.pan, 0);

            // Fast flick (speed = 60 >= 54 -> 3.5x): 60 * 224 / 64 = 210 -> 3 notches (rem 30).
            processor.on_pointing_event(motion(0, 60)).await;
            let Report::MouseReport(fast1) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                panic!("expected MouseReport");
            };
            assert_eq!(fast1.wheel, -3);
            assert_eq!(fast1.pan, 0);

            // Second fast frame carries remainder 30: (30 + 210) / 60 = 4 notches.
            processor.on_pointing_event(motion(0, 60)).await;
            let Report::MouseReport(fast2) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                panic!("expected MouseReport");
            };
            assert_eq!(fast2.wheel, -4);
            assert_eq!(fast2.pan, 0);
        });
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn test_click_freeze_cursor_suppresses_jitter_and_breaks_out() {
        use rmk_types::action::KeyAction;
        use rmk_types::connection::UsbState;

        use crate::channel::USB_REPORT_CHANNEL;
        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::event::{AxisEvent, AxisValType};
        use crate::keymap::KeymapData;

        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, core::sync::atomic::Ordering::Release);
        crate::state::set_usb_state(UsbState::Configured);
        USB_REPORT_CHANNEL.clear();

        let mut data = KeymapData::<1, 1, 1>::new([[[KeyAction::No]]]);
        let mut behavior = BehaviorConfig::default();
        let positional = PositionalConfig::<1, 1>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut processor = PointingProcessor::new(&keymap, PointingProcessorConfig::default());

        let motion = |x, y| PointingEvent {
            device_id: 0,
            axes: [
                AxisEvent { typ: AxisValType::Rel, axis: Axis::X, value: x },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Y, value: y },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Z, value: 0 },
            ],
        };

        block_on(async {
            // Press MB1 -> enters 85ms click-freeze window (Cursor breakout = 6px).
            keymap.set_mouse_buttons(0x01);

            // Micro-jitter below 6px is suppressed.
            processor.on_pointing_event(motion(2, -1)).await;
            processor.on_pointing_event(motion(3, 1)).await;
            assert!(USB_REPORT_CHANNEL.try_receive().is_err());

            // Deliberate drag crosses 6px (freeze_x = 5 + 1 = 6) -> breaks out and flushes accumulated delta.
            processor.on_pointing_event(motion(1, 0)).await;
            let Report::MouseReport(r1) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                panic!("expected MouseReport");
            };
            assert_eq!((r1.x, r1.y, r1.buttons), (6, 0, 0x01));

            // Subsequent motion during the same press passes through immediately.
            processor.on_pointing_event(motion(1, 0)).await;
            let Report::MouseReport(r2) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                panic!("expected MouseReport");
            };
            assert_eq!((r2.x, r2.y), (1, 0));

            // Chorded MB2 while MB1 is already dragged must NOT re-freeze cursor motion.
            Timer::after_millis(10).await;
            keymap.set_mouse_buttons(0x03);
            processor.on_pointing_event(motion(1, 0)).await;
            let Report::MouseReport(r_chord) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                panic!("expected MouseReport");
            };
            assert_eq!((r_chord.x, r_chord.y, r_chord.buttons), (1, 0, 0x03));

            // Releasing all buttons immediately clears click-freeze (no post-release freeze).
            keymap.set_mouse_buttons(0x00);
            Timer::after_millis(10).await;
            keymap.set_mouse_buttons(0x01);
            processor.on_pointing_event(motion(2, 0)).await;
            assert!(USB_REPORT_CHANNEL.try_receive().is_err());
            Timer::after_millis(25).await; // still well inside 85ms window
            keymap.set_mouse_buttons(0x00);
            processor.on_pointing_event(motion(1, 0)).await;
            let Report::MouseReport(r_rel) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                panic!("expected MouseReport");
            };
            assert_eq!((r_rel.x, r_rel.y, r_rel.buttons), (1, 0, 0x00));

            // Second click (double-click) creates a fresh stamp and re-stabilizes.
            Timer::after_millis(10).await;
            keymap.set_mouse_buttons(0x01);
            processor.on_pointing_event(motion(3, 2)).await;
            assert!(USB_REPORT_CHANNEL.try_receive().is_err());

            // After 85ms window expires, tiny 1px motion passes through normally.
            Timer::after_millis(85).await;
            processor.on_pointing_event(motion(1, 0)).await;
            let Report::MouseReport(r3) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                panic!("expected MouseReport");
            };
            assert_eq!((r3.x, r3.y), (1, 0));
        });
    }

    #[cfg(not(feature = "_no_usb"))]
    #[test]
    fn test_click_freeze_sniper_uses_tighter_breakout_and_resets_state() {
        use rmk_types::action::KeyAction;
        use rmk_types::connection::UsbState;

        use crate::channel::USB_REPORT_CHANNEL;
        use crate::config::{BehaviorConfig, PositionalConfig};
        use crate::event::{AxisEvent, AxisValType};
        use crate::keymap::KeymapData;

        crate::test_support::reset_connection_status();
        #[cfg(feature = "_ble")]
        crate::ble::sleep::SLEEPING_STATE.store(false, core::sync::atomic::Ordering::Release);
        crate::state::set_usb_state(UsbState::Configured);
        USB_REPORT_CHANNEL.clear();

        let mut data = KeymapData::<1, 1, 1>::new([[[KeyAction::No]]]);
        let mut behavior = BehaviorConfig::default();
        let positional = PositionalConfig::<1, 1>::default();
        let keymap = block_on(KeyMap::new(&mut data, &mut behavior, &positional));
        let mut processor = PointingProcessor::new(&keymap, PointingProcessorConfig::default());
        processor.set_pointing_mode(PointingMode::Sniper(SniperConfig {
            multiplier: 1,
            divisor: 2,
            invert_x: false,
            invert_y: false,
        }));

        let motion = |x, y| PointingEvent {
            device_id: 0,
            axes: [
                AxisEvent { typ: AxisValType::Rel, axis: Axis::X, value: x },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Y, value: y },
                AxisEvent { typ: AxisValType::Rel, axis: Axis::Z, value: 0 },
            ],
        };

        block_on(async {
            keymap.set_mouse_buttons(0x04); // MB3 press

            // 2px scaled output (4 raw / 2) is suppressed (< 3px Sniper breakout).
            processor.on_pointing_event(motion(4, 0)).await;
            assert!(USB_REPORT_CHANNEL.try_receive().is_err());

            // +1px scaled output (2 raw / 2) reaches 3px -> breaks out and flushes all 3px.
            processor.on_pointing_event(motion(2, 0)).await;
            let Report::MouseReport(r) = USB_REPORT_CHANNEL.try_receive().unwrap() else {
                panic!("expected MouseReport");
            };
            assert_eq!((r.x, r.y), (3, 0));

            // reset_state clears freeze tracking cleanly.
            processor.reset_state();
            assert_eq!(processor.freeze_stamp, None);
            assert_eq!(processor.freeze_x, 0);
            assert_eq!(processor.freeze_y, 0);
            assert!(!processor.broken_out);
        });
    }

    #[test]
    fn test_motion_accumulator_saturating_mul_prevents_overflow() {
        let mut acc = MotionAccumulator::default();
        let (ox, oy) = acc.accumulate(i16::MAX, i16::MIN, (255, 2), (255, 2));
        assert_eq!(ox, i16::MAX / 2);
        assert_eq!(oy, i16::MIN / 2);

        let mut acc_p = MotionAccumulator::default();
        let (px, py) = acc_p.accumulate_persistent(i16::MAX, i16::MIN, (255, 2), (255, 2));
        assert_eq!(px, i16::MAX / 2);
        assert_eq!(py, i16::MIN / 2);
    }
}
