//! Cornix P8 input on NEW Raytac CoreX right. Feature selects port/output role.
//! Transport identical to the successful IQS_HW_V2 ID diagnostic.
mod motion;
mod profile;
#[cfg(feature="iqs-p8-port1-paw")]
mod settings;
#[cfg(feature="iqs-p8-port1-paw")]
mod tap;
#[cfg(feature="iqs-p8-port1-paw")]
mod scroll;
#[cfg(feature="iqs-p8-port1-paw")]
#[cfg(not(feature="raytac-l-rev1"))]
use rmk::input_device::pointing::trackpad;
#[cfg(feature="raytac-l-rev1")]
mod trackpad {
    use core::sync::atomic::{AtomicU32,Ordering};
    use rmk::split::modules as link;
    static GENERATION: AtomicU32 = AtomicU32::new(0);
    pub fn generation()->u32{ GENERATION.load(Ordering::Relaxed) }
    pub fn cancel(){GENERATION.fetch_add(1,Ordering::Relaxed);}
    pub async fn wait_changed(){link::changed().await}
    pub fn codes(_: &(),_: [(u8,u8,u8);9])->[u16;9]{link::codes()}
    pub fn status(state:u8,words:[u16;9]){link::applied(state,words)}
    pub fn queue_click(button:u8){send(link::TAP,button.into())}
    pub fn queue_direction(down:bool){send(link::KEY,i16::from(down))}
    fn send(id:u8,value:i16){
        use rmk::event::{Axis, AxisEvent, AxisValType, PointingEvent, publish_event};
        // Non-cursor TAP/KEY messages use Abs so AML ignores them while BLE wake and left_modules still handle them.
        let axis=|axis,value|AxisEvent{axis,value,typ:AxisValType::Abs};
        publish_event(PointingEvent{device_id:id,axes:[axis(Axis::X,value),axis(Axis::Y,0),axis(Axis::Z,0)]});
    }
}
use core::sync::atomic::{Ordering, compiler_fence};
use embassy_nrf::gpio::{Flex, Input, OutputDrive, Pull};
use embassy_nrf::twim::Twim;
use embassy_time::{Duration, Instant, Timer, with_timeout};
use rmk::event::{Axis, AxisEvent, AxisValType, PointingEvent, publish_event};
#[cfg(not(feature="raytac-l-rev1"))]
use rmk::input_device::pointing::{
    PointingMode, PointingProcessor, PointingProcessorConfig, PointingProcessorProcessorEventEnum,
    ScrollConfig,
};
#[cfg(not(feature="raytac-l-rev1"))]
use rmk::keymap::KeyMap;
#[cfg(feature="raytac-l-rev1")]
type KeyMap<'a> = ();
#[cfg(not(feature="raytac-l-rev1"))]
use rmk::processor::Processor;
use static_cell::StaticCell;
#[cfg(feature = "iqs-p8-port1-paw")]
const DEVICE_ID: u8 = 1;
#[cfg(not(feature = "iqs-p8-port1-paw"))]
const DEVICE_ID: u8 = 0;
#[cfg(feature = "iqs-p8-port1-paw")]
const ROLE: &str = "Port1 scroll + Port2 PAW cursor";
#[cfg(not(feature = "iqs-p8-port1-paw"))]
const ROLE: &str = "Port2 cursor";
const ADDRESS: u8 = 0x56;
const IO_TIMEOUT: Duration = Duration::from_millis(30);
static TX: StaticCell<[u8; 66]> = StaticCell::new();
static RX: StaticCell<[u8; 64]> = StaticCell::new();
#[derive(Debug)]
pub enum Error {
    Bus(embassy_nrf::twim::Error),
    Settings,
    DmaStalled,
    ReadyTimeout,
    Product(u16),
    Verify(u16),
    ResetTimeout,
    AtiTimeout,
}
type Result<T> = core::result::Result<T, Error>;
pub struct IqsP8<'a> {
    #[cfg(feature="iqs-p8-port1-paw")]
    keymap: &'a KeyMap<'a>,
    #[cfg(feature="iqs-p8-port1-paw")]
    applied: [u16;9],
    #[cfg(feature="iqs-p8-port1-paw")]
    settings: settings::Settings,
    #[cfg(feature="iqs-p8-port1-paw")]
    last_key: Option<Instant>,
    #[cfg(feature="iqs-p8-port1-paw")]
    taps: tap::Taps,
    #[cfg(feature="iqs-p8-port1-paw")]
    two_scroll: scroll::Scroll,
    #[cfg(feature="iqs-p8-port1-paw")]
    tap_generation: u32,
    #[cfg(feature="iqs-p8-port1-paw")]
    last_touch_idle: bool,
    bus: Twim<'static>,
    ready: Input<'static>,
    reset: Flex<'static>,
    tx_scratch: &'static mut [u8; 66],
    rx_scratch: &'static mut [u8; 64],
    bus_unusable: bool,
    #[cfg(not(feature="raytac-l-rev1"))]
    output: PointingProcessor<'a>,
    cursor: motion::Cursor,
    frames: u32,
    moves: u32,
}
impl<'a> IqsP8<'a> {
    pub fn new(
        keymap: &'a KeyMap<'a>,
        bus: Twim<'static>,
        mut reset: Flex<'static>,
        ready: Input<'static>,
    ) -> Self {
        reset.set_as_input(Pull::None);
        #[cfg(not(feature="raytac-l-rev1"))]
        let mut output = PointingProcessor::new(
            keymap,
            PointingProcessorConfig {
                device_id: DEVICE_ID,
                ..Default::default()
            },
        );
        #[cfg(not(feature="raytac-l-rev1"))]
        if cfg!(feature = "iqs-p8-port1-paw") {
            // Motion has already been divided; RMK only converts X/Y to pan/wheel.
            output.set_pointing_mode(PointingMode::Scroll(ScrollConfig {
                multiplier_x: 1,
                divisor_x: 1,
                multiplier_y: 1,
                divisor_y: 1,
                invert_x: false,
                invert_y: false,
                ..Default::default()
            }));
        }
        Self {
            #[cfg(feature="iqs-p8-port1-paw")]
            keymap,
            #[cfg(feature="iqs-p8-port1-paw")]
            applied: [0xffff;9],
            #[cfg(feature="iqs-p8-port1-paw")]
            settings: settings::Settings::decode([0;9]).unwrap(),
            #[cfg(feature="iqs-p8-port1-paw")]
            last_key: None,
            #[cfg(feature="iqs-p8-port1-paw")]
            taps: tap::Taps::default(),
            #[cfg(feature="iqs-p8-port1-paw")]
            two_scroll: scroll::Scroll::default(),
            #[cfg(feature="iqs-p8-port1-paw")]
            tap_generation: trackpad::generation(),
            #[cfg(feature="iqs-p8-port1-paw")]
            last_touch_idle: false,
            bus,
            reset,
            ready,
            tx_scratch: TX.init([0; 66]),
            rx_scratch: RX.init([0; 64]),
            bus_unusable: false,
            #[cfg(not(feature="raytac-l-rev1"))]
            output,
            cursor: motion::Cursor::default(),
            frames: 0,
            moves: 0,
        }
    }
    async fn transfer_read(
        &mut self,
        address: u16,
        bytes: &mut [u8],
        timeout: Duration,
    ) -> Result<()> {
        if self.bus_unusable {
            return Err(Error::DmaStalled);
        }
        assert!(bytes.len() <= self.rx_scratch.len());
        self.tx_scratch[..2].copy_from_slice(&address.to_le_bytes());
        // Embassy 0.11 async TWIM is not cancellation safe. Its bounded
        // blocking API is used only on-wire; all waits and retries yield.
        // DMA always uses static scratch, never a future's temporary stack.
        let result = self.bus.blocking_write_read_timeout(
            ADDRESS,
            &self.tx_scratch[..2],
            &mut self.rx_scratch[..bytes.len()],
            timeout,
        );
        self.finish_transfer(result).await?;
        bytes.copy_from_slice(&self.rx_scratch[..bytes.len()]);
        Ok(())
    }
    async fn finish_transfer(
        &mut self,
        result: core::result::Result<(), embassy_nrf::twim::Error>,
    ) -> Result<()> {
        if matches!(result, Err(embassy_nrf::twim::Error::Timeout)) {
            // The upstream timeout requests STOP but returns before STOPPED.
            // Nordic requires STOPPED before DMA buffers may be reused. Retain
            // static scratch and release a clock-stretching IQS through MCLR.
            let registers = embassy_nrf::pac::TWIM1;
            registers.shorts().write(|w| w.0 = 0);
            registers.tasks_resume().write_value(1);
            registers.tasks_stop().write_value(1);
            self.reset.set_low();
            self.reset.set_as_output(OutputDrive::Standard0Disconnect1);
            Timer::after_millis(1).await;
            self.reset.set_as_input(Pull::None);
            let deadline = Instant::now() + Duration::from_millis(100);
            while registers.events_stopped().read() == 0 && Instant::now() < deadline {
                Timer::after_millis(1).await;
            }
            if registers.events_stopped().read() == 0 {
                self.bus_unusable = true;
                log::error!("IQS9151 DMA stalled; touch disabled until reboot");
                return Err(Error::DmaStalled);
            }
            compiler_fence(Ordering::SeqCst);
            registers.events_stopped().write_value(0);
        }
        // Yield after every STOP and let RDY release before the next window.
        Timer::after_millis(1).await;
        result.map_err(Error::Bus)
    }

    async fn read(&mut self, address: u16, data: &mut [u8]) -> Result<()> {
        self.wait_ready(1000).await?;
        self.transfer_read(address, data, IO_TIMEOUT).await
    }
    async fn wait_ready(&mut self, ms: u64) -> Result<()> {
        with_timeout(Duration::from_millis(ms), self.ready.wait_for_low())
            .await
            .map_err(|_| Error::ReadyTimeout)
    }
    async fn write_now(&mut self, address: u16, data: &[u8]) -> Result<()> {
        if self.bus_unusable {
            return Err(Error::DmaStalled);
        }
        assert!(data.len() <= 64);
        self.tx_scratch[..2].copy_from_slice(&address.to_le_bytes());
        self.tx_scratch[2..2 + data.len()].copy_from_slice(data);
        let result = self.bus.blocking_write_timeout(
            ADDRESS,
            &self.tx_scratch[..2 + data.len()],
            Duration::from_millis(100),
        );
        self.finish_transfer(result).await
    }
    async fn write(&mut self, address: u16, data: &[u8]) -> Result<()> {
        self.wait_ready(1000).await?;
        self.write_now(address, data).await
    }
    async fn word(&mut self, address: u16) -> Result<u16> {
        let mut b = [0; 2];
        self.read(address, &mut b).await?;
        Ok(u16::from_le_bytes(b))
    }
    async fn initialize(&mut self) -> Result<()> {
        self.cursor.clear();
        #[cfg(feature="iqs-p8-port1-paw")]
        { self.last_touch_idle=false; self.two_scroll.clear(); self.applied=[0xffff;9]; trackpad::status(0,self.applied); trackpad::cancel(); }
        log::info!(
            "IQS_P8 {} hardware TWIM1 100kHz; 4RX/10TX/36 active nodes, target={} touch={}/{}",
            ROLE,
            profile::ATI_TARGET,
            profile::TOUCH_SET_THRESHOLD,
            profile::TOUCH_CLEAR_THRESHOLD
        );
        self.reset.set_low();
        self.reset.set_as_output(OutputDrive::Standard0Disconnect1);
        Timer::after_millis(1).await;
        self.reset.set_as_input(Pull::None);
        Timer::after_millis(100).await;
        let mut id = [0; 10];
        self.transfer_read(0x1000, &mut id, Duration::from_millis(100))
            .await?;
        let product = u16::from_le_bytes([id[0], id[1]]);
        log::info!(
            "IQS_P8 product={:04x} version={}.{}",
            product,
            u16::from_le_bytes([id[2], id[3]]),
            u16::from_le_bytes([id[4], id[5]])
        );
        if product != 0x09bc {
            return Err(Error::Product(product));
        }
        self.write_now(0x11bc, &0x0200u16.to_le_bytes()).await?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if self.word(0x1020).await? & 0x80 != 0 {
                break;
            }
            if Instant::now() >= deadline {
                return Err(Error::ResetTimeout);
            }
            Timer::after_millis(10).await;
        }
        self.write(0x11bc, &0x0080u16.to_le_bytes()).await?;
        Timer::after_millis(100).await;
        for block in &profile::BLOCKS {
            for (i, chunk) in block.bytes.chunks(64).enumerate() {
                self.write(block.address + (i * 64) as u16, chunk).await?;
            }
        }
        // No per-channel correction and no virtual buttons/sliders.
        self.write(0x12f6, &[0; 40]).await?;
        self.write(0x14f0, &[0; 2]).await?;
        // Read back all static geometry, maps and thresholds before enabling motion.
        for block in &profile::BLOCKS {
            if !matches!(block.address, 0x1218 | 0x1246 | 0x129e | 0x11f6) {
                continue;
            }
            for (i, expected) in block.bytes.chunks(64).enumerate() {
                let address = block.address + (i * 64) as u16;
                let mut actual = [0; 64];
                self.read(address, &mut actual[..expected.len()]).await?;
                if actual[..expected.len()] != *expected {
                    return Err(Error::Verify(address));
                }
            }
        }
        let mut geometry = [0; 7];
        self.read(0x11e3, &mut geometry).await?;
        if geometry != [4, 10, 3, 0, 3, 0, 9] {
            return Err(Error::Verify(0x11e3));
        }
        if self.word(0x1196).await? != profile::ATI_TARGET {
            return Err(Error::Verify(0x1196));
        }
        if self.word(0x11cc).await?
            != u16::from_le_bytes([
                profile::TOUCH_SET_THRESHOLD,
                profile::TOUCH_CLEAR_THRESHOLD,
            ])
        {
            return Err(Error::Verify(0x11cc));
        }
        log::info!(
            "IQS_P8 geometry/map/masks/threshold readback OK; ATI start, keep surface untouched"
        );
        // TP command bit5; ALP command bit6 can remain queued until LP mode.
        // Wait on RDY for the entire ATI deadline, never force I2C while ATI blocks it.
        self.write(0x11bc, &0x0060u16.to_le_bytes()).await?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(Error::AtiTimeout);
            }
            self.wait_ready((deadline - now).as_millis())
                .await
                .map_err(|_| Error::AtiTimeout)?;
            let mut b = [0; 2];
            self.transfer_read(0x11bc, &mut b, IO_TIMEOUT).await?;
            if u16::from_le_bytes(b) & 0x20 == 0 {
                break;
            }
            Timer::after_millis(10).await;
        }
        let info = self.word(0x1020).await?;
        if info & 0x80 != 0 {
            return Err(Error::ResetTimeout);
        }
        log::info!(
            "IQS_P8 ATI completed info={:04x} TP_warning={}; target unchanged",
            info,
            info & 8 != 0
        );
        // Restore saved sensitivity while the sensor is still streaming RDY.
        // Enabling event mode first makes an untouched pad wait forever.
        #[cfg(feature="iqs-p8-port1-paw")]
        self.apply_settings(true).await?;
        self.write(0x11be, &profile::EVENT_CONFIG.to_le_bytes())
            .await?;
        let mut cfg = [0; 2];
        self.transfer_read(0x11be, &mut cfg, Duration::from_millis(100))
            .await?;
        if u16::from_le_bytes(cfg) != profile::EVENT_CONFIG {
            return Err(Error::Verify(0x11be));
        }
        // Experimental motion continues with any logged warning; not a shipping acceptance.
        log::info!("IQS_P8 READY: {}; no sweep or extra calibration", ROLE);
        Ok(())
    }
    #[cfg(feature="iqs-p8-port1-paw")]
    async fn apply_settings(&mut self, initialized:bool) -> Result<()> {
        let raw=trackpad::codes(self.keymap,settings::CELLS);
        if raw==self.applied && !initialized { return Ok(()); }
        trackpad::status(1,self.applied);
        trackpad::cancel();
        // The left defaults to cursor + taps + two-finger scroll. Keep
        // the raw zero in acknowledgments so Studio can verify factory cells.
        let config=raw;
        #[cfg(feature="raytac-l-rev1")]
        let config={let mut c=raw;if c[0]==0 {c[0]=0x7e02;} c};
        let next=settings::Settings::decode(config).ok_or(Error::Settings)?;
        if next.touch!=self.settings.touch || initialized && next.touch!=[24,22] {
            // Event mode has no RDY edge while idle. Config Settings bit 4=0
            // permits forced communication through clock stretching (§12.9.2).
            self.write_now(0x11cc,&next.touch).await?;
            let mut actual=[0;2];
            self.transfer_read(0x11cc,&mut actual,Duration::from_millis(100)).await?;
            if actual!=next.touch { return Err(Error::Verify(0x11cc)); }
        }
        self.cursor.clear(); self.last_key=None; self.taps.restart(self.last_touch_idle);self.two_scroll.clear();
        self.tap_generation=trackpad::generation();
        #[cfg(not(feature="raytac-l-rev1"))]
        self.output.set_pointing_mode(if next.mode==settings::Mode::Cursor {
            PointingMode::Cursor(Default::default())
        } else { PointingMode::Scroll(ScrollConfig { multiplier_x:1,divisor_x:1,multiplier_y:1,divisor_y:1,invert_x:false,invert_y:false,..Default::default() }) });
        self.settings=next; self.applied=raw;
        trackpad::status(2,raw);
        Ok(())
    }
    async fn sample(&mut self) -> Result<motion::Sample> {
        let mut raw = [0; motion::FRAME_LEN];
        self.read(0x1014, &mut raw).await?;
        #[cfg(feature="iqs-p8-port1-paw")]
        let mut s = { let (gain,div)=self.settings.scale(); self.cursor.update_axes(&raw,profile::X_MAX,profile::Y_MAX,gain,div) };
        #[cfg(not(feature="iqs-p8-port1-paw"))]
        let s = self.cursor.update_scaled(&raw,profile::X_MAX,profile::Y_MAX,4);
        #[cfg(feature="iqs-p8-port1-paw")]
        {
            let generation=trackpad::generation();
            if self.tap_generation!=generation {
                self.taps.restart(self.last_touch_idle);self.two_scroll.clear();self.tap_generation=generation;
            }
            let two_scroll=if matches!(self.settings.mode,settings::Mode::Cursor|settings::Mode::Scroll) {
                self.two_scroll.update(&raw,profile::X_MAX,profile::Y_MAX,self.settings.scroll,self.settings.invert)
            } else {self.two_scroll.clear();[0;2]};
            if self.settings.mode==settings::Mode::Cursor {
                // Suppress cursor until all fingers lift after a two-finger contact.
                // Scroll uses the same saved speed and direction in both modes.
                #[cfg(not(feature="raytac-l-rev1"))]
        self.output.set_pointing_mode(if self.two_scroll.active() {
                    PointingMode::Scroll(ScrollConfig {multiplier_x:1,divisor_x:1,multiplier_y:1,divisor_y:1,invert_x:false,invert_y:false,..Default::default()})
                } else {PointingMode::Cursor(Default::default())});
                if let Some(button)=self.taps.update(&raw,Instant::now().as_millis(),profile::X_MAX,profile::Y_MAX) {
                    trackpad::queue_click(button);
                }
                if self.taps.suppress_cursor() {s.out=two_scroll;}
                if two_scroll!=[0;2] {self.taps.reject_click();}
            }
            self.last_touch_idle=s.fingers==0 && s.info&0x90==0 && s.flags&0xe0==0;
            if self.settings.mode==settings::Mode::Scroll {
                if self.two_scroll.active() {s.out=two_scroll;} else {
                    for axis in 0..2 { if self.settings.invert[axis] { s.out[axis] = -s.out[axis]; } }
                }
            }
            if self.settings.mode==settings::Mode::Keys {
                if s.fingers!=1 || s.xy.is_none() { trackpad::cancel(); self.last_key=None; }
                if s.out[1]!=0 && self.last_key.is_none_or(|last|last.elapsed().as_millis()>=100) {
                    #[cfg(feature="raytac-l-rev1")]
                    trackpad::queue_direction(s.out[1]>0);
                    #[cfg(not(feature="raytac-l-rev1"))]
                    trackpad::queue_key(self.settings.keys[usize::from(s.out[1]>0)]);
                    self.last_key=Some(Instant::now());
                }
                s.out=[0;2];
            }
        }
        self.frames += 1;
        if s.info & 0x80 != 0 {
            return Err(Error::ResetTimeout);
        }
        if s.out != [0, 0] {
            #[cfg(feature="iqs-p8-port1-paw")]
            if self.two_scroll.active() {
                log::warn!("IQS_SCROLL fingers={} out={:?} flags={:04x}",s.fingers,s.out,s.flags);
            }
            self.moves += 1;
            #[cfg(feature="iqs-p8-port1-paw")]
            let scroll = self.settings.mode==settings::Mode::Scroll || self.two_scroll.active();
            #[cfg(not(feature="iqs-p8-port1-paw"))]
            let scroll = false;
            #[cfg(feature="raytac-l-rev1")]
            let id=if scroll {
                rmk::split::modules::SCROLL
            } else {rmk::split::modules::CURSOR};
            #[cfg(not(feature="raytac-l-rev1"))]
            let id=DEVICE_ID;
            // Scroll output uses Abs so AML ignores scroll events while PointingProcessor and BLE wake still handle them.
            let typ = if scroll { AxisValType::Abs } else { AxisValType::Rel };
            let event = PointingEvent {
                device_id: id,
                axes: [
                    AxisEvent {
                        typ,
                        axis: Axis::X,
                        value: s.out[0],
                    },
                    AxisEvent {
                        typ,
                        axis: Axis::Y,
                        value: s.out[1],
                    },
                    AxisEvent {
                        typ,
                        axis: Axis::Z,
                        value: 0,
                    },
                ],
            };
            // In dual mode PAW output controller handles device 0 only; IQS device 1
            // is processed here exactly once. Both retain shared keyboard button state.
            publish_event(event);
            #[cfg(not(feature="raytac-l-rev1"))]
            self.output
                .process(PointingProcessorProcessorEventEnum::Pointing(event))
                .await;
        }
        Ok(s)
    }
    pub async fn polling_loop(&mut self) -> ! {
        Timer::after_millis(700).await;
        let mut attempts = 0;
        loop {
            attempts += 1;
            match self.initialize().await {
                Ok(()) => break,
                Err(e) => log::error!("IQS_P8 init failure {:?} attempt={}/3", e, attempts),
            }
            if attempts >= 3 || self.bus_unusable {
                #[cfg(feature="iqs-p8-port1-paw")]
                trackpad::status(3,self.applied);
                loop {
                    Timer::after_secs(3).await;
                    log::error!("IQS_P8 stopped after init failure; reboot to retry");
                }
            }
            Timer::after_secs(2).await;
        }
        let mut last_log = Instant::now();
        let mut fingers = 255;
        let mut info = 0xffff;
        let mut failures = 0;
        loop {
            #[cfg(feature="iqs-p8-port1-paw")]
            if let Err(e)=self.apply_settings(false).await {
                self.cursor.clear();self.last_touch_idle=false;self.taps.cancel();self.two_scroll.clear();trackpad::cancel();trackpad::status(3,self.applied);
                log::error!("IQS_P8 apply failed {:?}",e);
                trackpad::wait_changed().await;
                continue;
            }
            // RDY-driven, with a heartbeat that makes no extra I2C transactions.
            #[cfg(feature="iqs-p8-port1-paw")]
            let ready = {
                use rmk::embassy_futures::select::{select,Either};
                match select(trackpad::wait_changed(),with_timeout(Duration::from_secs(2),self.ready.wait_for_low())).await {
                    Either::First(())=>continue,
                    Either::Second(result)=>result.is_ok(),
                }
            };
            #[cfg(not(feature="iqs-p8-port1-paw"))]
            let ready=with_timeout(Duration::from_secs(2),self.ready.wait_for_low()).await.is_ok();
            if !ready {
                log::info!(
                    "IQS_P8 idle frames={} output_reports={} RDY={}",
                    self.frames,
                    self.moves,
                    self.ready.is_high()
                );
                continue;
            }
            match self.sample().await {
                Ok(s) => {
                    failures = 0;
                    if s.fingers != fingers
                        || (s.info ^ info) & 0x009f != 0
                        || (s.fingers > 0
                            && Instant::now() - last_log >= Duration::from_millis(300))
                    {
                        log::warn!(
                            "IQS_P8 frame={} fingers={} xy={:?} rel={:?} out={:?} info={:04x} flags={:04x} reports={}",
                            self.frames,
                            s.fingers,
                            s.xy,
                            s.raw,
                            s.out,
                            s.info,
                            s.flags,
                            self.moves
                        );
                        last_log = Instant::now();
                        fingers = s.fingers;
                        info = s.info;
                    }
                }
                Err(e) => {
                    self.cursor.clear();
                    #[cfg(feature="iqs-p8-port1-paw")]
                    {self.last_touch_idle=false;self.taps.cancel();self.two_scroll.clear();trackpad::cancel();}
                    failures += 1;
                    log::error!("IQS_P8 sample error {:?} consecutive={}", e, failures);
                    if self.bus_unusable
                        || failures >= 3
                        || matches!(
                            e,
                            Error::ResetTimeout | Error::Bus(embassy_nrf::twim::Error::Timeout)
                        )
                    {
                        // A timeout pulses MCLR during safe DMA cleanup: restore the full configuration.
                        match self.initialize().await {
                            Ok(()) => {
                                failures = 0;
                                fingers = 255;
                            }
                            Err(e) => {
                                #[cfg(feature="iqs-p8-port1-paw")]
                                trackpad::status(3,self.applied);
                                log::error!(
                                    "IQS_P8 recovery failed {:?}; touch stopped until reset",
                                    e
                                );
                                loop {
                                    Timer::after_secs(3).await;
                                }
                            }
                        }
                    }
                    Timer::after_millis(20).await;
                }
            }
            Timer::after_millis(1).await;
        }
    }
}
