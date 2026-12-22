//! The core's SysTick as a periodic interrupt on clk_sys.
//!
//! Each core has its own SysTick. A core that declares `systick = true` receives
//! `p.systick` and handles the exception with `#[interrupt(procN)] fn SysTick()`; the build
//! fails when that handler is missing. The exception runs at priority 2 on both cores
//! (SHPR3, set by rp1-rt at reset), with the highest control interrupts.
//!
//! The deadline waits and the periods of a core use its `wait_timer` alarm; SysTick is the
//! core's other periodic source, for work that must not take an alarm (design §4.6).
//!
//! ```no_run
//! # mod rp1 { pub mod __irq_proc1 { pub trait Handler {} pub trait Declared {} pub enum SysTick {} impl Declared for SysTick {} } }
//! use rp1_hal::{clocks::Clocks, fugit::ExtU32, systick::SysTick};
//!
//! fn every_millisecond(systick: &mut SysTick<1>, clocks: &Clocks) {
//!     systick.start(clocks, 1.millis()).unwrap();
//! }
//!
//! #[rp1_rt::interrupt(proc1)]
//! fn SysTick() {
//!     // The exception has no flag to clear.
//! }
//! # fn main() {}
//! ```
use crate::clocks::Clocks;
use fugit::MicrosDurationU32;

/// SYST_CSR, SYST_RVR and SYST_CVR of the core that accesses them.
const CSR: usize = 0xe000_e010;
const RVR: usize = 0xe000_e014;
const CVR: usize = 0xe000_e018;
const ICSR: usize = 0xe000_ed04;
const PENDSTCLR: u32 = 1 << 25;
/// ENABLE, TICKINT and CLKSOURCE = the core clock (clk_sys).
const CSR_RUN: u32 = 0b111;
/// The counter is 24 bits wide and counts RELOAD + 1 cycles per period.
const MAX_CYCLES: u64 = 1 << 24;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Error {
    /// The period is not a whole number of clk_sys cycles from 2 to 2^24
    /// (83.886 ms at 200 MHz).
    Period,
}

/// The SysTick of core `CORE`, generated for a core that declares `systick = true`.
/// It is not `Send`: the registers belong to the core that accesses them.
pub struct SysTick<const CORE: u8> {
    _core: core::marker::PhantomData<*mut ()>,
}

impl<const CORE: u8> SysTick<CORE> {
    /// # Safety
    /// Generated code only, once per declared core.
    #[doc(hidden)]
    pub const unsafe fn __new() -> Self {
        Self {
            _core: core::marker::PhantomData,
        }
    }

    /// Start a full `period` of clk_sys before the first new interrupt. A restart discards
    /// any pending SysTick exception from the old period. On error SysTick is left as it was.
    pub fn start(&mut self, clocks: &Clocks, period: MicrosDurationU32) -> Result<(), Error> {
        start_at(clocks.sys().raw(), period)
    }

    /// Stop the counter and its exception. An exception already pending still runs once.
    pub fn stop(&mut self) {
        crate::write(CSR, 0);
    }
}

/// [`SysTick::start`] on the calling core, with clk_sys at `sys_hz`.
#[inline(always)]
pub(crate) fn start_at(sys_hz: u32, period: MicrosDurationU32) -> Result<(), Error> {
    let reload = reload(sys_hz, period)?;
    rp1_rt::interrupt::__primask_free(|| {
        crate::write(CSR, 0);
        crate::write_relaxed(ICSR, PENDSTCLR);
        crate::write_relaxed(RVR, reload);
        // Any write clears the counter and COUNTFLAG, so the first period is a whole one.
        crate::write_relaxed(CVR, 0);
        crate::write(CSR, CSR_RUN);
        #[cfg(all(target_arch = "arm", target_os = "none"))]
        unsafe {
            core::arch::asm!("isb sy", options(nostack, preserves_flags));
        }
    });
    Ok(())
}

/// RELOAD for `period` at `sys_hz`: whole cycles only, so the period is exact.
fn reload(sys_hz: u32, period: MicrosDurationU32) -> Result<u32, Error> {
    let cycles = u64::from(sys_hz) * u64::from(period.ticks());
    if cycles % 1_000_000 != 0 {
        return Err(Error::Period);
    }
    match cycles / 1_000_000 {
        cycles @ 2..=MAX_CYCLES => Ok(cycles as u32 - 1),
        _ => Err(Error::Period),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_mmio::{Trace, record};
    use fugit::ExtU32;

    #[test]
    fn reload_is_exact_and_within_24_bits() {
        assert_eq!(reload(200_000_000, 1.millis()), Ok(199_999));
        assert_eq!(reload(50_000_000, 1.micros()), Ok(49));
        // 2^24 cycles at 200 MHz is 83,886.08 µs: 83,886 µs is the longest whole period.
        assert_eq!(reload(200_000_000, 83_886.micros()), Ok(16_777_199));
        assert_eq!(reload(200_000_000, 83_887.micros()), Err(Error::Period));
        assert_eq!(reload(200_000_000, 0.micros()), Err(Error::Period));
        // One cycle would be RELOAD 0, which stops the counter.
        assert_eq!(reload(1_000_000, 1.micros()), Err(Error::Period));
        // 1 µs at 48.000001 MHz is not a whole number of cycles.
        assert_eq!(reload(48_000_001, 1.micros()), Err(Error::Period));
    }

    #[test]
    fn start_discards_the_previous_period_before_restarting() {
        let clocks = Clocks::for_test(200_000_000, 100_000_000);
        let mut systick = unsafe { SysTick::<0>::__new() };
        let mut pending = Trace::default();
        pending.registers.insert(CSR, CSR_RUN);
        pending.registers.insert(ICSR, 1 << 26);
        let trace = record(pending, || {
            systick.start(&clocks, 10.millis()).unwrap();
            assert_eq!(crate::read(ICSR) & (1 << 26), 0);
            systick.stop();
        });
        assert_eq!(
            trace.writes,
            [
                (CSR, 0),
                (0xe000_ed04, 1 << 25),
                (RVR, 1_999_999),
                (CVR, 0),
                (CSR, 0b111),
                (CSR, 0)
            ]
        );
        let trace = record(Trace::default(), || {
            assert_eq!(systick.start(&clocks, 100.millis()), Err(Error::Period));
        });
        assert!(trace.writes.is_empty());
    }
}
