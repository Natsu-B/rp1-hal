//! The lab's seam into the monitor (`test-hooks`; products never enable it).
//!
//! A lab image routes its generated SysTick handlers through its own code, which measures around
//! [`__monitor_tick`](super::__monitor_tick) / [`__backstop_tick`](super::__backstop_tick) and
//! calls [`monitor_tick`] for the monitor: the same tick, with a [`Probe`] told of every gate
//! access. Everything the lab measures or injects lives in the lab crate.
use super::{
    Hw, Table,
    io::{self, Monitor},
};
use rp1_proto::safety::{gate, lease};

/// What the monitor's gate accesses tell a lab probe; each call is inlined into the tick.
pub trait Probe {
    /// After each access of `gate::Io` (word, register, barrier).
    fn accessed(&mut self);
    /// After a register store, before its [`Self::accessed`].
    fn stored(&mut self, addr: u32, value: u32);
    /// After PRIMASK was set (the monitor masks only in a release).
    fn masked(&mut self);
    /// Before PRIMASK is restored.
    fn unmasking(&mut self);
    /// After the load of `LEASE` (only with a lease).
    #[inline(always)]
    fn lease(&mut self, _word: u32) {}
}

/// The monitor's gate access with `probe` told of each access.
struct Probed<'p, P> {
    hw: Hw<Monitor<'static>>,
    probe: &'p mut P,
}

impl<P: Probe> gate::Io for Probed<'_, P> {
    #[inline(always)]
    fn load(&mut self, word: gate::Word) -> u32 {
        let value = self.hw.load(word);
        self.probe.accessed();
        value
    }
    #[inline(always)]
    fn store(&mut self, word: gate::Word, value: u32) {
        self.hw.store(word, value);
        self.probe.accessed();
    }
    #[inline(always)]
    fn write_reg(&mut self, addr: u32, value: u32) {
        self.hw.write_reg(addr, value);
        self.probe.stored(addr, value);
        self.probe.accessed();
    }
    #[inline(always)]
    fn read_reg(&mut self, addr: u32) -> u32 {
        let value = self.hw.read_reg(addr);
        self.probe.accessed();
        value
    }
    #[inline(always)]
    fn dsb(&mut self) {
        self.hw.dsb();
        self.probe.accessed();
    }
    #[inline(always)]
    fn mask(&mut self) -> bool {
        let was = self.hw.mask();
        self.probe.masked();
        was
    }
    #[inline(always)]
    fn unmask(&mut self, was: bool) {
        self.probe.unmasking();
        self.hw.unmask(was);
    }
}

impl<P: Probe> gate::MonitorIo for Probed<'_, P> {
    #[inline(always)]
    fn lease(&mut self) -> u32 {
        let word = self.hw.lease();
        self.probe.lease(word);
        word
    }
    #[inline(always)]
    fn publish(&mut self, word: lease::Word, value: u32) {
        self.hw.publish(word, value);
    }
    #[inline(always)]
    fn healthy(&mut self, states: [u32; 2]) -> bool {
        self.hw.healthy(states)
    }
}

/// [`__monitor_tick`](super::__monitor_tick) with `probe` told of each gate access.
///
/// # Safety
/// As [`__monitor_tick`](super::__monitor_tick): only the monitor core's SysTick, after
/// [`__start_monitor`](super::__start_monitor), with the image's table.
#[inline(always)]
pub unsafe fn monitor_tick<const LEASE_US: u32>(table: &'static Table, probe: &mut impl Probe) {
    unsafe { super::monitor_tick::<LEASE_US, _>(table, |hw| Probed { hw, probe }) }
}

/// FORCE from the calling context, for measuring W.
///
/// # Safety
/// A lab image only, with its generated table.
#[inline(always)]
pub unsafe fn force(table: &'static Table) {
    gate::force(&mut Hw(()), &table.pins);
}

/// S, the period of the monitor and of the backstop, in µs.
#[inline(always)]
pub fn period_us(table: &Table) -> u32 {
    table.period_us
}

/// EN's row of the table.
#[inline(always)]
pub fn enable(table: &Table) -> gate::SafePin {
    table.pins.enable
}

/// TIMER µs, 64 bits: the monitor's own clock.
#[inline(always)]
pub fn now_us() -> u64 {
    io::now_us()
}
