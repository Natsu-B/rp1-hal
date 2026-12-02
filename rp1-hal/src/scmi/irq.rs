//! The SCMI server on its line: proc0's IRQ57, or with `unstable-scmi-proc1` proc1's IO_BANK1
//! line ([`super::proc1`]). Init finishes writing the handler's DSRAM state and published state
//! word before ISER. Only the server's handler writes them after ISER (rule E1).
//!
//! IRQ53, control and device IRQs can preempt the server.

use super::{
    CHANNEL, ClockHardware, Event, HOST_EVENTS_SET, ProcEvents, RP1_CLOCKS, Registers, Rp1Clocks,
    SHMEM, Served, Server, Transport,
};
use core::{
    mem::MaybeUninit,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};
use rp1_proto::status::{PLAT_SCMI_QUARANTINED as QUARANTINED, PLAT_SCMI_SERVING as SERVING};

/// A server's NVIC line, on the core that serves.
pub(crate) trait Line {
    const IRQ: usize;
    const BIT: u32 = 1 << (Self::IRQ % 32);
    const ISER: usize = 0xe000_e100 + (Self::IRQ / 32) * 4;
    const ICER: usize = Self::ISER + 0x80;
    const ISPR: usize = Self::ISER + 0x100;
    const ICPR: usize = Self::ISER + 0x180;
    const IPR: usize = 0xe000_e400 + Self::IRQ;
    /// The relay that forces this line quarantined itself. Read before each publish.
    fn relay_quarantined(_io: &mut impl Io) -> bool {
        false
    }
}

/// proc0's IRQ57, where Linux's mailbox event arrives: the server, or the relay.
pub(crate) struct Proc0Line;

impl Line for Proc0Line {
    const IRQ: usize = rp1_rt::pac::Interrupt::PROC_MISC as usize;
}

#[cfg(test)]
const IRQ_BIT: u32 = Proc0Line::BIT;
#[cfg(test)]
const ISER: usize = Proc0Line::ISER;
#[cfg(test)]
const ICER: usize = Proc0Line::ICER;
#[cfg(test)]
const ISPR: usize = Proc0Line::ISPR;
#[cfg(test)]
const ICPR: usize = Proc0Line::ICPR;
#[cfg(test)]
const IPR: usize = Proc0Line::IPR;
const PROC_GATE: usize = 0xf800_0008;
const PRIORITY: u8 = rp1_rt::interrupt::priority::encode(rp1_rt::interrupt::priority::SCMI);
const MAX_EMPTY_STREAK: u8 = 16;
const STATUS_WORD: usize = rp1_proto::LINK_START as usize + rp1_proto::status::PLAT_SCMI;

/// The SCMI server state published by the serving core, readable on either core.
pub use rp1_proto::status::ScmiState;

// Both cores can read the word. Plain atomic loads and stores need no shared-SRAM RMW.
fn status_word() -> &'static AtomicU32 {
    unsafe { AtomicU32::from_ptr(STATUS_WORD as *mut u32) }
}

/// Read the published SCMI state.
pub fn scmi_state() -> ScmiState {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    let word = status_word().load(Relaxed);
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    let word = 0;
    ScmiState::from_word(word)
}

/// A snapshot of the server's diagnostics on the core that serves.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScmiStats {
    pub requests: u32,
    pub duplicates: u32,
    pub spurious57: u32,
}

#[derive(Default)]
pub(crate) struct Counters {
    pub(crate) stats: ScmiStats,
    streak: u8,
}

pub(crate) trait Io: Registers {
    /// Writes the priority byte at `ipr`.
    fn set_priority(&mut self, ipr: usize, value: u8);
    fn publish(&mut self, word: u32);
    fn barrier(&mut self);
    /// The relay's state word (`relay::RELAY_STATE`), in shared SRAM.
    #[cfg_attr(not(feature = "unstable-scmi-proc1"), allow(dead_code))]
    fn relay_state(&mut self) -> u32;
    /// Publishes the relay's quarantine in its state word and completes the store.
    #[cfg_attr(not(feature = "unstable-scmi-proc1"), allow(dead_code))]
    fn quarantine_relay(&mut self);
}

/// The channel's shared memory and doorbells, with `E` as the request event.
struct Mailbox<'a, R, E> {
    io: &'a mut R,
    event: &'a mut E,
}

impl<R: Io, E: Event> Transport for Mailbox<'_, R, E> {
    fn take_event(&mut self) -> bool {
        self.event.take(self.io)
    }
    fn read(&mut self, word: usize) -> u32 {
        self.io.read(SHMEM + 4 * word)
    }
    fn write(&mut self, word: usize, value: u32) {
        self.io.write(SHMEM + 4 * word, value);
    }
    fn barrier(&mut self) {
        self.io.barrier();
    }
    fn notify(&mut self) {
        self.io.write(HOST_EVENTS_SET, CHANNEL);
        self.io.barrier();
    }
}

pub(crate) fn pend_if_event<L: Line>(io: &mut impl Io, event: &mut impl Event) {
    if event.pending(io) {
        io.write(L::ISPR, L::BIT);
    }
}

/// proc0's server: publishes Serving with zero requests, then opens IRQ57.
#[cfg_attr(feature = "unstable-scmi-proc1", allow(dead_code))]
pub(crate) fn enable(io: &mut impl Io) {
    io.publish(SERVING);
    io.barrier();
    open_irq57(io);
}

/// Opens proc0's gate and IRQ57 at the SCMI priority, then takes a request already in the
/// mailbox: the server's or the relay's last step.
pub(crate) fn open_irq57(io: &mut impl Io) {
    let gate = io.read(PROC_GATE);
    io.write(PROC_GATE, gate | 1);
    // Drain the posted gate write before arming the NVIC line.
    let _ = io.read(PROC_GATE);
    arm::<Proc0Line>(io);
    // The event bit survives a closed gate or an IRQ pending bit cleared by ICPR.
    pend_if_event::<Proc0Line>(io, &mut ProcEvents);
}

/// proc1's server: publishes Serving with zero requests, then enables its line `L`.
#[cfg(any(test, feature = "unstable-scmi-proc1"))]
#[cfg_attr(
    all(feature = "unstable-scmi-proc1", not(feature = "test-hooks")),
    allow(dead_code)
)]
pub(crate) fn publish_and_arm<L: Line>(io: &mut impl Io) {
    io.publish(SERVING);
    io.barrier();
    arm::<L>(io);
}

/// The line at the SCMI priority, its stale pending bit cleared, enabled.
pub(crate) fn arm<L: Line>(io: &mut impl Io) {
    io.set_priority(L::IPR, PRIORITY);
    io.write(L::ICPR, L::BIT);
    io.write(L::ISER, L::BIT);
}

pub(crate) fn handle<L: Line>(
    server: &mut Server<'_, impl ClockHardware>,
    c: &mut Counters,
    io: &mut impl Io,
    event: &mut impl Event,
) {
    let served = super::serve(server, &mut Mailbox { io, event });
    match served {
        Served::Request => {
            c.stats.requests = c.stats.requests.saturating_add(1);
            c.streak = 0;
        }
        Served::Duplicate => {
            c.stats.duplicates = c.stats.duplicates.saturating_add(1);
            c.streak = 0;
        }
        Served::NoEvent => {
            c.stats.spurious57 = c.stats.spurious57.saturating_add(1);
            c.streak += 1;
        }
    }
    // proc1's server also stops when the relay that feeds it stopped (design §3.3).
    if c.streak >= MAX_EMPTY_STREAK || L::relay_quarantined(io) {
        io.write(L::ICER, L::BIT);
        io.publish(QUARANTINED);
        io.barrier();
        return;
    }
    let requests = c.stats.requests.min(u16::MAX.into());
    io.publish(SERVING | (requests << 16));
    // A request posted after FREE can arrive before exception return without another IRQ entry.
    pend_if_event::<L>(io, event);
}

pub(crate) struct State {
    server: Server<'static, Rp1Clocks>,
    counters: Counters,
}

// The serving core's DSRAM. Init writes it before ISER, then the server's handler owns it.
// Thread readers on that core mask interrupts while copying the stats. Resident only when
// proc1 serves: in proc0's server its own section takes it out of LLVM's global merging at
// opt-level "z" and changes IRQ57's code (R2a).
#[cfg_attr(feature = "unstable-scmi-proc1", rp1_rt::resident)]
static mut STATE: MaybeUninit<State> = MaybeUninit::uninit();

pub(crate) struct Mmio;

impl Registers for Mmio {
    fn read(&mut self, address: usize) -> u32 {
        super::read(address)
    }
    fn write(&mut self, address: usize, value: u32) {
        crate::write_relaxed(address, value);
    }
}

impl Io for Mmio {
    fn set_priority(&mut self, ipr: usize, value: u8) {
        unsafe { (ipr as *mut u8).write_volatile(value) }
    }
    fn publish(&mut self, word: u32) {
        status_word().store(word, Relaxed);
    }
    fn barrier(&mut self) {
        rp1_proto::barrier();
    }
    fn relay_state(&mut self) -> u32 {
        #[cfg(any(test, feature = "unstable-scmi-proc1"))]
        return super::relay::RELAY_STATE.load();
        #[cfg(not(any(test, feature = "unstable-scmi-proc1")))]
        0
    }
    fn quarantine_relay(&mut self) {
        #[cfg(any(test, feature = "unstable-scmi-proc1"))]
        super::relay::RELAY_STATE.store(super::relay::QUARANTINED);
        rp1_proto::barrier();
    }
}

#[cfg_attr(
    all(feature = "unstable-scmi-proc1", not(feature = "test-hooks")),
    allow(dead_code)
)]
fn prepare_server<H: ClockHardware>(io: &mut impl Io, clocks: H, held: u32) -> Server<'static, H> {
    super::reset_channel(&mut Mailbox {
        io,
        event: &mut ProcEvents,
    });
    Server::new(RP1_CLOCKS, clocks).holding(held)
}

/// # Safety
/// Call once on the serving core with clock authority and the server's line disabled. The
/// server must have exclusive use of mailbox channel 0, its shared memory, and the
/// Linux-owned clock generators on RP1.
#[cfg_attr(
    all(feature = "unstable-scmi-proc1", not(feature = "test-hooks")),
    allow(dead_code)
)]
pub(crate) unsafe fn install(held: u32) {
    let state = State {
        server: prepare_server(&mut Mmio, Rp1Clocks { _private: () }, held),
        counters: Counters::default(),
    };
    unsafe { (&raw mut STATE).write(MaybeUninit::new(state)) };
}

/// [`install`] without clearing the channel, for a start in an epoch whose server already
/// served: a request in flight stays where it is.
///
/// # Safety
/// As [`install`].
#[cfg_attr(not(feature = "unstable-scmi-proc1"), allow(dead_code))]
#[cfg(any(test, feature = "unstable-scmi-proc1"))]
#[cfg_attr(
    all(feature = "unstable-scmi-proc1", not(feature = "test-hooks")),
    allow(dead_code)
)]
pub(crate) unsafe fn install_keeping_channel(held: u32) {
    let state = State {
        server: Server::new(RP1_CLOCKS, Rp1Clocks { _private: () }).holding(held),
        counters: Counters::default(),
    };
    unsafe { (&raw mut STATE).write(MaybeUninit::new(state)) };
}

/// Runs `f` with the server's (or relay's) line `L` of this core masked.
pub(crate) fn defer<L: Line, T>(f: impl FnOnce() -> T) -> T {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    return defer_with::<L, T, _>(&mut Mmio, f);
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    f()
}

#[cfg(any(test, all(target_arch = "arm", target_os = "none")))]
fn defer_with<L: Line, T, R: Io>(io: &mut R, f: impl FnOnce() -> T) -> T {
    struct Restore<'a, L: Line, R: Io>(&'a mut R, core::marker::PhantomData<L>);
    impl<L: Line, R: Io> Drop for Restore<'_, L, R> {
        fn drop(&mut self) {
            self.0.write(L::ISER, L::BIT);
            self.0.barrier();
        }
    }

    // The handler can quarantine itself. Sample ISER and mask delivery as one operation
    // with respect to that handler, leaving pending requests latched.
    let _restore = rp1_rt::interrupt::__with_scmi_masked(|| {
        if io.read(L::ISER) & L::BIT == 0 {
            return None;
        }
        io.write(L::ICER, L::BIT);
        io.barrier();
        Some(Restore::<L, R>(io, core::marker::PhantomData))
    });
    f()
}

pub(crate) fn stats() -> ScmiStats {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    let stats = rp1_rt::interrupt::__with_scmi_masked(|| {
        // The core's Scmi handle guarantees install ran. The server's line is masked here.
        unsafe { (*(&raw const STATE).cast::<State>()).counters.stats }
    });
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    let stats = ScmiStats::default();
    stats
}

// Platform handler: bypasses #[interrupt], which reserves this line. With
// `unstable-scmi-proc1` proc0's IRQ57 is the relay ([`super::relay`]).
#[cfg(not(feature = "unstable-scmi-proc1"))]
#[unsafe(export_name = "__rp1_p0_PROC_MISC")]
#[rp1_rt::resident]
unsafe extern "C" fn proc_misc_handler() {
    let state = unsafe { &mut *(&raw mut STATE).cast::<State>() };
    handle::<Proc0Line>(
        &mut state.server,
        &mut state.counters,
        &mut Mmio,
        &mut ProcEvents,
    );
}

// proc1's server, on the line proc0's relay forces. Its own name keeps proc0's vector table and
// the default images unchanged.
#[cfg(feature = "unstable-scmi-proc1")]
#[unsafe(export_name = "__rp1_p1_IO_BANK1")]
#[rp1_rt::resident]
unsafe extern "C" fn io_bank1_handler() {
    let state = unsafe { &mut *(&raw mut STATE).cast::<State>() };
    handle::<super::proc1::Proc1Line>(
        &mut state.server,
        &mut state.counters,
        &mut Mmio,
        &mut super::event::RelayForce,
    );
}

#[cfg(test)]
mod tests;
