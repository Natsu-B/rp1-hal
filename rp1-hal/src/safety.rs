//! Safety outputs without a lease (design §5; `docs/safety.md`).
//!
//! A product that declares `[package.metadata.rp1.safety]` names an enable pin (EN) and its
//! outputs, each with a safe level. Its pins are then written only by the gate of
//! `rp1_proto::safety::gate`, whose code runs here unchanged:
//!
//! - the **monitor**, the SysTick of the declared monitor core, offers an arm, releases the pins
//!   once the owner prepared it, and forces them safe when a core reports a trip, a core ends,
//!   the owner stops making progress or a pin does not read back as expected (pin audit);
//! - the **backstop**, the SysTick of the other core, forces the pins while that core has a
//!   report the monitor has not acknowledged, and when the monitor stops beating;
//! - the **owner** holds [`Safe`]: it prepares each arm (IDLE, settle) and drives only under it;
//! - every end of a core (stop, panic, fault) forces the pins (`rp1_rt::status`).
//!
//! Without the declaration nothing of this is in the image.
//!
//! ```no_run
//! # mod rp1 { pub struct Resources { pub safety: rp1_hal::safety::Token<6>, pub pin6: rp1_hal::gpio::Pin<6> } }
//! use rp1_hal::{pwm::{DutyTicks, Output, Running}, safety::{Safe, State}};
//!
//! fn control(p: rp1::Resources, motor: Output<0, 0, 12, Running>) -> ! {
//!     let mut safe = p.safety.into_safe(p.pin6, motor).unwrap();
//!     loop {
//!         // At least once per declared `progress_ms`.
//!         if safe.service().state == State::Idle {
//!             safe.arm_local();
//!         }
//!         let _ = safe.drive_local(|| DutyTicks::new(1_000));
//!     }
//! }
//! ```
use crate::gpio::Pin;
use core::marker::PhantomData;
use rp1_proto::safety::{gate, lease};

pub use gate::{Pins, Refused, SafePin};
pub use lease::{Reason, SafeState, State};

mod io;
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub mod lab;
mod outputs;
#[cfg(test)]
mod tests;

use io::{HwIo, MonitorHw, Word};

/// The longest delay from the monitor's SysTick becoming due to its first instruction that
/// [`Token::into_safe`] assumes (M of design §10). Not measured yet (H).
pub const MONITOR_DELAY_BUDGET_US: u32 = 1_000;

/// The outputs that the owner drives (PWM channels, GPIO levels, a PIO program).
///
/// `apply` must never write IO_BANK0 or PADS_BANK0 and never stop what drives the pins: the
/// gate owns the pins' function, override and pad.
pub trait Outputs {
    type Command: Copy + PartialEq;
    /// The command written before every release: nothing driven.
    const IDLE: Self::Command;
    fn apply(&mut self, command: Self::Command);
    /// Upper bound from `apply` to the command's effect at the pins (PWM: two periods).
    fn settle(&self) -> fugit::MicrosDurationU32;
}

/// The pins and times of one product, generated from its declaration.
#[derive(Debug)]
pub struct Table {
    pub pins: Pins<'static>,
    /// S, the period of the monitor and of the backstop.
    pub period_us: u32,
    /// P, the longest time between two [`Safe::service`] calls.
    pub progress_us: u32,
    /// The longest time an arm may stay in [`State::Preparing`].
    pub prepare_us: u32,
    /// The core whose SysTick runs the monitor; the other one runs the backstop.
    pub monitor: u8,
}
impl Table {
    fn timing(&self) -> lease::Timing {
        lease::Timing {
            period: u64::from(self.period_us),
            lease: 0,
            prepare: u64::from(self.prepare_us),
            offer_gap: lease::Timing::OFFER_GAP,
        }
    }
    /// The backstop reports a stalled monitor after 4S without a beat.
    fn stall_us(&self) -> u64 {
        4 * u64::from(self.period_us)
    }
    /// Whether an owner whose outputs settle in `settle_us` can prepare an arm in time: it sees
    /// `PREP` within P, issues IDLE, waits `settle_us`, stores `PREPARED` within P more, and the
    /// monitor sees it within S + M.
    fn prepares_in_time(&self, settle_us: u32) -> bool {
        let needed = 2 * u64::from(self.progress_us)
            + u64::from(settle_us)
            + u64::from(self.period_us)
            + u64::from(MONITOR_DELAY_BUDGET_US);
        needed <= u64::from(self.prepare_us)
    }
}

/// The outputs cannot be prepared within the declared `prepare_ms`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PrepareTooShort {
    /// The `prepare_ms` that 2 × progress_ms + settle + S + M would need, rounded up.
    pub needed_ms: u32,
}

/// The owner core's right to create its one [`Safe`], generated for the declared owner.
/// `EN` is the enable pin.
pub struct Token<const EN: u8> {
    table: &'static Table,
    core: u8,
    _local: PhantomData<*mut ()>,
}
impl<const EN: u8> Token<EN> {
    /// # Safety
    /// Generated code only, once, on the owner core.
    #[doc(hidden)]
    pub const unsafe fn __new(table: &'static Table, core: u8) -> Self {
        Self {
            table,
            core,
            _local: PhantomData,
        }
    }

    /// Take the outputs, with their drivers started (PWM running, GPIO outputs, ...), and the
    /// unconfigured enable pin. EN gets the RIO level opposite its safe level, but it reaches
    /// the pin only through a release; then IDLE and FORCE (design §5.5). From here on only the
    /// gate writes the pins' IO_BANK0 and PADS registers.
    ///
    /// The outputs are dropped on error; the monitor keeps their pins forced.
    pub fn into_safe<T: Outputs>(
        self,
        enable: Pin<EN>,
        outputs: T,
    ) -> Result<Safe<T>, PrepareTooShort> {
        let settle_us = outputs.settle().ticks();
        if !self.table.prepares_in_time(settle_us) {
            let needed_us = 2 * u64::from(self.table.progress_us)
                + u64::from(settle_us)
                + u64::from(self.table.period_us)
                + u64::from(MONITOR_DELAY_BUDGET_US);
            return Err(PrepareTooShort {
                needed_ms: needed_us.div_ceil(1000) as u32,
            });
        }
        let _ = enable;
        io::enable_through_rio(EN, !self.table.pins.enable.safe_high);
        let mut safe = Safe {
            owner: gate::Owner::new(SESSION),
            outputs,
            table: self.table,
            core: self.core,
            requested: 0,
            _local: PhantomData,
        };
        safe.outputs.apply(T::IDLE);
        gate::force(&mut HwIo, &self.table.pins);
        io::beat();
        Ok(safe)
    }
}

/// Without a lease there is no Linux session: every command is local.
const SESSION: u32 = 0;

/// Outputs that only the gate releases. There is no way back to `T` and no `&mut T`.
///
/// Call [`Self::service`] at least once per `progress_ms`, from the one context that also
/// drives (thread or one interrupt).
pub struct Safe<T: Outputs> {
    owner: gate::Owner,
    outputs: T,
    table: &'static Table,
    core: u8,
    /// The arm this owner asked for ([`Self::arm_local`]).
    requested: u32,
    _local: PhantomData<*mut ()>,
}
impl<T: Outputs> Safe<T> {
    /// The progress beat and the preparation step: when the monitor asks for an arm, IDLE, then
    /// `PREPARED` once the outputs settled. Returns the monitor's state.
    pub fn service(&mut self) -> SafeState {
        io::beat();
        self.owner.service(&mut io::Owned::new(&mut self.outputs));
        self.state()
    }

    /// Ask for the arm the monitor offers, if it offers one this owner has not asked for.
    pub fn arm_local(&mut self) {
        let state = self.state();
        if state.state == State::Idle && state.arm != self.requested {
            HwIo.store_word(Word::LocalArm, state.arm);
            self.requested = state.arm;
        }
    }

    /// Apply the command `f` computes, only while the arm this owner asked for is released;
    /// `PERMIT` is read again after `f` (design §5.3).
    pub fn drive_local(&mut self, f: impl FnOnce() -> T::Command) -> Result<(), Refused> {
        let tag = gate::Tag {
            generation: SESSION,
            arm: self.requested,
        };
        self.owner
            .drive(&mut io::Owned::new(&mut self.outputs), tag, f)
    }

    /// Report a trip of this core: its latch, then FORCE. The arm ends at the monitor's next tick.
    pub fn trip(&self) {
        gate::report_trip(&mut HwIo, &self.table.pins, usize::from(self.core));
    }

    /// The monitor's state and arm.
    pub fn state(&self) -> SafeState {
        io::published_state()
    }
}

/// A trip report from the core that is not the owner (thread or interrupt), generated for it.
#[derive(Clone, Copy)]
pub struct Reporter {
    table: &'static Table,
    core: u8,
    _local: PhantomData<*mut ()>,
}
impl Reporter {
    /// # Safety
    /// Generated code only, on core `core`.
    #[doc(hidden)]
    pub const unsafe fn __new(table: &'static Table, core: u8) -> Self {
        Self {
            table,
            core,
            _local: PhantomData,
        }
    }
    /// Report a trip of this core: its latch, then FORCE.
    pub fn trip(&self) {
        gate::report_trip(&mut HwIo, &self.table.pins, usize::from(self.core));
    }
    /// The monitor's state and arm.
    pub fn state(&self) -> SafeState {
        io::published_state()
    }
}

/// The monitor core's SysTick, from its generated handler.
///
/// # Safety
/// Only the monitor core's SysTick, after [`__start_monitor`].
#[doc(hidden)]
#[inline(always)]
pub unsafe fn __monitor_tick(table: &'static Table) {
    #[cfg(feature = "test-hooks")]
    lab::on_tick(0);
    let watcher = unsafe { io::watcher() };
    let armed = watcher.state().state == State::Armed;
    let mut hw = MonitorHw::new(table, armed);
    gate::monitor_tick(watcher, &table.timing(), &mut hw, &table.pins, io::now_us());
}

/// The backstop core's SysTick, from its generated handler.
///
/// # Safety
/// Only the backstop core's SysTick, after [`__start_backstop`].
#[doc(hidden)]
#[inline(always)]
pub unsafe fn __backstop_tick(table: &'static Table) {
    #[cfg(feature = "test-hooks")]
    lab::on_tick(1);
    let backstop = unsafe { io::backstop() };
    backstop.tick(&mut HwIo, &table.pins, table.stall_us(), io::now_us());
}

/// Start the monitor on this core, from its generated resources, before `main`.
///
/// # Safety
/// Generated code only, once, on the monitor core.
#[doc(hidden)]
pub unsafe fn __start_monitor(table: &'static Table) {
    unsafe { io::init_watcher() };
    io::start_systick(table.period_us);
}

/// Start the backstop on this core, from its generated resources, before `main`.
///
/// # Safety
/// Generated code only, once, on the core that is not the monitor.
#[doc(hidden)]
pub unsafe fn __start_backstop(table: &'static Table, core: u8) {
    unsafe { io::init_backstop(core) };
    io::start_systick(table.period_us);
}

/// A core's terminal state (`rp1_rt::status`): the state, DSB, then FORCE.
#[doc(hidden)]
#[inline(always)]
pub fn __end(table: &'static Table, core: u32, state: u32) {
    let state = rp1_proto::status::CoreState::from_word(state);
    gate::end(&mut HwIo, &table.pins, core as usize, state);
}
