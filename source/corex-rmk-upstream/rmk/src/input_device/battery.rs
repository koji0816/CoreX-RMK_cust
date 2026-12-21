#[cfg(feature = "_ble")]
use core::cell::Cell;

#[cfg(feature = "_ble")]
use embassy_sync::blocking_mutex::Mutex;
use embedded_hal::digital::InputPin;
use rmk_macro::{input_device, processor};
#[cfg(feature = "_ble")]
use rmk_types::battery::{BatteryStatus, ChargeState};

#[cfg(feature = "_ble")]
use crate::RawMutex;
#[cfg(feature = "_ble")]
use crate::event::BatteryStatusEvent;
use crate::event::{BatteryAdcEvent, ChargingStateEvent, publish_event};

/// Cached battery status, updated by [`BatteryProcessor::commit`] alongside every
/// [`BatteryStatusEvent`] publish so host services can read the current value
/// synchronously without subscribing to the event stream.
#[cfg(feature = "_ble")]
pub(crate) static BATTERY_STATUS: Mutex<RawMutex, Cell<BatteryStatus>> =
    Mutex::new(Cell::new(BatteryStatus::Unavailable));

#[cfg(feature = "_ble")]
pub(crate) fn current_battery_status() -> BatteryStatus {
    BATTERY_STATUS.lock(|c| c.get())
}

/// Reads charging state from a GPIO pin and publishes ChargingStateEvent.
///
/// This input device monitors a charging state pin and publishes events when
/// the charging state changes.
#[input_device(publish = ChargingStateEvent)]
pub struct ChargingStateReader<I: InputPin> {
    // Charging state pin or standby pin
    state_input: I,
    // True: low represents charging, False: high represents charging
    low_active: bool,
    // True: charging, False: not charging
    current_charging_state: bool,
    // First read done
    first_read: bool,
}

impl<I: InputPin> ChargingStateReader<I> {
    pub fn new(state_input: I, low_active: bool) -> Self {
        Self {
            state_input,
            low_active,
            current_charging_state: false,
            first_read: false,
        }
    }

    /// Read the charging state and return an event.
    /// This method waits until there's a state change to report.
    async fn read_charging_state_event(&mut self) -> ChargingStateEvent {
        // For the first read, don't check whether the charging state is changed
        if !self.first_read {
            // Wait 2s before reading the first value
            embassy_time::Timer::after_secs(2).await;
            let charging_state = if self.low_active {
                self.state_input.is_low().unwrap_or(false)
            } else {
                self.state_input.is_high().unwrap_or(false)
            };
            self.current_charging_state = charging_state;
            self.first_read = true;
            return ChargingStateEvent {
                charging: charging_state,
            };
        }

        loop {
            // Check charging state every 5 seconds
            embassy_time::Timer::after_secs(5).await;

            // Detect charging state
            let charging_state = if self.low_active {
                self.state_input.is_low().unwrap_or(false)
            } else {
                self.state_input.is_high().unwrap_or(false)
            };

            // Only return event when charging state changes
            if charging_state != self.current_charging_state {
                self.current_charging_state = charging_state;
                return ChargingStateEvent {
                    charging: charging_state,
                };
            }
        }
    }
}

/// BatteryProcessor processes battery adc value and charging state,
/// emits `BatteryStatusEvent` when battery status changes.
#[processor(subscribe = [BatteryAdcEvent, ChargingStateEvent])]
pub struct BatteryProcessor {
    adc_divider_measured: u32,
    adc_divider_total: u32,
    /// Current battery status
    battery_status: BatteryStatus,
}

impl BatteryProcessor {
    pub fn new(adc_divider_measured: u32, adc_divider_total: u32) -> Self {
        BatteryProcessor {
            adc_divider_measured,
            adc_divider_total,
            battery_status: BatteryStatus::Unavailable,
        }
    }

    /// Apply a new battery status: persist on the processor, mirror into
    /// [`BATTERY_STATUS`] for synchronous readers, and broadcast via
    /// [`BatteryStatusEvent`].
    #[cfg(feature = "_ble")]
    fn commit(&mut self, status: BatteryStatus) {
        self.battery_status = status;
        BATTERY_STATUS.lock(|c| c.set(status));
        publish_event(BatteryStatusEvent::from(status));
    }

    #[cfg(feature = "_ble")]
    fn get_battery_percent(&self, val: u16) -> Option<u8> {
        // Avoid overflow
        let val = val as i64;

        // According to nRF52840's datasheet, for single_ended saadc:
        // val = v_adc * (gain / reference) * 2^(resolution)
        //
        // When using default setting, gain = 1/6, reference = 0.6v, resolution = 12bits, so:
        // val = v_adc * 1137.8
        //
        // For example, rmk-ble-keyboard uses two resistors 820K and 2M adjusting the v_adc, then,
        // v_adc = v_bat * measured / total => val = v_bat * 1137.8 * measured / total
        //
        // If the battery voltage range is 3.6v ~ 4.2v, the adc val range should be (4096 ~ 4755) * measured / total
        // The code generator already supplies (1, 5) for VDDH. Never guess
        // another input/divider from an unexpectedly low measurement.
        let measured = self.adc_divider_measured as i64;
        let total = self.adc_divider_total as i64;
        if measured == 0 || total < measured || !(1..=4095).contains(&val) {
            return None;
        }
        let mv = val * 3600 * total / (4096 * measured);
        // A floating/grounded input (or a signed negative ADC cast to u16)
        // is an unavailable measurement, not an empty or full Li-ion cell.
        if !(2500..=4250).contains(&mv) { return None; }
        if val > 4755 * measured / total {
            // 4755 ~= 4.2v * 1137.8
            Some(100)
        } else if val < 4055 * measured / total {
            // 4096 ~= 3.6v * 1137.8
            // To simplify the calculation, we use 4055 here
            Some(0)
        } else {
            Some(((val * total / measured - 4055) / 7).clamp(0, 100) as u8)
        }
    }
}

#[cfg(all(test, feature = "_ble"))]
mod tests {
    use super::BatteryProcessor;

    #[test]
    fn invalid_adc_dividers_do_not_panic() {
        assert_eq!(BatteryProcessor::new(1, 0).get_battery_percent(2000), None);
        assert_eq!(BatteryProcessor::new(0, 1).get_battery_percent(2000), None);
    }

    #[test]
    fn divider_rounding_boundary_does_not_underflow() {
        assert_eq!(BatteryProcessor::new(2000, 2806).get_battery_percent(2890), Some(0));
    }

    #[test]
    fn invalid_measurements_are_not_empty_or_full_batteries() {
        let p = BatteryProcessor::new(2000, 3000);
        for raw in [0, 1, 800, 4095, 65534, 65535] {
            assert_eq!(p.get_battery_percent(raw), None, "raw={raw}");
        }
        assert_eq!(p.get_battery_percent(2600), Some(0)); // valid low cell, about3.43V
        assert_eq!(p.get_battery_percent(3186), Some(100)); // about4.20V
    }

    #[test]
    fn vddh_uses_its_explicit_divider_only() {
        assert_eq!(BatteryProcessor::new(1, 5).get_battery_percent(955), Some(100));
        assert_eq!(BatteryProcessor::new(2000, 3000).get_battery_percent(955), None);
    }
}

impl BatteryProcessor {
    async fn on_battery_adc_event(&mut self, event: BatteryAdcEvent) {
        let val = event.0;
        trace!("Detected battery ADC value: {:?}", val);

        // Keep the unmodified sample and configured divider visible together.
        // A reported 0% must not be mistaken for proof of an empty battery.
        #[cfg(all(feature = "_ble", feature = "battery_diagnostics"))]
        warn!(
            "BAT_DIAG adc={} divider={}/{} percent={:?} status={:?}",
            val,
            self.adc_divider_measured,
            self.adc_divider_total,
            self.get_battery_percent(val),
            self.battery_status,
        );

        #[cfg(all(feature = "battery_diagnostics", feature = "nrf52840_ble"))]
        warn!(
            "BAT_PINS en_out={} en_cnf={:#x} sense_cnf={:#x} adc_psel={:#x} adc_cfg={:#x}",
            (embassy_nrf::pac::P1.out().read().0 >> 10) & 1,
            embassy_nrf::pac::P1.pin_cnf(10).read().0,
            embassy_nrf::pac::P0.pin_cnf(3).read().0,
            embassy_nrf::pac::SAADC.ch(0).pselp().read().0,
            embassy_nrf::pac::SAADC.ch(0).config().read().0,
        );

        #[cfg(feature = "_ble")]
        match self.battery_status {
            // Skip ADC updates while charging
            BatteryStatus::Available {
                charge_state: ChargeState::Charging,
                ..
            } => {}
            // Not charging: publish if the percentage changed.
            BatteryStatus::Available { charge_state, level } => {
                let battery_percent = self.get_battery_percent(val);
                if level != battery_percent {
                    self.commit(BatteryStatus::Available {
                        charge_state,
                        level: battery_percent,
                    });
                }
            }
            // First ADC reading: transition from Unavailable.
            BatteryStatus::Unavailable => {
                let battery_percent = self.get_battery_percent(val);
                self.commit(BatteryStatus::Available {
                    charge_state: ChargeState::Unknown,
                    level: battery_percent,
                });
            }
        }
    }

    async fn on_charging_state_event(&mut self, event: ChargingStateEvent) {
        let charging = event.charging;
        info!("Charging state changed: {:?}", charging);

        #[cfg(feature = "_ble")]
        {
            let status = if charging {
                // Keep current level when charging
                let level = match self.battery_status {
                    BatteryStatus::Available { level, .. } => level,
                    BatteryStatus::Unavailable => None,
                };
                BatteryStatus::Available {
                    charge_state: ChargeState::Charging,
                    level,
                }
            } else {
                // When unplugged, mark the level unknown and mark status as discharging
                BatteryStatus::Available {
                    charge_state: ChargeState::Discharging,
                    level: None,
                }
            };

            self.commit(status);
        }
    }
}
