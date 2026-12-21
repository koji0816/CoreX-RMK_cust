//! Initialize communication boilerplate of RMK, including USB or BLE
//!

use proc_macro2::TokenStream as TokenStream2;
use quote::{ToTokens, format_ident, quote};
use rmk_config::resolved::Hardware;
use rmk_config::resolved::hardware::ChipSeries;
use syn::{ItemFn, ItemMod};

use crate::codegen::override_helper::{Overwritten, find_overwritten};

pub(crate) fn expand_usb_init(hardware: &Hardware, item_mod: &ItemMod) -> TokenStream2 {
    // If there is a function with `#[Overwritten(usb)]`, override the chip initialization
    if let Some((_, items)) = &item_mod.content {
        items
            .iter()
            .find_map(|item| {
                if let syn::Item::Fn(item_fn) = &item
                    && let Some(Ok(Overwritten::Usb)) = find_overwritten(item_fn)
                {
                    return Some(override_usb_init(item_fn));
                }
                None
            })
            .unwrap_or(usb_config_default(hardware))
    } else {
        usb_config_default(hardware)
    }
}

/// Default implementation of usb initialization
pub(crate) fn usb_config_default(hardware: &Hardware) -> TokenStream2 {
    if let Some(usb_info) = hardware.communication.get_usb_info() {
        let peripheral_name = format_ident!("{}", usb_info.peripheral_name);
        match hardware.chip.series {
            ChipSeries::Stm32 => {
                let dp = format_ident!("{}", usb_info.dp);
                let dm = format_ident!("{}", usb_info.dm);
                if usb_info.peripheral_name.contains("OTG") {
                    quote! {
                        static EP_OUT_BUFFER: ::static_cell::StaticCell<[u8; 1024]> = ::static_cell::StaticCell::new();
                        let mut usb_config = ::embassy_stm32::usb::Config::default();
                        usb_config.vbus_detection = false;
                        let driver = ::embassy_stm32::usb::Driver::new_fs(
                            p.#peripheral_name,
                            Irqs,
                            p.#dp,
                            p.#dm,
                            &mut EP_OUT_BUFFER.init([0; 1024])[..],
                            usb_config,
                        );
                    }
                } else {
                    quote! {
                        {
                            let _dp = ::embassy_stm32::gpio::Output::new(p.#dp.reborrow(), ::embassy_stm32::gpio::Level::Low, ::embassy_stm32::gpio::Speed::Low);
                            ::embassy_time::Timer::after_millis(10).await;
                        }
                        // Usb driver
                        let driver = ::embassy_stm32::usb::Driver::new(p.#peripheral_name, Irqs, p.#dp, p.#dm);
                    }
                }
            }
            ChipSeries::Nrf52 => {
                let clock = if hardware.communication.ble_enabled() {
                    nrf_usb_clock(&hardware.chip.chip)
                } else {
                    quote! {}
                };
                let wrap = if hardware.communication.ble_enabled() {
                    quote! { let driver = ::rmk::usb::clocked::ClockedDriver::new(driver, UsbCrystal { _mpsl: &*mpsl }); }
                } else {
                    quote! {}
                };
                quote! {
                    #clock
                    let driver = ::embassy_nrf::usb::Driver::new(p.#peripheral_name, Irqs, ::embassy_nrf::usb::vbus_detect::HardwareVbusDetect::new(Irqs));
                    #wrap
                }
            }
            ChipSeries::Rp2040 => quote! {
                let driver = ::embassy_rp::usb::Driver::new(p.#peripheral_name, Irqs);
            },
            ChipSeries::Esp32 => {
                let dp = format_ident!("{}", usb_info.dp);
                let dm = format_ident!("{}", usb_info.dm);
                quote! {
                    static mut EP_MEMORY: [u8; 1024] = [0; 1024];
                    let usb = ::esp_hal::usb::otg::Usb::new_fs(p.#peripheral_name, p.#dp, p.#dm);
                    let usb_config = ::esp_hal::usb::otg::embassy_usb_device::Config::default();
                    let driver = ::esp_hal::usb::otg::embassy_usb_device::Driver::new(usb, unsafe { &mut *core::ptr::addr_of_mut!(EP_MEMORY) }, usb_config);
                }
            }
        }
    } else {
        quote! {}
    }
}

fn override_usb_init(item_fn: &ItemFn) -> TokenStream2 {
    let initialization = item_fn.block.to_token_stream();
    quote! {
        let driver = #initialization;
    }
}

/// MPSL's radio clock policy does not grant USB ownership of the crystal.
/// The app has one USB peripheral and one application HFXO owner. Do not also
/// call request_hfclk() elsewhere: MPSL's application request is not refcounted.
/// Use raw MPSL here because nrf-mpsl 0.4's Hfclk::new leaves its global ENABLED
/// flag set when acquisition fails. The adapter records ownership only on Ok.
fn nrf_usb_clock(_chip: &str) -> TokenStream2 {
    quote! {
        struct UsbCrystal<'a> {
            _mpsl: &'a ::nrf_sdc::mpsl::MultiprotocolServiceLayer<'static>,
        }
        impl ::rmk::usb::clocked::ClockControl for UsbCrystal<'_> {
            fn powered(&self) -> bool {
                ::embassy_nrf::pac::POWER.usbregstatus().read().vbusdetect()
            }
            fn request(&mut self) -> Result<(), i32> {
                extern "C" fn started(_: ::nrf_sdc::mpsl::raw::mpsl_clock_hfclk_src_t) {
                    ::rmk::usb::clocked::wake_clock_waiter();
                }
                let result = unsafe {
                    ::nrf_sdc::mpsl::raw::mpsl_clock_hfclk_src_request(
                        ::nrf_sdc::mpsl::raw::MPSL_CLOCK_HF_SRC_XO, Some(started))
                };
                if result == 0 { Ok(()) } else { Err(result) }
            }
            fn poll_ready(&self, cx: &mut ::core::task::Context<'_>) -> ::core::task::Poll<Result<(), i32>> {
                ::rmk::usb::clocked::register_clock_waker(cx.waker());
                let mut running = 0;
                let result = unsafe {
                    ::nrf_sdc::mpsl::raw::mpsl_clock_hfclk_src_is_running(
                        ::nrf_sdc::mpsl::raw::MPSL_CLOCK_HF_SRC_XO, &mut running)
                };
                if result != 0 { ::core::task::Poll::Ready(Err(result)) }
                else if running != 0 { ::core::task::Poll::Ready(Ok(())) }
                else { ::core::task::Poll::Pending }
            }
            fn poll_removed(&self, cx: &mut ::core::task::Context<'_>) -> ::core::task::Poll<()> {
                ::rmk::usb::clocked::register_clock_waker(cx.waker());
                if self.powered() { ::core::task::Poll::Pending }
                else { ::core::task::Poll::Ready(()) }
            }
            fn quiesce(&mut self) {
                // All endpoint/interrupt and transition cleanup belongs to HAL.
                // Safety: the adapter exclusively owns this USB bus; inner
                // futures have been dropped before cleanup reaches this call.
                unsafe { ::embassy_nrf::usb::quiesce() };
            }

            fn release(&mut self) -> Result<(), i32> {
                // Let MPSL retain the crystal for BLE if it still needs it.
                // Never write CLOCK.HFCLKSTOP behind MPSL's back.
                let result = unsafe {
                    ::nrf_sdc::mpsl::raw::mpsl_clock_hfclk_src_release(
                        ::nrf_sdc::mpsl::raw::MPSL_CLOCK_HF_SRC_XO)
                };
                if result == 0 { Ok(()) } else { Err(result) }
            }
        }
    }
}

#[cfg(test)]
mod clock_tests {
    use super::*;
    use rmk_config::resolved::hardware::{ChipModel, CommunicationConfig, UsbInfo};

    fn hardware(communication: CommunicationConfig) -> Hardware {
        Hardware {
            chip: ChipModel {
                series: ChipSeries::Nrf52,
                chip: "nrf52840".into(),
                board: None,
            },
            chip_config: Default::default(),
            communication,
            board: Default::default(),
            storage: None,
            dfu: None,
            light: Default::default(),
            display: None,
            output: Vec::new(),
            dependency: Default::default(),
        }
    }

    #[test]
    fn usb_only_does_not_require_mpsl() {
        let output = usb_config_default(&hardware(CommunicationConfig::Usb(UsbInfo::new(
            "", "", "USBD", "USBD",
        ))))
        .to_string();
        assert!(output.contains("HardwareVbusDetect"));
        assert!(!output.contains("mpsl"));
        assert!(!output.contains("ClockedDriver"));
    }

    #[test]
    fn ble_usb_gets_the_clock_owner_but_ble_alone_does_not() {
        let output = usb_config_default(&hardware(CommunicationConfig::Both(
            UsbInfo::new("", "", "USBD", "USBD"),
            Default::default(),
        )))
        .to_string();
        assert!(output.contains("ClockedDriver"));
        assert!(output.contains("mpsl_clock_hfclk_src_request"));
        assert!(output.contains("mpsl_clock_hfclk_src_is_running"));
        assert!(output.contains("mpsl_clock_hfclk_src_release"));
        assert!(
            usb_config_default(&hardware(CommunicationConfig::Ble(Default::default()))).is_empty()
        );
    }

    #[test]
    fn cleanup_is_owned_by_hal_not_generated_register_pokes() {
        let output = nrf_usb_clock("nrf52840").to_string();
        assert!(output.contains("usb :: quiesce"));
        assert!(!output.contains("write_volatile"));
        assert!(!output.contains("0x4006"));
    }

    #[test]
    fn power_removed_observer_precedes_hal_event_clear() {
        let hardware = hardware(CommunicationConfig::Both(
            UsbInfo::new("", "", "USBD", "USBD"),
            Default::default(),
        ));
        let module: ItemMod = syn::parse_str("mod keyboard {}").unwrap();
        let output = super::super::bind_interrupt::bind_interrupt_default(&hardware, &module, None)
            .to_string();
        let clock_power = output.find("CLOCK_POWER =>").unwrap();
        let output = &output[clock_power..];
        assert!(
            output.find("PowerInterruptHandler").unwrap()
                < output.find("ClockInterruptHandler").unwrap()
        );
        assert!(
            output.find("PowerInterruptHandler").unwrap() < output.find("vbus_detect").unwrap()
        );
    }
}
