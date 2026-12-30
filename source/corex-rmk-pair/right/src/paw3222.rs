use crate::paw_wire::{PawWire, Wire};
#[cfg(feature="raytac-l-rev1")]
type HostMap<'a> = ();
#[cfg(not(feature="raytac-l-rev1"))]
type HostMap<'a> = rmk::keymap::KeyMap<'a>;
use crate::paw3222_schedule::{MotionSchedule, Wait};
use embassy_nrf::gpio::{Flex, Input, Output, OutputDrive, Pull};
use embassy_time::{Duration, Instant, Timer};
use rmk::embassy_futures::select::{Either, select};
use rmk::event::{
    Axis, AxisEvent, AxisValType, EventSubscriber, PointingEvent, SleepStateEvent, publish_event,
};
use rmk::macros::processor;
use rmk::processor::{PollingProcessor, Processor};

pub const SENSOR_COUNT: usize = if cfg!(all(feature = "raytac-r-a14", not(feature = "encoder-fpc-port1"))) { 2 } else { 1 };
/// Keep PAW3222 in Sleep1-only (~32ms optical wake) after recent ball motion,
/// then re-enable Sleep2 (~15-25 uA) during pure typing or idle periods.
const BALL_SLEEP1_WINDOW: Duration = Duration::from_secs(20);
const UNFRAMED_INTER_CMD_US: u32 = 30;

/// One registration keeps board-specific pins inside the initializer's cfg
/// blocks. Each sensor still owns its IRQ wait, sleep subscription and retry
/// schedule, so a missing module never stalls the other port.
pub struct PawSensors<'a> {
    primary: Paw3222<'a>,
    secondary: Option<Paw3222<'a>>,
}

impl<'a> PawSensors<'a> {
    pub fn new(primary: Paw3222<'a>, secondary: Option<Paw3222<'a>>) -> Self {
        Self { primary, secondary }
    }

    // register_processor(poll) invokes this method directly. There is no
    // wrapper event subscriber; the two drivers handle their own events.
    pub async fn polling_loop(&mut self) -> ! {
        if let Some(secondary) = self.secondary.as_mut() {
            loop {
                rmk::embassy_futures::join::join(
                    self.primary.polling_loop(), secondary.polling_loop(),
                ).await;
            }
        } else {
            self.primary.polling_loop().await
        }
    }
}

pub struct GpioWire {
    pub sck: Output<'static>,
    pub sdio: Flex<'static>,
}
impl Wire for GpioWire {
    // The published PAW3222 transaction gives the sensor 10 us to turn
    // SDIO around. Preserve the established timing on other boards.
    const READ_TURNAROUND_US: u32 = if cfg!(feature = "minew-r-rev1_1") { 10 } else { 4 };

    fn clock(&mut self, h: bool) {
        if h {
            self.sck.set_high()
        } else {
            self.sck.set_low()
        }
    }
    fn output(&mut self, yes: bool) {
        if yes {
            self.sdio.set_as_output(OutputDrive::Standard)
        } else {
            self.sdio.set_as_input(Pull::None)
        }
    }
    fn data(&mut self, h: bool) {
        if h {
            self.sdio.set_high()
        } else {
            self.sdio.set_low()
        }
    }
    fn sample(&mut self) -> bool {
        self.sdio.is_high()
    }
    fn delay_us(&mut self, us: u32) {
        cortex_m::asm::delay(us * 64);
    }
}

/// Own all three bus signals together so every register read and write is
/// framed by the same NCS pin. The routed PAW carrier connects FPC pin 1 to NCS.
struct SensorWire {
    gpio: GpioWire,
    ncs: Flex<'static>,
}
impl Wire for SensorWire {
    const READ_TURNAROUND_US: u32 = GpioWire::READ_TURNAROUND_US;
    const FRAMED: bool = cfg!(feature = "minew-r-rev1_1");

    fn select(&mut self, active: bool) {
        if active { self.ncs.set_low(); } else { self.ncs.set_high(); }
    }
    fn clock(&mut self, high: bool) { self.gpio.clock(high); }
    fn output(&mut self, enabled: bool) { self.gpio.output(enabled); }
    fn data(&mut self, high: bool) { self.gpio.data(high); }
    fn sample(&mut self) -> bool { self.gpio.sample() }
    fn delay_us(&mut self, us: u32) { self.gpio.delay_us(us); }
}

#[processor(subscribe = [SleepStateEvent])]
pub struct Paw3222<'a> {
    keymap: &'a HostMap<'a>,
    device_id: u8,
    bus: PawWire<SensorWire>,
    motion: Input<'static>,
    _battery_enable: Option<Output<'static>>,
    _j3_reset: Option<Input<'static>>,
    ready: bool,
    retry_at: Instant,
    attempts: u8,
    polls: u32,
    sleeping: bool,
    sleep2_enabled: bool,
    sleep2_deadline: Option<Instant>,
    schedule: MotionSchedule,
}
impl<'a> Paw3222<'a> {
    pub fn new(
        keymap: &'a HostMap<'a>,
        device_id: u8,
        bus: GpioWire,
        motion: Input<'static>,
        mut chip_select_or_aux: Flex<'static>,
        battery_enable: Option<Output<'static>>,
        j3_reset: Option<Input<'static>>,
    ) -> Self {
        chip_select_or_aux.set_low();
        #[cfg(feature = "minew-r-rev1_1")]
        // Nordic S0D1: drive LOW, release HIGH with a weak pull-up. Never
        // push-pull HIGH against an older carrier that straps this line LOW.
        chip_select_or_aux.set_as_input_output(Pull::Up, OutputDrive::Standard0Disconnect1);
        #[cfg(not(feature = "minew-r-rev1_1"))]
        chip_select_or_aux.set_as_output(OutputDrive::Standard);
        Self {
            keymap,
            device_id,
            bus: PawWire(SensorWire { gpio: bus, ncs: chip_select_or_aux }),
            motion,
            _battery_enable: battery_enable,
            _j3_reset: j3_reset,
            ready: false,
            retry_at: Instant::now() + embassy_time::Duration::from_millis(500),
            attempts: 0,
            polls: 0,
            sleeping: false,
            sleep2_enabled: true,
            sleep2_deadline: None,
            schedule: MotionSchedule::new(embassy_time::TICK_HZ),
        }
    }
    fn port(&self) -> &'static str {
        if self.device_id == 0 || cfg!(feature="raytac-l-rev1") { "J4" } else { "J3" }
    }
    fn inter_cmd_delay(&mut self) {
        if !SensorWire::FRAMED {
            self.bus.0.delay_us(UNFRAMED_INTER_CMD_US);
        }
    }
    fn set_sleep2_enabled(&mut self, enable_sleep2: bool) -> bool {
        if self.bus.read(0x00) != 0x30 {
            return false;
        }
        self.inter_cmd_delay();
        self.bus.write(0x09, 0x5a);
        self.inter_cmd_delay();
        let op = self.bus.read(0x05);
        self.inter_cmd_delay();
        if op == 0xff {
            self.bus.write(0x09, 0x00);
            self.inter_cmd_delay();
            return false;
        }
        let next = if enable_sleep2 {
            op | 0x18
        } else {
            (op & !0x18) | 0x08
        };
        if next != op {
            self.bus.write(0x05, next);
            self.inter_cmd_delay();
        }
        self.bus.write(0x09, 0x00);
        self.inter_cmd_delay();
        self.sleep2_enabled = enable_sleep2;
        true
    }
    fn maybe_reenable_sleep2(&mut self, now: Instant) {
        let Some(deadline) = self.sleep2_deadline else {
            return;
        };
        if now < deadline {
            return;
        }
        if self.sleep2_enabled || self.set_sleep2_enabled(true) {
            self.sleep2_deadline = None;
        } else {
            // Transient bus glitch: back off instead of spin-looping at `deadline`.
            self.sleep2_deadline = Some(now + Duration::from_secs(5));
        }
    }
    async fn on_sleep_state_event(&mut self, event: SleepStateEvent) {
        self.sleeping = event.0;
        // Keep rest modes, power and motion detection alive. A carrier can
        // strap NCS LOW, making recovery from forced power-down unreliable.
        // A normal wake must NOT reset the sensor or drain its first movement.
        // Sleep1-only (~32ms optical wake) is gated on recent ball motion
        // (`BALL_SLEEP1_WINDOW`), not keyboard typing; entering keyboard sleep
        // immediately restores Sleep2 (~15-25 uA).
        if self.sleeping {
            self.sleep2_deadline = None;
            if self.ready && !self.sleep2_enabled {
                let _ = self.set_sleep2_enabled(true);
            }
        }
        log::info!(
            "PAW3222 {} {}: motion IRQ armed, sensor power retained", self.port(),
            if event.0 { "idle" } else { "awake" }
        );
    }
    async fn poll(&mut self) {
        if !self.ready {
            if Instant::now() < self.retry_at {
                return;
            }
            // Requiring a valid ID before resetting strands a sensor that
            // did not start cleanly. Retry the complete reset/probe sequence
            // on Minew, asynchronously so the other port keeps running.
            #[cfg(feature = "minew-r-rev1_1")]
            let id = self.bus.reset_and_probe(Timer::after_millis).await;
            #[cfg(not(feature = "minew-r-rev1_1"))]
            let id = self.bus.read(0x00);
            if id != 0x30 {
                #[cfg(all(feature = "minew-r-rev1_1", feature = "paw-line-diagnostics"))]
                {
                    crate::paw_line_diagnostics::probe(self.device_id, &mut self.bus.0.gpio).await;
                    self.retry_at = Instant::now() + Duration::from_secs(2);
                    return;
                }
                self.attempts = self.attempts.saturating_add(1);
                if self.attempts == 1 || self.attempts == 10 || cfg!(feature = "paw-diagnostics") {
                    log::warn!("PAW3222 {} ID={id:02x}, expected 30; no motion output", self.port());
                }
                self.retry_at = Instant::now()
                    + embassy_time::Duration::from_millis(if cfg!(feature = "minew-r-rev1_1") {
                        // Missing modules must not be reset in a tight loop.
                        2000
                    } else if self.attempts < 10 {
                        100
                    } else {
                        2000
                    });
                return;
            }
            #[cfg(not(feature = "minew-r-rev1_1"))]
            {
                let cfg = self.bus.read(0x06);
                self.bus.write(0x06, cfg | 0x80);
                Timer::after_millis(2).await;
            }
            self.sleep2_deadline = None;
            let _ = self.set_sleep2_enabled(true);
            for reg in [0x02, 0x03, 0x04, 0x12] {
                let _ = self.bus.read(reg);
            }
            let check = self.bus.read(0x00);
            if check != 0x30 {
                self.retry_at = Instant::now() + embassy_time::Duration::from_millis(
                    if cfg!(feature = "minew-r-rev1_1") { 2000 } else { 100 }
                );
                return;
            }
            self.ready = true;
            self.schedule.on_ready(Instant::now().as_ticks());
            log::info!("CoreX RMK PAW3222 {} ready: ID=30, motion IRQ, 10ms active interval", self.port());
            return;
        }
        self.schedule.on_sample(Instant::now().as_ticks());
        let status = self.bus.read(0x02);
        if status == 0xff && self.bus.read(0x00) != 0x30 {
            self.ready = false;
            self.sleep2_deadline = None;
            self.sleep2_enabled = true;
            self.attempts = 0;
            self.retry_at = Instant::now() + embassy_time::Duration::from_millis(100);
            log::warn!("PAW3222 {} lost valid ID; motion suppressed until reinitialization", self.port());
            return;
        }
        if status & 0x80 == 0 {
            return;
        }
        let dx = (self.bus.read(0x03) as i8) as i16;
        let dy = (self.bus.read(0x04) as i8) as i16;
        if dx == 0 && dy == 0 {
            return;
        }
        // Keep Sleep1-only (~32ms wake) active for BALL_SLEEP1_WINDOW after
        // actual ball movement, rather than during pure typing sessions.
        self.sleep2_deadline = Some(Instant::now() + BALL_SLEEP1_WINDOW);
        if self.sleep2_enabled {
            let _ = self.set_sleep2_enabled(false);
        }
        // Publish raw counts. The output controller selects the mode and
        // applies gain once, so a queued layer change cannot reinterpret
        // already-scaled cursor data as scrolling (or the reverse).
        // Apply Vial's persisted AML setting before any motion subscriber sees
        // this sample. Active gesture suppression is checked atomically by RMK's
        // AutoMouseLayerRunner. No 50ms settings timer is needed while idle.
        #[cfg(not(feature="raytac-l-rev1"))]
        rmk::set_auto_mouse_layer_enabled(crate::tuning::aml_enabled(self.keymap));
        publish_event(PointingEvent {
            device_id: self.device_id,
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
        });
        self.polls += 1;
        // Sparse summary: no per-frame logging on the input hot path.
        if self.polls % 128 == 1 {
            log::info!("PAW3222 {} motion reports={}, last raw={dx},{dy}", self.port(), self.polls);
        }
    }
}

impl PollingProcessor for Paw3222<'_> {
    fn interval(&self) -> Duration {
        Duration::from_millis(10)
    }

    async fn update(&mut self) {
        self.poll().await;
    }

    // register_processor(poll) calls this override. There is no fixed ticker:
    // idle is a GPIO level wait with a sparse communication-health deadline.
    async fn polling_loop(&mut self) -> ! {
        let mut events = Self::subscriber();
        loop {
            if !self.ready {
                match select(events.next_event(), Timer::at(self.retry_at)).await {
                    Either::First(event) => self.process(event).await,
                    Either::Second(_) => self.poll().await,
                }
                continue;
            }
            let now = Instant::now();
            self.maybe_reenable_sleep2(now);
            let pending = self.schedule.wait(
                now.as_ticks(),
                self.sleeping,
                self.motion.is_low(),
            );
            let sleep2_deadline = self.sleep2_deadline;
            let wait = async {
                match pending {
                    Wait::Until(deadline) => {
                        Timer::at(Instant::from_ticks(deadline)).await;
                        false // Recheck IRQ after pacing; no need to read if HIGH.
                    }
                    Wait::MotionOrHealth { deadline } => {
                        let mut wake_at = Instant::from_ticks(deadline);
                        let mut sleep2_due = false;
                        if let Some(s2) = sleep2_deadline {
                            if s2 < wake_at {
                                wake_at = s2;
                                sleep2_due = true;
                            }
                        }
                        match select(
                            self.motion.wait_for_low(),
                            Timer::at(wake_at),
                        )
                        .await
                        {
                            Either::First(()) => true,
                            Either::Second(()) => !sleep2_due,
                        }
                    }
                    Wait::Read => true,
                }
            };
            match select(events.next_event(), wait).await {
                Either::First(event) => self.process(event).await,
                Either::Second(true) => self.poll().await,
                Either::Second(false) => {}
            }
        }
    }
}
