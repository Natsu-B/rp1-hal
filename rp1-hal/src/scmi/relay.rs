//! proc0's relay (lab feature `unstable-scmi-proc1`): IRQ57 takes Linux's mailbox event and
//! forces IO_BANK1 `PROC1_INTF` bit 0, which only proc1 has enabled, so that proc1's server
//! answers (relay A of the PR 2 design; the R2-0 probe showed the bank-1 force reaching proc1's
//! line 1 on 2 of 2 cold boots).
//!
//! The relay never touches the channel, the clocks or `PLAT_SCMI`. Its state on proc0 is the
//! relay count and the empty-entry streak; after 16 entries in a row without an event it masks
//! IRQ57, publishes [`RelayState::Quarantined`] in shared SRAM, and forces proc1 once so that
//! proc1's server publishes the quarantine at its next entry.
//!
//! Why no request is lost or doubled: Linux sends request N+1 only after it saw FREE for N, and
//! proc1 acknowledges the force before it reads the channel, so a force set after the
//! acknowledgement enters again and a force set before it belongs to a request already in the
//! channel. The force is a level, so forces merge and are not lost; a ring with FREE set is a
//! duplicate. The host model in the tests below checks these interleavings.
use super::{CHANNEL, PROC_EVENTS, PROC_EVENTS_CLR, ProcEvents, irq};
use core::sync::atomic::{AtomicU32, Ordering};
use irq::{Io, Line, Proc0Line};

/// IO_BANK1 (regdb `io-bank1.toml`), proc1's interrupt words. The bank-1 `PROC1_*` fields are
/// inherited from bank 0 in the PAC; the probe read and wrote them on hardware.
const BANK1: usize = 0x400d_4000;
#[cfg_attr(
    all(feature = "unstable-scmi-proc1", not(feature = "test-hooks")),
    allow(dead_code)
)]
pub(crate) const PROC1_INTE: usize = BANK1 + 0x110;
pub(crate) const PROC1_INTF: usize = BANK1 + 0x114;
#[cfg_attr(
    all(feature = "unstable-scmi-proc1", not(feature = "test-hooks")),
    allow(dead_code)
)]
pub(crate) const PROC1_INTS: usize = BANK1 + 0x118;
/// The SET and CLR aliases of `PROC1_INTF`: no read-modify-write of a shared register.
pub(crate) const FORCE_SET: usize = PROC1_INTF + 0x2000;
pub(crate) const FORCE_CLR: usize = PROC1_INTF + 0x3000;
pub(crate) const FORCE_BIT: u32 = 1 << 0;
const MAX_EMPTY_STREAK: u8 = 16;

/// A word in shared SRAM that one core writes and the other reads, with plain loads and stores
/// (no exclusive access touches shared SRAM).
pub(crate) struct Word(AtomicU32);

// Loads and stores only.
unsafe impl rp1_proto::SharedSafe for Word {}

impl Word {
    pub(crate) const fn new() -> Self {
        Self(AtomicU32::new(0))
    }
    pub(crate) fn load(&self) -> u32 {
        self.0.load(Ordering::Acquire)
    }
    pub(crate) fn store(&self, value: u32) {
        self.0.store(value, Ordering::Release);
    }
}

/// [`RELAY_STATE`] once the relay quarantined itself. Zero (image load) is relaying.
pub(crate) const QUARANTINED: u32 = 0x5251_0001;

/// The relay's state for proc1, written by proc0's relay only; RP1-internal, not ABI.
#[rp1_rt::resident(shared)]
pub(crate) static RELAY_STATE: Word = Word::new();

/// What [`crate::scmi::ScmiRelay::state`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayState {
    Relaying,
    /// 16 IRQ57 entries in a row found no request: IRQ57 is masked until reload.
    Quarantined,
}

/// The relay's proc0 DSRAM state, one word: the empty-entry streak in bits 7:0 and the relay
/// count above it (wrapping at 2^24), so the hot path keeps both with one load and one store.
/// Start writes nothing here: zero at startup is the start.
#[derive(Default)]
pub(crate) struct Relay {
    word: u32,
}

const STREAK: u32 = 0xff;
const ONE_RELAY: u32 = 1 << 8;

impl Relay {
    pub(crate) const fn relays(&self) -> u32 {
        self.word >> 8
    }
    pub(crate) const fn streak(&self) -> u32 {
        self.word & STREAK
    }
}

#[cfg_attr(not(feature = "unstable-scmi-proc1"), allow(dead_code))]
#[rp1_rt::resident]
static mut RELAY: Relay = Relay { word: 0 };

/// One IRQ57 entry: relay the request in the mailbox, if there is one.
#[inline(always)]
pub(crate) fn relay(io: &mut impl Io, r: &mut Relay) {
    if io.read(PROC_EVENTS) & CHANNEL == 0 {
        empty(io, r);
        return;
    }
    // Both posted. HYP (unverified): the read of the force drains them before the mailbox is
    // read again and before exception return, so a clear still in flight does not pend an
    // empty entry. No property of the host model needs it (removing it loses or doubles no
    // request); the hardware run prints the empty entries, from which R2d decides.
    io.write(PROC_EVENTS_CLR, CHANNEL);
    io.write(FORCE_SET, FORCE_BIT);
    let _ = io.read(PROC1_INTF);
    // Count the relay and end the empty streak.
    r.word = (r.word & !STREAK).wrapping_add(ONE_RELAY);
    // A ring that came after the clear: another entry relays it.
    irq::pend_if_event::<Proc0Line>(io, &mut ProcEvents);
}

/// An entry without a request. The 16th in a row masks IRQ57 and forces proc1 once, after the
/// quarantine is in shared SRAM, so that proc1 enters and publishes it. Out of line in shared
/// SRAM: only the hot path costs the ISRAM that both cores load.
#[rp1_rt::resident]
#[inline(never)]
fn empty(io: &mut impl Io, r: &mut Relay) {
    // The streak stops at 16: IRQ57 is masked then.
    let streak = r.streak() + 1;
    r.word = r.word & !STREAK | streak;
    if streak < u32::from(MAX_EMPTY_STREAK) {
        return;
    }
    io.write(Proc0Line::ICER, Proc0Line::BIT);
    io.quarantine_relay();
    io.write(FORCE_SET, FORCE_BIT);
    let _ = io.read(PROC1_INTF);
}

#[cfg_attr(not(feature = "unstable-scmi-proc1"), allow(dead_code))]
/// Step 9 of `start` when proc1 serves: IRQ57 opens as the relay. Nothing is published.
pub(crate) fn enable(io: &mut impl Io) {
    irq::open_irq57(io);
}

#[cfg_attr(not(feature = "unstable-scmi-proc1"), allow(dead_code))]
pub(crate) fn relays() -> u32 {
    // IRQ57 is masked here; only the relay writes the count.
    rp1_rt::interrupt::__with_scmi_masked(|| unsafe { (*core::ptr::addr_of!(RELAY)).relays() })
}

#[cfg_attr(not(feature = "unstable-scmi-proc1"), allow(dead_code))]
pub(crate) fn state() -> RelayState {
    match RELAY_STATE.load() {
        QUARANTINED => RelayState::Quarantined,
        _ => RelayState::Relaying,
    }
}

// Platform handler on proc0's IRQ57 when proc1 serves: in ISRAM, which both cores load.
#[cfg(feature = "unstable-scmi-proc1")]
#[unsafe(export_name = "__rp1_p0_PROC_MISC")]
#[rp1_rt::resident(isram)]
unsafe extern "C" fn relay_handler() {
    relay(&mut irq::Mmio, unsafe {
        &mut *core::ptr::addr_of_mut!(RELAY)
    });
}

#[cfg(test)]
mod tests;
