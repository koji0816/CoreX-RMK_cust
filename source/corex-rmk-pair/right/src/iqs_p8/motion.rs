//! Single-contact relative motion for cursor/scroll bring-up. RX grows rightwards, TX towards the narrow top.
pub const FRAME_LEN: usize = 36; // Three configured identities, including slot 3 XY.
#[derive(Default)]
pub struct Cursor {
    slot: Option<usize>,
    remainder: [i32; 2],
}
#[derive(Debug, Default)]
pub struct Sample {
    pub fingers: u8,
    pub info: u16,
    pub flags: u16,
    pub xy: Option<(u16, u16)>,
    pub raw: [i16; 2],
    pub out: [i16; 2],
}
impl Cursor {
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn update(&mut self, raw: &[u8; FRAME_LEN], xmax: u16, ymax: u16) -> Sample {
        self.update_scaled(raw, xmax, ymax, 4)
    }
    pub fn update_scaled(
        &mut self,
        raw: &[u8; FRAME_LEN],
        xmax: u16,
        ymax: u16,
        divisor: i32,
    ) -> Sample {
        assert!(divisor > 0);
        self.update_axes(raw,xmax,ymax,[1;2],[divisor;2])
    }
    pub fn update_axes(&mut self, raw: &[u8;FRAME_LEN], xmax:u16, ymax:u16, gain:[i32;2], divisor:[i32;2]) -> Sample {
        let word = |i| u16::from_le_bytes([raw[i], raw[i + 1]]);
        let mut s = Sample {
            fingers: (word(14) & 15) as u8,
            flags: word(14),
            info: word(12),
            raw: [word(0) as i16, word(2) as i16],
            ..Default::default()
        };
        // ATI-warning alone does not mean the reported coordinate is invalid.
        // A reset or re-ATI event breaks motion continuity and must not jump.
        if s.fingers != 1 || s.flags & 0x20 != 0 || s.info & 0x90 != 0 {
            self.clear();
            return s;
        }
        let mut active = None;
        for i in 0..3 {
            let x = word(16 + 8 * i);
            let y = word(18 + 8 * i);
            if x <= xmax && y <= ymax {
                if active.is_some() {
                    self.clear();
                    return s;
                }
                active = Some((i, x, y));
            }
        }
        if let Some((i, x, y)) = active {
            s.xy = Some((x, y));
            if self.slot == Some(i) {
                // Fractional accumulation preserves gentle/subpixel motion.
                self.remainder[0] += i32::from(s.raw[0]) * gain[0];
                self.remainder[1] -= i32::from(s.raw[1]) * gain[1];
                for axis in 0..2 {
                    if divisor[axis] > 0 {
                        s.out[axis] = (self.remainder[axis] / divisor[axis]).clamp(-32767,32767) as i16;
                        self.remainder[axis] %= divisor[axis];
                    } else { self.remainder[axis] = 0; }
                }
            } else {
                self.remainder = [0; 2];
            }
            self.slot = Some(i);
        } else {
            self.clear();
        }
        s
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn frame(slot: usize, dx: i16, dy: i16) -> [u8; FRAME_LEN] {
        let mut a = [0; FRAME_LEN];
        for i in 0..3 {
            a[16 + i * 8..20 + i * 8].fill(0xff);
        }
        a[14] = 1;
        a[16 + slot * 8..18 + slot * 8].copy_from_slice(&200u16.to_le_bytes());
        a[18 + slot * 8..20 + slot * 8].copy_from_slice(&500u16.to_le_bytes());
        a[..2].copy_from_slice(&dx.to_le_bytes());
        a[2..4].copy_from_slice(&dy.to_le_bytes());
        a
    }
    #[test]
    fn identity_three_and_fractional_motion() {
        let mut c = Cursor::default();
        let f = frame(2, 1, 2);
        assert_eq!(c.update(&f, 768, 2304).out, [0, 0]);
        let mut total = [0; 2];
        for _ in 0..4 {
            let s = c.update(&f, 768, 2304);
            total[0] += s.out[0];
            total[1] += s.out[1];
        }
        assert_eq!(total, [1, -2]);
    }
    #[test]
    fn no_jump_on_lift_or_recalibration() {
        let mut c = Cursor::default();
        let f = frame(0, 40, 40);
        c.update(&f, 768, 2304);
        assert_eq!(c.update(&f, 768, 2304).out, [10, -10]);
        let mut r = f;
        r[12] = 0x10;
        assert_eq!(c.update(&r, 768, 2304).out, [0, 0]);
        assert_eq!(c.update(&f, 768, 2304).out, [0, 0]);
        let mut r = f;
        r[14] = 0;
        c.update(&r, 768, 2304);
        assert_eq!(c.update(&f, 768, 2304).out, [0, 0]);
    }
    #[test]
    fn warning_is_observed_not_silently_disabling_pointer() {
        let mut c = Cursor::default();
        let mut f = frame(0, 8, 0);
        f[12] = 8;
        c.update(&f, 768, 2304);
        assert_eq!(c.update(&f, 768, 2304).out, [2, 0]);
    }
    #[test]
    fn invalid_or_multiple_slots_do_not_emit() {
        let mut c = Cursor::default();
        let f = frame(0, 8, 0);
        c.update(&f, 768, 2304);
        let mut bad = f;
        bad[24..28].fill(0);
        assert_eq!(c.update(&bad, 768, 2304).out, [0, 0]);
    }

    #[test]
    fn scroll_fraction_survives_samples_but_not_finger_lift() {
        let mut c = Cursor::default();
        let f = frame(1, 12, -12);
        assert_eq!(c.update_scaled(&f, 768, 2304, 144).out, [0, 0]);
        for _ in 0..11 {
            assert_eq!(c.update_scaled(&f, 768, 2304, 144).out, [0, 0]);
        }
        assert_eq!(c.update_scaled(&f, 768, 2304, 144).out, [1, 1]);
        c.update_scaled(&f, 768, 2304, 144);
        let mut lifted = f;
        lifted[14] = 0;
        c.update_scaled(&lifted, 768, 2304, 144);
        assert_eq!(c.update_scaled(&f, 768, 2304, 144).out, [0, 0]);
        for _ in 0..11 {
            assert_eq!(c.update_scaled(&f, 768, 2304, 144).out, [0, 0]);
        }
        assert_eq!(c.update_scaled(&f, 768, 2304, 144).out, [1, 1]);
    }
    #[test]
    fn axis_disable_and_cursor_gain_preserve_fraction_and_clear() {
        let mut c=Cursor::default();let f=frame(0,96,144);
        c.update_axes(&f,768,2304,[1;2],[0,144]);
        assert_eq!(c.update_axes(&f,768,2304,[1;2],[0,144]).out,[0,-1]);
        c.clear();assert_eq!(c.update_axes(&f,768,2304,[2;2],[8;2]).out,[0,0]);
        assert_eq!(c.update_axes(&f,768,2304,[2;2],[8;2]).out,[24,-36]);
        c.clear();c.update_axes(&f,768,2304,[0,1],[1,144]);
        assert_eq!(c.update_axes(&f,768,2304,[0,1],[1,144]).out,[0,-1]);
        let g=frame(0,-96,-144);assert_eq!(c.update_axes(&g,768,2304,[0,1],[1,144]).out,[0,1]);
    }

}
