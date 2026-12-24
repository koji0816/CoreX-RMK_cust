#![no_std]
#![no_main]
#[cfg(not(feature = "raytac-r-a14"))]
mod gesture_config;
#[cfg(feature = "raytac-r-a14")]
#[path = "gesture_config_raytac.rs"]
mod gesture_config;
#[cfg(all(feature = "minew-r-rev1_1", any(feature = "iqs-p8-port2", feature = "ydx-port1")))]
compile_error!("Minew supports dual PAW or Port1 IQS + Port2 PAW");
#[cfg(any(feature = "iqs-p8-port2", feature = "iqs-p8-port1-paw"))]
mod iqs_p8;
#[cfg(all(feature = "iqs-p8-port2", feature = "iqs-p8-port1-paw"))]
compile_error!("Choose one IQS port variant");
#[cfg(all(feature = "iqs-p8-port2", feature = "left-modules"))]
compile_error!("iqs-p8-port2 does not support left-modules");
#[cfg(any(feature = "iqs-p8-port2", feature = "iqs-p8-port1-paw"))]
embassy_nrf::bind_interrupts!(pub struct IqsIrqs { TWISPI1 => embassy_nrf::twim::InterruptHandler<embassy_nrf::peripherals::TWISPI1>; });
#[cfg(feature = "encoder-fpc-port1")]
mod encoder_fpc;
#[cfg(all(feature = "encoder-fpc-port1", any(feature = "iqs-p8-port2", feature = "iqs-p8-port1-paw", feature = "ydx-port1")))]
compile_error!("The encoder FPC requires PORT1 and the PORT2 PAW driver");
mod pairing_keys;
#[cfg(feature="left-modules")]
mod left_modules;
mod paw3222;
#[cfg(all(feature = "minew-r-rev1_1", feature = "paw-line-diagnostics"))]
mod paw_line_diagnostics;
mod paw3222_schedule;
mod paw_wire;
#[cfg(not(feature = "ydx-port1"))]
mod pointing_mode;
#[cfg(feature = "ydx-port1")]
#[path = "trackpoint_mode.rs"]
mod pointing_mode;
#[cfg(feature = "ydx-port1")]
mod ydx;
#[cfg(feature = "ydx-port1")]
mod ydx_wire;
#[cfg(all(feature = "ydx-port1", any(feature = "iqs-p8-port2", feature = "iqs-p8-port1-paw")))]
compile_error!("Choose one Port1 module");
#[path = "../../shared/status_led.rs"]
mod status_led;
mod tuning;
mod tuning_values;
use rmk::macros::rmk_central;
// Raytac/Minew use independent PAW3222 modules on J4 (device 0) and J3 (device 1).
// MS88SF3 pin-assignment drawings: pad 21 = P1.08 (J3 clock),
// pad 25 = P0.08 (J4 data). These two GPIOs differ from the Raytac board.
#[cfg(not(any(feature = "iqs-p8-port2", feature = "iqs-p8-port1-paw", feature = "ydx-port1")))]
#[rmk_central]
mod keyboard {
    #[register_processor(poll)]
    fn pairing_keys() -> crate::pairing_keys::PairingKeys {
        crate::pairing_keys::PairingKeys::new()
    }
    #[register_processor(poll)]
    fn status_leds() -> crate::status_led::StatusLeds<'static> {
        use embassy_nrf::gpio::{Level, Output, OutputDrive};
        #[cfg(not(feature = "raytac-r-a14"))]
        let lights = crate::status_led::Lights::Right {
            first: Output::new(p.P0_07, Level::Low, OutputDrive::Standard),
            second: Output::new(p.P1_09, Level::Low, OutputDrive::Standard),
        };
        #[cfg(feature = "raytac-r-a14")]
        let lights = crate::status_led::Lights::Raytac {
            first: [
                #[cfg(not(feature = "minew-r-rev1_1"))]
                Output::new(p.P0_16, Level::High, OutputDrive::Standard),
                #[cfg(feature = "minew-r-rev1_1")]
                Output::new(p.P0_02, Level::High, OutputDrive::Standard),
                Output::new(p.P0_19, Level::High, OutputDrive::Standard),
                #[cfg(not(feature = "minew-r-rev1_1"))]
                Output::new(p.P0_25, Level::High, OutputDrive::Standard),
                #[cfg(feature = "minew-r-rev1_1")]
                Output::new(p.P0_22, Level::High, OutputDrive::Standard),
            ],
            second: [
                Output::new(p.P0_20, Level::High, OutputDrive::Standard),
                Output::new(p.P0_11, Level::High, OutputDrive::Standard),
                Output::new(p.P0_23, Level::High, OutputDrive::Standard),
            ],
        };
        crate::status_led::StatusLeds::new(lights, true).with_keymap(&keymap)
    }
    #[register_processor(poll)]
    async fn paw() -> crate::paw3222::PawSensors<'static> {
        use embassy_nrf::gpio::{Flex, Input, Level, Output, OutputDrive, Pull};
        // Q3 drives Q2 to enable VSENSE. R7/R8 and C10 need 350 ms to settle
        // before the generated battery ADC task takes its first sample.
        #[cfg(not(feature = "raytac-r-a14"))]
        let battery_enable = Output::new(p.P0_31, Level::High, OutputDrive::Standard);
        #[cfg(feature = "raytac-r-a14")]
        let battery_enable = Output::new(p.P1_10, Level::High, OutputDrive::Standard);
        embassy_time::Timer::after_millis(350).await;
        #[cfg(not(feature = "raytac-r-a14"))]
        let (wire, motion, chip_select_or_aux, spare_reset) = (
            crate::paw3222::GpioWire {
                sck: Output::new(p.P1_02, Level::High, OutputDrive::Standard),
                sdio: Flex::new(p.P1_06),
            },
            Input::new(p.P1_04, Pull::Up),
            Flex::new(p.P1_01),
            Some(Input::new(p.P0_21, Pull::Up)),
        );
        #[cfg(feature = "raytac-r-a14")]
        let (wire, motion, chip_select_or_aux, spare_reset) = (
            crate::paw3222::GpioWire {
                sck: Output::new(p.P0_05, Level::High, OutputDrive::Standard),
                #[cfg(not(feature = "minew-r-rev1_1"))]
                sdio: Flex::new(p.P1_08),
                #[cfg(feature = "minew-r-rev1_1")]
                sdio: Flex::new(p.P0_08),
            },
            Input::new(p.P0_07, Pull::Up),
            // FPC pin 1 is NCS on the current PAW sensor carrier.
            Flex::new(p.P0_26),
            None,
        );
        let primary = crate::paw3222::Paw3222::new(
            &keymap,
            0,
            wire,
            motion,
            chip_select_or_aux,
            Some(battery_enable),
            spare_reset,
        );
        #[cfg(feature = "encoder-fpc-port1")]
        {
            // The encoder feet can touch their original pads. Leave A, B and COL6 floating.
            drop(Flex::new(p.P0_24));
            #[cfg(not(feature = "minew-r-rev1_1"))]
            {
                drop(Flex::new(p.P0_22));
                drop(Flex::new(p.P1_02));
            }
            #[cfg(feature = "minew-r-rev1_1")]
            {
                drop(Flex::new(p.P0_25));
                drop(Flex::new(p.P1_00));
            }
            // Ground S2 (the anode side of D106), so row scans cannot pull S1 low.
            let common = Output::new(p.P0_06, Level::Low, OutputDrive::Standard0Disconnect1);
            let switch = Input::new(p.P0_04, Pull::Up);
            spawner.spawn(crate::encoder_fpc::read_switch(switch, common).unwrap());
        }
        #[cfg(all(feature = "raytac-r-a14", not(feature = "encoder-fpc-port1")))]
        let secondary = Some(crate::paw3222::Paw3222::new(
            &keymap,
            1,
            crate::paw3222::GpioWire {
                #[cfg(not(feature = "minew-r-rev1_1"))]
                sck: Output::new(p.P0_08, Level::High, OutputDrive::Standard),
                #[cfg(feature = "minew-r-rev1_1")]
                sck: Output::new(p.P1_08, Level::High, OutputDrive::Standard),
                sdio: Flex::new(p.P0_04),
            },
            Input::new(p.P0_06, Pull::Up),
            Flex::new(p.P1_09),
            None,
            None,
        ));
        #[cfg(any(not(feature = "raytac-r-a14"), feature = "encoder-fpc-port1"))]
        let secondary = None;
        crate::paw3222::PawSensors::new(primary, secondary)
    }
    #[register_processor(poll)]
    fn pointing_mode()
    -> crate::pointing_mode::PointingModeController<'static, { crate::paw3222::SENSOR_COUNT }> {
        crate::pointing_mode::PointingModeController::<{ crate::paw3222::SENSOR_COUNT }>::new(
            &keymap,
        )
    }
}

#[cfg(feature = "iqs-p8-port2")]
#[rmk_central]
mod keyboard {
    #[register_processor(poll)]
    fn pairing_keys() -> crate::pairing_keys::PairingKeys {
        crate::pairing_keys::PairingKeys::new()
    }
    #[register_processor(poll)]
    async fn status_leds() -> crate::status_led::StatusLeds<'static> {
        use embassy_nrf::gpio::{Level, Output, OutputDrive};
        #[cfg(not(feature = "raytac-r-a14"))]
        let lights = crate::status_led::Lights::Right {
            first: Output::new(p.P0_07, Level::Low, OutputDrive::Standard),
            second: Output::new(p.P1_09, Level::Low, OutputDrive::Standard),
        };
        #[cfg(feature = "raytac-r-a14")]
        let lights = crate::status_led::Lights::Raytac {
            first: [
                Output::new(p.P0_16, Level::High, OutputDrive::Standard),
                Output::new(p.P0_19, Level::High, OutputDrive::Standard),
                Output::new(p.P0_25, Level::High, OutputDrive::Standard),
            ],
            second: [
                Output::new(p.P0_20, Level::High, OutputDrive::Standard),
                Output::new(p.P0_11, Level::High, OutputDrive::Standard),
                Output::new(p.P0_23, Level::High, OutputDrive::Standard),
            ],
        };
        // Q3 drives Q2 to enable VSENSE. R7/R8 and C10 need 350 ms to settle
        // before the generated battery ADC task takes its first sample.
        let battery_enable = Output::new(p.P1_10, Level::High, OutputDrive::Standard);
        embassy_time::Timer::after_millis(350).await;
        crate::status_led::StatusLeds::new(lights, true)
            .with_keymap(&keymap)
            .with_battery_enable(battery_enable)
    }
    #[register_processor(poll)]
    fn iqs_p8() -> crate::iqs_p8::IqsP8 {
        use embassy_nrf::gpio::{Flex, Input, Pull};
        use embassy_nrf::twim::{Config, Twim};
        static DMA: static_cell::StaticCell<[u8; 128]> = static_cell::StaticCell::new();
        let mut config = Config::default();
        config.frequency = embassy_nrf::twim::Frequency::K100;
        config.sda_pullup = true;
        config.scl_pullup = true;
        let bus = Twim::new(
            p.TWISPI1,
            crate::IqsIrqs,
            p.P1_08,
            p.P0_05,
            config,
            DMA.init([0; 128]),
        );
        crate::iqs_p8::IqsP8::new(
            &keymap,
            bus,
            Flex::new(p.P0_26),
            Input::new(p.P0_07, Pull::Up),
        )
    }
}

#[cfg(feature = "iqs-p8-port1-paw")]
#[rmk_central]
mod keyboard {
    #[register_processor(poll)]
    fn pairing_keys() -> crate::pairing_keys::PairingKeys {
        crate::pairing_keys::PairingKeys::new()
    }
    #[register_processor(poll)]
    fn status_leds() -> crate::status_led::StatusLeds<'static> {
        use embassy_nrf::gpio::{Level, Output, OutputDrive};
        #[cfg(not(feature = "raytac-r-a14"))]
        let lights = crate::status_led::Lights::Right {
            first: Output::new(p.P0_07, Level::Low, OutputDrive::Standard),
            second: Output::new(p.P1_09, Level::Low, OutputDrive::Standard),
        };
        #[cfg(feature = "raytac-r-a14")]
        let lights = crate::status_led::Lights::Raytac {
            first: [
                #[cfg(not(feature = "minew-r-rev1_1"))]
                Output::new(p.P0_16, Level::High, OutputDrive::Standard),
                #[cfg(feature = "minew-r-rev1_1")]
                Output::new(p.P0_02, Level::High, OutputDrive::Standard),
                Output::new(p.P0_19, Level::High, OutputDrive::Standard),
                #[cfg(not(feature = "minew-r-rev1_1"))]
                Output::new(p.P0_25, Level::High, OutputDrive::Standard),
                #[cfg(feature = "minew-r-rev1_1")]
                Output::new(p.P0_22, Level::High, OutputDrive::Standard),
            ],
            second: [
                Output::new(p.P0_20, Level::High, OutputDrive::Standard),
                Output::new(p.P0_11, Level::High, OutputDrive::Standard),
                Output::new(p.P0_23, Level::High, OutputDrive::Standard),
            ],
        };
        crate::status_led::StatusLeds::new(lights, true).with_keymap(&keymap)
    }
    #[register_processor(poll)]
    fn iqs_p8() -> crate::iqs_p8::IqsP8 {
        use embassy_nrf::gpio::{Flex, Input, Pull};
        use embassy_nrf::twim::{Config, Twim};
        static DMA: static_cell::StaticCell<[u8; 128]> = static_cell::StaticCell::new();
        let mut config = Config::default();
        config.frequency = embassy_nrf::twim::Frequency::K100;
        config.sda_pullup = true;
        config.scl_pullup = true;
        let bus = Twim::new(
            p.TWISPI1,
            crate::IqsIrqs,
            p.P0_04,
            #[cfg(not(feature = "minew-r-rev1_1"))]
            p.P0_08,
            #[cfg(feature = "minew-r-rev1_1")]
            p.P1_08,
            config,
            DMA.init([0; 128]),
        );
        crate::iqs_p8::IqsP8::new(
            &keymap,
            bus,
            Flex::new(p.P1_09),
            Input::new(p.P0_06, Pull::Up),
        )
    }

    #[register_processor(poll)]
    async fn paw_port2() -> crate::paw3222::PawSensors<'static> {
        use embassy_nrf::gpio::{Flex, Input, Level, Output, OutputDrive, Pull};
        let battery_enable = Output::new(p.P1_10, Level::High, OutputDrive::Standard);
        embassy_time::Timer::after_millis(350).await;
        let primary = crate::paw3222::Paw3222::new(
            &keymap,
            0,
            crate::paw3222::GpioWire {
                sck: Output::new(p.P0_05, Level::High, OutputDrive::Standard),
                #[cfg(not(feature = "minew-r-rev1_1"))]
                sdio: Flex::new(p.P1_08),
                #[cfg(feature = "minew-r-rev1_1")]
                sdio: Flex::new(p.P0_08),
            },
            Input::new(p.P0_07, Pull::Up),
            Flex::new(p.P0_26),
            Some(battery_enable),
            None,
        );
        crate::paw3222::PawSensors::new(primary, None)
    }
    #[register_processor(poll)]
    fn paw_pointing_mode() -> crate::pointing_mode::PointingModeController<'static, 1> {
        // Only device 0 (PAW); IQS device 1 owns its scroll output directly.
        crate::pointing_mode::PointingModeController::<1>::new(&keymap)
    }
}

#[cfg(feature = "ydx-port1")]
#[rmk_central]
mod keyboard {
    #[register_processor(poll)]
    fn pairing_keys() -> crate::pairing_keys::PairingKeys {
        crate::pairing_keys::PairingKeys::new()
    }
    #[register_processor(poll)]
    fn status_leds() -> crate::status_led::StatusLeds<'static> {
        use embassy_nrf::gpio::{Level, Output, OutputDrive};
        #[cfg(not(feature = "raytac-r-a14"))]
        let lights = crate::status_led::Lights::Right {
            first: Output::new(p.P0_07, Level::Low, OutputDrive::Standard),
            second: Output::new(p.P1_09, Level::Low, OutputDrive::Standard),
        };
        #[cfg(feature = "raytac-r-a14")]
        let lights = crate::status_led::Lights::Raytac {
            first: [
                Output::new(p.P0_16, Level::High, OutputDrive::Standard),
                Output::new(p.P0_19, Level::High, OutputDrive::Standard),
                Output::new(p.P0_25, Level::High, OutputDrive::Standard),
            ],
            second: [
                Output::new(p.P0_20, Level::High, OutputDrive::Standard),
                Output::new(p.P0_11, Level::High, OutputDrive::Standard),
                Output::new(p.P0_23, Level::High, OutputDrive::Standard),
            ],
        };
        crate::status_led::StatusLeds::new(lights, true).with_keymap(&keymap)
    }
    #[register_processor(poll)]
    fn trackpoint() -> crate::ydx::Ydx<'static> {
        use embassy_nrf::gpio::{Flex, Input, Pull};
        // Same Port1 pins as the confirmed P8 build. TP-FPC pin 1 is NC.
        crate::ydx::Ydx::new(
            &keymap,
            crate::ydx::GpioBus::new(Flex::new(p.P0_08), Flex::new(p.P0_04)),
            Input::new(p.P0_06, Pull::Up),
            Input::new(p.P1_09, Pull::None),
        )
    }

    #[register_processor(poll)]
    async fn paw_port2() -> crate::paw3222::PawSensors<'static> {
        use embassy_nrf::gpio::{Flex, Input, Level, Output, OutputDrive, Pull};
        let battery_enable = Output::new(p.P1_10, Level::High, OutputDrive::Standard);
        embassy_time::Timer::after_millis(350).await;
        let primary = crate::paw3222::Paw3222::new(
            &keymap,
            0,
            crate::paw3222::GpioWire {
                sck: Output::new(p.P0_05, Level::High, OutputDrive::Standard),
                sdio: Flex::new(p.P1_08),
            },
            Input::new(p.P0_07, Pull::Up),
            Flex::new(p.P0_26),
            Some(battery_enable),
            None,
        );
        crate::paw3222::PawSensors::new(primary, None)
    }
    #[register_processor(poll)]
    fn paw_pointing_mode() -> crate::pointing_mode::PointingModeController<'static, 2> {
        // Independent gains for device 0 (ball) and device 1 (trackpoint).
        crate::pointing_mode::PointingModeController::<2>::new(&keymap)
    }
}
