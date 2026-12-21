//! P8-only virtual slots. No=the shipping P8 defaults, with no migration erase.
pub const CELLS: [(u8,u8,u8);9] = [(1,0,6),(1,1,6),(1,3,6),(1,4,6),(1,5,6),(1,7,6),(2,0,6),(2,1,6),(2,3,6)];
pub const DEFAULT_CODES: [u16;9] = [0x7e00,0x7e09,0x7e11,0x7e11,0x7e1e,0x7e09,0xa9,0xaa,0x7e0b];
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub enum Mode { Scroll, Keys, Cursor, Disabled }
#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub struct Settings {
    pub mode: Mode,
    pub touch: [u8;2],
    pub scroll: [i32;2],
    pub invert: [bool;2],
    pub gain: i32,
    pub keys: [u16;2],
    pub step: i32,
}
pub fn key_allowed(code:u16) -> bool {
    (4..=0xa4).contains(&code) || (0xa8..=0xbe).contains(&code) ||
    (0x100..=0x1fff).contains(&code) && (code>>8)&15 != 0 && (4..=0xa4).contains(&(code&255))
}
impl Settings {
    pub fn decode(raw:[u16;9]) -> Option<Self> {
        let c = core::array::from_fn::<_,9,_>(|i| if raw[i]==0 {DEFAULT_CODES[i]} else {raw[i]});
        if !(0x7e00..=0x7e03).contains(&c[0]) || !(0x7e08..=0x7e0a).contains(&c[1]) ||
           !(0x7e0e..=0x7e13).contains(&c[2]) || !(0x7e0e..=0x7e13).contains(&c[3]) ||
           !(0x7e1c..=0x7e1f).contains(&c[4]) || !(0x7e08..=0x7e0d).contains(&c[5]) ||
           !key_allowed(c[6]) || !key_allowed(c[7]) || !(0x7e08..=0x7e0d).contains(&c[8]) { return None; }
        let div = [0,48,96,144,192,288];
        Some(Self {
            mode: [Mode::Scroll,Mode::Keys,Mode::Cursor,Mode::Disabled][(c[0]-0x7e00) as usize],
            touch: [[30,26],[24,22],[20,18]][(c[1]-0x7e08) as usize],
            scroll: [div[(c[3]-0x7e0e) as usize],div[(c[2]-0x7e0e) as usize]],
            invert: [(c[4]-0x7e1c)&1!=0,(c[4]-0x7e1c)&2!=0],
            gain: [1,2,3,4,6,8][(c[5]-0x7e08) as usize],
            keys:[c[6],c[7]], step:[48,72,96,144,192,288][(c[8]-0x7e08) as usize],
        })
    }
    pub fn scale(self)->([i32;2],[i32;2]) {
        match self.mode {
            Mode::Scroll => ([1,1],self.scroll),
            Mode::Cursor => ([self.gain;2],[8;2]),
            Mode::Keys => ([0,1],[1,self.step]),
            Mode::Disabled => ([0,0],[1,1]),
        }
    }
}
#[cfg(test)] mod tests {
    use super::*;
    #[test] fn defaults_reverse_only_vertical_scroll(){let s=Settings::decode([0;9]).unwrap();assert_eq!(s.touch,[24,22]);assert_eq!(s.scroll,[144,144]);assert_eq!(s.mode,Mode::Scroll);assert_eq!(s.invert,[false,true]);}
    #[test] fn invalid_codes_fail_closed(){for i in 0..9{let mut r=[0;9];r[i]=0xffff;assert!(Settings::decode(r).is_none());}assert!(!key_allowed(0x5221));assert!(!key_allowed(0x7c00));assert!(!key_allowed(0xd1));}
    #[test] fn modes_and_axes_are_independent(){for mode in 0..4{let mut r=[0;9];r[0]=0x7e00+mode;let s=Settings::decode(r).unwrap();assert_eq!(s.touch,[24,22]);}for mask in 0..4{let mut r=[0;9];r[4]=0x7e1c+mask;let s=Settings::decode(r).unwrap();assert_eq!(s.invert,[mask&1!=0,mask&2!=0]);}}
}
