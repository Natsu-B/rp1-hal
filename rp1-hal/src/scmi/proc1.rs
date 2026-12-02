//! The SCMI server on proc1, when the declaration names it (`services.scmi.core = "proc1"`),
//! and the start handshake with proc0. proc1 serves on IO_BANK1's line, which proc0's relay
//! forces ([`super::relay`]).
//!
//! Start order (design §6.2): proc0's `prepare` quiesces the endpoint, publishes the held clocks
//! and then [`Handshake::quiesced`] = the boot epoch. proc1 waits in WFE for it, or for
//! [`Handshake::failed`] = the epoch, which proc0 publishes when its `prepare` fails, when it
//! parks on a panic or fault before the quiesce, or when its `start` stops waiting for proc1:
//! then proc1 does not serve. On a cold start (`ready` is not this epoch) proc1 checks the line
//! (§3.4), clears the channel, installs the server, enables its line and publishes `ready` =
//! epoch; or it publishes `refused` = epoch with the reason and leaves the line disabled.
//! proc0's `start` waits for either with its wait timer (10 ms from the entry into `start`)
//! before it lets the link up.
//!
//! A start in an epoch that already published `ready` (only a reload of proc1 while Linux runs
//! could do it; reload is not implemented) keeps the channel as it is but installs the server
//! again with zero votes and counters and publishes Serving with zero requests (handover M4).
//!
//! The generated code of the declaration calls the start before proc1's `main`
//! (`Scmi::<Proc1>::__start` in `Proc1Resources::new`).
use super::{
    irq::{self, Io, Line, Priority, State},
    relay::{FORCE_BIT, FORCE_CLR, PROC1_INTE, PROC1_INTF, PROC1_INTS, QUARANTINED, Word},
};
use crate::platform::ScmiNotReady;
use core::mem::MaybeUninit;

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

/// The start words of proc0 and proc1. `.shared`, zero at image load, RP1-internal (not ABI).
/// Each word has one writer, named on it.
pub(crate) struct Handshake {
    /// proc0: the clocks RP1 holds ([`super::Server::holding`]), before `quiesced`.
    held: Word,
    /// proc0: the boot epoch once the endpoint is quiesced (end of `prepare`).
    quiesced: Word,
    /// proc1: the epoch once the server is installed and its line enabled.
    ready: Word,
    /// proc1: `PROC1_INTE`, `PROC1_INTF`, `PROC1_INTS` of a refused start, before `refused`.
    busy: [Word; 3],
    /// proc1: the epoch when it refused to start.
    refused: Word,
    /// proc0: the epoch when its `prepare` failed or its `start` stopped waiting for proc1.
    failed: Word,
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
            ready: Word::new(),
            busy: [Word::new(), Word::new(), Word::new()],
            refused: Word::new(),
            failed: Word::new(),
        }
    }
}

/// What proc1's start uses besides the registers: the start words, the epoch, events and the
/// server state. Separate so the host tests can run the start against a fake.
pub(crate) trait Proc1Io: Io {
    fn epoch(&mut self) -> u32;
    fn quiesced(&mut self) -> u32;
    fn failed(&mut self) -> u32;
    fn held(&mut self) -> u32;
    fn ready(&mut self) -> u32;
    fn set_ready(&mut self, epoch: u32);
    /// Writes the line's words and then `refused` = `epoch`.
    fn refuse(&mut self, epoch: u32, busy: [u32; 3]);
    fn send_event(&mut self);
    fn wait_for_event(&mut self);
    /// Writes the server state: with `clear_channel` the channel is cleared first.
    fn install(&mut self, held: u32, clear_channel: bool);
}

/// How proc1's server started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Start {
    Cold,
    /// The epoch's server had already started: the channel was left as it was.
    Again,
}

/// proc1's start at `priority`. Returns once the server serves, with the refusal it published,
/// or with [`ScmiNotReady::Platform`] once proc0 published that it gave up: each wait in WFE
/// ends with an event from proc0 (handover M6).
pub(crate) fn start(io: &mut impl Proc1Io, priority: Priority) -> Result<Start, ScmiNotReady> {
    let epoch = io.epoch();
    // `failed` first: proc0 publishes it after `quiesced` when its start stops waiting.
    loop {
        if io.failed() == epoch {
            return Err(ScmiNotReady::Platform);
        }
        if io.quiesced() == epoch {
            break;
        }
        io.wait_for_event();
    }
    let held = io.held();
    if io.ready() == epoch {
        io.install(held, false);
        irq::publish_and_arm::<Proc1Line>(io, priority);
        return Ok(Start::Again);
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
        io.refuse(epoch, [inte, intf, ints]);
        io.send_event();
        return Err(ScmiNotReady::RelayLineBusy { inte, intf, ints });
    }
    io.install(held, true);
    irq::publish_and_arm::<Proc1Line>(io, priority);
    io.set_ready(epoch);
    io.send_event();
    Ok(Start::Cold)
}

/// proc0, at the end of `prepare`: the held clocks, then `quiesced` = `epoch`, then an event.
pub(crate) fn publish_quiesced(h: &Handshake, epoch: u32, held: u32) {
    h.held.store(held);
    h.quiesced.store(epoch);
    rp1_rt::send_event();
}

/// proc0, when its `prepare` failed or its `start` stopped waiting for proc1: `failed` =
/// `epoch`, then an event, so that a proc1 waiting for the quiesce does not wait without end.
pub(crate) fn publish_failed(h: &Handshake, epoch: u32) {
    h.failed.store(epoch);
    rp1_rt::send_event();
}

/// proc0, when it parks on a panic or a fault (the generated `__rp1_scmi_park`): a `prepare`
/// that had not published `quiesced` for `epoch` never will, so `failed` = `epoch` and an event.
/// After the quiesce proc1 does not wait for proc0 any more, and nothing is published.
pub(crate) fn publish_parked(h: &Handshake, epoch: u32) {
    if h.quiesced.load() != epoch {
        publish_failed(h, epoch);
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

/// proc0's probe in `start`: `Some` once proc1 published `ready` or `refused` for `epoch`.
pub(crate) fn readiness(h: &Handshake, epoch: u32) -> Option<Result<(), ScmiNotReady>> {
    if h.ready.load() == epoch {
        return Some(Ok(()));
    }
    if h.refused.load() != epoch {
        return None;
    }
    let [inte, intf, ints] = h.busy.each_ref().map(Word::load);
    Some(Err(ScmiNotReady::RelayLineBusy { inte, intf, ints }))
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
    fn quiesced(&mut self) -> u32 {
        HANDSHAKE.quiesced.load()
    }
    fn failed(&mut self) -> u32 {
        HANDSHAKE.failed.load()
    }
    fn held(&mut self) -> u32 {
        HANDSHAKE.held.load()
    }
    fn ready(&mut self) -> u32 {
        HANDSHAKE.ready.load()
    }
    fn set_ready(&mut self, epoch: u32) {
        HANDSHAKE.ready.store(epoch);
    }
    fn refuse(&mut self, epoch: u32, busy: [u32; 3]) {
        for (word, value) in HANDSHAKE.busy.iter().zip(busy) {
            word.store(value);
        }
        HANDSHAKE.refused.store(epoch);
    }
    fn send_event(&mut self) {
        rp1_rt::send_event();
    }
    fn wait_for_event(&mut self) {
        rp1_rt::wait_for_event();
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
