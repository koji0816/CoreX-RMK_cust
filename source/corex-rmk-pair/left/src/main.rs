#![no_std]
#![no_main]
#[path = "../../shared/status_led.rs"]
mod status_led;
#[cfg(feature = "left-modules")]
#[path = "../../right/src/paw3222.rs"]
mod paw3222;
#[cfg(feature = "left-modules")]
#[path = "../../right/src/paw3222_schedule.rs"]
mod paw3222_schedule;
#[cfg(feature = "left-modules")]
#[path = "../../right/src/paw_wire.rs"]
mod paw_wire;
#[cfg(feature = "encoder-fpc-port1")]
#[path = "../../right/src/encoder_fpc.rs"]
mod encoder_fpc;
#[cfg(feature = "iqs-p8-port1-paw")]
#[path = "../../right/src/iqs_p8/mod.rs"]
mod iqs_p8;
#[cfg(feature = "iqs-p8-port1-paw")]
embassy_nrf::bind_interrupts!(pub struct IqsIrqs { TWISPI1 => embassy_nrf::twim::InterruptHandler<embassy_nrf::peripherals::TWISPI1>; });
#[cfg(all(feature="encoder-fpc-port1",feature="iqs-p8-port1-paw"))]
compile_error!("Only one PORT 1 module");

#[cfg(feature="left-modules")]
#[embassy_executor::task]
async fn ball_task(mut sensor: paw3222::Paw3222<'static>) {
    use rmk::processor::PollingProcessor;
    sensor.polling_loop().await;
}
#[cfg(feature="iqs-p8-port1-paw")]
#[embassy_executor::task]
async fn pad_task(mut pad: iqs_p8::IqsP8<'static>) { pad.polling_loop().await; }
use rmk::macros::rmk_peripheral;
#[rmk_peripheral(id = 0)]
mod keyboard {
    #[register_processor(poll)]
    async fn status_leds() -> crate::status_led::StatusLeds<'static> {
        use embassy_nrf::gpio::{Level, Output, OutputDrive};
        #[cfg(feature = "raytac-l-rev1")]
        {
            #[cfg(feature="left-modules")]
            {
                use embassy_nrf::gpio::{Input, Pull, Flex};
                let tasks = spawner;
                rmk::split::modules::set_module(if cfg!(feature="encoder-fpc-port1") {2} else if cfg!(feature="iqs-p8-port1-paw") {3} else {1});
                // L rev1.0 J4 MOTION is P1.00. P0.07 drives the red LED.
                tasks.spawn(crate::ball_task(crate::paw3222::Paw3222::new(
                    &(), rmk::split::modules::BALL,
                    crate::paw3222::GpioWire {
                        sck: Output::new(p.P0_05, Level::High, OutputDrive::Standard),
                        sdio: Flex::new(p.P1_08),
                    },
                    Input::new(p.P1_00, Pull::Up), Flex::new(p.P0_26), None, None,
                )).unwrap());
                #[cfg(feature="encoder-fpc-port1")]
                {
                    drop(Flex::new(p.P0_24));
                    drop(Flex::new(p.P0_22));
                    drop(Flex::new(p.P1_02));
                    let common = Output::new(p.P0_06, Level::Low, OutputDrive::Standard0Disconnect1);
                    tasks.spawn(crate::encoder_fpc::read_switch(Input::new(p.P0_04,Pull::Up),common).unwrap());
                }
                #[cfg(feature="iqs-p8-port1-paw")]
                {
                    use embassy_nrf::twim::{Config, Twim, Frequency};
                    static DMA: static_cell::StaticCell<[u8;128]> = static_cell::StaticCell::new();
                    let mut config=Config::default();
                    config.frequency=Frequency::K100;
                    config.sda_pullup=true;
                    config.scl_pullup=true;
                    let bus=Twim::new(p.TWISPI1,crate::IqsIrqs,p.P0_04,p.P0_08,config,DMA.init([0;128]));
                    tasks.spawn(crate::pad_task(crate::iqs_p8::IqsP8::new(
                        &(),bus,Flex::new(p.P1_09),Input::new(p.P0_06,Pull::Up)
                    )).unwrap());
                }
            }
            // Rev1.0: two common-anode RGB LEDs; HIGH means off.
            let lights = crate::status_led::Lights::Raytac {
                first: [
                    Output::new(p.P0_19, Level::High, OutputDrive::Standard),
                    Output::new(p.P0_16, Level::High, OutputDrive::Standard),
                    Output::new(p.P0_25, Level::High, OutputDrive::Standard),
                ],
                second: [
                    Output::new(p.P0_07, Level::High, OutputDrive::Standard),
                    Output::new(p.P0_27, Level::High, OutputDrive::Standard),
                    Output::new(p.P0_23, Level::High, OutputDrive::Standard),
                ],
            };
            let battery_enable = Output::new(p.P1_10, Level::High, OutputDrive::Standard);
            // Registered initializers finish before the generated ADC task.
            // R7/R8/C10 settle first; retain Output to keep the rail enabled.
            embassy_time::Timer::after_millis(350).await;
            crate::status_led::StatusLeds::new(lights, false).with_battery_enable(battery_enable)
        }
        #[cfg(not(feature = "raytac-l-rev1"))]
        {
            use embassy_nrf::pwm::{Config, Prescaler, SequenceLoad, SequencePwm};
            // Verified stock Cornix left RGB: P0.13 power, P0.24 data, two GRB pixels.
            // PWM0 generates the waveform with EasyDMA, independently of BLE IRQs.
            let mut config = Config::default();
            config.prescaler = Prescaler::Div1;
            config.max_duty = 20;
            config.sequence_load = SequenceLoad::Common;
            config.ch0_idle_level = Level::Low;
            crate::status_led::StatusLeds::new(
                crate::status_led::Lights::Left {
                    power: Output::new(p.P0_13, Level::Low, OutputDrive::Standard),
                    pwm: SequencePwm::new_1ch(p.PWM0, p.P0_24, config).unwrap(),
                },
                false,
            )
            .with_battery_divider(2000, 2806)
        }
    }
}
