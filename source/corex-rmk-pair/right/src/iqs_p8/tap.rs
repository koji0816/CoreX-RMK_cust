//! Host-side tap recognition without enabling the IC's relative-motion suppression.
//! Raw frame is IQS9151 0x1014..0x1037; confidence belongs to tracking identity.
const MIN_MS: u64 = 30;
const MAX_MS: u64 = 280;
const JOIN_MS: u64 = 100;
const MAX_DISTANCE: u16 = 64; // Native coordinates; independent of cursor gain.

pub struct Taps {
    armed: bool,
    started: Option<u64>,
    seen: u8,
    active: u8,
    peak: u8,
    releasing: bool,
    last: [[u16; 2]; 3],
    travel: [[u16; 2]; 3],
    overlap: Option<u64>,
    overlap_ok: bool,
}
impl Default for Taps {
    fn default() -> Self {
        Self { armed:false, started:None, seen:0, active:0, peak:0, releasing:false,
            last:[[0;2];3], travel:[[0;2];3], overlap:None, overlap_ok:false }
    }
}
impl Taps {
    /// Require a clean lift after mode/connection changes, errors or wake-up.
    pub fn cancel(&mut self) { *self=Self::default(); }
    /// A previously observed clean idle frame permits the first tap after a mode change.
    pub fn restart(&mut self, idle: bool) { self.cancel(); self.armed=idle; }
    pub fn reject_click(&mut self) { self.armed=false; }
    pub fn suppress_cursor(&self) -> bool { self.peak>=2 }
    /// Returns the mouse button number only after every finger has lifted.
    pub fn update(&mut self, raw:&[u8;36], now:u64, xmax:u16, ymax:u16) -> Option<u8> {
        let word=|i|u16::from_le_bytes([raw[i],raw[i+1]]);
        let flags=word(14);
        let count=(flags&15) as u8;
        self.peak=self.peak.max(count);
        // Do not turn reset/re-ATI/noise/saturation/palm frames into clicks.
        if word(12)&0x90!=0 || flags&0xe0!=0 || count>2 {
            self.armed=false;return None;
        }
        if let Some(start)=self.overlap {
            self.overlap_ok |= now.saturating_sub(start)>=MIN_MS;
        }
        if count==0 {
            let duration=self.started.map(|start|now.saturating_sub(start));
            let click=if self.armed && duration.is_some_and(|d|(MIN_MS..=MAX_MS).contains(&d)) {
                match self.peak {1=>Some(1),2 if self.overlap_ok=>Some(2),_=>None}
            } else {None};
            self.cancel();self.armed=true;return click;
        }
        if !self.armed {return None;}
        let mut mask=0u8;
        let mut points=[[0;2];3];
        for (i,point) in points.iter_mut().enumerate() {
            *point=[word(16+i*8),word(18+i*8)];
            if point[0]<=xmax && point[1]<=ymax {
                mask|=1<<i;
                if flags&(1<<(8+i))==0 {self.armed=false;return None;}
            }
        }
        if mask.count_ones()!=u32::from(count) {self.armed=false;return None;}
        let start=*self.started.get_or_insert(now);
        if now.saturating_sub(start)>MAX_MS {self.armed=false;return None;}
        let added=mask&!self.active;
        if added!=0 && (self.releasing || self.active&!mask!=0 || added&self.seen!=0 || self.seen!=0 && now.saturating_sub(start)>JOIN_MS) {
            self.armed=false;return None;
        }
        self.releasing |= self.active&!mask!=0;
        self.seen|=mask;
        if self.seen.count_ones()>2 {self.armed=false;return None;}
        for (i,point) in points.iter().enumerate() {
            if mask&self.active&(1<<i)!=0 {
                for axis in 0..2 {
                    self.travel[i][axis]=self.travel[i][axis].saturating_add(point[axis].abs_diff(self.last[i][axis]));
                    if self.travel[i][axis]>MAX_DISTANCE {self.armed=false;return None;}
                }
            }
        }
        self.last=points;self.active=mask;self.peak=self.peak.max(count);
        if count==2 {self.overlap.get_or_insert(now);} else {self.overlap=None;}
        None
    }
}

#[cfg(test)] mod tests {
    use super::*;
    fn frame(points:&[(usize,u16,u16)]) -> [u8;36] {
        let mut f=[0;36];let mut flags=points.len() as u16;
        for i in 0..3 {f[16+i*8..20+i*8].fill(255);}
        for &(i,x,y) in points {flags|=1<<(8+i);f[16+i*8..18+i*8].copy_from_slice(&x.to_le_bytes());f[18+i*8..20+i*8].copy_from_slice(&y.to_le_bytes());}
        f[14..16].copy_from_slice(&flags.to_le_bytes());f
    }
    fn step(t:&mut Taps,ms:u64,p:&[(usize,u16,u16)]) -> Option<u8> {t.update(&frame(p),ms,768,2304)}
    fn ready()->Taps {let mut t=Taps::default();step(&mut t,0,&[]);t}
    #[test] fn single_and_double_finger_taps_release_once() {
        for slot in 0..3 {
            let mut t=ready();step(&mut t,10,&[(slot,200,500)]);step(&mut t,40,&[(slot,204,503)]);
            assert_eq!(step(&mut t,70,&[]),Some(1));assert_eq!(step(&mut t,80,&[]),None);
        }
        let mut t=ready();step(&mut t,10,&[(0,200,500)]);step(&mut t,40,&[(0,202,500),(2,210,1000)]);
        assert!(t.suppress_cursor());step(&mut t,90,&[(2,212,1002)]);
        assert_eq!(step(&mut t,120,&[]),Some(2));assert!(!t.suppress_cursor());
    }
    #[test] fn movement_and_return_long_holds_and_brief_noise_do_not_click() {
        let mut t=ready();step(&mut t,10,&[(0,200,500)]);step(&mut t,40,&[(0,240,500)]);step(&mut t,70,&[(0,200,500)]);assert_eq!(step(&mut t,100,&[]),None);
        let mut t=ready();step(&mut t,10,&[(0,200,500)]);step(&mut t,40,&[(0,400,500)]);assert!(!t.suppress_cursor());
        for lift in [20,291] {let mut t=ready();step(&mut t,10,&[(0,200,500)]);assert_eq!(step(&mut t,lift,&[]),None);}
    }
    #[test] fn two_finger_taps_need_overlap_and_early_join() {
        for (join,lift) in [(30,40),(120,180)] {let mut t=ready();step(&mut t,10,&[(0,200,500)]);step(&mut t,join,&[(0,200,500),(1,200,1000)]);assert_eq!(step(&mut t,lift,&[]),None);}
    }
    #[test] fn palm_extra_finger_and_malformed_frames_cancel_until_lift() {
        for fault in 0..5 {let mut t=ready();step(&mut t,10,&[(0,200,500)]);let mut f=frame(&[(0,200,500)]);
            match fault {0=>f[15]=0,1=>f[14]|=0x80,2=>f[14]=3,3=>f[12]=0x10,_=>f[14]=2};
            assert_eq!(t.update(&f,40,768,2304),None);step(&mut t,60,&[(0,200,500)]);assert_eq!(step(&mut t,90,&[]),None);
        }
    }
    #[test] fn identity_replacement_and_retouch_are_not_two_finger_taps() {
        let mut t=ready();step(&mut t,10,&[(0,200,500)]);step(&mut t,40,&[(1,200,500)]);assert_eq!(step(&mut t,80,&[]),None);
        let mut t=ready();step(&mut t,10,&[(0,200,500),(1,200,1000)]);step(&mut t,50,&[(0,200,500)]);step(&mut t,70,&[(0,200,500),(1,200,1000)]);assert_eq!(step(&mut t,100,&[]),None);
    }
    #[test] fn mode_change_while_idle_accepts_the_first_tap() {
        let mut t=Taps::default();t.restart(true);
        step(&mut t,10,&[(0,200,500)]);assert_eq!(step(&mut t,70,&[]),Some(1));
        t.restart(false);step(&mut t,100,&[(0,200,500)]);assert_eq!(step(&mut t,170,&[]),None);
    }
    #[test] fn cancel_during_touch_needs_fresh_touch_after_lift() {
        let mut t=ready();step(&mut t,10,&[(0,200,500)]);t.cancel();step(&mut t,40,&[(0,200,500)]);assert_eq!(step(&mut t,80,&[]),None);
        step(&mut t,100,&[(0,200,500)]);assert_eq!(step(&mut t,150,&[]),Some(1));
    }
}
