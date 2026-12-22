#![no_std]
//! Two cores share code; ordinary statics have a private DSRAM copy on each core.
//!
//! Startup contract: each core installs its own vector table, disables all 64 NVIC
//! lines, clears pending IRQs, sets their priority to 4, marks itself running in the link
//! page's [`status`] words (proc0 first starts a new epoch). Before entering main, each
//! core sets AIRCR.PRIGROUP to 0 (all implemented priority bits select preemption
//! priority), sets CCR.STKALIGN for 8-byte exception stack alignment, and clears
//! BASEPRI and FAULTMASK. It sets the configurable faults to priority 1 and enables them
//! before clearing PRIMASK. Peripheral IRQs remain disabled until
//! explicitly enabled. Unhandled external IRQs mask themselves and update
//! [`interrupt::unhandled`].
//!
//! # Fault containment
//!
//! STATIC. IRQ53 has priority 0. MemManage, BusFault and UsageFault have priority 1.
//! When a context parks, the runtime promotes an enabled, inactive IRQ57 to
//! priority 1 so it can still service SCMI. A parked context that interrupted
//! an active IRQ57 leaves SCMI suspended until reload. When the declaration names proc1 as the
//! SCMI serving core (rp1-build `services.scmi`), proc1 serves on IO_BANK1's line and a parked
//! proc1 promotes that line as well; proc0's IRQ57 is then the relay to it, and a proc0 that
//! parks before its platform `prepare` finished tells the waiting proc1 so. The generated code
//! of the declaration does that part (`__rp1_scmi_park`).
//!
//! The default `default-panic-handler` feature installs the panic handler on bare-metal ARM.
//! It gives up this core's claim on the declared log, calls [`status::record_panic`], sets
//! BASEPRI to `0x40`, clears PRIMASK, and waits in a `wfi` loop. Any previously published
//! terminal record is preserved. To supply a custom handler (it records with
//! [`status::record_panic`] and ends in [`status::park`] or [`status::stop`], which give up the
//! log claim), set `default-features = false` for rp1-rt and keep `default-panic-handler` disabled
//! throughout the firmware's dependency graph. Select other features such as
//! `critical-section-single-core` explicitly as needed.
//!
//! | Context or fault | Outcome |
//! | --- | --- |
//! | proc0 thread or user ISR panic | The default panic handler parks the context with IRQ53 and an enabled, inactive IRQ57 eligible to run. |
//! | proc1 panic | The default panic handler attempts to record `Panicked` and parks proc1. proc0 can continue. |
//! | proc0 thread or user ISR with a configurable fault and a valid MSP frame | Records the stacked PC and CFSR and returns to a wait loop in the original context. BASEPRI masks user IRQs before exception return, leaving IRQ53 and an enabled, inactive IRQ57 eligible to run. |
//! | proc1 thread or user ISR with a configurable fault and a valid MSP frame | Records `Fault` for proc1 and parks it. proc0 can continue. |
//! | Stacking or unstacking error, INVPC, or a PSP frame | Terminal without frame access. Recording is best effort. IRQ53 may still run on proc0, while IRQ57 cannot preempt the priority-1 handler. A broken stack can lock up the core. |
//! | Imprecise BusFault taken in a containable context | Returns to the same wait loop. The saved CFSR includes IMPRECISERR. The stacked PC and parked context may differ from the cause. |
//! | Panic in IRQ57 or a configurable fault in IRQ57 at its normal priority 6 | The context parks. SCMI stops and IRQ53 remains eligible to run. |
//! | Fault in IRQ57 after it was promoted to priority 1 | Escalates to terminal HardFault because a configurable fault at priority 1 cannot preempt it. |
//! | Fault in IRQ53 or while PRIMASK is set or BASEPRI masks priority 1 (0x20), or HardFault | Terminal on the affected core. HardFault attempts to record CFSR and the stacked PC when stack status and EXC_RETURN allow it. IRQ53/57 cannot preempt it. |
//! | Infinite loop holding PRIMASK or BASEPRI | No fault containment or watchdog recovery. Linux can detect a stalled heartbeat if configured. |
use core::{cell::UnsafeCell, marker::PhantomData};
/// Placement mark for the resident part, used by rp1-hal and generated code. Reload, which
/// would give it a meaning for applications, is not implemented.
#[doc(hidden)]
pub use rp1_macros::resident;
pub use rp1_macros::{cold, entry, interrupt, isram, proc0, proc1, shared};
pub use rp1_proto::SharedSafe;

// The `safety` feature (set by rp1-hal's) and `[package.metadata.rp1.safety]` go together.
// Generated code calls one of these two macros, so that a mismatch is an error naming the fix,
// before any missing item or undefined symbol.
/// Generated code of a declaration with `[package.metadata.rp1.safety]`.
#[cfg(feature = "safety")]
#[doc(hidden)]
#[macro_export]
macro_rules! __safety_declared {
    () => {};
}
#[cfg(not(feature = "safety"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __safety_declared {
    () => {
        compile_error!(
            "[package.metadata.rp1.safety] needs rp1-hal's `safety` feature: rp1-hal = { features = [\"safety\"] }"
        );
    };
}
/// Generated code of a declaration without `[package.metadata.rp1.safety]`. Host builds of a
/// workspace unify features across packages, so only an RP1 image is checked.
#[cfg(all(feature = "safety", target_arch = "arm", target_os = "none"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __safety_undeclared {
    () => {
        compile_error!(
            "rp1-hal's `safety` feature is on, but the declaration has no [package.metadata.rp1.safety]: declare the safety outputs or turn the feature off"
        );
    };
}
#[cfg(not(all(feature = "safety", target_arch = "arm", target_os = "none")))]
#[doc(hidden)]
#[macro_export]
macro_rules! __safety_undeclared {
    () => {};
}
#[cfg(all(target_arch = "arm", target_os = "none"))]
mod cpu;
#[cfg(any(test, all(target_arch = "arm", target_os = "none")))]
mod fault;
pub mod interrupt;
#[cfg(all(target_arch = "arm", target_os = "none"))]
mod startup;
pub mod status;
pub mod sync;
pub use rp1_pac as pac;

mod sealed {
    pub trait Sealed {}
}
pub trait Core: sealed::Sealed {}
pub struct Proc0 {
    _local: PhantomData<*mut ()>,
}
pub struct Proc1 {
    _local: PhantomData<*mut ()>,
}
macro_rules! core_token {
    ($t:ty) => {
        impl sealed::Sealed for $t {}
        impl Core for $t {}
        impl $t {
            /// # Safety
            /// Runtime only: construct once on this core, in thread mode.
            pub unsafe fn new() -> Self {
                Self {
                    _local: PhantomData,
                }
            }
        }
    };
}
core_token!(Proc0);
core_token!(Proc1);

pub struct Local<T, C: Core> {
    value: UnsafeCell<T>,
    _core: PhantomData<fn(C)>,
}
unsafe impl<T, C: Core> Sync for Local<T, C> {}
impl<T, C: Core> Local<T, C> {
    pub const fn new(value: T) -> Self {
        Self {
            value: UnsafeCell::new(value),
            _core: PhantomData,
        }
    }
    pub fn get<'a>(&'a self, _core: &'a C) -> &'a T {
        unsafe { &*self.value.get() }
    }
}

pub struct Proc1Launcher {
    _private: PhantomData<*mut ()>,
}
impl Proc1Launcher {
    /// # Safety
    /// Runtime only, once on proc0; proc1 must still be held in reset.
    pub unsafe fn new() -> Self {
        Self {
            _private: PhantomData,
        }
    }
    /// Releases proc1 from reset and waits, bounded, until the reset controller reports it out
    /// of reset. The [`Launched`] value is the proof; it carries no time, so a wait for proc1
    /// counts from its own start.
    pub fn launch(self, _core: &mut Proc0) -> Result<Launched, LaunchError> {
        #[cfg(target_arch = "arm")]
        unsafe {
            unsafe extern "C" {
                fn __rp1_reset1();
            }
            let ctrl = (0x4001_4000 as *const u32).read_volatile();
            let done = (0x4001_4018 as *const u32).read_volatile();
            if ctrl & (1 << 31) == 0 || done & (1 << 31) != 0 {
                return Err(LaunchError::AlreadyRunning);
            }
            (0x4015_400c as *mut u32).write_volatile(0xb007_c0de);
            (0x4015_401c as *mut u32).write_volatile(0x1000_4000);
            rp1_proto::barrier();
            (0x4015_4014 as *mut u32)
                .write_volatile((__rp1_reset1 as *const () as u32 | 1) ^ 0x4ff8_3f2d);
            rp1_proto::barrier();
            // CLR alias touches only proc1 reset, preserving unrelated reset lines.
            (0x4001_7000 as *mut u32).write_volatile(1 << 31);
            rp1_proto::barrier();
            // Bounded wait for RESET_DONE0.proc1, as in the PoC proc1 start (STATIC; HW-proven there).
            let mut released = false;
            for _ in 0..100_000 {
                if (0x4001_4018 as *const u32).read_volatile() & (1 << 31) != 0 {
                    released = true;
                    break;
                }
                core::hint::spin_loop();
            }
            send_event();
            if released {
                Ok(Launched { _private: () })
            } else {
                Err(LaunchError::ResetTimeout)
            }
        }
        #[cfg(not(target_arch = "arm"))]
        Err(LaunchError::UnsupportedHost)
    }
}
/// proc1 has left reset ([`Proc1Launcher::launch`]). Only `launch` makes one.
#[derive(Debug, PartialEq, Eq)]
pub struct Launched {
    _private: (),
}

#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LaunchError {
    AlreadyRunning,
    ResetTimeout,
    UnsupportedHost,
}

#[macro_export]
macro_rules! bind {
    () => {
        include!(concat!(env!("OUT_DIR"), "/rp1.rs"));
    };
}

/// Complete preceding memory accesses, then signal an event to both RP1 cores.
///
/// An event wakes a core in [`wait_for_event`] or remains latched until its next wait.
/// Events can coalesce, so publish state before signaling and recheck it after waking.
#[inline]
pub fn send_event() {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("dsb sy", "sev", options(nostack, preserves_flags));
    }
}

/// Wait for a latched event. A wake may be unrelated to the condition being waited on.
#[inline]
pub fn wait_for_event() {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("wfe", options(nostack, preserves_flags));
        #[cfg(feature = "test-hooks-wfe")]
        {
            unsafe extern "Rust" {
                fn __rp1_after_wfe();
            }
            __rp1_after_wfe();
        }
    }
    #[cfg(not(target_arch = "arm"))]
    core::hint::spin_loop();
}
