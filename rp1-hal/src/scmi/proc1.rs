//! The SCMI server on proc1, when the declaration names it (`services.scmi.core = "proc1"`),
//! and the start handshake with proc0. proc1 serves on IO_BANK1's line, which proc0's relay
//! forces ([`super::relay`]).
//!
//! Start order (design §6.2). proc0's `prepare` quiesces the endpoint, publishes the held clocks
//! and then [`Handshake::quiesced`] = the boot epoch. proc1 waits for it in WFE, bounded by its
//! own wait timer ([`SCMI_QUIESCE_WAIT_US`]). For a cold start proc1 must observe the
//! publication before its deadline. It then checks the line (§3.4); a busy
//! line is refused (`refused` = epoch, with the values). Otherwise proc1 reports `ready` = epoch
//! with the shared TIMER at that point (`ready_at`).
//!
//! proc0 alone decides the epoch, once, in [`decide`]: with interrupts masked from its read of the
//! words and the TIMER through the store, DSB and SEV, it publishes [`Decision::Go`] when proc1
//! was ready by the deadline of its `start` ([`crate::platform::SCMI_READY_US`]), proc0 observed
//! the report by that deadline, and the TIMER is still within [`SCMI_DECIDE_US`] of `ready_at`,
//! and [`Decision::Abort`] otherwise; a failed `prepare` and a park before the decision publish
//! `Abort` too. proc1 waits until `ready_at` + [`DECIDE_US`] + [`DECISION_SLACK_US`] and then
//! reads the word a last time; without its alarm it polls the word until then. A proc0 that
//! stops without notifying (HardFault, a stack or PC fault, `status::stop`, a hang) leaves proc1
//! to its own deadline.
//!
//! On `Go`, proc1 clears the channel, installs the server, publishes Serving, and enables
//! its IRQ. It reports `armed` = epoch after a DSB completes the ISER write. proc0 must
//! observe that report before its arm deadline to attempt the link. If observation times out,
//! LTSSM and the relay stay disabled. Go still allows proc1 to arm, with no path for Linux
//! requests to reach the server.
//!
//! Premises (not proven on hardware): the shared TIMER reads the same on both cores; proc0's
//! decision store is visible to proc1 within [`DECISION_SLACK_US`] of proc0's masked TIMER
//! read (1 ms); nothing preempts it under PRIMASK but NMI and HardFault, which on RP1
//! only stop the core (no NMI source is documented; the vector is the default handler).
//!
//! A start in an epoch that already decided `Go` (only a reload of proc1 while Linux runs could
//! do it; reload is not implemented) keeps the channel as it is but installs the server again
//! with zero votes and counters and publishes Serving with zero requests (handover M4).
//!
//! The generated code of the declaration calls the start before proc1's `main`
//! (`Scmi::<Proc1>::__start` in `Proc1Resources::new`).
use super::{
    irq::{self, Io, Line, Priority, State},
    relay::{FORCE_BIT, FORCE_CLR, PROC1_INTE, PROC1_INTF, PROC1_INTS, QUARANTINED, Word},
};
use crate::{
    platform::{SCMI_ARM_US, SCMI_DECIDE_US, SCMI_QUIESCE_WAIT_US, ScmiNotReady},
    timer,
};
use core::mem::MaybeUninit;

const DECIDE_US: u64 = SCMI_DECIDE_US as u64;
/// What proc1 waits beyond [`DECIDE_US`] before the decision word is final: proc0's masked TIMER
/// read, compare, store and DSB.
const DECISION_SLACK_US: u64 = 1_000;

/// proc1's IO_BANK1 line, forced by proc0's relay.
pub(crate) struct Proc1Line;

impl Line for Proc1Line {
    const IRQ: usize = rp1_rt::pac::Interrupt::IO_BANK1 as usize;
    // Another core sets the force: if its clear never takes, every entry is a duplicate, and
    // the line must still end in quarantine instead of holding proc1 at the SCMI priority
    // (handover M5).
    const DUPLICATE_EXTENDS_STREAK: bool = true;
    fn state() -> *mut MaybeUninit<State> {
        &raw mut STATE
    }
    fn relay_quarantined(io: &mut impl Io) -> bool {
        io.relay_state() == QUARANTINED
    }
}

// proc1's DSRAM. Its start writes it before ISER, then the server's handler owns it. proc1's
// thread masks interrupts while copying the stats.
#[rp1_rt::resident]
static mut STATE: MaybeUninit<State> = MaybeUninit::uninit();

/// The start words of proc0 and proc1. `.shared`, zero at image load (no valid epoch is 0),
/// RP1-internal (not ABI). Each word has one writer, named on it.
pub(crate) struct Handshake {
    /// proc0: the clocks RP1 holds ([`super::Server::holding`]), before `quiesced`.
    held: Word,
    /// proc0: the boot epoch once the endpoint is quiesced (end of `prepare`).
    quiesced: Word,
    /// proc1: the shared TIMER (µs, low and high word) after the line checks, before `ready`.
    ready_at: [Word; 2],
    /// proc1: the epoch once the line checks pass, with the IRQ still disabled.
    ready: Word,
    /// proc1: `PROC1_INTE`, `PROC1_INTF`, `PROC1_INTS` of a refused start, before `refused`.
    busy: [Word; 3],
    /// proc1: the epoch when it refused to start.
    refused: Word,
    /// proc0: the epoch's one [`Decision`].
    decision: Word,
    /// proc1: the epoch once the server is installed and the enable write has completed.
    armed: Word,
}

// Words of plain loads and stores.
unsafe impl rp1_proto::SharedSafe for Handshake {}

#[rp1_rt::resident(shared)]
pub(crate) static HANDSHAKE: Handshake = Handshake::new();

impl Handshake {
    pub(crate) const fn new() -> Self {
        Self {
            held: Word::new(),
            quiesced: Word::new(),
            ready_at: [Word::new(), Word::new()],
            ready: Word::new(),
            busy: [Word::new(), Word::new(), Word::new()],
            refused: Word::new(),
            decision: Word::new(),
            armed: Word::new(),
        }
    }

    fn decision(&self, epoch: u32) -> Option<Decision> {
        Decision::of(self.decision.load(), epoch)
    }
}

/// proc0's decision for an epoch, in one word: the epoch for `Go`, the epoch | 1 for `Abort`.
/// Valid epochs are even and never 0, so neither is the image-load zero or another epoch's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Go,
    Abort,
}

impl Decision {
    const fn word(self, epoch: u32) -> u32 {
        match self {
            Self::Go => epoch,
            Self::Abort => epoch | 1,
        }
    }
    fn of(word: u32, epoch: u32) -> Option<Self> {
        [Self::Go, Self::Abort]
            .into_iter()
            .find(|d| d.word(epoch) == word)
    }
}

/// What proc1's start uses besides the registers and the start words. Separate so the host
/// tests can run the start against a fake.
pub(crate) trait Proc1Io: Io {
    fn epoch(&mut self) -> u32;
    fn send_event(&mut self);
    /// Writes the server state: with `clear_channel` the channel is cleared first.
    fn install(&mut self, held: u32, clear_channel: bool);
}

/// Startup deadlines, on the shared TIMER (µs).
pub(crate) trait HandshakeClock {
    fn now(&mut self) -> u64;
    /// Waits in WFE until `probe` returns `Some`, or `Ok(None)` once the TIMER reached `end`.
    /// The value comes with the TIMER read just after the probe that returned it: what the probe
    /// read was visible by then, however late the wait itself returns. The alarm's final probe
    /// after expiry can return `Some` with a stamp at or after `end`. Stamping after the read
    /// can only make a word look later (an interrupt in between), never earlier: keep it so.
    fn wait_until<T>(
        &mut self,
        end: u64,
        probe: impl FnMut() -> Option<T>,
    ) -> Result<Option<(T, u64)>, timer::Error>;
    /// Without the alarm, only after a failed wait: polls `probe` until it returns `Some` or
    /// the TIMER reached `end`.
    fn poll_until<T>(&mut self, end: u64, probe: impl FnMut() -> Option<T>) -> Option<T>;
    /// The wait alarm's force bit is set. Its line would re-enter from the first enable on,
    /// and no wait would return to judge its deadline.
    fn alarm_forced(&mut self) -> bool;
}

/// How proc1's server started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Start {
    Cold,
    /// The epoch's server had already started: the channel was left as it was.
    Again,
}

/// proc1's start at `priority`. Returns once it reports the server armed, with the refusal it published,
/// with [`ScmiNotReady::Platform`] once proc0 decided `Abort`, or with
/// [`ScmiNotReady::Timeout`] when proc0 neither quiesced nor decided in time (handover M6).
pub(crate) fn start(
    io: &mut impl Proc1Io,
    clock: &mut impl HandshakeClock,
    h: &Handshake,
    priority: Priority,
) -> Result<Start, ScmiNotReady> {
    let epoch = io.epoch();
    // Before the first wait enables the line.
    if clock.alarm_forced() {
        return Err(ScmiNotReady::Wait(timer::Error::AlarmUnavailable));
    }
    // An early decision first: `Abort` (proc0's `prepare` failed or proc0 parked), or `Go`
    // (this epoch's server already started).
    let end = deadline(clock.now(), SCMI_QUIESCE_WAIT_US)?;
    let quiesced = clock.wait_until(end, || match h.decision(epoch) {
        Some(d) => Some(Some(d)),
        None => (h.quiesced.load() == epoch).then_some(None),
    });
    match quiesced.map_err(ScmiNotReady::Wait)? {
        None => return Err(ScmiNotReady::Timeout),
        Some((Some(Decision::Abort), _)) => return Err(ScmiNotReady::Platform),
        Some((Some(Decision::Go), _)) => {
            io.install(h.held.load(), false);
            arm_and_report(io, h, epoch, priority);
            return Ok(Start::Again);
        }
        // The alarm's final probe can see a publication made after expiry.
        Some((None, seen_at)) if seen_at < end => {}
        Some((None, _)) => return Err(ScmiNotReady::Timeout),
    }
    let inte = io.read(PROC1_INTE);
    let intf = io.read(PROC1_INTF);
    let mut ints = io.read(PROC1_INTS);
    // Any `PROC1_INTE` bit could route a Linux GPIO event to the line; the HAL never clears it.
    let mut refused = inte != 0 || intf & !FORCE_BIT != 0;
    if !refused && intf & FORCE_BIT != 0 {
        // A force left by an earlier image: without the clear, the first entry is a phantom.
        io.write(FORCE_CLR, FORCE_BIT);
        let _ = io.read(PROC1_INTF);
        ints = io.read(PROC1_INTS);
    }
    refused |= ints & FORCE_BIT != 0;
    if refused {
        for (word, value) in h.busy.iter().zip([inte, intf, ints]) {
            word.store(value);
        }
        h.refused.store(epoch);
        io.send_event();
        return Err(ScmiNotReady::RelayLineBusy { inte, intf, ints });
    }
    let ready_at = clock.now();
    let horizon = deadline(ready_at, SCMI_DECIDE_US + DECISION_SLACK_US as u32)?;
    h.ready_at[0].store(ready_at as u32);
    h.ready_at[1].store((ready_at >> 32) as u32);
    h.ready.store(epoch);
    io.send_event();
    // proc0 decides `Go` only up to `DECIDE_US` after `ready_at`: past the horizon the word is
    // final. A failed wait polls the word until then, so that a `Go` is armed within proc0's
    // arm deadline and a late one is not missed.
    let decision = match clock.wait_until(horizon, || h.decision(epoch)) {
        Ok(Some((decision, _))) => Some(decision),
        Ok(None) => h.decision(epoch),
        Err(_) => clock
            .poll_until(horizon, || h.decision(epoch))
            .or_else(|| h.decision(epoch)),
    };
    match decision {
        Some(Decision::Go) => {
            io.install(h.held.load(), true);
            arm_and_report(io, h, epoch, priority);
            Ok(Start::Cold)
        }
        Some(Decision::Abort) => Err(ScmiNotReady::Platform),
        None => Err(ScmiNotReady::Timeout),
    }
}

fn arm_and_report(io: &mut impl Proc1Io, h: &Handshake, epoch: u32, priority: Priority) {
    irq::publish_and_arm::<Proc1Line>(io, priority);
    // Complete ISER before the report makes it safe for proc0 to attempt the link.
    io.barrier();
    h.armed.store(epoch);
    io.send_event();
}

/// proc0 must observe the current epoch's arm report strictly before the deadline.
/// A late report cannot reopen the link after this wait fails.
pub(crate) fn wait_for_arm(
    clock: &mut impl HandshakeClock,
    h: &Handshake,
    epoch: u32,
    decided_at: u64,
) -> Result<(), ScmiNotReady> {
    let end = deadline(decided_at, SCMI_ARM_US)?;
    let seen = clock
        .wait_until(end, || (h.armed.load() == epoch).then_some(()))
        .map_err(ScmiNotReady::Wait)?;
    // The final probe can see a word that became visible at or after the deadline.
    match seen {
        Some(((), seen_at)) if seen_at < end => Ok(()),
        _ => Err(ScmiNotReady::ArmTimeout),
    }
}

fn deadline(now: u64, delay: u32) -> Result<u64, ScmiNotReady> {
    timer::Deadline::after_ticks(timer::Instant::from_ticks(now), delay)
        .map(|end| end.instant().ticks())
        .map_err(ScmiNotReady::Wait)
}

/// proc0, at the end of `prepare`: the held clocks, then `quiesced` = `epoch`, then an event.
pub(crate) fn publish_quiesced(h: &Handshake, epoch: u32, held: u32) {
    h.held.store(held);
    h.quiesced.store(epoch);
    rp1_rt::send_event();
}

/// proc0, when its `prepare` failed: `Abort` for `epoch`, then an event.
pub(crate) fn publish_abort(h: &Handshake, epoch: u32) {
    h.decision.store(Decision::Abort.word(epoch));
    rp1_rt::send_event();
}

/// proc0, before its first wait for proc1: a force left on its wait alarm would make the line
/// re-enter from that wait's enable on, and proc0 would hang without deciding. Refused: `Abort`
/// is published so proc1 leaves at once, and `start` returns `Wait(AlarmUnavailable)`.
pub(crate) fn refuse_forced_wait(
    clock: &mut impl HandshakeClock,
    h: &Handshake,
    epoch: u32,
) -> Result<(), ScmiNotReady> {
    if clock.alarm_forced() {
        publish_abort(h, epoch);
        return Err(ScmiNotReady::Wait(timer::Error::AlarmUnavailable));
    }
    Ok(())
}

/// proc0, when it parks on a panic or a fault (the generated `__rp1_scmi_park`): a `start`
/// that had not decided for `epoch` never will, so `Abort`. A decision already published
/// stays.
pub(crate) fn publish_parked(h: &Handshake, epoch: u32) {
    if h.decision(epoch).is_none() {
        publish_abort(h, epoch);
    }
}

/// proc0's part of the generated `__rp1_scmi_park` when proc1 serves: [`publish_parked`].
///
/// # Safety
/// Only on proc0, from its park (rp1-rt's panic or fault park, after `mask_for_park`): proc0
/// never returns to its `prepare` or `start` in this epoch. Anywhere else it would cancel a
/// start that proc0 still completes.
#[doc(hidden)]
#[inline]
pub unsafe fn proc0_parked() {
    publish_parked(&HANDSHAKE, epoch());
}

/// What proc0 sees of proc1's start: `Some(Ok(ready_at))` once proc1 reported ready for
/// `epoch`, `Some(Err)` once it refused.
pub(crate) fn readiness(h: &Handshake, epoch: u32) -> Option<Result<u64, ScmiNotReady>> {
    if h.ready.load() == epoch {
        let [low, high] = h.ready_at.each_ref().map(Word::load);
        return Some(Ok(u64::from(high) << 32 | u64::from(low)));
    }
    if h.refused.load() != epoch {
        return None;
    }
    let [inte, intf, ints] = h.busy.each_ref().map(Word::load);
    Some(Err(ScmiNotReady::RelayLineBusy { inte, intf, ints }))
}

/// proc0's one decision for `epoch`: `Go` when proc1 reported ready no later than `end` (the
/// deadline of `start`), proc0 observed that report no later than `end`, and the decision is
/// within [`DECIDE_US`] of the report, so proc1 is still waiting for it; `Abort` otherwise.
/// `waited` is how proc0's wait for the report ended: the TIMER just after the probe that saw a
/// report, or the wait's error. `now` reads the TIMER after the words, so a report read here
/// was visible by then. Returns the verdict and that TIMER, the decision's time. The caller
/// keeps interrupts masked from here through the event.
pub(crate) fn decide(
    h: &Handshake,
    epoch: u32,
    end: u64,
    waited: Result<u64, timer::Error>,
    now: impl FnOnce() -> u64,
) -> (Result<(), ScmiNotReady>, u64) {
    let report = readiness(h, epoch);
    let now = now();
    let observed_at = *waited.as_ref().unwrap_or(&now);
    // READY is due by the deadline (`ready_at <= end`), so its observation shares that inclusive
    // edge. The arm report is due in less than `SCMI_ARM_US`, and the quiesce before its wait's
    // end: both are strict (`< end`).
    let in_time = |at: u64| {
        at <= end && observed_at <= end && now.checked_sub(at).is_some_and(|d| d <= DECIDE_US)
    };
    let verdict = match report {
        Some(Ok(at)) if in_time(at) => Ok(()),
        Some(Ok(_)) => Err(ScmiNotReady::Timeout),
        Some(Err(refused)) => Err(refused),
        None => Err(match waited {
            Err(error) if error != timer::Error::Timeout => ScmiNotReady::Wait(error),
            _ => ScmiNotReady::Timeout,
        }),
    };
    let decision = if verdict.is_ok() {
        Decision::Go
    } else {
        Decision::Abort
    };
    h.decision.store(decision.word(epoch));
    (verdict, now)
}

/// The boot epoch proc0's startup wrote in the link page ([`rp1_proto::status::EPOCH`]).
pub(crate) fn epoch() -> u32 {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    return unsafe {
        core::sync::atomic::AtomicU32::from_ptr(
            (rp1_proto::LINK_START as usize + rp1_proto::status::EPOCH) as *mut u32,
        )
    }
    .load(core::sync::atomic::Ordering::Relaxed);
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    0
}

// proc1's start on RP1.
impl Proc1Io for irq::Mmio {
    fn epoch(&mut self) -> u32 {
        epoch()
    }
    fn send_event(&mut self) {
        rp1_rt::send_event();
    }
    fn install(&mut self, held: u32, clear_channel: bool) {
        // SAFETY: proc1, once per start, line disabled (startup disabled every line). Proc0
        // quiesced the endpoint and no longer serves or touches the channel when proc1 serves.
        unsafe {
            if clear_channel {
                irq::install::<Proc1Line>(held);
            } else {
                irq::install_keeping_channel::<Proc1Line>(held);
            }
        }
    }
}

// Each core uses its declared wait timer.
impl HandshakeClock for timer::WaitTimer {
    fn now(&mut self) -> u64 {
        timer::Timer::new().now().ticks()
    }
    fn wait_until<T>(
        &mut self,
        end: u64,
        mut probe: impl FnMut() -> Option<T>,
    ) -> Result<Option<(T, u64)>, timer::Error> {
        let observed = || probe().map(|value| (value, timer::Timer::new().now().ticks()));
        match timer::WaitTimer::wait_until(self, timer::Instant::from_ticks(end), observed) {
            Ok(value) => Ok(Some(value)),
            Err(timer::Error::Timeout) => Ok(None),
            Err(error) => Err(error),
        }
    }
    fn poll_until<T>(&mut self, end: u64, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
        loop {
            if let Some(value) = probe() {
                return Some(value);
            }
            if self.now() >= end {
                return None;
            }
        }
    }
    fn alarm_forced(&mut self) -> bool {
        self.forced()
    }
}

/// The body of proc1's IO_BANK1 line when proc1 serves. Only the code generated from a
/// declaration that names proc1 calls it, from `__rp1_scmi_proc1_server`, which the generated
/// linker script binds to the line.
///
/// # Safety
/// Only as that vector, after proc1's start installed the server.
#[doc(hidden)]
pub unsafe fn proc1_server() {
    let state = unsafe { &mut *(&raw mut STATE).cast::<State>() };
    irq::handle::<Proc1Line>(
        &mut state.server,
        &mut state.counters,
        &mut irq::Mmio,
        &mut super::event::RelayForce,
    );
}

#[cfg(test)]
mod tests;
