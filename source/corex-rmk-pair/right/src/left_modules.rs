//! Right-side receiver. Motor counts, scroll residues and pad settings never
//! share state with a local sensor. Auto-mouse and gestures are keyboard-wide.
use rmk::event::{Axis, PointingEvent};
use rmk::input_device::pointing::{
    PointingMode, PointingProcessor, PointingProcessorConfig, PointingProcessorProcessorEventEnum,
    ScrollConfig, gesture, trackpad,
};
use rmk::keymap::KeyMap;
use rmk::processor::Processor;
use rmk::split::modules as link;
use rmk::types::action::{Action,KeyAction};

// Slots which have no physical key. Right row 3/col 6 is Studio row 2/col 6.
const PAD: [(u8,u8,u8);9] = [
    (7,1,6),(7,3,6),(7,4,6),(7,5,6),(7,7,6),
    (8,1,6),(8,3,6),(8,4,6),(8,5,6),
];
pub struct Remote<'a> {
    map:&'a KeyMap<'a>,
    ball:PointingProcessor<'a>,
    pad:PointingProcessor<'a>,
    scale:crate::paw_wire::Scale,
    last:Option<(bool,i32,u8,bool,bool)>,
}
impl<'a> Remote<'a> {
    pub fn new(map:&'a KeyMap<'a>)->Self{
        link::settings(trackpad::codes(map,PAD));
        Self{map,ball:PointingProcessor::new(map,PointingProcessorConfig{device_id:link::BALL,..Default::default()}),
            pad:PointingProcessor::new(map,PointingProcessorConfig{device_id:link::CURSOR,..Default::default()}),
            scale:Default::default(),last:None}
    }
    pub fn sync(&self){link::settings(trackpad::codes(self.map,PAD));}
    pub async fn process(&mut self,mut e:PointingEvent){
        let [x,y,_]=e.axes;
        if !matches!(x.axis,Axis::X) || !matches!(y.axis,Axis::Y) {return;}
        let (x,y)=(x.value,y.value);
        if x==i16::MIN || y==i16::MIN {return;}
        if e.device_id==link::BALL {
            if link::kind()==0 || !(-128..=127).contains(&x) || !(-128..=127).contains(&y){return;}
            let read=|row|match self.map.action_at_pos(9,row,6) {
                KeyAction::Single(Action::User(id))=>Some(id),_=>None};
            let t=crate::tuning_values::Tuning::from_ids([read(1),read(3)]);
            let (ix,iy)=crate::tuning_values::scroll_inversion(read(4));
            let scroll=self.map.active_layer()==3;
            let next=(scroll,t.cursor,t.scroll,ix,iy);
            if self.last!=Some(next){
                self.last=Some(next);
                self.scale.reset();
                self.ball.set_pointing_mode(if scroll {PointingMode::Scroll(ScrollConfig{
                    multiplier_x:1,multiplier_y:1,divisor_x:t.scroll,divisor_y:t.scroll,invert_x:ix,invert_y:iy
                })}else{PointingMode::Cursor(Default::default())});
            }
            let (gx,gy)=crate::paw_wire::gesture_motion(x,y);
            if gesture::consume_motion(self.map,gx,gy){self.scale.reset();return;}
            if !scroll {
                (e.axes[0].value,e.axes[1].value)=self.scale.cursor_with_gain(x,y,t.cursor,t.cursor);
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
                self.pad.set_pointing_mode(if e.device_id==link::SCROLL {
                    PointingMode::Scroll(ScrollConfig{multiplier_x:1,multiplier_y:1,divisor_x:1,divisor_y:1,invert_x:false,invert_y:false})
                }else{PointingMode::Cursor(Default::default())});
                e.device_id=link::CURSOR;
                self.pad.process(PointingProcessorProcessorEventEnum::Pointing(e)).await;
            }
            _=>{}
        }
    }
}
