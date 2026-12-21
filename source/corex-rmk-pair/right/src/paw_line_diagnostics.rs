//! Local Minew bring-up only. No sensor register writes or settings changes.
//! The caller exclusively owns this port during the probe. Direct PAC access
//! bypasses HAL GPIO conversion; it does not claim to measure connector voltage.
use crate::paw3222::GpioWire;
use crate::paw_wire::{PawWire, Wire};
use embassy_nrf::{gpio::Pull, pac};
use embassy_time::Timer;

struct Slow<'a>(&'a mut GpioWire);
impl Wire for Slow<'_> {
    fn clock(&mut self, high: bool) { self.0.clock(high); }
    fn output(&mut self, enabled: bool) { self.0.output(enabled); }
    fn data(&mut self, high: bool) { self.0.data(high); }
    fn sample(&mut self) -> bool { self.0.sample() }
    fn delay_us(&mut self, us: u32) { self.0.delay_us(us * 10); }
}

fn set(port: pac::gpio::Gpio, pin: usize, high: bool) {
    if high { port.outset().write(|w| w.set_pin(pin, true)); }
    else { port.outclr().write(|w| w.set_pin(pin, true)); }
}
fn delay() { cortex_m::asm::delay(640); }

// Some sensor carriers ground NCS. Release with only the internal weak pull-up,
// never a push-pull HIGH, so this diagnostic cannot drive against that ground.
async fn release_cs(cs: pac::gpio::Gpio, pin: usize) -> bool {
    use pac::gpio::vals::{Dir, Input, Pull};
    cs.pin_cnf(pin).write(|w| {
        w.set_dir(Dir::Input); w.set_input(Input::Connect); w.set_pull(Pull::Pullup);
    });
    Timer::after_millis(2).await;
    cs.in_().read().pin(pin)
}
fn select_cs(cs: pac::gpio::Gpio, pin: usize) -> bool {
    use pac::gpio::vals::{Dir, Input};
    set(cs,pin,false);
    cs.pin_cnf(pin).write(|w| { w.set_dir(Dir::Output); w.set_input(Input::Connect); });
    for _ in 0..10 { delay(); }
    cs.in_().read().pin(pin)
}

// Independent, slow, read-only mode-3 transaction. Samples both sides of the
// rising edge to expose a sampling-phase difference without trying writes.
fn raw_read(data: pac::gpio::Gpio, dp: usize, clock: pac::gpio::Gpio, cp: usize, reg: u8, pull: pac::gpio::vals::Pull) -> (u8,u8,u8) {
    use pac::gpio::vals::{Dir, Input, Sense};
    clock.pin_cnf(cp).modify(|w| { w.set_dir(Dir::Output); w.set_input(Input::Connect); });
    set(clock,cp,true);
    data.pin_cnf(dp).write(|w| { w.set_dir(Dir::Output); w.set_input(Input::Disconnect); });
    let mut clock_errors=0u8;
    for bit in (0..8).rev() {
        set(clock,cp,false);
        set(data,dp,(reg & 0x7f) & (1 << bit) != 0);
        delay();
        if clock.in_().read().pin(cp) { clock_errors+=1; }
        set(clock,cp,true); delay();
        if !clock.in_().read().pin(cp) { clock_errors+=1; }
    }
    data.pin_cnf(dp).write(|w| { w.set_dir(Dir::Input); w.set_input(Input::Connect); w.set_pull(pull); w.set_sense(Sense::Disabled); });
    delay(); delay(); delay(); delay();
    let (mut falling,mut rising)=(0,0);
    for _ in 0..8 {
        set(clock,cp,false); delay();
        falling=(falling << 1) | u8::from(data.in_().read().pin(dp));
        if clock.in_().read().pin(cp) { clock_errors+=1; }
        set(clock,cp,true); delay();
        rising=(rising << 1) | u8::from(data.in_().read().pin(dp));
        if !clock.in_().read().pin(cp) { clock_errors+=1; }
    }
    delay(); delay(); delay(); delay();
    (falling,rising,clock_errors)
}

pub async fn probe(device: u8, wire: &mut GpioWire) {
    // MS88SF3 pin-assignment drawings: J4 P0.05/P0.08, J3 P1.08/P0.04.
    let (data,dp,clock,cp,cs,irq,port)=if device==0 {
        (pac::P0,8,pac::P0,5,26,7,"PORT2")
    } else { (pac::P0,4,pac::P1,8,41,6,"PORT1") };
    let cs_port=if cs>=32 {pac::P1} else {pac::P0};
    let clock_cfg=clock.pin_cnf(cp).read();
    let data_cfg=data.pin_cnf(dp).read();
    let cs_cfg=cs_port.pin_cnf(cs%32).read();
    let cs_out=cs_port.out().read().pin(cs%32);
    log::warn!("PAW-PROBE v3 {port} cnf clk={:08x} data={:08x} cs={:08x} cs_out={} irq={}",clock_cfg.0,data_cfg.0,cs_cfg.0,cs_out,pac::P0.in_().read().pin(irq));
    Timer::after_millis(10).await;
    let mut normal=PawWire(Slow(&mut *wire));
    let hal_slow=normal.read(0);
    Timer::after_millis(10).await;
    let hal_slow_id2=normal.read(1);
    drop(normal);
    Timer::after_millis(10).await;
    let raw=raw_read(data,dp,clock,cp,0,pac::gpio::vals::Pull::Disabled);
    Timer::after_millis(10).await;
    let raw_id2=raw_read(data,dp,clock,cp,1,pac::gpio::vals::Pull::Disabled);
    Timer::after_millis(10).await;
    let raw_up=raw_read(data,dp,clock,cp,0,pac::gpio::vals::Pull::Pullup);
    Timer::after_millis(10).await;
    let raw_down=raw_read(data,dp,clock,cp,0,pac::gpio::vals::Pull::Pulldown);
    // Only weak pulls, never drive SDIO against a sensor's response.
    wire.sdio.set_as_input(Pull::Up); wire.delay_us(100);
    let idle_up=wire.sdio.is_high();
    wire.sdio.set_as_input(Pull::Down); wire.delay_us(100);
    let idle_down=wire.sdio.is_high();
    wire.sdio.set_as_input(Pull::None);
    let cs_released=release_cs(cs_port,cs%32).await;
    let cs_selected=select_cs(cs_port,cs%32);
    let framed_id=raw_read(data,dp,clock,cp,0,pac::gpio::vals::Pull::Disabled);
    let _=release_cs(cs_port,cs%32).await;
    select_cs(cs_port,cs%32);
    let framed_id2=raw_read(data,dp,clock,cp,1,pac::gpio::vals::Pull::Disabled);
    let _=release_cs(cs_port,cs%32).await;
    select_cs(cs_port,cs%32);
    let framed_up=raw_read(data,dp,clock,cp,0,pac::gpio::vals::Pull::Pullup);
    let _=release_cs(cs_port,cs%32).await;
    select_cs(cs_port,cs%32);
    let framed_down=raw_read(data,dp,clock,cp,0,pac::gpio::vals::Pull::Pulldown);
    let _=release_cs(cs_port,cs%32).await;
    set(cs_port,cs%32,cs_out);
    cs_port.pin_cnf(cs%32).write_value(cs_cfg);
    wire.sck.set_high();
    clock.pin_cnf(cp).write_value(clock_cfg);
    data.pin_cnf(dp).write_value(data_cfg);
    log::warn!("PAW-PROBE {port} HALslow={hal_slow:02x}/{hal_slow_id2:02x} RAWfall/rise={:02x}/{:02x} ID2={:02x}/{:02x}",raw.0,raw.1,raw_id2.0,raw_id2.1);
    Timer::after_millis(10).await;
    log::warn!("PAW-PROBE {port} UP={:02x}/{:02x} DOWN={:02x}/{:02x} idle_up/down={idle_up}/{idle_down} clock_errors={}/{}/{}/{}",raw_up.0,raw_up.1,raw_down.0,raw_down.1,raw.2,raw_id2.2,raw_up.2,raw_down.2);
    Timer::after_millis(10).await;
    log::warn!("PAW-PROBE {port} CS released/selected={cs_released}/{cs_selected} framed_ID={:02x}/{:02x} ID2={:02x}/{:02x} UP={:02x}/{:02x} DOWN={:02x}/{:02x}",framed_id.0,framed_id.1,framed_id2.0,framed_id2.1,framed_up.0,framed_up.1,framed_down.0,framed_down.1);
}
