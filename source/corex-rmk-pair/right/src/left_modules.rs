//! Right-side receiver. Motor counts, scroll residues and pad settings never
//! share state with a local sensor. Auto-mouse and gestures are keyboard-wide.
use rmk::event::{Axis, PointingEvent};
use rmk::input_device::pointing::{
    CaretConfig, PointingMode, PointingProcessor, PointingProcessorConfig,
    PointingProcessorProcessorEventEnum, ScrollConfig, SniperConfig, gesture, trackpad,
};
use rmk::keymap::KeyMap;
use rmk::processor::Processor;
use rmk::split::modules as link;
use rmk::types::action::{Action,KeyAction};
use rmk::types::keycode::HidKeyCode;

// Slots which have no physical key. Right row 3/col 6 is Studio row 2/col 6.
const PAD: [(u8,u8,u8);9] = [
    (7,1,6),(7,3,6),(7,4,6),(7,5,6),(7,7,6),
    (8,1,6),(8,3,6),(8,4,6),(8,5,6),
];
const POINTING_HOLD_WAKE_THRESHOLD: u16 = 8;

pub struct Remote<'a> {
    map:&'a KeyMap<'a>,
    ball:PointingProcessor<'a>,
    pad:PointingProcessor<'a>,
    scale:crate::paw_wire::Scale,
    last:Option<(PointingMode,i32)>,
    pending_hold_travel:u16,
    pending_hold_gen:u32,
}
impl<'a> Remote<'a> {
    pub fn new(map:&'a KeyMap<'a>)->Self{
        link::settings(trackpad::codes(map,PAD));
        Self{map,ball:PointingProcessor::new(map,PointingProcessorConfig{device_id:link::BALL,..Default::default()}),
            pad:PointingProcessor::new(map,PointingProcessorConfig{device_id:link::CURSOR,..Default::default()}),
            scale:Default::default(),last:None,pending_hold_travel:0,
            pending_hold_gen:rmk::keyboard::pending_pointing_hold_generation()}
    }
    fn sync_pending_hold(&mut self){
        let generation=rmk::keyboard::pending_pointing_hold_generation();
        if self.pending_hold_gen!=generation {
            self.pending_hold_gen=generation;
            self.pending_hold_travel=0;
        }
        if !rmk::keyboard::has_pending_pointing_hold() {
            self.pending_hold_travel=0;
        }
    }
    fn maybe_wake_pending_hold(&mut self,x:i16,y:i16)->bool{
        self.sync_pending_hold();
        if rmk::keyboard::has_pending_pointing_hold() {
            self.pending_hold_travel=self.pending_hold_travel
                .saturating_add(x.unsigned_abs())
                .saturating_add(y.unsigned_abs());
            if self.pending_hold_travel>=POINTING_HOLD_WAKE_THRESHOLD {
                self.pending_hold_travel=0;
                rmk::keyboard::signal_pointing_hold_wake();
            }
            true
        } else {
            self.pending_hold_travel=0;
            false
        }
    }
    pub fn sync(&self){link::settings(trackpad::codes(self.map,PAD));}
    pub fn refresh_mode(&mut self)->(PointingMode,i32){
        self.sync_pending_hold();
        let read=|row|match self.map.action_at_pos(9,row,6) {
            KeyAction::Single(Action::User(id))=>Some(id),_=>None};
        let t=crate::tuning_values::Tuning::from_ids([read(1),read(3)]);
        let (ix,iy)=crate::tuning_values::scroll_inversion(read(4));
        let mode=match self.map.active_layer() {
            3 => PointingMode::Scroll(ScrollConfig{
                multiplier_x:1,multiplier_y:1,divisor_x:t.scroll,divisor_y:t.scroll,invert_x:ix,invert_y:iy,..Default::default()
            }.with_axis_lock(true)),
            7 => PointingMode::Sniper(SniperConfig{multiplier:1,divisor:3,invert_x:false,invert_y:false}),
            8 => PointingMode::Caret(CaretConfig{
                disable_x:false,disable_y:false,invert_x:true,invert_y:true,threshold:40,
                keycode_up:HidKeyCode::Up,keycode_down:HidKeyCode::Down,
                keycode_left:HidKeyCode::Left,keycode_right:HidKeyCode::Right,
            }),
            _ => PointingMode::Cursor(Default::default()),
        };
        let next=(mode,t.cursor);
        if self.last!=Some(next){
            let mode_changed=self.last.map(|(m,_)|m)!=Some(mode);
            self.last=Some(next);
            self.scale.reset();
            if mode_changed {
                self.ball.set_pointing_mode(mode);
            }
        }
        next
    }
    pub async fn process(&mut self,mut e:PointingEvent){
        let [x,y,_]=e.axes;
        if !matches!(x.axis,Axis::X) || !matches!(y.axis,Axis::Y) {return;}
        let (x,y)=(x.value,y.value);
        if x==i16::MIN || y==i16::MIN {return;}
        if e.device_id==link::BALL {
            if link::kind()==0 || !(-128..=127).contains(&x) || !(-128..=127).contains(&y){return;}
            let (mode,cursor_gain)=self.refresh_mode();
            let (gx,gy)=crate::paw_wire::gesture_motion(x,y);
            if gesture::consume_motion(self.map,gx,gy) || gesture::is_suppressing_motion() {
                self.pending_hold_travel=0;
                self.scale.reset();
                self.ball.reset_state();
                return;
            }
            if self.maybe_wake_pending_hold(x,y) {
                return;
            }
            match mode {
                PointingMode::Scroll(_) | PointingMode::Caret(_) => {}
                PointingMode::Sniper(_) => {
                    (e.axes[0].value,e.axes[1].value)=self.scale.cursor_linear_with_gain(x,y,cursor_gain,cursor_gain);
                }
                PointingMode::Cursor(_) => {
                    (e.axes[0].value,e.axes[1].value)=self.scale.cursor_with_gain(x,y,cursor_gain,cursor_gain);
                }
            }
            self.ball.process(PointingProcessorProcessorEventEnum::Pointing(e)).await;
            return;
        }
        if !link::pad_synced(){return;}
        match e.device_id {
            link::TAP if (1..=2).contains(&x) => {trackpad::queue_click(x as u8);}
            link::KEY if (0..=1).contains(&x) => {
                // Accept a direction only, never an arbitrary keycode from BLE.
                let idx=x as usize;
                let code=trackpad::codes(self.map,PAD)[6+idx];
                let key=if code==0 {[0xa9,0xaa][idx]} else {code};
                trackpad::queue_key(key);
            }
            link::CURSOR|link::SCROLL => {
                if e.device_id==link::CURSOR && self.maybe_wake_pending_hold(x,y) {
                    return;
                }
                self.pad.set_pointing_mode(if e.device_id==link::SCROLL {
                    PointingMode::Scroll(ScrollConfig{multiplier_x:1,multiplier_y:1,divisor_x:1,divisor_y:1,invert_x:false,invert_y:false,..Default::default()})
                }else{PointingMode::Cursor(Default::default())});
                e.device_id=link::CURSOR;
                self.pad.process(PointingProcessorProcessorEventEnum::Pointing(e)).await;
            }
            _=>{}
        }
    }
}
