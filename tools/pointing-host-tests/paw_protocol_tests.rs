//! A small framed peripheral model, separate from the driver's implementation.
//! It decodes actual pin edges, commits writes only at NCS release, and does
//! not answer ID reads until the reset settling time has elapsed. This checks
//! the transaction contract; it is not a model of the PAW's analog behaviour.
use super::paw_wire::{PawWire, Wire};
use std::{
    cell::{Cell, RefCell},
    future::Future,
    pin::Pin,
    rc::Rc,
    task::{Context, Poll, Waker},
};

#[derive(Debug, PartialEq)]
enum Frame {
    Startup(u64),
    Write(u8, u8),
    Read(u8, u8),
    Malformed,
}

struct Sensor {
    now_us: u64,
    selected: bool,
    selected_at: u64,
    clock_high: bool,
    host_drives: bool,
    host_data: bool,
    tx: Vec<bool>,
    rx_bit: Option<bool>,
    rx_count: usize,
    sampled: usize,
    response: u8,
    registers: [u8; 128],
    ready_at: Option<u64>,
    reset_count: usize,
    frames: Vec<Frame>,
    waits: Vec<u64>,
}

impl Sensor {
    fn new(ready: bool) -> Self {
        let mut registers = [0; 128];
        registers[0] = 0x30;
        registers[1] = 0x02;
        Self {
            now_us: 0,
            selected: false,
            selected_at: 0,
            clock_high: true,
            host_drives: false,
            host_data: false,
            tx: Vec::new(),
            rx_bit: None,
            rx_count: 0,
            sampled: 0,
            response: 0,
            registers,
            ready_at: ready.then_some(0),
            reset_count: 0,
            frames: Vec::new(),
            waits: Vec::new(),
        }
    }

    fn byte(bits: &[bool]) -> u8 {
        bits.iter().fold(0, |value, bit| (value << 1) | u8::from(*bit))
    }

    fn complete_frame(&mut self) {
        let frame = if self.tx.is_empty() && self.rx_count == 0 {
            Frame::Startup(self.now_us - self.selected_at)
        } else if self.tx.len() == 16 && self.tx[0] && self.rx_count == 0 {
            let address = Self::byte(&self.tx[..8]) & 0x7f;
            let value = Self::byte(&self.tx[8..]);
            self.registers[address as usize] = value;
            if (address, value) == (0x06, 0x80) {
                self.reset_count += 1;
                self.ready_at = Some(self.now_us + 50_000);
            }
            Frame::Write(address, value)
        } else if self.tx.len() == 8 && !self.tx[0] && self.rx_count == 8 && self.sampled == 8 {
            Frame::Read(Self::byte(&self.tx), self.response)
        } else {
            Frame::Malformed
        };
        self.frames.push(frame);
        self.tx.clear();
        self.rx_bit = None;
        self.rx_count = 0;
        self.sampled = 0;
    }
}

struct FramedWire(Rc<RefCell<Sensor>>);

impl Wire for FramedWire {
    const FRAMED: bool = true;
    const READ_TURNAROUND_US: u32 = 10;

    fn select(&mut self, active: bool) {
        let mut s = self.0.borrow_mut();
        if s.selected == active {
            return; // Reasserting LOW cannot fix an incomplete command.
        }
        assert!(s.clock_high, "NCS boundaries require idle-high SCLK");
        assert!(!s.host_drives, "release SDIO before changing NCS");
        if active {
            s.selected_at = s.now_us;
        } else {
            s.complete_frame();
        }
        s.selected = active;
    }

    fn clock(&mut self, high: bool) {
        let mut s = self.0.borrow_mut();
        if high == s.clock_high {
            return;
        }
        if s.selected && high && s.host_drives {
            let bit = s.host_data;
            s.tx.push(bit);
        } else if s.selected && !high && !s.host_drives {
            if s.rx_count == 0 {
                s.response = if s.tx.len() == 8 && !s.tx[0]
                    && s.ready_at.is_some_and(|at| s.now_us >= at)
                {
                    s.registers[Sensor::byte(&s.tx) as usize]
                } else {
                    0
                };
            }
            assert!(s.rx_count < 8, "too many response clocks");
            s.rx_bit = Some(s.response & (0x80 >> s.rx_count) != 0);
            s.rx_count += 1;
        }
        if high {
            // The author bit-bang implementation samples while LOW. Do not
            // let stale bus charge accidentally make a late sample pass.
            s.rx_bit = None;
        }
        s.clock_high = high;
    }

    fn output(&mut self, enabled: bool) {
        self.0.borrow_mut().host_drives = enabled;
    }

    fn data(&mut self, high: bool) {
        self.0.borrow_mut().host_data = high;
    }

    fn sample(&mut self) -> bool {
        let mut s = self.0.borrow_mut();
        assert!(s.selected, "sensor must be selected for every response bit");
        assert!(!s.host_drives, "host must not drive against the sensor");
        assert!(!s.clock_high, "sample the response in its stable LOW phase");
        let bit = s.rx_bit.expect("sample requires a preceding response clock");
        s.sampled += 1;
        bit
    }

    fn delay_us(&mut self, us: u32) {
        self.0.borrow_mut().now_us += u64::from(us);
    }
}

fn fixture(ready: bool) -> (PawWire<FramedWire>, Rc<RefCell<Sensor>>) {
    let state = Rc::new(RefCell::new(Sensor::new(ready)));
    (PawWire(FramedWire(state.clone())), state)
}

struct ManualWait {
    sensor: Rc<RefCell<Sensor>>,
    elapsed: Rc<Cell<bool>>,
    ms: u64,
    entered: bool,
}

impl Future for ManualWait {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        if !self.entered {
            {
                let mut s = self.sensor.borrow_mut();
                assert!(!s.host_drives);
                assert!(s.clock_high);
                match self.ms {
                    10 => assert!(s.selected, "startup must hold NCS LOW"),
                    50 => {
                        assert!(!s.selected, "release NCS before waiting for reset");
                        assert!(s.reset_count > 0, "reset must precede settling wait");
                    }
                    other => panic!("unexpected startup wait {other} ms"),
                }
                s.waits.push(self.ms);
            }
            self.entered = true;
        }
        if self.elapsed.get() {
            self.sensor.borrow_mut().now_us += self.ms * 1000;
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

#[test]
fn register_reads_and_writes_are_separate_complete_frames() {
    let (mut port, state) = fixture(true);
    port.write(0x0d, 0xa5);
    port.write(0x0e, 0x5a);
    assert_eq!(port.read(0x0d), 0xa5);
    assert_eq!(port.read(0x0e), 0x5a);
    let s = state.borrow();
    assert_eq!(s.frames, [
        Frame::Write(0x0d, 0xa5), Frame::Write(0x0e, 0x5a),
        Frame::Read(0x0d, 0xa5), Frame::Read(0x0e, 0x5a),
    ]);
    assert!(!s.selected && !s.host_drives && s.clock_high);
}

#[test]
fn startup_delimits_reset_and_waits_without_blocking_the_other_port() {
    let (mut first, state) = fixture(false);
    let (mut second, other_state) = fixture(true);
    let startup_elapsed = Rc::new(Cell::new(false));
    let reset_elapsed = Rc::new(Cell::new(false));
    let mut startup = Box::pin(first.reset_and_probe({
        let state = state.clone();
        let start = startup_elapsed.clone();
        let reset = reset_elapsed.clone();
        move |ms| ManualWait {
            sensor: state.clone(),
            elapsed: if ms == 10 { start.clone() } else { reset.clone() },
            ms,
            entered: false,
        }
    }));
    let mut cx = Context::from_waker(Waker::noop());
    assert_eq!(startup.as_mut().poll(&mut cx), Poll::Pending);
    assert!(state.borrow().frames.is_empty());
    startup_elapsed.set(true);
    assert_eq!(startup.as_mut().poll(&mut cx), Poll::Pending);
    assert_eq!(state.borrow().frames, [Frame::Startup(10_000), Frame::Write(0x06, 0x80)]);
    assert_eq!(state.borrow().waits, [10, 50]);
    assert!(!state.borrow().selected);
    assert_eq!(second.read(0x00), 0x30);
    second.write(0x0d, 0x66);
    assert_eq!(other_state.borrow().reset_count, 0);
    assert_eq!(state.borrow().registers[0x0d], 0);
    reset_elapsed.set(true);
    assert_eq!(startup.as_mut().poll(&mut cx), Poll::Ready(0x30));
    drop(startup);
    assert_eq!(state.borrow().frames.last(), Some(&Frame::Read(0x00, 0x30)));
    assert_eq!(state.borrow().reset_count, 1);
    assert_eq!(second.read(0x0d), 0x66);
}

#[test]
fn incomplete_transaction_is_cleared_by_the_next_ncs_release() {
    let (mut port, state) = fixture(true);
    // Simulate an interrupted earlier command with three bits already clocked.
    // A LOW-to-LOW assertion cannot synchronize it; the next HIGH boundary can.
    {
        let mut s = state.borrow_mut();
        s.selected = true;
        s.tx = vec![false, false, true];
    }
    assert_eq!(port.read(0x00), 0);
    assert_eq!(state.borrow().frames, [Frame::Malformed]);
    assert_eq!(port.read(0x00), 0x30);
    assert_eq!(state.borrow().frames.last(), Some(&Frame::Read(0x00, 0x30)));
}

#[test]
fn a_reset_write_without_elapsed_settling_time_cannot_fake_a_valid_id() {
    let (mut port, state) = fixture(true);
    port.write(0x06, 0x80);
    assert_eq!(port.read(0x00), 0);
    state.borrow_mut().now_us += 50_000;
    assert_eq!(port.read(0x00), 0x30);
    assert_eq!(state.borrow().reset_count, 1);
}
