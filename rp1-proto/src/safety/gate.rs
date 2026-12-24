//! The gate of the safety outputs (docs/protocol.md §11): who forces the outputs safe, how the
//! watcher releases them, how the owner prepares and drives, and the backstop of a core.
//!
//! - **FORCE** ([`force`]): anyone, at any time, without waiting. Whole-word stores from the pin
//!   table, EN first (CTRL, then PADS with OD = 0 for every pin), each read back before the next.
//! - **RELEASE** ([`release`], inside [`monitor_tick`] only): the RUN word of every output, EN
//!   last, each read back, under PRIMASK, then the latches and core states once more (m4);
//!   `PERMIT = A` last.
//! - **Trip report** ([`report_trip`]): `LATCH[me] += 1` under PRIMASK, DSB, FORCE.
//! - **Owner** ([`Owner`]): prepares an arm (IDLE, settle, `PREPARED = A`) and drives only while
//!   `PERMIT` names the arm of the snapshot, read before and after computing the command.
//! - **Backstop** ([`Backstop`]): on a core's SysTick, FORCE while the core has a trip report the
//!   watcher's grant does not cover, and when `MON_BEAT` stops, report one trip and FORCE until it
//!   moves again.
//!
//! Every shared access goes through [`Io`] (one access per call), registers included, so that the
//! host model in `safety::tests` runs this code against store buffers and two cores. rp1-hal's
//! `safety` module runs the same functions on RP1 (its `Io` is the hardware).
//!
//! The functions that the monitor, the backstop and a core's end run are `#[inline(always)]`:
//! rp1-hal's handlers are resident (design §3.9 C-1), and resident code calls nothing outside
//! the resident part, so this code becomes part of them.
use crate::safety::lease::{self, Timing, Watch, Watcher};
use crate::status::CoreState;

/// A shared SRAM word of the gate. Each has one writer context (design §3.6).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Word {
    /// `LATCH[core]`: the trips the core reported. Written by the core, under PRIMASK.
    Latch(usize),
    /// `ACKED[core]`: the reports the current offer knows. Watcher.
    Acked(usize),
    /// `PERMIT`: the arm the outputs are released for, 0 = none. Watcher.
    Permit,
    /// `PREP`: the arm the owner is asked to prepare for, 0 = none. Watcher.
    Prep,
    /// `MON_BEAT`: +1 at every entry of the watcher's tick. Watcher.
    MonBeat,
    /// `PREPARED`: the arm the owner finished preparing for. Owner.
    Prepared,
    /// `LOCAL_ARM`: the owner's request when there is no lease. Owner.
    LocalArm,
    /// The core's state word ([`CoreState`]). Written by the core.
    State(usize),
}

/// One core's access to the gate's words and registers. Each call is one access.
pub trait Io {
    fn load(&mut self, word: Word) -> u32;
    fn store(&mut self, word: Word, value: u32);
    /// A whole-word store to an IO_BANK0 or PADS_BANK0 register.
    fn write_reg(&mut self, addr: u32, value: u32);
    /// A register load; it completes after the core's earlier register stores.
    fn read_reg(&mut self, addr: u32) -> u32;
    /// DSB: every store issued before has completed.
    fn dsb(&mut self);
    /// Set PRIMASK. Returns whether it was set before.
    fn mask(&mut self) -> bool;
    /// Restore PRIMASK to `was`.
    fn unmask(&mut self, was: bool);
}

/// What the watcher reads besides the gate's words.
pub trait MonitorIo: Io {
    /// `LEASE` in the link page.
    fn lease(&mut self) -> u32;
    /// Store a word of the link page that Linux reads.
    fn publish(&mut self, word: lease::Word, value: u32);
    /// The link was not lost (with a lease), every progress deadline holds and the pin audit
    /// passed.
    /// `states` are both cores' state words as this tick read them: a core whose state is
    /// terminal stored it before its FORCE, so that FORCE may be done or still in progress, and
    /// the pin audit must not take the words it wrote for another writer's.
    fn healthy(&mut self, states: [u32; 2]) -> bool;
}

/// The outputs the owner drives (design §5.2).
pub trait Outputs {
    type Command: Copy + PartialEq;
    const IDLE: Self::Command;
    /// Issue the command. Never writes IO_BANK0 CTRL or PADS.
    fn apply(&mut self, command: Self::Command);
    /// The owner's monotonic clock in the same units as [`Self::settle`].
    fn now(&mut self) -> u64;
    /// Upper bound from issuing a command to its effect at the pins, including bus delivery
    /// and the peripheral update (for example the next PWM period boundary).
    fn settle(&self) -> u64;
}

const IO_BANK0_CTRL: u32 = 0x400d_0004;
const PADS_BANK0: u32 = 0x400f_0004;
/// The SET alias of a register. FORCE and RELEASE never use it.
pub const SET_ALIAS: u32 = 0x2000;
const OUTOVER_LOW: u32 = 2 << 12;
const OUTOVER_HIGH: u32 = 3 << 12;
const OEOVER_ENABLE: u32 = 3 << 14;
const PAD_OD: u8 = 1 << 7;

/// One output pin of the gate.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SafePin {
    pub gpio: u8,
    /// The function the driver set up (PWM, RIO, PIO).
    pub funcsel: u8,
    /// The level the pin is forced to.
    pub safe_high: bool,
    /// PADS_BANK0 bits of the driver's set-up; FORCE stores them with OD = 0.
    pub pad: u8,
}
impl SafePin {
    pub const fn ctrl(self) -> u32 {
        IO_BANK0_CTRL + 8 * self.gpio as u32
    }
    pub const fn pad_addr(self) -> u32 {
        PADS_BANK0 + 4 * self.gpio as u32
    }
    /// CTRL when forced: the function, the output overridden to the safe level and enabled.
    pub const fn safe_ctrl(self) -> u32 {
        let level = if self.safe_high {
            OUTOVER_HIGH
        } else {
            OUTOVER_LOW
        };
        self.funcsel as u32 | level | OEOVER_ENABLE
    }
    /// CTRL when released: the function alone.
    pub const fn run_ctrl(self) -> u32 {
        self.funcsel as u32
    }
    pub const fn safe_pad(self) -> u32 {
        (self.pad & !PAD_OD) as u32
    }
}

/// The pins of one product. `enable` (EN) is forced first and released last.
#[derive(Clone, Copy, Debug)]
pub struct Pins<'a> {
    pub enable: SafePin,
    pub outputs: &'a [SafePin],
}

/// FORCE: every pin to its safe words, EN first, whole-word stores, each read back before the
/// next store: when this returns, every store has completed (the readback of PADS completes
/// its own slave's store, not only IO_BANK0's).
#[inline(always)]
pub fn force(io: &mut impl Io, pins: &Pins) {
    if !mutant!(ForceEnableLast) {
        force_pin(io, pins.enable);
    }
    for &pin in pins.outputs {
        force_pin(io, pin);
    }
    if mutant!(ForceEnableLast) {
        force_pin(io, pins.enable);
    }
}

#[inline(always)]
fn force_pin(io: &mut impl Io, pin: SafePin) {
    if mutant!(ForceAlias) {
        // The SET alias only adds bits: a CTRL with OUTOVER = 1 becomes 3, high.
        io.write_reg(pin.ctrl() + SET_ALIAS, pin.safe_ctrl());
        io.read_reg(pin.ctrl());
    } else {
        store(io, pin.ctrl(), pin.safe_ctrl());
    }
    store(io, pin.pad_addr(), pin.safe_pad());
}

/// A register store and the readback of the same register, which completes it.
#[inline(always)]
fn store(io: &mut impl Io, addr: u32, value: u32) {
    io.write_reg(addr, value);
    io.read_reg(addr);
}

/// A trip report of core `me` (t1–t4): the latch first, then the outputs.
#[inline(always)]
pub fn report_trip(io: &mut impl Io, pins: &Pins, me: usize) {
    report_trip_with(io, pins, me, |_, _| {});
}

/// [`report_trip`] with `publish(io, count)` inside t1, before `LATCH[me]` becomes `count`:
/// the caller's details of this report, under its number and the same PRIMASK, so that no
/// report of an interrupt of this core comes between them.
#[inline(always)]
pub fn report_trip_with<I: Io>(
    io: &mut I,
    pins: &Pins,
    me: usize,
    publish: impl FnOnce(&mut I, u32),
) {
    // t1: the thread and the core's interrupts both report; neither may split the other's +1.
    let was = io.mask();
    let count = io.load(Word::Latch(me)).wrapping_add(1);
    publish(io, count);
    io.store(Word::Latch(me), count);
    io.unmask(was);
    // t2: the report lands before the FORCE does, so a release that sees the FORCE overwritten
    // finds the report at m4.
    io.dsb();
    // t3, t4.
    force(io, pins);
}

/// The fault handler's first action (`status::finish`): the core's terminal state, DSB, FORCE.
///
/// The state lands before the FORCE, like a trip report's latch: a release whose RUN words
/// overwrite this FORCE finds the state at m4. With the FORCE first, such a release could end
/// Armed with EN on until the watcher's next tick.
#[inline(always)]
pub fn fault(io: &mut impl Io, pins: &Pins, me: usize) {
    end(io, pins, me, CoreState::Fault);
}

/// [`fault`] for any terminal `state` (stop, panic, fault): every end of a core forces the
/// outputs the same way. The core's details are written before this.
#[inline(always)]
pub fn end(io: &mut impl Io, pins: &Pins, me: usize, state: CoreState) {
    io.mask();
    if mutant!(FaultForceFirst) || mutant!(FaultForceAround) {
        force(io, pins);
    }
    if !mutant!(FaultForceFirst) {
        io.store(Word::State(me), state.word());
        io.dsb();
        force(io, pins);
    } else {
        io.store(Word::State(me), state.word());
        io.dsb();
    }
}

#[inline(always)]
fn latches(io: &mut impl Io) -> [u32; 2] {
    [io.load(Word::Latch(0)), io.load(Word::Latch(1))]
}
#[inline(always)]
fn states(io: &mut impl Io) -> [u32; 2] {
    [io.load(Word::State(0)), io.load(Word::State(1))]
}
#[inline(always)]
fn running(io: &mut impl Io) -> bool {
    states(io) == [CoreState::Running.word(); 2]
}

/// The watcher's FORCE: `PERMIT = 0` first, so the owner stops driving, then the outputs.
#[inline(always)]
pub fn monitor_force(io: &mut impl Io, pins: &Pins) {
    io.store(Word::Permit, 0);
    if !mutant!(TripWithoutForce) {
        force(io, pins);
    }
}

/// The release of `arm` (m2–m5), once the watcher saw `PREPARED == arm`, the latches equal to
/// `acked`, both cores running and the health input (m1). False if a trip report or a core's end
/// came in between: the outputs are forced again.
#[inline(always)]
pub fn release(io: &mut impl Io, pins: &Pins, arm: u32, acked: [u32; 2]) -> bool {
    if mutant!(PermitBeforeRelease) {
        io.store(Word::Permit, arm);
    }
    // m2: bounded, so that EN rises for at most this sequence when a FORCE races it.
    let was = io.mask();
    if latches(io) != acked {
        force(io, pins);
        io.unmask(was);
        return false;
    }
    let enable = pins.enable;
    if mutant!(ReleaseEnableFirst) {
        store(io, enable.ctrl(), enable.run_ctrl());
    }
    for &pin in pins.outputs {
        store(io, pin.ctrl(), pin.run_ctrl());
    }
    if !mutant!(ReleaseEnableFirst) {
        store(io, enable.ctrl(), enable.run_ctrl());
    }
    // m3: every RUN word was read back, EN's last.
    io.dsb();
    // m4: a report whose FORCE the RUN words overwrote landed before them (t2), so it is seen.
    if !mutant!(NoRecheck) && (latches(io) != acked || !running(io)) {
        force(io, pins);
        io.unmask(was);
        return false;
    }
    io.unmask(was);
    // m5
    if !mutant!(PermitBeforeRelease) {
        io.store(Word::Permit, arm);
    }
    true
}

/// The watcher's view of the gate: [`Watch`] over [`MonitorIo`].
struct Watching<'a, 'p, X> {
    io: &'a mut X,
    pins: &'a Pins<'p>,
}
impl<X: MonitorIo> Watch for Watching<'_, '_, X> {
    #[inline(always)]
    fn lease(&mut self) -> u32 {
        self.io.lease()
    }
    #[inline(always)]
    fn local_arm(&mut self) -> u32 {
        self.io.load(Word::LocalArm)
    }
    #[inline(always)]
    fn latch(&mut self, core: usize) -> u32 {
        self.io.load(Word::Latch(core))
    }
    #[inline(always)]
    fn conditions(&mut self) -> bool {
        let states = states(self.io);
        let running = states == [CoreState::Running.word(); 2];
        self.io.healthy(states) && running
    }
    #[inline(always)]
    fn prepared(&mut self) -> u32 {
        self.io.load(Word::Prepared)
    }
    #[inline(always)]
    fn set_acked(&mut self, core: usize, count: u32) {
        self.io.store(Word::Acked(core), count);
    }
    #[inline(always)]
    fn set_prep(&mut self, arm: u32) {
        self.io.store(Word::Prep, arm);
    }
    #[inline(always)]
    fn publish(&mut self, word: lease::Word, value: u32) {
        self.io.publish(word, value);
    }
    #[inline(always)]
    fn barrier(&mut self) {
        self.io.dsb();
    }
    #[inline(always)]
    fn force(&mut self) {
        monitor_force(self.io, self.pins);
    }
    #[inline(always)]
    fn release(&mut self, arm: u32, acked: [u32; 2]) -> bool {
        release(self.io, self.pins, arm, acked)
    }
}

/// One tick of the watcher (its periodic interrupt): `MON_BEAT += 1`, then [`Watcher::tick`] with
/// the gate's FORCE and release.
#[inline(always)]
pub fn monitor_tick(
    watcher: &mut Watcher,
    timing: &Timing,
    io: &mut impl MonitorIo,
    pins: &Pins,
    now: u64,
) {
    let beat = io.load(Word::MonBeat);
    io.store(Word::MonBeat, beat.wrapping_add(1));
    watcher.tick(timing, &mut Watching { io, pins }, now);
}

/// Why [`Owner::drive`] did not apply the command.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Refused {
    /// No arm is released, or it changed while the command was computed.
    NotArmed,
    /// The snapshot was written under another session or arm.
    Stale,
}

/// The tag a `latest` snapshot carries: the session and the arm it was written under.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Tag {
    pub generation: u32,
    pub arm: u32,
}

/// The owner's preparation of an arm.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Prep {
    None,
    /// `since` was sampled after issuing IDLE; `PREPARED = arm` once the outputs settled.
    Settling {
        arm: u32,
        since: u64,
    },
    Prepared(u32),
}

/// The owner's side of the gate. All of its calls come from one context (design §5.2).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Owner {
    pub(crate) session: u32,
    pub(crate) prep: Prep,
}
impl Owner {
    pub const fn new(session: u32) -> Self {
        Self {
            session,
            prep: Prep::None,
        }
    }

    /// The preparation step (p1, p3). When `PREP` names a new arm: IDLE now, and `PREPARED` in
    /// the first call after `settle()` passed, so that every command written before has reached
    /// the pins and been replaced by IDLE. When `PREP` becomes 0 or another arm, the preparation
    /// is dropped. (p2, re-arming the dead-man, belongs to the PIO dead-man.)
    pub fn service<X: Io + Outputs>(&mut self, x: &mut X) {
        let early = mutant!(ClockBeforeIdle).then(|| x.now());
        let prep = x.load(Word::Prep);
        match self.prep {
            Prep::Settling { arm, since } if prep == arm => {
                let now = early.unwrap_or_else(|| x.now());
                if now.wrapping_sub(since) >= x.settle() || mutant!(NoSettle) {
                    x.store(Word::Prepared, arm);
                    self.prep = Prep::Prepared(arm);
                }
            }
            Prep::Prepared(arm) if prep == arm => {}
            _ if prep == 0 => self.prep = Prep::None,
            _ => {
                if !mutant!(NoIdle) {
                    x.apply(X::IDLE);
                }
                self.prep = Prep::Settling {
                    arm: prep,
                    since: early.unwrap_or_else(|| x.now()),
                };
            }
        }
    }

    /// Drive a command computed from a snapshot tagged `tag` (d1–d5).
    pub fn drive<X: Io + Outputs>(
        &mut self,
        x: &mut X,
        tag: Tag,
        command: impl FnOnce() -> X::Command,
    ) -> Result<(), Refused> {
        // d1
        let permit = x.load(Word::Permit);
        if permit == 0 {
            return Err(Refused::NotArmed);
        }
        // d2
        if (tag.generation != self.session || tag.arm != permit) && !mutant!(NoSnapshotCheck) {
            return Err(Refused::Stale);
        }
        // d3
        let command = command();
        // d4
        if !mutant!(NoPermitRecheck) && x.load(Word::Permit) != permit {
            return Err(Refused::NotArmed);
        }
        // d5: a trip after d4 lets this command into the compare registers only; the pins are
        // forced, and the next arm writes IDLE before it is prepared.
        x.apply(command);
        Ok(())
    }
}

/// The backstop on a core's SysTick (design §5.4).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Backstop {
    pub(crate) me: usize,
    /// `MON_BEAT` as last seen, and when it was seen to change.
    pub(crate) beat: u32,
    pub(crate) since: u64,
    /// `MON_BEAT` has not moved for `stall`: reported once, forcing until it moves.
    pub(crate) stalled: bool,
}
impl Backstop {
    pub const fn new(me: usize, now: u64) -> Self {
        Self {
            me,
            beat: 0,
            since: now,
            stalled: false,
        }
    }

    /// One SysTick. `stall` is 4S.
    ///
    /// A report of this core that the watcher's grant does not cover is forced again every
    /// tick: a release may have overwritten the report's FORCE, and the watcher may have
    /// stopped before m4. When the watcher stops beating, one report per stop makes it fall to
    /// Blocked when it comes back, wherever it stopped.
    #[inline(always)]
    pub fn tick<X: Io>(&mut self, x: &mut X, pins: &Pins, stall: u64, now: u64) {
        let beat = x.load(Word::MonBeat);
        if beat != self.beat {
            self.beat = beat;
            self.since = now;
            self.stalled = false;
        } else if !self.stalled && now.wrapping_sub(self.since) >= stall {
            self.stalled = true;
            if !mutant!(NoStallReport) {
                return report_trip(x, pins, self.me);
            }
        }
        if self.stalled {
            return force(x, pins);
        }
        let unacked = x.load(Word::Latch(self.me)) != x.load(Word::Acked(self.me));
        if unacked && !mutant!(NoBackstop) {
            force(x, pins);
        }
    }
}
