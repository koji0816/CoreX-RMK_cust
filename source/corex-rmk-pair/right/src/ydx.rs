// SPDX-License-Identifier: MIT OR Apache-2.0
//! Port1 YDX-C09 trial. Keyboard keys supply clicks; no module button/tap output.
use crate::ydx_wire::{Bus, SLEEP, WAKE, Wire};
use embassy_nrf::gpio::{Flex, Input, Level, OutputDrive, Pull};
use embassy_time::{Duration, Instant, Timer};
use rmk::embassy_futures::select::{Either, select};
use rmk::event::{
    Axis, AxisEvent, AxisValType, EventSubscriber, PointingEvent, SleepStateEvent, publish_event,
};
use rmk::macros::processor;
use rmk::processor::{PollingProcessor, Processor};

pub struct GpioBus {
    pub scl: Flex<'static>,
    pub sda: Flex<'static>,
}
impl GpioBus {
    fn line(pin: &mut Flex<'static>, release: bool) {
        if release {
            pin.set_as_input(Pull::Up);
        } else {
            pin.set_low();
            pin.set_as_output(OutputDrive::Standard);
        }
    }
    pub fn new(mut scl: Flex<'static>, mut sda: Flex<'static>) -> Self {
        // Pull-ups are enabled for the DNP resistor option on TP-FPC.
        // Actual rise time and installed pull-ups remain a hardware test.
        scl.set_level(Level::Low);
        sda.set_level(Level::Low);
        Self::line(&mut scl, true);
        Self::line(&mut sda, true);
        Self { scl, sda }
    }
}
impl Wire for GpioBus {
    fn scl(&mut self, release: bool) {
        Self::line(&mut self.scl, release);
    }
    fn sda(&mut self, release: bool) {
        Self::line(&mut self.sda, release);
    }
    fn clock_high(&mut self) -> bool {
        self.scl.is_high()
    }
    fn data_high(&mut self) -> bool {
        self.sda.is_high()
    }
    fn delay_us(&mut self, us: u32) {
        cortex_m::asm::delay(us * 64);
    }
}

#[processor(subscribe = [SleepStateEvent])]
pub struct Ydx<'a> {
    keymap: &'a rmk::keymap::KeyMap<'a>,
    bus: Bus<GpioBus>,
    interrupt: Input<'static>,
    _unused_ncs: Input<'static>,
    ready: bool,
    sleeping: bool,
    next_poll: Instant,
    errors: u8,
}
impl<'a> Ydx<'a> {
    pub fn new(
        keymap: &'a rmk::keymap::KeyMap<'a>,
        bus: GpioBus,
        interrupt: Input<'static>,
        unused_ncs: Input<'static>,
    ) -> Self {
        Self {
            keymap,
            bus: Bus(bus),
            interrupt,
            _unused_ncs: unused_ncs,
            ready: false,
            sleeping: false,
            next_poll: Instant::now() + Duration::from_millis(500),
            errors: 0,
        }
    }
    async fn on_sleep_state_event(&mut self, event: SleepStateEvent) {
        self.sleeping = event.0;
        if self.sleeping && self.ready {
            let _ = self.bus.write(&SLEEP);
        }
        // Always send WAKE on resume, including a failed previous SLEEP.
        self.ready = false;
        self.next_poll = Instant::now() + Duration::from_millis(100);
        self.errors = 0;
    }
    async fn poll(&mut self) {
        if self.sleeping {
            return;
        }
        if !self.ready {
            self.ready = self.bus.write(&WAKE).is_ok();
            self.next_poll =
                Instant::now() + Duration::from_millis(if self.ready { 100 } else { 2000 });
            if self.ready {
                log::info!("YDX Port1 wake acknowledged; waiting for valid motion report");
            }
            return;
        }
        self.next_poll = Instant::now() + Duration::from_millis(10);
        match self.bus.report() {
            Ok(motion) => {
                self.errors = 0;
                if motion.x == 0 && motion.y == 0 {
                    return;
                }
                rmk::set_auto_mouse_layer_enabled(crate::tuning::aml_enabled(self.keymap));
                let (x, y) = motion.controller_axes();
                publish_event(PointingEvent {
                    device_id: 1,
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
                });
            }
            Err(error) => {
                self.errors = self.errors.saturating_add(1);
                self.next_poll = Instant::now() + Duration::from_millis(50);
                if self.errors >= 3 {
                    log::warn!("YDX Port1 report failed ({error:?}); retrying wake after 2 seconds");
                    self.ready = false;
                    self.next_poll = Instant::now() + Duration::from_millis(2000);
                    self.errors = 0;
                }
            }
        }
    }
}
impl PollingProcessor for Ydx<'_> {
    fn interval(&self) -> Duration {
        Duration::from_millis(10)
    }
    async fn update(&mut self) {
        self.poll().await;
    }
    async fn polling_loop(&mut self) -> ! {
        let mut events = Self::subscriber();
        loop {
            if self.sleeping {
                self.process(events.next_event().await).await;
                continue;
            }
            let ready = self.ready;
            let deadline = self.next_poll;
            let wait = async {
                Timer::at(deadline).await;
                if ready {
                    self.interrupt.wait_for_low().await;
                }
            };
            match select(events.next_event(), wait).await {
                Either::First(event) => self.process(event).await,
                Either::Second(_) => self.poll().await,
            }
        }
    }
}
