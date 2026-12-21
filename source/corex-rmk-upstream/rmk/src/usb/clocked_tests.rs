//! Actual ClockedBus, fake crystal/USB backend; no duplicate session model.
use super::*;
use core::{cell::RefCell,future::Future,pin::{Pin,pin},task::Waker};
use std::{rc::Rc,sync::{Arc,atomic::{AtomicUsize,Ordering}},task::Wake,collections::VecDeque,vec::Vec};
#[derive(Default)]struct WakeCount(AtomicUsize);
impl Wake for WakeCount {fn wake(self:Arc<Self>){self.0.fetch_add(1,Ordering::Relaxed);}fn wake_by_ref(self:&Arc<Self>){self.0.fetch_add(1,Ordering::Relaxed);}}
fn poll<F:Future>(f:Pin<&mut F>)->Poll<F::Output>{let w:Waker=Arc::new(WakeCount::default()).into();f.poll(&mut Context::from_waker(&w))}
fn ready<F:Future>(f:F)->F::Output{let mut f=pin!(f);match poll(f.as_mut()){Poll::Ready(v)=>v,Poll::Pending=>panic!("unexpected pending")}}
fn pending<F:Future>(f:Pin<&mut F>){assert!(poll(f).is_pending())}

#[derive(Default)]struct State{
 powered:bool,clock_ready:bool,request_error:bool,ready_error:bool,release_failures:usize,release_loses_lease:bool,
 leases:usize,requests:usize,releases:usize,enable_blocked:bool,disable_blocked:bool,wake_blocked:bool,wake_unsupported:bool,
 replug_on_quiesce:bool,peripheral:bool,events:VecDeque<Event>,clock_waiter:Option<Waker>,bus_waiter:Option<Waker>,log:Vec<&'static str>,
}
#[derive(Clone,Default)]struct Control(Rc<RefCell<State>>);
impl Control{
 fn powered_ready()->Self{let s=Self::default();{let mut i=s.0.borrow_mut();i.powered=true;i.clock_ready=true;}s}
 fn signal_clock(&self){let w=self.0.borrow_mut().clock_waiter.take();if let Some(w)=w{w.wake();}}
 fn set_power(&self,v:bool){self.0.borrow_mut().powered=v;self.signal_clock();}
 fn push(&self,event:Event){let w={let mut s=self.0.borrow_mut();s.events.push_back(event);s.bus_waiter.take()};if let Some(w)=w{w.wake();}}
 fn assert_balanced(&self){let s=self.0.borrow();assert_eq!(s.leases,0);assert!(!s.peripheral);for (i,c) in s.log.iter().enumerate(){if *c=="release"{assert_eq!(s.log[i-1],"quiesce");}}}
}
struct Clock(Control);
impl ClockControl for Clock{
 fn powered(&self)->bool{self.0.0.borrow().powered}
 fn request(&mut self)->Result<(),i32>{let mut s=self.0.0.borrow_mut();s.requests+=1;s.log.push("request");if s.request_error{return Err(-1)};assert_eq!(s.leases,0);s.leases+=1;Ok(())}
 fn poll_ready(&self,cx:&mut Context<'_>)->Poll<Result<(),i32>>{let mut s=self.0.0.borrow_mut();if s.ready_error{Poll::Ready(Err(-2))}else if s.clock_ready{Poll::Ready(Ok(()))}else{s.clock_waiter=Some(cx.waker().clone());Poll::Pending}}
 fn poll_removed(&self,cx:&mut Context<'_>)->Poll<()>{let mut s=self.0.0.borrow_mut();if !s.powered{Poll::Ready(())}else{s.clock_waiter=Some(cx.waker().clone());Poll::Pending}}
 fn quiesce(&mut self){let mut s=self.0.0.borrow_mut();s.log.push("quiesce");s.peripheral=false;if s.replug_on_quiesce {s.replug_on_quiesce=false;s.powered=true;}}
 fn release(&mut self)->Result<(),i32>{let mut s=self.0.0.borrow_mut();s.log.push("release");assert!(s.leases<=1);if s.release_failures>0{s.release_failures-=1;if s.release_loses_lease{s.leases=0;}return Err(-3)};s.leases=0;s.releases+=1;Ok(())}
}
struct Inner(Control);
impl Bus for Inner{
 async fn enable(&mut self){poll_fn(|cx|{let mut s=self.0.0.borrow_mut();assert_eq!(s.leases,1);assert!(s.clock_ready);if s.enable_blocked{s.bus_waiter=Some(cx.waker().clone());Poll::Pending}else{s.peripheral=true;s.log.push("enable");Poll::Ready(())}}).await}
 async fn disable(&mut self){poll_fn(|cx|{let mut s=self.0.0.borrow_mut();if s.disable_blocked{s.bus_waiter=Some(cx.waker().clone());Poll::Pending}else{s.peripheral=false;s.log.push("disable");Poll::Ready(())}}).await}
 async fn poll(&mut self)->Event{poll_fn(|cx|{let mut s=self.0.0.borrow_mut();if let Some(e)=s.events.pop_front(){Poll::Ready(e)}else{s.bus_waiter=Some(cx.waker().clone());Poll::Pending}}).await}
 fn endpoint_set_enabled(&mut self,_:EndpointAddress,_:bool){self.0.0.borrow_mut().log.push("endpoint_enabled")}
 fn endpoint_set_stalled(&mut self,_:EndpointAddress,_:bool){self.0.0.borrow_mut().log.push("endpoint_stalled")}
 fn endpoint_is_stalled(&mut self,_:EndpointAddress)->bool{true}
 fn force_reset(&mut self)->Result<(),Unsupported>{self.0.0.borrow_mut().log.push("force_reset");Ok(())}
 async fn remote_wakeup(&mut self)->Result<(),Unsupported>{poll_fn(|cx|{let mut s=self.0.0.borrow_mut();if s.wake_blocked{s.bus_waiter=Some(cx.waker().clone());Poll::Pending}else{s.log.push("wake");Poll::Ready(if s.wake_unsupported{Err(Unsupported)}else{Ok(())})}}).await}
}
fn bus(c:&Control)->ClockedBus<Inner,Clock>{ClockedBus::new(Inner(c.clone()),Clock(c.clone()))}
fn remove(c:&Control,b:&mut ClockedBus<Inner,Clock>){c.set_power(false);c.push(Event::PowerRemoved);assert_eq!(ready(b.poll()),Event::PowerRemoved);ready(b.disable());}
fn reattach(c:&Control,b:&mut ClockedBus<Inner,Clock>){c.set_power(true);c.push(Event::PowerDetected);assert_eq!(ready(b.poll()),Event::PowerDetected);ready(b.enable());assert!(c.0.borrow().peripheral);}

#[test]fn unplugged_boot_acquires_nothing(){let c=Control::default();let mut b=bus(&c);ready(b.enable());ready(b.disable());drop(b);assert_eq!(c.0.borrow().requests,0);c.assert_balanced();}
#[test]fn callback_before_wait_is_observed_without_wake(){let c=Control::powered_ready();let mut b=bus(&c);ready(b.enable());assert_eq!(&c.0.borrow().log[..2],&["request","enable"]);ready(b.disable());c.assert_balanced();}
#[test]fn callback_after_wait_wakes_then_enables(){let c=Control::powered_ready();c.0.borrow_mut().clock_ready=false;let mut b=bus(&c);let count=Arc::new(WakeCount::default());let w:Waker=count.clone().into();{let mut f=pin!(b.enable());assert!(f.as_mut().poll(&mut Context::from_waker(&w)).is_pending());assert!(!c.0.borrow().peripheral);c.0.borrow_mut().clock_ready=true;c.signal_clock();assert!(count.0.load(Ordering::Relaxed)>0);assert!(f.as_mut().poll(&mut Context::from_waker(&w)).is_ready());}ready(b.disable());c.assert_balanced();}
#[test]fn request_failure_is_quiet_until_unplug_then_reattaches(){let c=Control::powered_ready();c.0.borrow_mut().request_error=true;let mut b=bus(&c);{let mut f=pin!(b.enable());pending(f.as_mut());pending(f.as_mut());assert_eq!(c.0.borrow().requests,1);assert_eq!(c.0.borrow().leases,0);c.set_power(false);assert!(poll(f.as_mut()).is_ready());}c.push(Event::PowerRemoved);assert_eq!(ready(b.poll()),Event::PowerRemoved);ready(b.disable());c.0.borrow_mut().request_error=false;reattach(&c,&mut b);ready(b.disable());c.assert_balanced();}
#[test]fn readiness_failure_releases_and_waits_without_retry(){let c=Control::powered_ready();c.0.borrow_mut().ready_error=true;let mut b=bus(&c);{let mut f=pin!(b.enable());pending(f.as_mut());pending(f.as_mut());assert_eq!(c.0.borrow().requests,1);assert_eq!(c.0.borrow().releases,1);assert!(!c.0.borrow().peripheral);c.set_power(false);assert!(poll(f.as_mut()).is_ready());}drop(b);c.assert_balanced();}
#[test]fn canceled_clock_wait_releases_and_stale_callback_cannot_reenable(){let c=Control::powered_ready();c.0.borrow_mut().clock_ready=false;let mut b=bus(&c);{let mut f=pin!(b.enable());pending(f.as_mut());}c.assert_balanced();c.0.borrow_mut().clock_ready=true;c.signal_clock();{let mut f=pin!(b.enable());pending(f.as_mut());assert_eq!(c.0.borrow().requests,1);assert!(!c.0.borrow().peripheral);}remove(&c,&mut b);reattach(&c,&mut b);ready(b.disable());c.assert_balanced();}
#[test]fn unplug_beats_simultaneous_clock_readiness(){let c=Control::powered_ready();c.0.borrow_mut().clock_ready=false;let mut b=bus(&c);{let mut f=pin!(b.enable());pending(f.as_mut());c.0.borrow_mut().clock_ready=true;c.set_power(false);assert!(poll(f.as_mut()).is_ready());}assert!(!c.0.borrow().log.contains(&"enable"));c.assert_balanced();}
#[test]fn canceled_regulator_wait_quiesces_before_release(){let c=Control::powered_ready();c.0.borrow_mut().enable_blocked=true;let mut b=bus(&c);{let mut f=pin!(b.enable());pending(f.as_mut());}c.assert_balanced();assert_eq!(c.0.borrow().releases,1);}
#[test]fn removed_during_regulator_wait_does_not_enable(){let c=Control::powered_ready();c.0.borrow_mut().enable_blocked=true;let mut b=bus(&c);{let mut f=pin!(b.enable());pending(f.as_mut());c.set_power(false);assert!(poll(f.as_mut()).is_ready());}assert!(!c.0.borrow().log.contains(&"enable"));c.assert_balanced();}
#[test]fn repeated_disable_and_removed_disable_allow_reattach(){let c=Control::powered_ready();let mut b=bus(&c);ready(b.enable());remove(&c,&mut b);ready(b.disable());assert_eq!(c.0.borrow().releases,1);reattach(&c,&mut b);ready(b.disable());ready(b.disable());assert_eq!(c.0.borrow().requests,2);assert_eq!(c.0.borrow().releases,2);c.assert_balanced();}
#[test]fn canceled_disable_still_quiesces_and_releases(){let c=Control::powered_ready();let mut b=bus(&c);ready(b.enable());c.0.borrow_mut().disable_blocked=true;{let mut f=pin!(b.disable());pending(f.as_mut());}c.assert_balanced();}
#[test]fn suspend_and_completed_unsupported_wake_keep_lease(){let c=Control::powered_ready();let mut b=bus(&c);ready(b.enable());c.push(Event::Suspend);assert_eq!(ready(b.poll()),Event::Suspend);assert_eq!(c.0.borrow().leases,1);c.0.borrow_mut().wake_unsupported=true;assert!(ready(b.remote_wakeup()).is_err());assert_eq!(c.0.borrow().leases,1);assert!(c.0.borrow().peripheral);ready(b.disable());c.assert_balanced();}
#[test]fn canceled_remote_wake_quiesces_and_releases(){let c=Control::powered_ready();let mut b=bus(&c);ready(b.enable());c.0.borrow_mut().wake_blocked=true;{let mut f=pin!(b.remote_wakeup());pending(f.as_mut());}c.assert_balanced();}
#[test]fn failed_release_retains_lease_until_disable_retry(){let c=Control::powered_ready();let mut b=bus(&c);ready(b.enable());c.0.borrow_mut().release_failures=1;ready(b.disable());assert_eq!(c.0.borrow().leases,1);assert_eq!(c.0.borrow().releases,0);assert!(!c.0.borrow().peripheral);ready(b.disable());assert_eq!(c.0.borrow().requests,1);assert_eq!(c.0.borrow().releases,1);c.assert_balanced();}
#[test]fn dropping_enabled_bus_quiesces_before_releasing(){let c=Control::powered_ready();let mut b=bus(&c);ready(b.enable());drop(b);c.assert_balanced();assert_eq!(c.0.borrow().releases,1);}
#[test]fn unplug_during_pending_remote_wake_releases(){let c=Control::powered_ready();let mut b=bus(&c);ready(b.enable());c.0.borrow_mut().wake_blocked=true;{let mut f=pin!(b.remote_wakeup());pending(f.as_mut());c.set_power(false);assert!(matches!(poll(f.as_mut()),Poll::Ready(Err(_))));}c.assert_balanced();}

// A minimal driver permits exercising the actual embassy_usb::UsbDevice
// cancellation/disable state machine. No non-control endpoints are allocated.
enum NeverEndpoint {}
impl embassy_usb::driver::Endpoint for NeverEndpoint {fn info(&self)->&embassy_usb::driver::EndpointInfo{match *self{}}async fn wait_enabled(&mut self){match *self{}}}
impl embassy_usb::driver::EndpointIn for NeverEndpoint {async fn write(&mut self,_:&[u8])->Result<(),embassy_usb::driver::EndpointError>{match *self{}}}
impl embassy_usb::driver::EndpointOut for NeverEndpoint {async fn read(&mut self,_:&mut[u8])->Result<usize,embassy_usb::driver::EndpointError>{match *self{}}}
struct Pipe;
impl embassy_usb::driver::ControlPipe for Pipe{
 fn max_packet_size(&self)->usize{64}
 async fn setup(&mut self)->[u8;8]{core::future::pending().await}
 async fn data_out(&mut self,_:&mut[u8],_:bool,_:bool)->Result<usize,embassy_usb::driver::EndpointError>{Ok(0)}
 async fn data_in(&mut self,_:&[u8],_:bool,_:bool)->Result<(),embassy_usb::driver::EndpointError>{Ok(())}
 async fn accept(&mut self){}async fn reject(&mut self){}async fn accept_set_address(&mut self,_:u8){}
}
struct RawDriver(Control);
impl<'d> Driver<'d> for RawDriver{
 type EndpointOut=NeverEndpoint;type EndpointIn=NeverEndpoint;type ControlPipe=Pipe;type Bus=Inner;
 fn alloc_endpoint_out(&mut self,_:EndpointType,_:Option<EndpointAddress>,_:u16,_:u8)->Result<NeverEndpoint,EndpointAllocError>{Err(EndpointAllocError)}
 fn alloc_endpoint_in(&mut self,_:EndpointType,_:Option<EndpointAddress>,_:u16,_:u8)->Result<NeverEndpoint,EndpointAllocError>{Err(EndpointAllocError)}
 fn start(self,_:u16)->(Inner,Pipe){(Inner(self.0),Pipe)}
}
#[test]fn actual_usb_device_cancel_disable_then_removed_disable_reattach(){
 let c=Control::powered_ready();c.0.borrow_mut().clock_ready=false;
 let driver=ClockedDriver::new(RawDriver(c.clone()),Clock(c.clone()));
 let(mut config,mut bos,mut msos,mut control)=([0;128],[0;64],[0;64],[0;64]);
 let mut device=embassy_usb::Builder::new(driver,embassy_usb::Config::new(0x1209,1),&mut config,&mut bos,&mut msos,&mut control).build();
 c.push(Event::PowerDetected);{let mut run=pin!(device.run());pending(run.as_mut());}
 c.assert_balanced();ready(device.disable());assert!(c.0.borrow().log.contains(&"disable"));
 c.set_power(false);c.push(Event::PowerRemoved);{let mut run=pin!(device.run());pending(run.as_mut());}ready(device.disable());
 c.0.borrow_mut().clock_ready=true;c.set_power(true);c.push(Event::PowerDetected);{let mut run=pin!(device.run());pending(run.as_mut());assert!(c.0.borrow().peripheral);assert_eq!(c.0.borrow().leases,1);}ready(device.disable());c.assert_balanced();
 c.set_power(false);c.push(Event::PowerRemoved);{let mut run=pin!(device.run());pending(run.as_mut());}ready(device.disable());
 c.set_power(true);c.push(Event::PowerDetected);{let mut run=pin!(device.run());pending(run.as_mut());assert!(c.0.borrow().peripheral);}ready(device.disable());c.assert_balanced();assert_eq!(c.0.borrow().requests,3);assert_eq!(c.0.borrow().releases,3);
}
#[test]fn duplicate_enable_is_idempotent(){let c=Control::powered_ready();let mut b=bus(&c);ready(b.enable());ready(b.enable());ready(b.enable());assert_eq!(c.0.borrow().requests,1);assert_eq!(c.0.borrow().log.iter().filter(|x|**x=="enable").count(),1);assert_eq!(c.0.borrow().leases,1);ready(b.disable());assert_eq!(c.0.borrow().releases,1);c.assert_balanced();}
#[test]fn failed_release_does_not_permit_remote_wake_on_inactive_bus(){let c=Control::powered_ready();let mut b=bus(&c);ready(b.enable());c.0.borrow_mut().release_failures=1;ready(b.disable());assert_eq!(c.0.borrow().leases,1);assert!(!c.0.borrow().peripheral);assert!(ready(b.remote_wakeup()).is_err());assert!(!c.0.borrow().log.contains(&"wake"));drop(b);c.assert_balanced();}

// nRF Bus::poll derives power edges from (saved power_available, current level).
// It does not queue both edges when unplug/replug occurs between two polls.
struct LevelBus { inner: Inner, power_available: bool }
impl LevelBus {fn new(c:Control)->Self{Self{inner:Inner(c),power_available:false}}}
impl Bus for LevelBus {
 async fn enable(&mut self){self.inner.enable().await}async fn disable(&mut self){self.inner.disable().await}
 async fn poll(&mut self)->Event{poll_fn(|cx|{let mut s=self.inner.0.0.borrow_mut();if self.power_available!=s.powered {self.power_available=s.powered;return Poll::Ready(if self.power_available{Event::PowerDetected}else{Event::PowerRemoved})}if let Some(e)=s.events.pop_front(){return Poll::Ready(e)}s.bus_waiter=Some(cx.waker().clone());Poll::Pending}).await}
 fn endpoint_set_enabled(&mut self,a:EndpointAddress,b:bool){self.inner.endpoint_set_enabled(a,b)}
 fn endpoint_set_stalled(&mut self,a:EndpointAddress,b:bool){self.inner.endpoint_set_stalled(a,b)}
 fn endpoint_is_stalled(&mut self,a:EndpointAddress)->bool{self.inner.endpoint_is_stalled(a)}
 async fn remote_wakeup(&mut self)->Result<(),Unsupported>{self.inner.remote_wakeup().await}
}
struct LevelDriver(Control);
impl<'d> Driver<'d> for LevelDriver {
 type EndpointOut=NeverEndpoint;type EndpointIn=NeverEndpoint;type ControlPipe=Pipe;type Bus=LevelBus;
 fn alloc_endpoint_out(&mut self,_:EndpointType,_:Option<EndpointAddress>,_:u16,_:u8)->Result<NeverEndpoint,EndpointAllocError>{Err(EndpointAllocError)}
 fn alloc_endpoint_in(&mut self,_:EndpointType,_:Option<EndpointAddress>,_:u16,_:u8)->Result<NeverEndpoint,EndpointAllocError>{Err(EndpointAllocError)}
 fn start(self,_:u16)->(LevelBus,Pipe){(LevelBus::new(self.0),Pipe)}
}
#[test]fn rapid_replug_after_wake_unplug_preserves_remove_attach_edges(){
 let c=Control::powered_ready();let mut b=ClockedBus::new(LevelBus::new(c.clone()),Clock(c.clone()));assert_eq!(ready(b.poll()),Event::PowerDetected);ready(b.enable());{let mut f=pin!(b.poll());pending(f.as_mut());}c.0.borrow_mut().wake_blocked=true;
 {let mut f=pin!(b.remote_wakeup());pending(f.as_mut());c.set_power(false);assert!(matches!(poll(f.as_mut()),Poll::Ready(Err(_))));}
 c.assert_balanced();c.set_power(true); // inner saved power_available is still true
 assert_eq!(ready(b.poll()),Event::PowerRemoved);ready(b.disable());assert_eq!(ready(b.poll()),Event::PowerDetected);ready(b.enable());assert!(c.0.borrow().peripheral);ready(b.disable());c.assert_balanced();
}
#[test]fn actual_usb_device_recovers_rapid_replug_during_enable_cleanup(){
 let c=Control::powered_ready();c.0.borrow_mut().clock_ready=false;
 let driver=ClockedDriver::new(LevelDriver(c.clone()),Clock(c.clone()));let(mut config,mut bos,mut msos,mut control)=([0;128],[0;64],[0;64],[0;64]);
 let mut device=embassy_usb::Builder::new(driver,embassy_usb::Config::new(0x1209,1),&mut config,&mut bos,&mut msos,&mut control).build();
 {let mut run=pin!(device.run());pending(run.as_mut());assert_eq!(c.0.borrow().requests,1);c.set_power(false);c.0.borrow_mut().replug_on_quiesce=true;pending(run.as_mut());assert_eq!(c.0.borrow().requests,2,"replug was lost after adapter observed removal; inner level stayed true");c.0.borrow_mut().clock_ready=true;c.signal_clock();pending(run.as_mut());assert!(c.0.borrow().peripheral);assert_eq!(c.0.borrow().leases,1);}
 ready(device.disable());c.assert_balanced();
}
#[test]fn observed_removal_at_enable_entry_survives_rapid_replug(){let c=Control::powered_ready();let mut b=ClockedBus::new(LevelBus::new(c.clone()),Clock(c.clone()));assert_eq!(ready(b.poll()),Event::PowerDetected);c.set_power(false);ready(b.enable());c.set_power(true);assert_eq!(ready(b.poll()),Event::PowerRemoved);ready(b.disable());assert_eq!(ready(b.poll()),Event::PowerDetected);ready(b.enable());assert!(c.0.borrow().peripheral);ready(b.disable());c.assert_balanced();}
#[test]fn observed_removal_at_wake_entry_survives_rapid_replug(){let c=Control::powered_ready();let mut b=ClockedBus::new(LevelBus::new(c.clone()),Clock(c.clone()));assert_eq!(ready(b.poll()),Event::PowerDetected);ready(b.enable());{let mut f=pin!(b.poll());pending(f.as_mut());}c.set_power(false);assert!(ready(b.remote_wakeup()).is_err());c.set_power(true);assert_eq!(ready(b.poll()),Event::PowerRemoved);ready(b.disable());assert_eq!(ready(b.poll()),Event::PowerDetected);ready(b.enable());assert!(c.0.borrow().peripheral);ready(b.disable());c.assert_balanced();}

// Independent review regression: embassy-usb documents disable() as the full
// reset after canceling run(). VBUS remains connected throughout this sequence.
#[test]
fn regression_cancel_disable_same_vbus_restart() {
 let c=Control::powered_ready();c.0.borrow_mut().clock_ready=false;
 let driver=ClockedDriver::new(RawDriver(c.clone()),Clock(c.clone()));
 let(mut config,mut bos,mut msos,mut control)=([0;128],[0;64],[0;64],[0;64]);
 let mut device=embassy_usb::Builder::new(driver,embassy_usb::Config::new(0x1209,1),&mut config,&mut bos,&mut msos,&mut control).build();
 c.push(Event::PowerDetected);
 {let mut run=pin!(device.run());pending(run.as_mut());}
 assert_eq!(c.0.borrow().requests,1);
 c.assert_balanced();
 ready(device.disable());
 assert!(c.0.borrow().log.contains(&"disable"));
 c.0.borrow_mut().clock_ready=true;
 c.push(Event::PowerDetected);
 {let mut run=pin!(device.run());pending(run.as_mut());}
 assert_eq!(c.0.borrow().requests,2,"disable() must permit a fresh clock request without an intervening unplug");
 assert!(c.0.borrow().peripheral,"the same still-powered VBUS session must be able to restart after disable()");
}

#[test]fn disable_resets_after_canceled_enable_without_unplug(){
 let c=Control::powered_ready();let mut b=bus(&c);
 c.0.borrow_mut().enable_blocked=true;
 {let mut f=pin!(b.enable());pending(f.as_mut());}
 ready(b.disable());c.0.borrow_mut().enable_blocked=false;
 assert_eq!(ready(b.poll()),Event::PowerDetected);ready(b.enable());
 assert!(c.0.borrow().peripheral);assert_eq!(c.0.borrow().requests,2);
 ready(b.disable());c.assert_balanced();
}

#[test]fn disable_resets_after_canceled_wake_without_unplug(){
 let c=Control::powered_ready();let mut b=bus(&c);
 ready(b.enable());c.0.borrow_mut().wake_blocked=true;
 {let mut f=pin!(b.remote_wakeup());pending(f.as_mut());}
 ready(b.disable());c.0.borrow_mut().wake_blocked=false;
 assert_eq!(ready(b.poll()),Event::PowerDetected);ready(b.enable());
 assert!(c.0.borrow().peripheral);assert_eq!(c.0.borrow().requests,2);
 ready(b.disable());c.assert_balanced();
}

// Independent re-review: a canceled disable is not the completed reset.
// Completing another disable must recover the same-VBUS session.
#[test]
fn canceled_disable_requires_completed_retry_then_recovers() {
 let c=Control::powered_ready();let mut b=bus(&c);
 c.0.borrow_mut().enable_blocked=true;
 {let mut f=pin!(b.enable());pending(f.as_mut());}
 c.0.borrow_mut().disable_blocked=true;
 {let mut f=pin!(b.disable());pending(f.as_mut());}
 assert!(b.session.reported_power);assert!(b.session.blocked);
 c.push(Event::PowerDetected);
 {let mut f=pin!(b.poll());pending(f.as_mut());}
 assert_eq!(c.0.borrow().requests,1);
 c.0.borrow_mut().disable_blocked=false;c.0.borrow_mut().enable_blocked=false;
 ready(b.disable());
 assert!(!b.session.reported_power);assert!(!b.session.blocked);
 assert_eq!(ready(b.poll()),Event::PowerDetected);ready(b.enable());
 assert!(c.0.borrow().peripheral);assert_eq!(c.0.borrow().requests,2);
 ready(b.disable());c.assert_balanced();
}

// Candidate guard: unresolved release ownership blocks same-VBUS restart.
#[test]
fn release_failure_after_disable_blocks_same_vbus_until_unplug() {
 let c=Control::powered_ready();let mut b=bus(&c);
 ready(b.enable());
 c.0.borrow_mut().release_failures=1;
 ready(b.disable());
 assert!(b.session.held);assert!(!b.session.reported_power);assert!(!b.session.blocked);
 assert_eq!(ready(b.poll()),Event::PowerDetected);
 {let mut f=pin!(b.enable());pending(f.as_mut());assert!(!c.0.borrow().peripheral);assert_eq!(c.0.borrow().requests,1);}
 c.set_power(false);assert_eq!(ready(b.poll()),Event::PowerRemoved);ready(b.disable());
 c.set_power(true);assert_eq!(ready(b.poll()),Event::PowerDetected);ready(b.enable());
 assert!(c.0.borrow().peripheral);assert_eq!(c.0.borrow().requests,2);
 ready(b.disable());c.assert_balanced();
}

// The same guard covers cancellation followed by repeated release failures.
#[test]
fn canceled_enable_release_failures_then_disable_blocks_same_vbus() {
 let c=Control::powered_ready();let mut b=bus(&c);
 c.0.borrow_mut().enable_blocked=true;c.0.borrow_mut().release_failures=2;
 {let mut f=pin!(b.enable());pending(f.as_mut());}
 assert!(b.session.held);assert_eq!(c.0.borrow().leases,1);
 ready(b.disable());
 assert!(b.session.held);assert!(!b.session.reported_power);assert!(!b.session.blocked);
 c.0.borrow_mut().enable_blocked=false;
 assert_eq!(ready(b.poll()),Event::PowerDetected);
 {let mut f=pin!(b.enable());pending(f.as_mut());assert!(!c.0.borrow().peripheral);assert_eq!(c.0.borrow().requests,1);}
 c.set_power(false);assert_eq!(ready(b.poll()),Event::PowerRemoved);ready(b.disable());
 c.set_power(true);assert_eq!(ready(b.poll()),Event::PowerDetected);ready(b.enable());
 assert!(c.0.borrow().peripheral);assert_eq!(c.0.borrow().requests,2);
 ready(b.disable());c.assert_balanced();
}

// Failure contracts can vary across backends. Even when the error consumed
// ownership, a running radio clock must not be mistaken for USB ownership.
#[test] fn release_error_without_retained_lease_cannot_restart_usb() {
 let c=Control::powered_ready();let mut b=bus(&c);ready(b.enable());
 {let mut s=c.0.borrow_mut();s.release_failures=1;s.release_loses_lease=true;}
 ready(b.disable());assert_eq!(c.0.borrow().leases,0);
 assert_eq!(ready(b.poll()),Event::PowerDetected);
 {let mut f=pin!(b.enable());pending(f.as_mut());assert!(!c.0.borrow().peripheral);assert_eq!(c.0.borrow().requests,1);}
 ready(b.disable());assert_eq!(ready(b.poll()),Event::PowerDetected);ready(b.enable());
 assert_eq!(c.0.borrow().requests,2);ready(b.disable());c.assert_balanced();
}
