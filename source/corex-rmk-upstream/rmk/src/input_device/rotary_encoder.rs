//! General rotary encoder
//!
//! The rotary encoder implementation is adapted from: <https://github.com/leshow/rotary-encoder-hal/blob/master/src/lib.rs>
use embassy_time::{Duration, Instant, Timer};
use embedded_hal::digital::InputPin;
#[cfg(feature = "async_matrix")]
use embedded_hal_async::digital::Wait;
use postcard::experimental::max_size::MaxSize;
use rmk_macro::input_device;
use serde::{Deserialize, Serialize};

use crate::event::KeyboardEvent;

/// Hold duration between emitting a rotary encoder press and its paired release.
const RELEASE_HOLD_MS: u64 = 5;

/// Capacity of the pending detent queue captured while a previous press is being held.
const PENDING_STEPS_CAPACITY: usize = 8;

/// Fixed-capacity ring buffer of decoded detents waiting to be emitted as
/// press/release pairs while an earlier press is still within its hold window.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
struct PendingSteps {
    buf: [Direction; PENDING_STEPS_CAPACITY],
    head: u8,
    len: u8,
}

impl Default for PendingSteps {
    fn default() -> Self {
        Self {
            buf: [Direction::None; PENDING_STEPS_CAPACITY],
            head: 0,
            len: 0,
        }
    }
}

impl PendingSteps {
    fn push(&mut self, dir: Direction) {
        if dir == Direction::None || (self.len as usize) >= PENDING_STEPS_CAPACITY {
            return;
        }
        let tail = ((self.head as usize) + (self.len as usize)) % PENDING_STEPS_CAPACITY;
        self.buf[tail] = dir;
        self.len += 1;
    }

    fn pop(&mut self) -> Option<Direction> {
        if self.len == 0 {
            return None;
        }
        let dir = self.buf[self.head as usize];
        self.head = ((self.head as usize + 1) % PENDING_STEPS_CAPACITY) as u8;
        self.len -= 1;
        Some(dir)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.len as usize
    }
}

fn read_pin_state<A: InputPin, B: InputPin>(pin_a: &mut A, pin_b: &mut B) -> Option<u8> {
    let a_low = pin_a.is_low().ok()?;
    let b_low = pin_b.is_low().ok()?;
    Some((u8::from(b_low) << 1) | u8::from(a_low))
}

/// Holds current/old state and both [`InputPin`](https://docs.rs/embedded-hal/latest/embedded_hal/digital/trait.InputPin.html)
#[derive(Clone, Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[input_device(publish = KeyboardEvent)]
pub struct RotaryEncoder<
    #[cfg(feature = "async_matrix")] A: InputPin + Wait,
    #[cfg(not(feature = "async_matrix"))] A: InputPin,
    #[cfg(feature = "async_matrix")] B: InputPin + Wait,
    #[cfg(not(feature = "async_matrix"))] B: InputPin,
    P: Phase,
> {
    pin_a: A,
    pin_b: B,
    state: u8,
    phase: P,
    /// The index of the rotary encoder
    id: u8,
    /// Active held press awaiting its paired release at `deadline`.
    active_release: Option<(Direction, Instant)>,
    /// Additional detents decoded while an earlier press is still held.
    pending: PendingSteps,
    /// Timestamp of the last accepted direction event, used for debounce.
    last_event_time: Option<Instant>,
    /// Direction of the last accepted event, used to distinguish rapid
    /// same-direction spins from opposite-direction bounce/chatter.
    last_accepted_dir: Option<Direction>,
    /// Minimum interval in milliseconds for bounce suppression.
    debounce_ms: u16,
}

/// The encoder direction is either `Clockwise`, `CounterClockwise`, or `None`
#[derive(Serialize, Deserialize, Clone, Copy, Debug, MaxSize, PartialEq, Eq)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub enum Direction {
    /// A clockwise turn
    Clockwise,
    /// A counterclockwise turn
    CounterClockwise,
    /// No change
    None,
}

/// Allows customizing which Quadrature Phases should be considered movements
/// and in which direction or ignored.
pub trait Phase {
    /// Given the current state `s`, return the direction.
    fn direction(&mut self, s: u8) -> Direction;

    /// Returns `true` when this phase accumulates multiple sequential quadrature
    /// transitions per detent (e.g. `ResolutionPhase` with `resolution >= 2`).
    ///
    /// Multi-step Gray-code phases inherently cancel single-pin contact bounce
    /// (`+1, -1`), so rapid same-direction detents are not suppressed by
    /// `debounce_ms`; only immediate opposite-direction reversals are filtered.
    fn is_multi_step(&self) -> bool {
        false
    }
}

/// Default implementation of `Phase`.
pub struct DefaultPhase;

/// The useful values of `s` are:
/// - 0b0001 | 0b0111 | 0b1000 | 0b1110
/// - 0b0010 | 0b0100 | 0b1011 | 0b1101
impl Phase for DefaultPhase {
    fn direction(&mut self, s: u8) -> Direction {
        match s {
            0b0001 | 0b0111 | 0b1000 | 0b1110 => Direction::Clockwise,
            0b0010 | 0b0100 | 0b1011 | 0b1101 => Direction::CounterClockwise,
            _ => Direction::None,
        }
    }
}

/// Phase implementation for E8H7 encoder
pub struct E8H7Phase;
impl Phase for E8H7Phase {
    fn direction(&mut self, s: u8) -> Direction {
        match s {
            0b0010 | 0b1101 => Direction::Clockwise,
            0b0001 | 0b1110 => Direction::CounterClockwise,
            _ => Direction::None,
        }
    }
}

/// Phase implementation based on configurable resolution
pub struct ResolutionPhase {
    resolution: u8,
    lut: [i8; 16],
    current_pulses: i8,
}

impl ResolutionPhase {
    pub fn new(resolution: u8, reverse: bool) -> Self {
        // Each entry corresponds to a state transition and provides +1, -1, or 0 pulse
        let mut lut = [0, -1, 1, 0, 1, 0, 0, -1, -1, 0, 0, 1, 0, 1, -1, 0];
        if reverse {
            lut = lut.map(|x| -x);
        }
        Self {
            resolution: resolution.max(1),
            lut,
            current_pulses: 0,
        }
    }

    pub fn new_with_detent_and_pulse(detent: u8, pulse: u8, reverse: bool) -> Self {
        // Each entry corresponds to a state transition and provides +1, -1, or 0 pulse
        let mut lut = [0, -1, 1, 0, 1, 0, 0, -1, -1, 0, 0, 1, 0, 1, -1, 0];
        if reverse {
            lut = lut.map(|x| -x);
        }
        Self {
            resolution: (pulse * 4 / detent.max(1)).max(1),
            lut,
            current_pulses: 0,
        }
    }
}

impl Phase for ResolutionPhase {
    fn direction(&mut self, s: u8) -> Direction {
        // Only proceed if there was a state change (bits [3:2] != bits [1:0])
        if ((s >> 2) & 0x3) != (s & 0x3) {
            // Add pulse value from the lookup table
            self.current_pulses += self.lut[s as usize & 0xF];
            // Check if we've reached the resolution threshold
            if self.current_pulses >= self.resolution as i8 {
                self.current_pulses %= self.resolution as i8;
                return Direction::CounterClockwise;
            } else if self.current_pulses <= -(self.resolution as i8) {
                self.current_pulses %= self.resolution as i8;
                return Direction::Clockwise;
            }
        }

        Direction::None
    }

    fn is_multi_step(&self) -> bool {
        self.resolution >= 2
    }
}

impl<
    #[cfg(feature = "async_matrix")] A: InputPin + Wait,
    #[cfg(not(feature = "async_matrix"))] A: InputPin,
    #[cfg(feature = "async_matrix")] B: InputPin + Wait,
    #[cfg(not(feature = "async_matrix"))] B: InputPin,
> RotaryEncoder<A, B, DefaultPhase>
{
    /// Accepts two [`InputPin`](https://docs.rs/embedded-hal/latest/embedded_hal/digital/trait.InputPin.html)s, these will be read on every `update()`.
    pub fn new(pin_a: A, pin_b: B, id: u8) -> Self {
        Self::with_phase(pin_a, pin_b, DefaultPhase, id)
    }
}

/// Create a resolution-based rotary encoder
impl<
    #[cfg(feature = "async_matrix")] A: InputPin + Wait,
    #[cfg(not(feature = "async_matrix"))] A: InputPin,
    #[cfg(feature = "async_matrix")] B: InputPin + Wait,
    #[cfg(not(feature = "async_matrix"))] B: InputPin,
> RotaryEncoder<A, B, ResolutionPhase>
{
    /// Creates a new encoder with the specified resolution
    pub fn with_resolution(pin_a: A, pin_b: B, resolution: u8, reverse: bool, id: u8) -> Self {
        Self::with_phase(pin_a, pin_b, ResolutionPhase::new(resolution, reverse), id)
    }
}

impl<
    #[cfg(feature = "async_matrix")] A: InputPin + Wait,
    #[cfg(not(feature = "async_matrix"))] A: InputPin,
    #[cfg(feature = "async_matrix")] B: InputPin + Wait,
    #[cfg(not(feature = "async_matrix"))] B: InputPin,
    P: Phase,
> RotaryEncoder<A, B, P>
{
    /// Accepts two [`InputPin`](https://docs.rs/embedded-hal/latest/embedded_hal/digital/trait.InputPin.html)s, these will be read on every `update()`, while using `phase` to determine the direction.
    pub fn with_phase(mut pin_a: A, mut pin_b: B, phase: P, id: u8) -> Self {
        let state = read_pin_state(&mut pin_a, &mut pin_b).unwrap_or(0u8);
        Self {
            pin_a,
            pin_b,
            state,
            phase,
            id,
            active_release: None,
            pending: PendingSteps::default(),
            last_event_time: None,
            last_accepted_dir: None,
            debounce_ms: 0,
        }
    }

    /// Set the debounce interval in milliseconds. Events arriving faster than
    /// this interval after the last emitted event are suppressed.
    pub fn with_debounce(mut self, debounce_ms: u16) -> Self {
        self.debounce_ms = debounce_ms;
        self
    }

    /// Call `update` to evaluate the next state of the encoder, propagates errors from `InputPin` read
    pub fn update(&mut self) -> Direction {
        // use mask to get previous state value
        let mut s = self.state & 0b11;

        let (a_is_low, b_is_low) = (self.pin_a.is_low(), self.pin_b.is_low());

        // move in the new state
        match a_is_low {
            Ok(true) => s |= 0b0100,
            Ok(false) => {}
            Err(_) => return Direction::None,
        }
        match b_is_low {
            Ok(true) => s |= 0b1000,
            Ok(false) => {}
            Err(_) => return Direction::None,
        }

        // move new state in
        self.state = s >> 2;

        // Use the phase implementation
        self.phase.direction(s)
    }

    /// Returns a reference to the first pin. Can be used to clear interrupt.
    pub fn pin_a(&mut self) -> &mut A {
        &mut self.pin_a
    }

    /// Returns a reference to the second pin. Can be used to clear interrupt.
    pub fn pin_b(&mut self) -> &mut B {
        &mut self.pin_b
    }

    /// Returns a reference to both pins. Can be used to clear interrupt.
    pub fn pins(&mut self) -> (&mut A, &mut B) {
        (&mut self.pin_a, &mut self.pin_b)
    }

    /// Consumes this `Rotary`, returning the underlying pins `A` and `B`.
    pub fn into_inner(self) -> (A, B) {
        (self.pin_a, self.pin_b)
    }

    /// Decide whether a decoded detent `direction` at `now` should be emitted
    /// or suppressed as contact bounce.
    ///
    /// - When `debounce_ms == 0`, every decoded detent is accepted.
    /// - For multi-step quadrature phases (`Phase::is_multi_step() == true`),
    ///   Gray-code accumulation already cancels single-pin contact bounce, so
    ///   rapid same-direction detents are never dropped; only an immediate
    ///   opposite-direction reversal within `debounce_ms` is suppressed.
    /// - For single-edge/stateless phases (`DefaultPhase`, `E8H7Phase`, or
    ///   `ResolutionPhase` with `resolution == 1`), any detent arriving within
    ///   `debounce_ms` of the last accepted detent is suppressed.
    fn accept_direction(&mut self, direction: Direction, now: Instant) -> bool {
        if direction == Direction::None {
            return false;
        }
        if self.debounce_ms == 0 {
            self.last_event_time = Some(now);
            self.last_accepted_dir = Some(direction);
            return true;
        }
        let debounce = Duration::from_millis(self.debounce_ms as u64);
        let ok = match (self.last_event_time, self.last_accepted_dir) {
            (Some(last_time), Some(last_dir)) => {
                if self.phase.is_multi_step() && last_dir == direction {
                    true
                } else {
                    now.saturating_duration_since(last_time) >= debounce
                }
            }
            _ => true,
        };
        if ok {
            self.last_event_time = Some(now);
            self.last_accepted_dir = Some(direction);
        }
        ok
    }

    /// Sample both pins at `now`, advancing quadrature state and enqueueing any
    /// accepted detent without blocking on an active release hold window.
    fn sample_pins(&mut self, now: Instant) {
        let direction = self.update();
        if direction != Direction::None && self.accept_direction(direction, now) {
            self.pending.push(direction);
        }
    }

    /// Return the next immediately ready press or release event at `now`, if any.
    fn next_ready_event(&mut self, now: Instant) -> Option<KeyboardEvent> {
        if let Some((held_dir, deadline)) = self.active_release {
            if now >= deadline {
                self.active_release = None;
                return Some(KeyboardEvent::rotary_encoder(self.id, held_dir, false));
            }
            return None;
        }
        let dir = self.pending.pop()?;
        let deadline = now + Duration::from_millis(RELEASE_HOLD_MS);
        self.active_release = Some((dir, deadline));
        Some(KeyboardEvent::rotary_encoder(self.id, dir, true))
    }
}

impl<
    #[cfg(feature = "async_matrix")] A: InputPin + Wait,
    #[cfg(not(feature = "async_matrix"))] A: InputPin,
    #[cfg(feature = "async_matrix")] B: InputPin + Wait,
    #[cfg(not(feature = "async_matrix"))] B: InputPin,
    P: Phase,
> RotaryEncoder<A, B, P>
{
    /// Read a keyboard event from the rotary encoder.
    /// This method is called by the generated InputDevice implementation.
    async fn read_keyboard_event(&mut self) -> KeyboardEvent {
        loop {
            // Sample pins up front so any transition occurring between calls
            // (before edge interrupts are re-armed) is never missed.
            let now = Instant::now();
            self.sample_pins(now);
            if let Some(event) = self.next_ready_event(now) {
                return event;
            }

            #[cfg(feature = "async_matrix")]
            {
                match self.active_release {
                    Some((held_dir, deadline)) => {
                        let edge_fut = embassy_futures::select::select(
                            self.pin_a.wait_for_any_edge(),
                            self.pin_b.wait_for_any_edge(),
                        );
                        match embassy_futures::select::select(Timer::at(deadline), edge_fut).await {
                            embassy_futures::select::Either::First(_) => {
                                self.sample_pins(Instant::now());
                                self.active_release = None;
                                return KeyboardEvent::rotary_encoder(self.id, held_dir, false);
                            }
                            embassy_futures::select::Either::Second(_) => {
                                // Loop back to sample the new pin state and check the release deadline.
                            }
                        }
                    }
                    None => {
                        let (pin_a, pin_b) = self.pins();
                        embassy_futures::select::select(pin_a.wait_for_any_edge(), pin_b.wait_for_any_edge()).await;
                    }
                }
            }

            #[cfg(not(feature = "async_matrix"))]
            {
                match self.active_release {
                    Some((_, deadline)) => {
                        let next_poll = (Instant::now() + Duration::from_millis(1)).min(deadline);
                        Timer::at(next_poll).await;
                    }
                    None => {
                        // Wait for 20ms when idle to avoid busy loop
                        Timer::after_millis(20).await;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod test {
    use core::cell::Cell;
    use core::convert::Infallible;
    use std::rc::Rc;

    use embedded_hal::digital::{ErrorType, InputPin};

    use super::*;
    use crate::event::{KeyboardEventPos, RotaryEncoderPos};

    #[derive(Clone)]
    struct MockPin {
        low: Rc<Cell<bool>>,
    }

    impl MockPin {
        fn new(is_low: bool) -> (Self, Rc<Cell<bool>>) {
            let cell = Rc::new(Cell::new(is_low));
            (Self { low: cell.clone() }, cell)
        }
    }

    impl ErrorType for MockPin {
        type Error = Infallible;
    }

    impl InputPin for MockPin {
        fn is_high(&mut self) -> Result<bool, Self::Error> {
            Ok(!self.low.get())
        }

        fn is_low(&mut self) -> Result<bool, Self::Error> {
            Ok(self.low.get())
        }
    }

    #[cfg(feature = "async_matrix")]
    impl Wait for MockPin {
        async fn wait_for_high(&mut self) -> Result<(), Self::Error> {
            core::future::pending().await
        }

        async fn wait_for_low(&mut self) -> Result<(), Self::Error> {
            core::future::pending().await
        }

        async fn wait_for_rising_edge(&mut self) -> Result<(), Self::Error> {
            core::future::pending().await
        }

        async fn wait_for_falling_edge(&mut self) -> Result<(), Self::Error> {
            core::future::pending().await
        }

        async fn wait_for_any_edge(&mut self) -> Result<(), Self::Error> {
            core::future::pending().await
        }
    }

    fn set_ab(a: &Cell<bool>, b: &Cell<bool>, state: u8) {
        a.set((state & 0b01) != 0);
        b.set((state & 0b10) != 0);
    }

    #[test]
    fn test_resolutin_phase() {
        // Check with E8H7 phase
        let mut default_phase = E8H7Phase {};
        let mut resolution_phase = ResolutionPhase::new(2, true);
        // Clockwise sequence
        for item in [0b100, 0b1101, 0b1011, 0b10] {
            let d = default_phase.direction(item);
            let d2 = resolution_phase.direction(item);
            info!("Item: {:b}, {:?} {:?}", item, d, d2);
            assert_eq!(d, d2);
        }
        // Counterclockwise sequence
        for item in [0b1000, 0b1110, 0b111, 0b1] {
            let d = default_phase.direction(item);
            let d2 = resolution_phase.direction(item);
            info!("Item: {:b}, {:?} {:?}", item, d, d2);
            assert_eq!(d, d2);
        }

        // Check with default phase
        let mut default_phase = DefaultPhase {};
        let mut resolution_phase = ResolutionPhase::new(1, false);
        for item in 0u8..16 {
            let d = default_phase.direction(item);
            let d2 = resolution_phase.direction(item);
            info!("Item: {:b}, {:?} {:?}", item, d, d2);
            assert_eq!(d, d2);
        }
    }

    #[test]
    fn test_resolution_phase_no_change_states_are_ignored() {
        let mut phase = ResolutionPhase::new(4, false);
        for s in [0b0000, 0b0101, 0b1010, 0b1111] {
            assert_eq!(phase.direction(s), Direction::None);
            assert_eq!(phase.current_pulses, 0);
        }
    }

    #[test]
    fn test_initial_pin_levels_are_sampled_on_construction() {
        // Quadrature cycle (CCW with reverse=false): 00 -> 01 -> 11 -> 10 -> 00.
        // Start from every possible resting pin state and verify the very first
        // 4-step cycle produces a clean detent without corrupting step 1.
        let cycle = [0b00u8, 0b01, 0b11, 0b10];
        for start_idx in 0..cycle.len() {
            let init_state = cycle[start_idx];
            let (pin_a, a) = MockPin::new((init_state & 0b01) != 0);
            let (pin_b, b) = MockPin::new((init_state & 0b10) != 0);
            let mut enc = RotaryEncoder::with_resolution(pin_a, pin_b, 4, false, 0);
            assert_eq!(enc.state, init_state);

            let mut outputs = [Direction::None; 4];
            for step in 1..=4 {
                let next_state = cycle[(start_idx + step) % cycle.len()];
                set_ab(&a, &b, next_state);
                outputs[step - 1] = enc.update();
            }
            assert_eq!(
                outputs,
                [
                    Direction::None,
                    Direction::None,
                    Direction::None,
                    Direction::CounterClockwise,
                ],
                "failed for initial resting state {:#04b}",
                init_state
            );
        }
    }

    #[test]
    fn test_contact_bounce_cancelled_by_resolution_phase() {
        let (pin_a, a) = MockPin::new(false);
        let (pin_b, b) = MockPin::new(false);
        let mut enc = RotaryEncoder::with_resolution(pin_a, pin_b, 4, false, 0).with_debounce(5);

        // Single-pin bounce on first edge (00 -> 01 -> 00 -> 01 -> 00 -> 01) followed by
        // rest of detent (11 -> 10 -> 00), then post-detent bounce (00 -> 10 -> 00 -> 10 -> 00).
        let states = [
            0b01, 0b00, 0b01, 0b00, 0b01, // bounced edge 1
            0b11, 0b10, 0b00, // edges 2..4 -> completes 1 detent
            0b10, 0b00, 0b10, 0b00, // post-detent contact bounce on pin B
        ];
        let mut emitted = Vec::new();
        for (i, &state) in states.iter().enumerate() {
            set_ab(&a, &b, state);
            let now = Instant::from_millis(i as u64);
            let dir = enc.update();
            if dir != Direction::None && enc.accept_direction(dir, now) {
                emitted.push(dir);
            }
        }
        assert_eq!(emitted, vec![Direction::CounterClockwise]);
    }

    #[test]
    fn test_debounce_preserves_rapid_multi_step_detents_and_filters_reversal() {
        let (pin_a, a) = MockPin::new(false);
        let (pin_b, b) = MockPin::new(false);
        let mut enc = RotaryEncoder::with_resolution(pin_a, pin_b, 4, false, 0).with_debounce(5);

        // Drive 3 consecutive CCW detents spaced only 2ms apart (< debounce_ms = 5ms).
        // Multi-step quadrature must NEVER drop rapid same-direction detents.
        let ccw_cycle = [0b01u8, 0b11, 0b10, 0b00];
        let mut t = 10u64;
        for detent in 0..3 {
            for &s in &ccw_cycle {
                set_ab(&a, &b, s);
                enc.sample_pins(Instant::from_millis(t));
            }
            assert_eq!(enc.pending.len(), detent + 1, "rapid detent #{detent} must not be dropped");
            t += 2;
        }
        assert_eq!(enc.pending.pop(), Some(Direction::CounterClockwise));
        assert_eq!(enc.pending.pop(), Some(Direction::CounterClockwise));
        assert_eq!(enc.pending.pop(), Some(Direction::CounterClockwise));
        assert_eq!(enc.pending.pop(), None);

        // Immediate opposite-direction chatter 2ms later (< 5ms) is suppressed.
        let cw_cycle = [0b10u8, 0b11, 0b01, 0b00];
        for &s in &cw_cycle {
            set_ab(&a, &b, s);
            enc.sample_pins(Instant::from_millis(t));
        }
        assert_eq!(enc.pending.pop(), None, "reversal within debounce_ms should be filtered");

        // Deliberate reversal >= 5ms after last accepted detent is accepted.
        for &s in &cw_cycle {
            set_ab(&a, &b, s);
            enc.sample_pins(Instant::from_millis(t + 5));
        }
        assert_eq!(enc.pending.pop(), Some(Direction::Clockwise));
    }

    #[test]
    fn test_debounce_filters_bounce_on_single_step_phases() {
        // E8H7Phase is stateless (is_multi_step == false): contact bounce on 10 -> 00 -> 10 -> 00
        // emits the same direction twice within 1ms and must be filtered by debounce_ms = 5.
        let (pin_a, a) = MockPin::new(false);
        let (pin_b, b) = MockPin::new(true); // 0b10
        let mut enc = RotaryEncoder::with_phase(pin_a, pin_b, E8H7Phase, 0).with_debounce(5);

        set_ab(&a, &b, 0b00); // 10 -> 00: Clockwise at t=10ms
        enc.sample_pins(Instant::from_millis(10));
        set_ab(&a, &b, 0b10); // bounce back
        enc.sample_pins(Instant::from_millis(11));
        set_ab(&a, &b, 0b00); // bounce forward at t=12ms (< 5ms): suppressed
        enc.sample_pins(Instant::from_millis(12));
        set_ab(&a, &b, 0b10);
        enc.sample_pins(Instant::from_millis(14));
        set_ab(&a, &b, 0b00); // valid detent at t=15ms (>= 5ms): accepted
        enc.sample_pins(Instant::from_millis(15));

        assert_eq!(enc.pending.pop(), Some(Direction::Clockwise));
        assert_eq!(enc.pending.pop(), Some(Direction::Clockwise));
        assert_eq!(enc.pending.pop(), None);
    }

    #[test]
    fn test_fast_spin_during_release_hold_window_preserves_all_detents() {
        // Simulate a fast spin with 1ms per quadrature edge (4ms per detent < 5ms release hold!)
        // proving that decoupled edge sampling + pending queue drops zero edges and zero detents.
        let (pin_a, a) = MockPin::new(false);
        let (pin_b, b) = MockPin::new(false);
        let mut enc = RotaryEncoder::with_resolution(pin_a, pin_b, 4, false, 7).with_debounce(5);

        let ccw_cycle = [0b01u8, 0b11, 0b10, 0b00];
        let mut events = Vec::new();

        // 3 consecutive detents = 12 edges at t = 1..=12ms (edges arrive during the 5ms hold window!).
        for edge in 0..12usize {
            let now = Instant::from_millis((edge + 1) as u64);
            set_ab(&a, &b, ccw_cycle[edge % 4]);
            enc.sample_pins(now);
            while let Some(ev) = enc.next_ready_event(now) {
                events.push((now.as_millis(), ev));
            }
        }
        // Advance time to drain remaining queued detents and their 5ms release holds.
        for ms in 13..=30u64 {
            let now = Instant::from_millis(ms);
            enc.sample_pins(now);
            while let Some(ev) = enc.next_ready_event(now) {
                events.push((ms, ev));
            }
        }

        let expected_pos = KeyboardEventPos::RotaryEncoder(RotaryEncoderPos {
            id: 7,
            direction: Direction::CounterClockwise,
        });
        assert_eq!(events.len(), 6, "expected 3 press + 3 release events, got {:?}", events);
        for pair in events.chunks_exact(2) {
            let (press_ms, press_ev) = pair[0];
            let (rel_ms, rel_ev) = pair[1];
            assert_eq!(press_ev.pos, expected_pos);
            assert!(press_ev.pressed);
            assert_eq!(rel_ev.pos, expected_pos);
            assert!(!rel_ev.pressed);
            assert_eq!(rel_ms - press_ms, RELEASE_HOLD_MS);
        }
    }

    #[cfg(feature = "async_matrix")]
    #[test]
    fn test_async_select_samples_edges_during_5ms_release_hold() {
        use core::future::Future;
        use core::pin::pin;
        use core::task::{Context, Poll, Waker};
        use std::sync::Arc;
        use std::task::Wake;

        use embassy_sync::signal::Signal;

        struct NoopWake;
        impl Wake for NoopWake {
            fn wake(self: Arc<Self>) {}
            fn wake_by_ref(self: &Arc<Self>) {}
        }

        struct AsyncMockPin {
            low: Rc<Cell<bool>>,
            edge: Rc<Signal<crate::RawMutex, ()>>,
        }

        impl AsyncMockPin {
            fn new(is_low: bool) -> (Self, Rc<Cell<bool>>, Rc<Signal<crate::RawMutex, ()>>) {
                let low = Rc::new(Cell::new(is_low));
                let edge = Rc::new(Signal::new());
                (
                    Self {
                        low: low.clone(),
                        edge: edge.clone(),
                    },
                    low,
                    edge,
                )
            }
        }

        impl ErrorType for AsyncMockPin {
            type Error = Infallible;
        }

        impl InputPin for AsyncMockPin {
            fn is_high(&mut self) -> Result<bool, Self::Error> {
                Ok(!self.low.get())
            }
            fn is_low(&mut self) -> Result<bool, Self::Error> {
                Ok(self.low.get())
            }
        }

        impl Wait for AsyncMockPin {
            async fn wait_for_high(&mut self) -> Result<(), Self::Error> {
                core::future::pending().await
            }
            async fn wait_for_low(&mut self) -> Result<(), Self::Error> {
                core::future::pending().await
            }
            async fn wait_for_rising_edge(&mut self) -> Result<(), Self::Error> {
                core::future::pending().await
            }
            async fn wait_for_falling_edge(&mut self) -> Result<(), Self::Error> {
                core::future::pending().await
            }
            async fn wait_for_any_edge(&mut self) -> Result<(), Self::Error> {
                self.edge.wait().await;
                Ok(())
            }
        }

        let driver = embassy_time::MockDriver::get();
        driver.reset();

        let (pin_a, a_low, a_edge) = AsyncMockPin::new(false);
        let (pin_b, b_low, b_edge) = AsyncMockPin::new(false);
        let mut enc = RotaryEncoder::with_resolution(pin_a, pin_b, 4, false, 0).with_debounce(5);

        let waker = Waker::from(Arc::new(NoopWake));
        let mut cx = Context::from_waker(&waker);

        let drive_edge = |next: u8| {
            let prev_a = a_low.get();
            let prev_b = b_low.get();
            set_ab(&a_low, &b_low, next);
            if a_low.get() != prev_a {
                a_edge.signal(());
            }
            if b_low.get() != prev_b {
                b_edge.signal(());
            }
        };

        // Detent 1 at t = 1..=4ms -> Press(CCW) returned at t = 4ms.
        let ccw = [0b01u8, 0b11, 0b10, 0b00];
        let press1 = {
            let mut fut = pin!(enc.read_keyboard_event());
            assert_eq!(fut.as_mut().poll(&mut cx), Poll::Pending);
            let mut result = None;
            for &s in &ccw {
                driver.advance(Duration::from_millis(1));
                drive_edge(s);
                if let Poll::Ready(ev) = fut.as_mut().poll(&mut cx) {
                    result = Some(ev);
                    break;
                }
            }
            result.expect("detent 1 press should fire on 4th edge")
        };
        assert!(press1.pressed);
        assert_eq!(
            press1.pos,
            KeyboardEventPos::RotaryEncoder(RotaryEncoderPos {
                id: 0,
                direction: Direction::CounterClockwise,
            })
        );

        // Detent 2 arrives ENTIRELY inside detent 1's 5ms release window (t = 5, 6, 7, 8ms)!
        // Release 1 fires at t = 9ms without dropping any of detent 2's edges.
        let release1 = {
            let mut fut = pin!(enc.read_keyboard_event());
            assert_eq!(fut.as_mut().poll(&mut cx), Poll::Pending);
            for &s in &ccw {
                driver.advance(Duration::from_millis(1));
                drive_edge(s);
                assert_eq!(
                    fut.as_mut().poll(&mut cx),
                    Poll::Pending,
                    "edges during 5ms hold must be sampled without releasing early"
                );
            }
            // Advance final 1ms to hit the 5ms release deadline (4 + 5 = 9ms).
            driver.advance(Duration::from_millis(1));
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(ev) => ev,
                Poll::Pending => panic!("release 1 should fire at +5ms"),
            }
        };
        assert!(!release1.pressed);

        // Next call immediately emits queued detent 2 Press(CCW), then Release(CCW) at +5ms.
        let press2 = {
            let mut fut = pin!(enc.read_keyboard_event());
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(ev) => ev,
                Poll::Pending => panic!("queued detent 2 press should emit immediately"),
            }
        };
        assert!(press2.pressed);
        assert_eq!(press2.pos, press1.pos);

        let release2 = {
            let mut fut = pin!(enc.read_keyboard_event());
            assert_eq!(fut.as_mut().poll(&mut cx), Poll::Pending);
            driver.advance(Duration::from_millis(RELEASE_HOLD_MS));
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(ev) => ev,
                Poll::Pending => panic!("release 2 should fire at +5ms"),
            }
        };
        assert!(!release2.pressed);
        assert_eq!(release2.pos, press1.pos);
    }
}
