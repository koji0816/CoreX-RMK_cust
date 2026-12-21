// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded, single-master open-drain I2C for the YDX-C09 bench configuration.
//! Implemented here from I2C framing and the observed device wire format;
//! no ZMK driver code is included. No DMA or peripheral instance is shared.

pub const ADDRESS: u8 = 0x15;
pub const WAKE: [u8; 4] = [0x22, 0, 0, 8];
pub const SLEEP: [u8; 4] = [0x22, 0, 1, 8];
const HALF_US: u32 = 5;
const STRETCH_BUDGET: u16 = 400; // 2 ms total, not per bit.

pub trait Wire {
    /// true releases the line; false pulls LOW. Never drive HIGH.
    fn scl(&mut self, release: bool);
    fn sda(&mut self, release: bool);
    fn clock_high(&mut self) -> bool;
    fn data_high(&mut self) -> bool;
    fn delay_us(&mut self, us: u32);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    ClockTimeout,
    BusStuck,
    Nack,
    InvalidReport,
}

pub struct Bus<W>(pub W);
impl<W: Wire> Bus<W> {
    fn high(&mut self, budget: &mut u16) -> Result<(), Error> {
        self.0.scl(true);
        while !self.0.clock_high() {
            if *budget == 0 {
                return Err(Error::ClockTimeout);
            }
            *budget -= 1;
            self.0.delay_us(HALF_US);
        }
        self.0.delay_us(HALF_US);
        Ok(())
    }
    fn low(&mut self) {
        self.0.scl(false);
        self.0.delay_us(HALF_US);
    }
    fn stop(&mut self, budget: &mut u16) -> Result<(), Error> {
        self.low();
        self.0.sda(false);
        let result = self.high(budget);
        self.0.sda(true);
        self.0.scl(true);
        self.0.delay_us(HALF_US);
        result
    }
    fn start(&mut self, budget: &mut u16) -> Result<(), Error> {
        self.0.sda(true);
        self.high(budget)?;
        if !self.0.data_high() {
            // A reset may have interrupted a read. At most nine clocks,
            // followed by STOP; never spin indefinitely on a missing device.
            for _ in 0..9 {
                self.low();
                self.high(budget)?;
            }
            self.stop(budget)?;
            if !self.0.data_high() {
                return Err(Error::BusStuck);
            }
        }
        self.0.sda(false);
        self.0.delay_us(HALF_US);
        self.low();
        Ok(())
    }
    fn send(&mut self, byte: u8, budget: &mut u16) -> Result<(), Error> {
        for bit in (0..8).rev() {
            self.0.sda(byte & (1 << bit) != 0);
            self.0.delay_us(HALF_US);
            self.high(budget)?;
            self.low();
        }
        self.0.sda(true);
        self.0.delay_us(HALF_US);
        self.high(budget)?;
        let nack = self.0.data_high();
        self.low();
        if nack { Err(Error::Nack) } else { Ok(()) }
    }
    fn receive(&mut self, last: bool, budget: &mut u16) -> Result<u8, Error> {
        self.0.sda(true);
        let mut byte = 0;
        for _ in 0..8 {
            self.high(budget)?;
            byte = (byte << 1) | u8::from(self.0.data_high());
            self.low();
        }
        self.0.sda(last); // ACK every byte except the final byte (NACK).
        self.0.delay_us(HALF_US);
        self.high(budget)?;
        self.low();
        self.0.sda(true);
        Ok(byte)
    }
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let mut budget = STRETCH_BUDGET;
        let result = (|| {
            self.start(&mut budget)?;
            self.send(ADDRESS << 1, &mut budget)?;
            for &byte in bytes {
                self.send(byte, &mut budget)?;
            }
            Ok(())
        })();
        let stopped = self.stop(&mut budget);
        result.and(stopped)
    }
    pub fn report(&mut self) -> Result<Motion, Error> {
        let mut budget = STRETCH_BUDGET;
        let mut bytes = [0; 7];
        let result = (|| {
            self.start(&mut budget)?;
            self.send((ADDRESS << 1) | 1, &mut budget)?;
            for (i, byte) in bytes.iter_mut().enumerate() {
                *byte = self.receive(i == 6, &mut budget)?;
            }
            Ok(())
        })();
        let stopped = self.stop(&mut budget);
        result.and(stopped)?;
        decode(&bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Motion {
    pub x: i16,
    pub y: i16,
}

impl Motion {
    /// The shared controller reverses the installed PAW's axes. Counteract
    /// that here so YDX cursor/gesture axes retain the module's native signs.
    /// Mounting direction still needs the physical four-direction test.
    pub fn controller_axes(self) -> (i16, i16) {
        (self.x.saturating_neg(), self.y.saturating_neg())
    }
}

pub fn decode(bytes: &[u8; 7]) -> Result<Motion, Error> {
    // 7-byte HID-over-I2C input: LE length=7, report ID=1,
    // buttons, signed X, signed Y, trailing byte.
    if bytes[..3] != [7, 0, 1] {
        return Err(Error::InvalidReport);
    }
    // Buttons are deliberately owned by the keyboard. The first trial does
    // not turn undocumented module/tap bits into clicks or a stuck drag.
    Ok(Motion {
        x: i16::from(bytes[4] as i8),
        y: i16::from(bytes[5] as i8),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    #[test]
    fn native_direction_is_not_reversed_by_the_paw_controller() {
        for x in -128..=127i16 {
            let (cx, cy) = Motion { x, y: -x }.controller_axes();
            assert_eq!((-cx, -cy), (x, -x));
        }
    }
    struct Mock {
        samples: VecDeque<bool>,
        scl: bool,
        sda: bool,
        stuck_clock: bool,
        elapsed: u32,
        edges: Vec<bool>,
    }
    impl Mock {
        fn new(samples: Vec<bool>) -> Self {
            Self {
                samples: samples.into(),
                scl: true,
                sda: true,
                stuck_clock: false,
                elapsed: 0,
                edges: vec![],
            }
        }
    }
    impl Wire for Mock {
        fn scl(&mut self, high: bool) {
            if high && !self.scl {
                self.edges.push(self.sda);
            }
            self.scl = high;
        }
        fn sda(&mut self, high: bool) {
            self.sda = high;
        }
        fn clock_high(&mut self) -> bool {
            !self.stuck_clock
        }
        fn data_high(&mut self) -> bool {
            self.samples.pop_front().expect("unexpected SDA sample")
        }
        fn delay_us(&mut self, us: u32) {
            self.elapsed += us;
        }
    }
    #[test]
    fn signed_counts_and_header_validation() {
        assert_eq!(
            decode(&[7, 0, 1, 0, 128, 127, 0]),
            Ok(Motion { x: -128, y: 127 })
        );
        for i in 0..3 {
            let mut r = [7, 0, 1, 0, 1, 2, 0];
            r[i] ^= 1;
            assert_eq!(decode(&r), Err(Error::InvalidReport));
        }
    }
    #[test]
    fn buttons_do_not_inject_clicks_or_change_motion() {
        for b in 0..=255 {
            assert_eq!(decode(&[7, 0, 1, b, 0, 0, 0]), Ok(Motion { x: 0, y: 0 }));
        }
    }
    #[test]
    fn read_sends_read_address_acks_six_bytes_then_nacks() {
        let mut samples = vec![true, false]; // bus idle, address ACK
        for b in [7u8, 0, 1, 0, 255, 2, 0] {
            for bit in (0..8).rev() {
                samples.push(b & (1 << bit) != 0);
            }
        }
        let mut bus = Bus(Mock::new(samples));
        assert_eq!(bus.report(), Ok(Motion { x: -1, y: 2 }));
        let address = bus.0.edges[..8]
            .iter()
            .fold(0u8, |n, b| (n << 1) | u8::from(*b));
        assert_eq!(address, 0x2b);
        for i in 0..7 {
            assert_eq!(bus.0.edges[9 + i * 9 + 8], i == 6);
        }
        assert!(bus.0.scl && bus.0.sda);
        assert!(bus.0.elapsed < 2000);
    }
    #[test]
    fn wake_command_has_correct_address_and_bytes() {
        let mut bus = Bus(Mock::new(vec![true, false, false, false, false, false]));
        assert_eq!(bus.write(&WAKE), Ok(()));
        for (i, expected) in [0x2a, 0x22, 0, 0, 8].iter().enumerate() {
            let byte = bus.0.edges[i * 9..i * 9 + 8]
                .iter()
                .fold(0u8, |n, b| (n << 1) | u8::from(*b));
            assert_eq!(byte, *expected);
        }
    }
    #[test]
    fn absent_device_nack_releases_bus() {
        let mut bus = Bus(Mock::new(vec![true, true]));
        assert_eq!(bus.write(&WAKE), Err(Error::Nack));
        assert!(bus.0.scl && bus.0.sda);
        assert!(bus.0.elapsed < 500);
    }
    #[test]
    fn data_nack_stops_before_remaining_command_bytes() {
        let mut bus = Bus(Mock::new(vec![true, false, true]));
        assert_eq!(bus.write(&WAKE), Err(Error::Nack));
        assert_eq!(bus.0.edges.len(), 19); // two bytes + STOP
        assert!(bus.0.scl && bus.0.sda);
    }
    #[test]
    fn stuck_clock_has_one_transaction_budget_and_releases_lines() {
        let mut bus = Bus(Mock::new(vec![]));
        bus.0.stuck_clock = true;
        assert_eq!(bus.report(), Err(Error::ClockTimeout));
        assert!(bus.0.elapsed <= 2020);
        assert!(bus.0.scl && bus.0.sda);
    }
    #[test]
    fn stuck_sda_recovery_is_bounded_to_nine_clocks() {
        let mut bus = Bus(Mock::new(vec![false, false]));
        assert_eq!(bus.report(), Err(Error::BusStuck));
        assert_eq!(bus.0.edges.len(), 11); // 9 clocks, recovery STOP, final STOP
        assert!(bus.0.scl && bus.0.sda);
    }
}
