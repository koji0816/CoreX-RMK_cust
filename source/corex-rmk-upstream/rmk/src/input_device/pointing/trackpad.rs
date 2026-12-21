//! Volatile P8 apply status. Settings remain ordinary Vial keymap entries.
use core::{cell::RefCell, sync::atomic::{AtomicU32, Ordering}};
use embassy_sync::{blocking_mutex::Mutex, signal::Signal};
use crate::RawMutex;

pub const FIELD_COUNT: usize = 9;
static STATUS: Mutex<RawMutex, RefCell<(u8, [u16; FIELD_COUNT])>> = Mutex::new(RefCell::new((0, [0; FIELD_COUNT])));
static CHANGED: Signal<RawMutex, ()> = Signal::new();
static GENERATION: AtomicU32 = AtomicU32::new(0);
pub fn changed() { cancel(); CHANGED.signal(()); }
pub async fn wait_changed() { CHANGED.wait().await; }
pub fn cancel() { GENERATION.fetch_add(1, Ordering::Relaxed); }
pub fn generation() -> u32 { GENERATION.load(Ordering::Relaxed) }
/// 0 initializing, 1 applying, 2 ready, 3 failed. Values are raw persisted codes.
pub fn status(state: u8, values: [u16; FIELD_COUNT]) {
    STATUS.lock(|s| *s.borrow_mut() = (state, values));
}
pub(crate) fn report(out: &mut [u8;32]) {
    out.fill(0);
    out[..4].copy_from_slice(&[8, 0x43, 0x50, 1]);
    STATUS.lock(|s| {
        let (state, values) = *s.borrow();
        out[4] = state; out[5] = FIELD_COUNT as u8;
        for (i,value) in values.iter().enumerate() { out[8+i*2..10+i*2].copy_from_slice(&value.to_be_bytes()); }
    });
}

pub fn codes(keymap: &crate::keymap::KeyMap<'_>, cells: [(u8,u8,u8);FIELD_COUNT]) -> [u16;FIELD_COUNT] {
    cells.map(|(layer,row,col)| crate::host::via::keycode_convert::to_via_keycode(keymap.action_at_pos(layer as usize,row,col)))
}
pub fn queue_key(code:u16) -> bool {
    #[cfg(feature = "_ble")]
    crate::ble::sleep::report_activity();
    super::gesture::queue_trackpad(crate::host::via::keycode_convert::from_via_keycode(code),false)
}
/// Fixed tap gestures; not exposed as held or arbitrarily mapped mouse actions.
pub fn queue_click(button:u8) -> bool {
    let action=match button {1=>crate::k!(MouseBtn1),2=>crate::k!(MouseBtn2),_=>return false};
    #[cfg(feature = "_ble")]
    crate::ble::sleep::report_activity();
    super::gesture::queue_trackpad(action,true)
}

#[cfg(all(test, feature="_ble"))]
mod tests {
    use super::*;
    #[test]
    fn key_motion_wakes_sleep_without_replaying_old_input() {
        use embassy_futures::select::select;
        use embassy_time::{Duration,Timer};
        crate::test_support::test_block_on(async {
            select(crate::ble::sleep::run_sleep_manager_for_test(Duration::from_millis(50)), async {
                Timer::after_millis(60).await;
                assert!(crate::state::current_sleep_state());
                assert!(!queue_key(0xa9)); // wake edge is not an old shortcut
                Timer::after_millis(5).await;
                assert!(!crate::state::current_sleep_state());
            }).await;
        });
    }
}
