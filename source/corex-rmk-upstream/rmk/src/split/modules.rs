//! CoreX module handshake. 12 bytes + the postcard tag fit an ATT MTU of 23.
//! No change to the persisted RMK schema. The central is the only settings owner.
use core::cell::Cell;
use embassy_sync::{blocking_mutex::Mutex, signal::Signal};
use crate::RawMutex;

type Packet = [u8;12];
type Slot = Mutex<RawMutex,Cell<Packet>>;
const EMPTY: Packet = [0;12];
const SET: u8 = 0x40;
const HELLO: u8 = 0x80;
const PAD: u8 = 3;
static LOCAL: Slot = Mutex::new(Cell::new(EMPTY));
static REMOTE: Slot = Mutex::new(Cell::new(EMPTY));
static DESIRED: Slot = Mutex::new(Cell::new(EMPTY));
static TX: Signal<RawMutex,Packet> = Signal::new();
static RX: Signal<RawMutex,()> = Signal::new();
pub const BALL:u8=2;
pub const CURSOR:u8=3;
pub const SCROLL:u8=4;
pub const TAP:u8=5;
pub const KEY:u8=6;

// Two ordinary key codes + seven User0..31 codes (zero means default).
fn pack(tag:u8, words:[u16;9])->Packet {
    let mut p=[0;12];
    p[0]=tag;
    for (i,n) in [0,1,2,3,4,5,8].into_iter().enumerate() {
        p[i+1]=match words[n] { 0=>0, w @ 0x7e00..=0x7e1f => (w-0x7e00+1) as u8, _=>255 };
    }
    p[8..10].copy_from_slice(&words[6].to_be_bytes());
    p[10..].copy_from_slice(&words[7].to_be_bytes());
    p
}
fn unpack(p:Packet)->[u16;9] {
    let mut out=[0;9];
    for (i,n) in [0,1,2,3,4,5,8].into_iter().enumerate() {
        out[n]=match p[i+1] {0=>0, v @ 1..=32 => 0x7dff+v as u16, _=>0xffff};
    }
    out[6]=u16::from_be_bytes([p[8],p[9]]);
    out[7]=u16::from_be_bytes([p[10],p[11]]);
    out
}
// Peripheral. Announce only after the key state synchronization completed.
pub fn set_module(kind:u8) {
    LOCAL.lock(|s|s.set(pack(kind,[0;9])));
}
pub(crate) fn announce(){
    TX.reset();
    let mut msg=LOCAL.lock(Cell::get);
    msg[0]|=HELLO;
    TX.signal(msg);
}
pub(crate) async fn uplink()->Packet { TX.wait().await }
pub(crate) fn apply_remote(p:Packet){
    let local=LOCAL.lock(Cell::get);
    if p[0]!=SET || local[0]&15!=PAD {return}
    DESIRED.lock(|s|s.set(p));
    // Initialization can finish in the interval between HELLO and SET.
    // The sensor skips already applied values, so acknowledge them here.
    if (local[0]==0x23 && local[1..]==p[1..]) || local[0]==0x33 {
        TX.signal(local);
    }
    RX.signal(());
}
pub async fn changed(){RX.wait().await}
pub fn codes()->[u16;9]{unpack(DESIRED.lock(Cell::get))}
pub fn applied(state:u8,words:[u16;9]){
    let msg=pack(PAD|(state<<4),words);
    LOCAL.lock(|s|s.set(msg));
    // A state update before sync must not replace a pending hello.
    if DESIRED.lock(Cell::get)[0]==SET {TX.signal(msg)}
}
// Central. No new packets sent to a stock left.
pub fn settings(words:[u16;9]){
    let msg=pack(SET,words);
    let old=DESIRED.lock(|s|s.replace(msg));
    if old!=msg && REMOTE.lock(Cell::get)[0]&15==PAD {TX.signal(msg)}
}
pub(crate) fn receive_status(mut msg:Packet){
    let hello=msg[0]&HELLO!=0;
    msg[0]&=!HELLO;
    let kind=msg[0]&15;
    if !(1..=3).contains(&kind) || msg[0]>>4>3 {return}
    let previous=REMOTE.lock(|s|s.replace(msg));
    if (hello || previous[0]==0) && kind==PAD {
        let mut latest=DESIRED.lock(Cell::get);
        latest[0]=SET;
        TX.signal(latest);
    }
}
pub(crate) fn disconnected(){ REMOTE.lock(|s|s.set(EMPTY)); TX.reset(); }
pub(crate) async fn downlink()->Packet{ TX.wait().await }
pub fn kind()->u8{REMOTE.lock(Cell::get)[0]&15}
pub fn pad_synced()->bool{
    let p=REMOTE.lock(Cell::get);
    p[0]==0x23 && p[1..]==DESIRED.lock(Cell::get)[1..]
}
pub(crate) fn report(out:&mut [u8;32]){
    let p=REMOTE.lock(Cell::get);
    out.fill(0);
    out[..8].copy_from_slice(&[8,0x43,0x4c,1,p[0]>>4,9,p[0]&15,0]);
    for (i,w) in unpack(p).into_iter().enumerate(){
        out[8+2*i..10+2*i].copy_from_slice(&w.to_be_bytes());
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn initialization_between_hello_and_first_set_reports_ready() {
        set_module(PAD);
        announce();
        assert_eq!(TX.try_take(),Some(pack(HELLO|PAD,[0;9])));
        applied(2,[0;9]);
        apply_remote(pack(SET,[0;9]));
        assert_eq!(TX.try_take(),Some(pack(0x23,[0;9])));
        let next=[0x7e00;9];
        apply_remote(pack(SET,next));
        assert!(!TX.signaled());
        applied(2,next);
        assert_eq!(TX.try_take(),Some(pack(0x23,next)));
    }
    #[test] fn compressed_round_trip(){
        let v=[0x7e00,0x7e09,0x7e11,0x7e0e,0x7e1f,0x7e08,0x1f04,0x00aa,0];
        assert_eq!(unpack(pack(SET,v)),v);
        assert_eq!(unpack(pack(SET,[0;9])),[0;9]);
    }

    #[test]
    fn reconnect_resends_settings_and_verifies_applied_values() {
        disconnected();
        let mut v=[0x7e00,0x7e09,0x7e11,0x7e0e,0x7e1f,0x7e08,0x1f04,0x00aa,0];
        settings(v);
        assert!(!TX.signaled());
        receive_status(pack(HELLO|PAD,[0;9]));
        assert_eq!(TX.try_take(),Some(pack(SET,v)));
        assert!(!pad_synced());
        receive_status(pack(0x23,v));
        assert!(pad_synced());
        let mut bytes=[0;32];
        report(&mut bytes);
        assert_eq!(&bytes[..8],&[8,67,76,1,2,9,3,0]);
        assert_eq!(&bytes[20..24],&[0x1f,4,0,0xaa]);
        v[8]=0x7e01;
        settings(v);
        assert!(!pad_synced());
        disconnected();
        assert_eq!(kind(),0);
        receive_status(pack(HELLO|1,[0;9]));
        assert!(!TX.signaled());
        disconnected();
        receive_status(pack(HELLO|PAD,[0;9]));
        assert_eq!(TX.try_take(),Some(pack(SET,v)));
    }
}
