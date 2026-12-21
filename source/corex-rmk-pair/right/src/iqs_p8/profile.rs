// SPDX-License-Identifier: MIT
//! Cornix P8 symmetric 1mm, board SHA 33e69324a0cddee98dd12138c57b199b417e56798f578a84d2da744eb3e06c01.
//! Baseline settings derived from ShiniNet's MIT Azoteq GUI export (legacy CoreX driver).
//! Native U1 pads rechecked 2026-11-02. Function indices, not physical pin numbers.
pub const ATI_TARGET: u16 = 400;
pub const TOUCH_SET_THRESHOLD: u8 = 24;
pub const TOUCH_CLEAR_THRESHOLD: u8 = 22;
pub const TRACKING_SLOTS: usize = 3;
pub const RX: [u8; 4] = [2, 3, 4, 6];
pub const TX: [u8; 10] = [11, 5, 33, 12, 9, 36, 7, 8, 34, 35];
pub const X_MAX: u16 = 768;
pub const Y_MAX: u16 = 2304;
const MAIN_START: u16 = 0x1178;
pub struct RegisterBlock {
    pub address: u16,
    pub bytes: &'static [u8],
}
const ALP_COMPENSATION: [u8; 26] = [
    0xB1, 0x12, 0xDE, 0x12, 0xCB, 0x12, 0xB5, 0x12, // 0x115C
    0xA1, 0x12, 0xD1, 0x12, 0xA8, 0x12, 0xB8, 0x12, // 0x1164
    0xB3, 0x12, 0xC6, 0x12, 0xA6, 0x12, 0xAF, 0x12, // 0x116C
    0xAD, 0x12, // 0x1174
];

const MAIN_BASELINE: [u8; 126] = [
    0x00, 0x00, 0x21, 0x4B, 0x04, 0x5F, 0x04, 0x5D, // 0x1178
    0x04, 0x5D, 0x04, 0x5D, 0x04, 0x5D, 0x04, 0x5D, // 0x1180
    0x04, 0x5F, 0x04, 0x5D, 0x04, 0x5D, 0x04, 0x5D, // 0x1188
    0x04, 0x5F, 0x04, 0x5F, 0x02, 0x5F, 0x90, 0x01, // 0x1190
    0x2C, 0x01, 0x32, 0x00, 0x32, 0x00, 0xE8, 0x03, // 0x1198
    0x32, 0x14, 0x0A, 0x00, 0x32, 0x00, 0x32, 0x00, // 0x11A0
    0x32, 0x00, 0x32, 0x00, 0x0A, 0x00, 0x0A, 0x00, // 0x11A8
    0x05, 0x00, 0x28, 0x00, 0xDC, 0x05, 0x05, 0x08, // 0x11B0
    0x64, 0x00, 0x14, 0x00, 0x00, 0x00, 0x0E, 0x06, // 0x11B8
    0xA4, 0x00, 0xFF, 0x1F, 0x00, 0xD0, 0x00, 0x00, // 0x11C0
    0x00, 0x00, 0xFE, 0x0F, 0x1E, 0x1A, 0x08, 0x08, // 0x11C8
    0x02, 0x02, 0x32, 0x32, 0x46, 0x04, 0xB4, 0x64, // 0x11D0
    0x28, 0x02, 0x02, 0x10, 0x07, 0x07, 0x00, 0x44, // 0x11D8
    0x40, 0x4B, 0x28, 0x0C, 0x0D, 0x03, 0x99, 0x09, // 0x11E0
    0x00, 0x0C, 0x14, 0x00, 0xFF, 0x01, 0x0A, 0x14, // 0x11E8
    0x05, 0x03, 0x14, 0x14, 0x02, 0x14, // 0x11F0
];

// Host handles gestures. Native taps suppress relative XY while pending
// (datasheet section 8.1), so both native gesture-enable words are zero.
const GESTURE_SETTINGS: [u8; 34] = [
    0x00, 0x00, 0x00, 0x00, 0x96, 0x00, 0x96, 0x00, // 0x11F6
    0x32, 0x00, 0x2C, 0x01, 0x96, 0x00, 0x2C, 0x01, // 0x11FE
    0x96, 0x00, 0x64, 0x00, 0x32, 0x00, 0x25, 0x25, // 0x1206
    0x64, 0x00, 0x0A, 0x00, 0x32, 0x00, 0x05, 0x00, // 0x120E
    0x32, 0x00, // 0x1216
];

// Symmetric P8 top notches: logical (RX0,TX8/9) and (RX3,TX8/9) absent.
// Datasheet A.28: one 32-bit RX mask per logical TX row.
const fn disable_map() -> [u8; 88] {
    let mut b = [0; 88];
    b[8 * 4] = 0b1001;
    b[9 * 4] = 0b1001;
    b
}
const CHANNEL_DISABLE: [u8; 88] = disable_map();
const SNAP_ENABLE: [u8; 88] = [0; 88];

const fn set_u16(data: &mut [u8; 126], address: u16, value: u16) {
    let offset = (address - MAIN_START) as usize;
    data[offset] = value as u8;
    data[offset + 1] = (value >> 8) as u8;
}

const fn main_config(rx: &[u8], tx: &[u8], x: u16, y: u16, low_frequency: bool) -> [u8; 126] {
    let mut bytes = MAIN_BASELINE;
    if low_frequency {
        // Independent comparison only: datasheet A.17/Table A.7 defines
        // 1 MHz as Fraction=16, Period1=7, Period2=7. ALP stays unchanged.
        // A.11: Fine Mult=1, Fine Div=6, Coarse Mult=9, Coarse Div=1.
        // User Guide 4.2.1 permits Fine Div=6; no measured tuning is implied.
        set_u16(&mut bytes, 0x117A, 0x4D21);
        bytes[(0x11D8 - MAIN_START) as usize] = 0x10;
        bytes[(0x11D9 - MAIN_START) as usize] = 0x07;
        bytes[(0x11DA - MAIN_START) as usize] = 0x07;
    }
    // Other Settings bit 15 enables the external switch on physical TX45.
    // Both boards use this pin as a Tx electrode, so SW_IN must be disabled.
    bytes[(0x11C1 - MAIN_START) as usize] &= 0x7F;
    // Neutral chip coordinates; the host applies the mounting rotation.
    bytes[(0x11E2 - MAIN_START) as usize] &= !0x07;
    bytes[(0x11E3 - MAIN_START) as usize] = rx.len() as u8;
    bytes[(0x11E4 - MAIN_START) as usize] = tx.len() as u8;
    bytes[(0x11E5 - MAIN_START) as usize] = TRACKING_SLOTS as u8;
    set_u16(&mut bytes, 0x11E6, x);
    set_u16(&mut bytes, 0x11E8, y);
    set_u16(&mut bytes, 0x1196, ATI_TARGET);
    bytes[(0x11CC - MAIN_START) as usize] = TOUCH_SET_THRESHOLD;
    bytes[(0x11CD - MAIN_START) as usize] = TOUCH_CLEAR_THRESHOLD;

    // ALP masks use PHYSICAL pins, unlike the order in RxTx Mapping.
    // Keep the baseline ALP self-capacitance/filter/active-Tx-shield mode.
    bytes[(0x11C2 - MAIN_START) as usize] = 0;
    bytes[(0x11C3 - MAIN_START) as usize] = 0;
    bytes[(0x11C4 - MAIN_START) as usize] = 0;
    bytes[(0x11C5 - MAIN_START) as usize] = 0xD0;
    let mut i = 0;
    while i < rx.len() {
        let index = (0x11C2 - MAIN_START) as usize + rx[i] as usize / 8;
        bytes[index] |= 1 << (rx[i] % 8);
        i += 1;
    }
    i = 0;
    while i < 6 {
        bytes[(0x11C6 - MAIN_START) as usize + i] = 0;
        i += 1;
    }
    i = 0;
    while i < tx.len() {
        let index = (0x11C6 - MAIN_START) as usize + tx[i] as usize / 8;
        bytes[index] |= 1 << (tx[i] % 8);
        i += 1;
    }
    bytes
}

const fn mapping(rx: &[u8], tx: &[u8]) -> [u8; 46] {
    let mut bytes = [0; 46];
    let mut i = 0;
    while i < rx.len() {
        bytes[i] = rx[i];
        i += 1;
    }
    i = 0;
    while i < tx.len() {
        // Datasheet section 7.1.4: Tx starts directly after Total Rxs entries.
        // P8 TX starts at byte 4, directly after its four RX mappings.
        bytes[rx.len() + i] = tx[i];
        i += 1;
    }
    bytes // byte 45 is the reserved/open byte, kept zero.
}

const MAIN: [u8; 126] = main_config(&RX, &TX, X_MAX, Y_MAX, false);
const MAP: [u8; 46] = mapping(&RX, &TX);
pub const BLOCKS: [RegisterBlock; 6] = [
    RegisterBlock {
        address: 0x115c,
        bytes: &ALP_COMPENSATION,
    },
    RegisterBlock {
        address: 0x1178,
        bytes: &MAIN,
    },
    RegisterBlock {
        address: 0x11f6,
        bytes: &GESTURE_SETTINGS,
    },
    RegisterBlock {
        address: 0x1218,
        bytes: &MAP,
    },
    RegisterBlock {
        address: 0x1246,
        bytes: &CHANNEL_DISABLE,
    },
    RegisterBlock {
        address: 0x129e,
        bytes: &SNAP_ENABLE,
    },
];
pub const EVENT_CONFIG: u16 = 0x0d0e; // TP/re-ATI events, automatic power, STOP termination.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn map_matches_native_u1() {
        assert_eq!(
            &MAP[..14],
            &[2, 3, 4, 6, 11, 5, 33, 12, 9, 36, 7, 8, 34, 35]
        );
        assert!(MAP[14..].iter().all(|x| *x == 0));
    }
    #[test]
    fn notch_mask_has_fixed_32bit_stride() {
        let disabled: Vec<_> = (0..10)
            .flat_map(|tx| (0..4).map(move |rx| (rx, tx)))
            .filter(|&(rx, tx)| CHANNEL_DISABLE[tx * 4] & (1 << rx) != 0)
            .collect();
        assert_eq!(disabled, vec![(0, 8), (3, 8), (0, 9), (3, 9)]);
        assert_eq!(
            CHANNEL_DISABLE.iter().map(|b| b.count_ones()).sum::<u32>(),
            4
        );
    }
    #[test]
    fn geometry_and_thresholds() {
        let byte = |a: u16| MAIN[(a - MAIN_START) as usize];
        assert_eq!([byte(0x11e3), byte(0x11e4), byte(0x11e5)], [4, 10, 3]);
        assert_eq!(
            [byte(0x11e6), byte(0x11e7), byte(0x11e8), byte(0x11e9)],
            [0, 3, 0, 9]
        );
        assert_eq!([byte(0x1196), byte(0x1197)], [0x90, 1]);
        assert_eq!([byte(0x11cc), byte(0x11cd)], [24, 22]);
        assert_eq!(&GESTURE_SETTINGS[..4], &[0; 4]);
        assert_eq!(byte(0x11c1) & 0x80, 0);
    }
}
