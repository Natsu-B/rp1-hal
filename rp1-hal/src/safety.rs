//! Safety outputs, armed by their owner core or by Linux under a lease (design §5;
//! `docs/safety.md`).
//!
//! A product that declares `[package.metadata.rp1.safety]` names an enable pin (EN) and its
//! outputs, each with a safe level and a pad. The generated `rp1::safety` owns these pins: no
//! `Pin` of them exists. The owner core's `p.safety` turns them into one [`Safe`], one call per
//! declared output in declaration order; the first call forces every declared pin and checks
//! it, each call starts its output at IDLE. From then on the pins are written only by the gate
//! of `rp1_proto::safety::gate`, whose code runs here unchanged:
//!
//! - the **monitor**, the SysTick of the declared monitor core, offers an arm, releases the pins
//!   once the owner prepared it, and forces them safe when a core reports a trip, a core ends,
//!   a progress source stops or a pin does not read back as expected (pin audit);
//! - the **backstop**, the SysTick of the other core, forces the pins while that core has a
//!   report the monitor has not acknowledged, and when the monitor stops beating;
//! - the **owner** holds [`Safe`]: it prepares each arm (IDLE, settle) and drives only under it;
//! - every end of a core (stop, panic, fault) forces the pins (`rp1_rt::status`).
//!
//! Without the declaration nothing of this is in the image.
//!
//! With `lease_ms`, Linux asks for each arm and must feed it: the monitor reads the `LEASE` word
//! and forces the pins once the last feed it saw is older than the lease. It never arms again
//! by itself. The `Safe` is then a [`Safe`]`<_, `[`Leased`]`>`.
//!
//! One PWM output (declared `{ gpio = 12, kind = "pwm", safe = "low" }`) and its EN, driven
//! every millisecond; asking for a new arm after a trip is this loop's policy:
//!
//! ```no_run
//! # mod rp1 { pub struct Safety; impl Safety { pub fn gpio12(self, _: rp1_hal::pwm::Channel<0, 0>, _: rp1_hal::pwm::Config) -> Result<rp1_hal::safety::Safe<rp1_hal::safety::PwmOutput<0, 0>>, rp1_hal::safety::SetupError> { todo!() } }
//! # pub struct Proc1Resources { pub safety: Safety, pub pwm0: rp1_hal::pwm::Token<0>, pub wait_timer: rp1_hal::timer::WaitTimer } }
//! # fn f(p: rp1::Proc1Resources, clocks: &rp1_hal::clocks::Clocks) -> ! {
//! use rp1_hal::{fugit::ExtU32, pwm::{Config, DutyTicks}, safety::Phase, timer::Timer};
//!
//! let pwm = p.pwm0.init(clocks).unwrap();
//! let mut safe = p.safety.gpio12(pwm.channel0, Config::from_ticks(5_000)).unwrap();
//! let mut timer = p.wait_timer;
//! let mut next = Timer::new().now();
//! loop {
//!     next += 1.millis();
//!     timer.delay_until(next).unwrap();
//!     match safe.service() {
//!         Phase::Offered => safe.arm_local(),
//!         Phase::Armed => { let _ = safe.drive_local(|| DutyTicks::new(2_500)); }
//!         _ => {}
//!     }
//! }
//! # }
//! ```
use core::marker::PhantomData;
use rp1_proto::safety::{gate, lease};

/// The command of a [`GpioOutput`].
pub use embedded_hal::digital::PinState;
pub use gate::{Pins, SafePin};
pub use io::ReadBack;
pub use lease::{Reason, SafeState, State};
pub use outputs::{GpioOutput, Outputs, PwmOutput};

mod io;
mod outputs;
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub mod probe;
#[cfg(test)]
mod tests;

use io::{Hw, Monitor, Owned, Word};

/// M: the longest delay from the monitor's SysTick becoming due to the later of its read of
/// `LEASE` and its first FORCE store. The preparation time and the lease's bounds assume it.
pub const MONITOR_DELAY_BUDGET_US: u32 = lease::MONITOR_DELAY_US;

/// The outputs' rows of the table, a resident static of generated code.
#[doc(hidden)]
pub struct Rows<const N: usize>(pub [SafePin; N]);
// Constants: never written after the image is loaded.
unsafe impl<const N: usize> rp1_proto::SharedSafe for Rows<N> {}

/// The pins and times of one product, generated from its declaration.
#[derive(Debug)]
pub struct Table {
    pins: Pins<'static>,
    /// S, the period of the monitor and of the backstop.
    period_us: u32,
    /// P, the longest time between two beats of each progress source.
    progress_us: u32,
    /// The longest time an arm may stay in [`State::Preparing`].
    prepare_us: u32,
    /// The owner core.
    owner: u8,
    /// [`ThreadBeat`] is a progress source besides [`Safe::service`].
    thread_progress: bool,
}
// Constants: never written after the image is loaded.
unsafe impl rp1_proto::SharedSafe for Table {}
impl Table {
    /// # Safety
    /// Generated code only: the one table of the image, from its checked declaration (rp1-build
    /// checked the times, the cores and that the pins belong to the owner and to nothing else).
    #[doc(hidden)]
    pub const unsafe fn __new(
        pins: Pins<'static>,
        period_us: u32,
        progress_us: u32,
        prepare_us: u32,
        owner: u8,
        thread_progress: bool,
    ) -> Self {
        Self {
            pins,
            period_us,
            progress_us,
            prepare_us,
            owner,
            thread_progress,
        }
    }
    fn timing(&self, lease_us: u32) -> lease::Timing {
        lease::Timing {
            period: u64::from(self.period_us),
            lease: u64::from(lease_us),
            prepare: u64::from(self.prepare_us),
            offer_gap: lease::Timing::OFFER_GAP,
        }
    }
    /// The backstop reports a stalled monitor after 4S without a beat.
    fn stall_us(&self) -> u64 {
        4 * u64::from(self.period_us)
    }
    /// The longest settle the outputs may have: the owner sees `PREP` within P, issues IDLE,
    /// waits the settle, stores `PREPARED` within P more, and the monitor sees it within S + M;
    /// all within `prepare_ms`. rp1-build checks 2P + S + M ≤ `prepare_ms`.
    fn settle_budget_us(&self) -> u32 {
        self.prepare_us
            .saturating_sub(2 * self.progress_us + self.period_us + MONITOR_DELAY_BUDGET_US)
    }
}

/// Why `p.safety` could not create the [`Safe`]. Every declared pin stays forced: the FORCE
/// came first, and the monitor keeps forcing them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SetupError {
    /// A declared pin did not read back its SAFE words after the FORCE.
    PinAudit(PinMismatch),
    /// A store of EN's or an output's start did not read back, or IO_BANK0 stayed in reset.
    ReadBack(ReadBack),
    /// The output settles too slowly to be prepared within the declared `prepare_ms`.
    PrepareTooShort {
        /// The `prepare_ms` that 2 × progress_ms + settle + S + M would need, rounded up.
        needed_ms: u32,
    },
    /// The PWM channel could not start.
    Pwm(crate::pwm::Error),
}

/// The register of a pin that the pin audit found changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PinRegister {
    Ctrl,
    Pad,
}
/// The first pin the pin audit found changed, and its register. "Audit passed" proves the
/// registers, not the level at the pin.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PinMismatch {
    pub gpio: u8,
    pub register: PinRegister,
}
impl PinMismatch {
    /// `1 << 31 | register << 8 | gpio` (register: 0 CTRL, 1 PAD).
    const fn word(self) -> u32 {
        1 << 31 | (self.register as u32) << 8 | self.gpio as u32
    }
    const fn from_word(word: u32) -> Option<Self> {
        if word >> 31 == 0 {
            return None;
        }
        let register = if (word >> 8) & 1 == 0 {
            PinRegister::Ctrl
        } else {
            PinRegister::Pad
        };
        Some(Self {
            gpio: word as u8,
            register,
        })
    }
}

/// A trip's code, as [`Safe::trip`] or [`Reporter::trip`] gave it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TripCode {
    /// The core that reported.
    pub core: u8,
    pub code: u16,
}
impl TripCode {
    /// The code of a [`Safe`] that was dropped.
    pub const DROPPED: u16 = 0xffff;
    /// The code of an output store that did not read back.
    pub const READ_BACK: u16 = 0xfffe;
    const fn from_word(word: u32) -> Option<Self> {
        if word >> 31 == 0 {
            return None;
        }
        Some(Self {
            core: ((word >> 16) & 1) as u8,
            code: word as u16,
        })
    }
}

/// The monitor's record of the last trip.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Trip {
    pub arm: u32,
    pub reason: Option<Reason>,
    /// TIMER µs when the monitor recorded it.
    pub at_us: u64,
    /// For [`Reason::Latch`]: the reporting core's code, if the report was made with one (a
    /// backstop's report of a stalled monitor has none).
    pub code: Option<TripCode>,
    /// For [`Reason::PinAudit`]: the first pin and register found changed.
    pub pin: Option<PinMismatch>,
}

/// The owner core's right to create its one [`Safe`], inside the generated `p.safety`.
#[doc(hidden)]
pub struct Token {
    table: &'static Table,
    _local: PhantomData<*mut ()>,
}
impl Token {
    /// # Safety
    /// Generated code only, once, on the owner core, with the image's table.
    #[doc(hidden)]
    pub const unsafe fn __new(table: &'static Table) -> Self {
        Self {
            table,
            _local: PhantomData,
        }
    }

    /// FORCE every declared pin, EN first, and check that each reads back its SAFE words; then
    /// EN's RIO level (active) and output enable, each read back. EN reaches its pin only
    /// through a release.
    ///
    /// # Safety
    /// Generated code only, as its first step.
    #[doc(hidden)]
    pub unsafe fn __force(self) -> Result<Setup, SetupError> {
        let pins = &self.table.pins;
        io::io_bank0_out_of_reset().map_err(SetupError::ReadBack)?;
        gate::force(&mut Hw(()), pins);
        io::audit(pins, false, false).map_err(SetupError::PinAudit)?;
        let enable = pins.enable;
        io::rio(io::rio_out(), enable.gpio, !enable.safe_high).map_err(SetupError::ReadBack)?;
        io::rio(io::rio_oe(), enable.gpio, true).map_err(SetupError::ReadBack)?;
        Ok(Setup {
            table: self.table,
            _local: PhantomData,
        })
    }
}

/// The pins are forced and checked; the declared outputs start one by one.
#[doc(hidden)]
pub struct Setup {
    table: &'static Table,
    _local: PhantomData<*mut ()>,
}
impl Setup {
    #[cfg(test)]
    fn new_for_test(table: &'static Table) -> Self {
        Self {
            table,
            _local: PhantomData,
        }
    }

    /// The declared PWM output: its settle checked against `prepare_ms`, then IDLE, its
    /// period, and the channel on.
    ///
    /// # Safety
    /// Generated code only, with the channel of a declared PWM output.
    #[doc(hidden)]
    pub unsafe fn __pwm<const N: u8, const C: u8, I>(
        &self,
        _channel: crate::pwm::Channel<N, C, crate::pwm::Disabled, I>,
        config: crate::pwm::Config,
    ) -> Result<PwmOutput<N, C, I>, SetupError> {
        let settle = PwmOutput::<N, C, I>::settle_of(config).map_err(SetupError::Pwm)?;
        if settle > self.table.settle_budget_us() {
            let needed = u64::from(self.table.prepare_us - self.table.settle_budget_us())
                + u64::from(settle);
            return Err(SetupError::PrepareTooShort {
                needed_ms: needed.div_ceil(1000) as u32,
            });
        }
        PwmOutput::start(config).map_err(SetupError::Pwm)
    }

    /// The declared GPIO output: RIO OUT at its safe level, then OE.
    ///
    /// # Safety
    /// Generated code only, for a declared GPIO output with its safe level.
    #[doc(hidden)]
    pub unsafe fn __gpio<const P: u8, const SAFE_HIGH: bool>(
        &self,
    ) -> Result<GpioOutput<P, SAFE_HIGH>, SetupError> {
        GpioOutput::start().map_err(SetupError::ReadBack)
    }

    /// The [`Safe`] of every declared output, in declaration order.
    ///
    /// # Safety
    /// Generated code only, with every declared output.
    #[doc(hidden)]
    pub unsafe fn __finish<T: Outputs, A: Arming>(self, outputs: T) -> Safe<T, A> {
        let mut safe = Safe {
            owner: gate::Owner::new(SESSION),
            outputs,
            table: self.table,
            requested: 0,
            beats: 0,
            _local: PhantomData,
        };
        safe.beat();
        safe
    }
}

/// The gate's tag of a command names only the arm: an arm number is offered once per boot.
const SESSION: u32 = 0;

mod sealed {
    pub trait Sealed {}
}
/// Who arms a [`Safe`]: [`Local`] or [`Leased`].
pub trait Arming: sealed::Sealed {
    #[doc(hidden)]
    const LEASED: bool;
}
/// The owner asks for each arm itself ([`Safe::arm_local`]).
pub enum Local {}
/// Linux asks for each arm and keeps it by feeding its lease (`lease_ms`). Every command names
/// the arm it was computed for ([`Safe::drive`]).
pub enum Leased {}
impl sealed::Sealed for Local {}
impl sealed::Sealed for Leased {}
impl Arming for Local {
    const LEASED: bool = false;
}
impl Arming for Leased {
    const LEASED: bool = true;
}

/// What the owner sees at [`Safe::service`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Phase {
    /// The monitor has not ticked yet (at most one SysTick period after it starts: 4S before
    /// `platform::prepare`). Nothing is offered or released; the owner's `Safe` forced the pins
    /// when it was created.
    Off,
    /// An arm is offered: [`Safe::arm_local`] asks for it. With a lease, the monitor waits for
    /// Linux to ask.
    Offered,
    /// This owner asked for the offered arm; the monitor takes it at its next tick. Not used
    /// with a lease.
    Requested,
    /// The monitor asks this owner to prepare: IDLE, then the settle.
    Preparing,
    /// Released: [`Safe::drive_local`] ([`Safe::drive`] with a lease) applies commands.
    Armed,
    /// Forced safe; why, if the record is complete. A new offer follows once every condition
    /// holds, at least 1 s after the last one. Before `platform::prepare` moves clk_sys to
    /// 200 MHz this is `Blocked(None)` from the monitor's first tick on: no arm is offered while
    /// the SysTicks' period is not S.
    Blocked(Option<Reason>),
    /// Every arm number of this boot was used: safe until RP1 is reloaded.
    Exhausted,
}

/// Why [`Safe::drive_local`] or [`Safe::drive`] did not apply the command.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Refused {
    /// No arm is released, or it changed while the command was computed.
    NotArmed,
    /// The arm released is not the one this owner asked for, or not the one the command names.
    Stale,
    /// The arm this owner asked for (with a lease: last served) ended in a trip. With a
    /// lease the reason is `None` if the record is already a later arm's.
    Tripped(Option<Reason>),
    /// A store of the command did not read back: this core reported a trip
    /// ([`TripCode::READ_BACK`]) and forced every declared pin. The other outputs took their
    /// part of the command.
    ReadBack(ReadBack),
}

/// Outputs that only the gate releases. There is no way back to `T` and no `&mut T`.
///
/// Call [`Self::service`] at least once per `progress_ms`, from the one context that also
/// drives (thread or one interrupt: [`SafeSlot`]). Dropping it reports a trip
/// ([`TripCode::DROPPED`]); forgetting it stops its beat, and the monitor forces the pins once
/// the progress deadline passes.
///
/// `A` follows the declaration: [`Leased`] with `lease_ms`, else [`Local`]. A [`Leased`] `Safe`
/// has neither `arm_local` nor `drive_local`, so no command escapes the check of its arm.
pub struct Safe<T: Outputs, A: Arming = Local> {
    owner: gate::Owner,
    outputs: T,
    table: &'static Table,
    /// The arm this owner asked for ([`Safe::arm_local`]); with a lease, the last one it saw
    /// being prepared or released.
    requested: u32,
    beats: u32,
    _local: PhantomData<(*mut (), A)>,
}
impl<T: Outputs, A: Arming> Safe<T, A> {
    /// The progress beat and the preparation step: when the monitor asks for an arm, IDLE, then
    /// `PREPARED` once the outputs settled.
    pub fn service(&mut self) -> Phase {
        self.beat();
        let mut hw = Hw(Owned::new(&mut self.outputs, self.table));
        self.owner.service(&mut hw);
        let state = self.state();
        if A::LEASED && matches!(state.state, State::Preparing | State::Armed) {
            self.requested = state.arm;
        }
        self.phase(state)
    }

    fn drive_arm(&mut self, arm: u32, f: impl FnOnce() -> T::Command) -> Result<(), Refused> {
        let tag = gate::Tag {
            generation: SESSION,
            arm,
        };
        let mut hw = Hw(Owned::new(&mut self.outputs, self.table));
        let driven = self.owner.drive(&mut hw, tag, f);
        let failed = hw.0.failed;
        match driven {
            Ok(()) => failed.map_or(Ok(()), |store| Err(Refused::ReadBack(store))),
            Err(gate::Refused::Stale) => Err(Refused::Stale),
            Err(_) => Err(self.not_armed(self.state())),
        }
    }

    /// Report a trip of this core with `code`: its latch, then FORCE. The arm ends at the
    /// monitor's next tick.
    pub fn trip(&self, code: u16) {
        report(self.table, self.table.owner, code);
    }

    /// The monitor's state and arm.
    pub fn state(&self) -> SafeState {
        published_state()
    }

    /// The monitor's record of the last trip, if it is complete.
    pub fn last_trip(&self) -> Option<Trip> {
        read_trip()
    }

    fn beat(&mut self) {
        self.beats = self.beats.wrapping_add(1);
        io::store(Word::Progress, self.beats);
    }

    fn phase(&self, state: SafeState) -> Phase {
        match state.state {
            State::Off => Phase::Off,
            State::Idle if state.arm == self.requested => Phase::Requested,
            State::Idle => Phase::Offered,
            State::Preparing => Phase::Preparing,
            State::Armed => Phase::Armed,
            State::Exhausted => Phase::Exhausted,
            State::Blocked => Phase::Blocked(Self::trip_reason(state.arm)),
            _ => Phase::Blocked(None),
        }
    }

    /// Why `arm` ended. With a lease, `None` if the record is already a later arm's.
    fn trip_reason(arm: u32) -> Option<Reason> {
        read_trip()
            .filter(|trip| !A::LEASED || trip.arm == arm)?
            .reason
    }

    fn not_armed(&self, state: SafeState) -> Refused {
        if self.requested != 0 && state.state == State::Blocked && state.arm == self.requested {
            Refused::Tripped(Self::trip_reason(state.arm))
        } else {
            Refused::NotArmed
        }
    }
}
impl<T: Outputs> Safe<T, Local> {
    /// Ask for the arm the monitor offers, if it offers one this owner has not asked for.
    pub fn arm_local(&mut self) {
        let state = self.state();
        if state.state == State::Idle && state.arm != self.requested {
            io::store(Word::LocalArm, state.arm);
            self.requested = state.arm;
        }
    }

    /// Apply the command `f` computes, only while the arm this owner asked for is released;
    /// `PERMIT` is read again after `f` (design §5.3).
    pub fn drive_local(&mut self, f: impl FnOnce() -> T::Command) -> Result<(), Refused> {
        self.drive_arm(self.requested, f)
    }
}
impl<T: Outputs> Safe<T, Leased> {
    /// Apply the command `f` computes, only while `arm` is released. `arm` is the number Linux
    /// sent with the data `f` uses (`rp1_linux::lease::Arm::number`): a command written under an
    /// earlier arm is [`Refused::Stale`]. `PERMIT` is read again after `f`.
    pub fn drive(&mut self, arm: u32, f: impl FnOnce() -> T::Command) -> Result<(), Refused> {
        self.drive_arm(arm, f)
    }
}
impl<T: Outputs, A: Arming> Drop for Safe<T, A> {
    fn drop(&mut self) {
        self.trip(TripCode::DROPPED);
    }
}

/// A trip report of `core` (t1–t4) whose code word carries the report's number. Both are
/// stored in t1's PRIMASK section, so a report of an interrupt of this core never splits them:
/// that section is one load and two stores, about 10 instructions.
fn report(table: &Table, core: u8, code: u16) {
    let core = usize::from(core);
    gate::report_trip_with(&mut Hw(()), &table.pins, core, |_, count| {
        io::store(Word::Code(core), (count & 0xffff) << 16 | u32::from(code));
    });
}

/// The [`Safe`] of the owner core in a [`rp1_rt::interrupt::Slot`], for its interrupts
/// (design §5.2): the owner's one context is then that interrupt.
///
/// A `Safe` is created on the owner core and never leaves it: [`Self::put`] and
/// [`Self::try_with`] act only on core `CORE` (another core gets `Err` / `None`), so a slot of
/// another core never holds one.
pub struct SafeSlot<T: Outputs, const CORE: u8, const CEILING: u8 = 4, A: Arming = Local> {
    slot: rp1_rt::interrupt::Slot<Option<Safe<T, A>>, CORE, CEILING>,
}
// SAFETY: the inner Slot serializes the contexts of core CORE; a `Safe` only ever exists on
// its owner core (created there from the !Send token, moved only through this slot, which
// admits only core CORE).
unsafe impl<T: Outputs, const CORE: u8, const CEILING: u8, A: Arming> Sync
    for SafeSlot<T, CORE, CEILING, A>
{
}
impl<T: Outputs, const CORE: u8, const CEILING: u8, A: Arming> SafeSlot<T, CORE, CEILING, A> {
    pub const fn new() -> Self {
        Self {
            slot: rp1_rt::interrupt::Slot::new(None),
        }
    }
    /// Move `safe` in. `Err(safe)` on another core, while the slot is borrowed, or when it
    /// already holds one.
    pub fn put(&self, safe: Safe<T, A>) -> Result<(), Safe<T, A>> {
        let mut safe = Some(safe);
        let _ = self.slot.try_with(|slot| {
            if slot.is_none() {
                *slot = safe.take();
            }
        });
        safe.map_or(Ok(()), Err)
    }
    /// Run `f` on the `Safe`; `None` on another core, when nested, or when the slot is empty.
    pub fn try_with<R>(&self, f: impl FnOnce(&mut Safe<T, A>) -> R) -> Option<R> {
        self.slot.try_with(|slot| slot.as_mut().map(f)).flatten()
    }
}
impl<T: Outputs, const CORE: u8, const CEILING: u8, A: Arming> Default
    for SafeSlot<T, CORE, CEILING, A>
{
    fn default() -> Self {
        Self::new()
    }
}

/// The owner core's thread beat (`progress = [.., "thread"]`): with the `Safe` in an
/// interrupt, the thread's progress is a deadline of its own. Beat from the thread only.
#[derive(Clone, Copy)]
pub struct ThreadBeat {
    _local: PhantomData<*mut ()>,
}
impl ThreadBeat {
    /// # Safety
    /// Generated code only, on the owner core of a declaration with a thread progress source.
    #[doc(hidden)]
    pub const unsafe fn __new() -> Self {
        Self {
            _local: PhantomData,
        }
    }
    pub fn beat(&self) {
        io::store(
            Word::ThreadProgress,
            io::load(Word::ThreadProgress).wrapping_add(1),
        );
    }
}

/// The trip report of the core that is not the owner, for its thread (not `Send`).
#[derive(Clone, Copy)]
pub struct Reporter {
    table: &'static Table,
    core: u8,
    _local: PhantomData<*mut ()>,
}
impl Reporter {
    /// # Safety
    /// Generated code only, on core `core`, with the image's table.
    #[doc(hidden)]
    pub const unsafe fn __new(table: &'static Table, core: u8) -> Self {
        Self {
            table,
            core,
            _local: PhantomData,
        }
    }
    /// Report a trip of this core with `code`: its latch, then FORCE.
    pub fn trip(&self, code: u16) {
        report(self.table, self.core, code);
    }
    /// The monitor's state and arm.
    pub fn state(&self) -> SafeState {
        published_state()
    }
    /// The monitor's record of the last trip, if it is complete.
    pub fn last_trip(&self) -> Option<Trip> {
        read_trip()
    }
}

fn published_state() -> SafeState {
    SafeState::from_word(io::load(Word::SafeState)).unwrap_or(SafeState {
        arm: 0,
        state: State::Off,
    })
}

/// [`lease::read_own_trip`] over the gate's words, with the details stored before the reason.
fn read_trip() -> Option<Trip> {
    struct Words;
    impl lease::Link for Words {
        fn load(&mut self, word: lease::Word) -> u32 {
            io::load(match word {
                lease::Word::Lease => return 0,
                lease::Word::SafeState => Word::SafeState,
                lease::Word::TripArm => Word::TripArm,
                lease::Word::TripReason => Word::TripReason,
                lease::Word::TripAtLow => Word::TripAtLow,
                lease::Word::TripAtHigh => Word::TripAtHigh,
            })
        }
        fn store(&mut self, _: lease::Word, _: u32) {}
    }
    // Read before the record's own words: `read_own_trip` loads TRIP_ARM last, which rejects them
    // if a newer record began.
    let state = io::load(Word::SafeState);
    let pin = io::load(Word::TripPin);
    let code = io::load(Word::TripCode);
    let trip = lease::read_own_trip(&mut Words)?;
    (io::load(Word::SafeState) == state).then_some(Trip {
        arm: trip.arm,
        reason: trip.reason,
        at_us: trip.at,
        code: TripCode::from_word(code),
        pin: PinMismatch::from_word(pin),
    })
}

/// The monitor core's SysTick, from its generated handler.
///
/// # Safety
/// Only the monitor core's SysTick, after [`__start_monitor`], with the image's table and its
/// declared lease in µs (0: none).
#[doc(hidden)]
#[inline(always)]
pub unsafe fn __monitor_tick<const LEASE_US: u32>(table: &'static Table) {
    unsafe { monitor_tick::<LEASE_US, _>(table, |hw| hw) }
}

/// The monitor's tick with its gate access `io`, which `with_io` makes from the monitor's own.
///
/// # Safety
/// As [`__monitor_tick`].
#[inline(always)]
unsafe fn monitor_tick<const LEASE_US: u32, H: gate::MonitorIo>(
    table: &'static Table,
    with_io: impl FnOnce(Hw<Monitor<'static>>) -> H,
) {
    let state = unsafe { io::monitor() };
    let armed = state.watcher.state().state == State::Armed;
    let now = io::now_us();
    let mut io = with_io(Hw(Monitor::new(
        table,
        armed,
        LEASE_US != 0,
        &mut state.progress,
    )));
    gate::monitor_tick(
        &mut state.watcher,
        &table.timing(LEASE_US),
        &mut io,
        &table.pins,
        now,
    );
    if LEASE_US != 0 {
        io::mirror();
    }
}

/// The backstop core's SysTick, from its generated handler.
///
/// # Safety
/// Only the backstop core's SysTick, after [`__start_backstop`], with the image's table.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn __backstop_tick(table: &'static Table) {
    let backstop = unsafe { io::backstop() };
    backstop.tick(&mut Hw(()), &table.pins, table.stall_us(), io::now_us());
}

/// Start the monitor on this core, from its generated resources, before `main`.
///
/// # Safety
/// Generated code only, once, on the monitor core, with the image's table.
#[doc(hidden)]
pub unsafe fn __start_monitor(table: &'static Table) {
    unsafe { io::init_monitor() };
    io::start_systick(table.period_us);
}

/// Start the backstop on this core, from its generated resources, before `main`.
///
/// # Safety
/// Generated code only, once, on the core that is not the monitor, with the image's table.
#[doc(hidden)]
pub unsafe fn __start_backstop(table: &'static Table, core: u8) {
    unsafe { io::init_backstop(core) };
    io::start_systick(table.period_us);
}

/// A core's terminal state (`rp1_rt::status`): the state, DSB, then FORCE.
///
/// # Safety
/// Generated code only (the hook `rp1_rt::status` calls), on core `core`, with the image's
/// table and a terminal `state`.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn __end(table: &'static Table, core: u32, state: u32) {
    let state = rp1_proto::status::CoreState::from_word(state);
    gate::end(&mut Hw(()), &table.pins, core as usize, state);
}
