//! USB owns its high-frequency crystal clock from attach through suspend.
//!
//! The underlying USB driver still owns endpoints, descriptors and bus events.
//! This adapter only orders crystal readiness, USB enable, and clock release.
use core::future::{Future, poll_fn};
use core::pin::pin;
use core::task::{Context, Poll};

use embassy_futures::select::{Either, select};
use embassy_usb::driver::{
    Bus, Driver, EndpointAddress, EndpointAllocError, EndpointType, Event, Unsupported,
};

/// Platform operations used by the real adapter and its host lifecycle tests.
///
/// `request` must leave no lease on failure. `quiesce` must synchronously remove
/// the USB pullup and disable the peripheral, including after a canceled enable
/// or wake. Clock callbacks are notifications only: `poll_ready` must query the
/// oscillator, not accept an old callback as proof of readiness.
pub trait ClockControl {
    fn powered(&self) -> bool;
    fn request(&mut self) -> Result<(), i32>;
    fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<Result<(), i32>>;
    fn poll_removed(&self, cx: &mut Context<'_>) -> Poll<()>;
    fn quiesce(&mut self);
    fn release(&mut self) -> Result<(), i32>;
}

struct Session<C: ClockControl> {
    clock: C,
    held: bool,
    active: bool,
    reported_power: bool,
    removal_pending: bool,
    // Failed/canceled startup needs unplug or a completed explicit disable. In
    // particular, a stale RESET must not revive an unclocked USB peripheral.
    blocked: bool,
}

impl<C: ClockControl> Session<C> {
    fn stop(&mut self) {
        self.clock.quiesce();
        self.active = false;
        if self.held {
            match self.clock.release() {
                Ok(()) => self.held = false,
                // Keep ownership recorded if the backend could not release it.
                // A later disable/drop may retry; never reset or busy-loop.
                Err(code) => warn!("USB crystal release failed: {}", code),
            }
        }
    }
}

/// Cancellation cleanup runs after the inner future has been dropped, and
/// always stops USB before releasing the clock that made USB operation valid.
struct Cleanup<'a, C: ClockControl> {
    session: &'a mut Session<C>,
    armed: bool,
    block_on_drop: bool,
}

impl<C: ClockControl> Drop for Cleanup<'_, C> {
    fn drop(&mut self) {
        if self.armed {
            if self.block_on_drop {
                self.session.blocked = self.session.clock.powered();
                if !self.session.blocked {
                    self.session.removal_pending = true;
                }
            }
            self.session.stop();
        }
    }
}

/// Wrap an existing driver without changing its control pipe or endpoints.
pub struct ClockedDriver<D, C> {
    inner: D,
    clock: C,
}

impl<D, C> ClockedDriver<D, C> {
    pub fn new(inner: D, clock: C) -> Self {
        Self { inner, clock }
    }
}

impl<'d, D: Driver<'d>, C: ClockControl + 'd> Driver<'d> for ClockedDriver<D, C> {
    type EndpointOut = D::EndpointOut;
    type EndpointIn = D::EndpointIn;
    type ControlPipe = D::ControlPipe;
    type Bus = ClockedBus<D::Bus, C>;

    fn alloc_endpoint_out(
        &mut self,
        kind: EndpointType,
        addr: Option<EndpointAddress>,
        size: u16,
        interval: u8,
    ) -> Result<Self::EndpointOut, EndpointAllocError> {
        self.inner.alloc_endpoint_out(kind, addr, size, interval)
    }
    fn alloc_endpoint_in(
        &mut self,
        kind: EndpointType,
        addr: Option<EndpointAddress>,
        size: u16,
        interval: u8,
    ) -> Result<Self::EndpointIn, EndpointAllocError> {
        self.inner.alloc_endpoint_in(kind, addr, size, interval)
    }
    fn start(self, size: u16) -> (Self::Bus, Self::ControlPipe) {
        let (bus, control) = self.inner.start(size);
        (ClockedBus::new(bus, self.clock), control)
    }
}

/// The clock lease follows the physical bus, independent of USB/BLE priority.
pub struct ClockedBus<B, C: ClockControl> {
    inner: B,
    session: Session<C>,
}

impl<B, C: ClockControl> ClockedBus<B, C> {
    pub fn new(inner: B, clock: C) -> Self {
        Self {
            inner,
            session: Session {
                clock,
                held: false,
                active: false,
                reported_power: false,
                removal_pending: false,
                blocked: false,
            },
        }
    }
}

impl<B, C: ClockControl> Drop for ClockedBus<B, C> {
    fn drop(&mut self) {
        self.session.stop();
    }
}

impl<B: Bus, C: ClockControl> Bus for ClockedBus<B, C> {
    async fn enable(&mut self) {
        if !self.session.clock.powered() {
            self.session.removal_pending |= self.session.reported_power;
            self.session.stop();
            return;
        }
        if self.session.active {
            return;
        }
        // An inactive held lease is an unresolved release, not permission to
        // restart. Never stack a request or trust another radio user's clock.
        if self.session.held {
            self.session.blocked = true;
        }
        self.session.reported_power = true;
        let mut cleanup = Cleanup {
            session: &mut self.session,
            armed: true,
            block_on_drop: true,
        };
        if !cleanup.session.blocked && !cleanup.session.held {
            match cleanup.session.clock.request() {
                Ok(()) => cleanup.session.held = true,
                Err(code) => {
                    warn!("USB crystal request failed: {}", code);
                    cleanup.session.blocked = true;
                }
            }
        }
        if !cleanup.session.blocked {
            // Prefer unplug if both conditions become ready in the same poll.
            match select(
                poll_fn(|cx| cleanup.session.clock.poll_removed(cx)),
                poll_fn(|cx| cleanup.session.clock.poll_ready(cx)),
            )
            .await
            {
                Either::First(()) => {
                    cleanup.session.removal_pending = true;
                    return;
                }
                Either::Second(Err(code)) => {
                    warn!("USB crystal readiness failed: {}", code);
                    cleanup.session.blocked = true;
                    cleanup.session.stop();
                }
                Either::Second(Ok(())) => {
                    // The inner driver asserts the pullup only after its own
                    // regulator-ready wait. Also interrupt that wait on unplug.
                    if let Either::Second(()) = select(
                        poll_fn(|cx| cleanup.session.clock.poll_removed(cx)),
                        self.inner.enable(),
                    )
                    .await
                    {
                        if cleanup.session.clock.powered() {
                            cleanup.session.active = true;
                            cleanup.armed = false;
                            return;
                        }
                    }
                    cleanup.session.removal_pending = true;
                    return;
                }
            }
        }
        // No reset/retry loop on a clock error. BLE keeps running while USB
        // waits for the next physical unplug/attach to start a fresh session.
        poll_fn(|cx| cleanup.session.clock.poll_removed(cx)).await;
        cleanup.session.removal_pending = true;
    }

    // Like UsbDevice::disable, this full reset must run to completion. If the
    // caller cancels it, complete another disable before restarting USB.
    async fn disable(&mut self) {
        let _cleanup = Cleanup {
            session: &mut self.session,
            armed: true,
            block_on_drop: false,
        };
        self.inner.disable().await;
        // UsbDevice::disable is a full reset after cancellation, including
        // when VBUS remains high. Preserve held: release may still fail.
        _cleanup.session.reported_power = false;
        _cleanup.session.removal_pending = false;
        _cleanup.session.blocked = false;
    }

    async fn poll(&mut self) -> Event {
        loop {
            // A removal observed while enable/wake was pending must survive a
            // rapid replug. The HAL only compares current VBUS against its last
            // level, so it can otherwise miss both edges. Own the power-event
            // sequence here and discard the HAL's duplicate power notifications.
            let event = {
                let mut inner = pin!(self.inner.poll());
                poll_fn(|cx| {
                    if self.session.removal_pending
                        || (self.session.reported_power && !self.session.clock.powered())
                    {
                        return Poll::Ready(Event::PowerRemoved);
                    }
                    if !self.session.reported_power
                        && !self.session.blocked
                        && self.session.clock.powered()
                    {
                        return Poll::Ready(Event::PowerDetected);
                    }
                    inner.as_mut().poll(cx)
                })
                .await
            };
            match event {
                Event::PowerRemoved => {
                    if !self.session.reported_power && !self.session.removal_pending {
                        continue;
                    }
                    self.session.stop();
                    self.session.reported_power = false;
                    self.session.removal_pending = false;
                    self.session.blocked = false;
                    return event;
                }
                Event::PowerDetected => {
                    if self.session.reported_power || self.session.blocked {
                        continue;
                    }
                    self.session.reported_power = true;
                    return event;
                }
                _ if !self.session.active
                    || self.session.blocked
                    || !self.session.clock.powered() => {}
                _ => return event,
            }
        }
    }

    fn endpoint_set_enabled(&mut self, addr: EndpointAddress, enabled: bool) {
        self.inner.endpoint_set_enabled(addr, enabled)
    }
    fn endpoint_set_stalled(&mut self, addr: EndpointAddress, stalled: bool) {
        self.inner.endpoint_set_stalled(addr, stalled)
    }
    fn endpoint_is_stalled(&mut self, addr: EndpointAddress) -> bool {
        self.inner.endpoint_is_stalled(addr)
    }
    fn force_reset(&mut self) -> Result<(), Unsupported> {
        self.inner.force_reset()
    }

    async fn remote_wakeup(&mut self) -> Result<(), Unsupported> {
        if !self.session.clock.powered() {
            self.session.removal_pending |= self.session.reported_power;
            self.session.stop();
            return Err(Unsupported);
        }
        if !self.session.active || !self.session.held {
            self.session.stop();
            return Err(Unsupported);
        }
        let mut cleanup = Cleanup {
            session: &mut self.session,
            armed: true,
            block_on_drop: true,
        };
        let result = select(
            poll_fn(|cx| cleanup.session.clock.poll_removed(cx)),
            self.inner.remote_wakeup(),
        )
        .await;
        match result {
            Either::Second(result) if cleanup.session.clock.powered() => {
                // A completed unsupported wake leaves USB suspended; retain its
                // clock just as for a normal suspend. Cancellation/unplug does
                // not: quiesce before releasing the lease.
                cleanup.armed = false;
                result
            }
            _ => {
                cleanup.session.removal_pending = true;
                Err(Unsupported)
            }
        }
    }
}

// A separate waiter is necessary during crystal startup: the inner USB bus
// has not started polling yet. CLOCK_POWER and the MPSL callback only wake it;
// the backend always reads current hardware state on the subsequent poll.
static CLOCK_WAKER: embassy_sync::waitqueue::AtomicWaker =
    embassy_sync::waitqueue::AtomicWaker::new();

#[doc(hidden)]
pub fn register_clock_waker(waker: &core::task::Waker) {
    CLOCK_WAKER.register(waker);
}
#[doc(hidden)]
pub fn wake_clock_waiter() {
    CLOCK_WAKER.wake();
}

#[cfg(feature = "_nrf_ble")]
#[doc(hidden)]
pub struct PowerInterruptHandler;

#[cfg(feature = "_nrf_ble")]
impl embassy_nrf::interrupt::typelevel::Handler<embassy_nrf::interrupt::typelevel::CLOCK_POWER>
    for PowerInterruptHandler
{
    unsafe fn on_interrupt() {
        // Run before HardwareVbusDetect clears USBREMOVED. Do not wake the USB
        // task on unrelated BLE clock interrupts after USB is detached.
        if embassy_nrf::pac::POWER.events_usbremoved().read() != 0 {
            wake_clock_waiter();
        }
    }
}

#[cfg(test)]
#[path = "clocked_tests.rs"]
mod tests;
