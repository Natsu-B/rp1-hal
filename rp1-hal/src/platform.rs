//! Platform bring-up on proc0: the clocks, the blocks Linux owns, the log, the PCIe endpoint
//! and the SCMI clock server, once per image, before any driver.
//!
//! The firmware calls the generated `rp1::platform::prepare(&mut core, p.platform)`, which runs
//! steps 0–5 and returns a [`Prepared`], then [`Prepared::start`] for steps 6–11. The steps, in
//! order:
//!
//! 0. `PLAT_PCIE` = Initializing ([`rp1_proto::status::PLAT_PCIE`], written by `perstn`).
//! 1. Cold clocks: PLL_SYS and CLK_UART, if RP1 is at cold defaults ([`crate::cold`]).
//! 2. clk_sys = PLL_SYS and the blocks Linux owns; on success the [`Clocks`] are published for
//!    proc1 ([`Clocks::wait_from_proc0`]).
//! 3. The declared log.
//! 4. A link that is already up is a warm start: refused ([`InitError::Warm`]) before anything
//!    is written to the SCMI channel or the endpoint.
//! 5. Quiesce: endpoint clock, LTSSM enable dropped and read back, then the link is read again
//!    and must be down. `prepare` returns here.
//! 6. The SCMI channel is cleared and the server installed with zeroed counters. Linux needs
//!    the link to write the channel, and the link cannot come up while LTSSM enable is 0 (DesignWare
//!    `app_ltssm_enable`, HYP on RP1), so nothing writes the channel while it is cleared.
//!    Requests that arrive before IRQ57 is enabled wait in the mailbox.
//!    When the declaration names proc1 as the SCMI serving core (`services.scmi.core =
//!    "proc1"`, type parameter [`ServingCore`] = [`rp1_rt::Proc1`]), `prepare` ends by
//!    publishing that the endpoint is quiesced. proc1 checks its line and reports ready.
//!    proc0 waits up to [`SCMI_READY_US`] from entry into `start` for this report and decides
//!    once, Go or Abort. On Go, proc1 clears the channel, installs and arms the server, then
//!    reports completion. proc0 must observe that report before [`SCMI_ARM_US`] elapses from
//!    the decision's TIMER sample. A refusal or failed wait returns [`InitError::ScmiNotReady`]
//!    with LTSSM and the relay disabled.
//! 7. Endpoint bring-up: PERSTn wait (up to 20 s), core alive, DBI, LTSSM enable, link.
//! 8. SYSCFG reset released.
//! 9. Publish SCMI Serving with zero requests, then enable proc0 IRQ57 at the declared SCMI
//!    priority. When proc1 serves, IRQ57 opens as the relay and nothing is published (proc1
//!    publishes).
//! 10. Arm the PERSTn detector on proc0 IRQ53 (`perstn`). A forced PCIe interrupt source
//!     leaves it off (`DetectorOff`), and start still succeeds.
//! 11. Return. Start writes no handler state and no status word after the ISER of its line:
//!     a handler that ran at once keeps what it wrote (rule E1).
//!
//! `start` returns once Linux's PCIe probe has released PERSTn and
//! the link is up: about 3 s (HW 2026-11, cold boot, reboot and poweroff: the PERSTn wait
//! ended after 3.06 s each time).
use crate::{Error, clocks::Clocks, cold, linux_blocks, scmi};
use core::{fmt, marker::PhantomData};
use scmi::{Scmi, ScmiRelay, irq};

pub(crate) mod perstn;

pub use crate::cold::ColdError;
mod pcie;
pub use pcie::{__startup_window_live, EnableError, StartupEnableError};

pub use perstn::{DetectorReport, LostDetail, PcieState, pcie_state};

/// The core that serves SCMI, as the declaration names it (`services.scmi.core`):
/// [`rp1_rt::Proc0`] (the default) or [`rp1_rt::Proc1`]. The generated resources carry it in
/// the [`Token`]'s type, so [`Prepared::start`] has the signature that core needs. Sealed.
pub trait ServingCore: sealed::Sealed {
    /// proc0's SCMI handle in [`System::scmi`]: the server ([`Scmi<Proc0>`]) when proc0 serves,
    /// the relay ([`ScmiRelay`]) when proc1 serves.
    ///
    /// [`Scmi<Proc0>`]: Scmi
    type Proc0Handle;
    /// Why [`InitError::ScmiNotReady`] can be returned: [`ScmiNotReady`] when proc1 serves;
    /// [`Infallible`](core::convert::Infallible) when proc0 serves, which cannot fail that way.
    type NotReady;
    #[doc(hidden)]
    const PROC1: bool;
}

impl ServingCore for rp1_rt::Proc0 {
    type Proc0Handle = Scmi<rp1_rt::Proc0>;
    type NotReady = core::convert::Infallible;
    const PROC1: bool = false;
}

impl ServingCore for rp1_rt::Proc1 {
    type Proc0Handle = ScmiRelay;
    type NotReady = ScmiNotReady;
    const PROC1: bool = true;
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for rp1_rt::Proc0 {}
    impl Sealed for rp1_rt::Proc1 {}
}

/// `Send`, not `Sync`, whatever `C` is: the token moves to proc0 once.
type Proc0Only<C> = PhantomData<(core::cell::Cell<()>, fn() -> C)>;

/// The platform resource: one per image, issued to proc0 only. [`Token::prepare`] consumes it,
/// so the bring-up runs once. `C` is the declared SCMI serving core.
pub struct Token<C: ServingCore = rp1_rt::Proc0> {
    _proc0: Proc0Only<C>,
    linux: linux_blocks::LinuxBlocks,
    sys_hz: u32,
    scmi_priority: scmi::Priority,
}

/// Steps 0–5 done: the clocks run, the log is up and the endpoint is quiesced, so Linux cannot
/// reach RP1 yet. proc0 only (not `Send`).
///
/// Call [`Prepared::start`] without delay: until it brings the link up, Linux's PCIe probe finds
/// no RP1, and how long the probe waits is not measured. The token is spent, so a `Prepared`
/// that is dropped cannot be made again before the next image load. When proc1 serves SCMI
/// (`Prepared<Proc1>`), `start` takes the [`rp1_rt::Launched`] proof, so proc1 is launched
/// before it: between `prepare` and `start`, or before `prepare` (proc1 waits until the
/// endpoint is quiesced).
#[must_use = "the link and the SCMI server come up only in `start`"]
pub struct Prepared<C: ServingCore = rp1_rt::Proc0> {
    _proc0: PhantomData<*mut ()>,
    steps: Rp1<C>,
    clocks: Clocks,
    quiesced: Quiesced,
}

/// What [`Prepared::start`] brought up.
pub struct System<C: ServingCore = rp1_rt::Proc0> {
    pub clocks: Clocks,
    pub pcie: Pcie,
    /// proc0's part in SCMI: the server on IRQ57 ([`Scmi<Proc0>`](Scmi)) when proc0 serves, the
    /// relay to proc1's server ([`ScmiRelay`]) when proc1 serves.
    pub scmi: C::Proc0Handle,
    pub report: InitReport,
}

/// The PCIe endpoint start brought up. proc0 only (not `Send`).
pub struct Pcie {
    // Not `Send`: the handle stays on proc0, whose IRQ53 state `lost_detail` reads.
    _proc0: PhantomData<*mut ()>,
    /// The SHM transaction published the reservation, or outbound region 0 read back wrong:
    /// the window stays as it is until RP1 is reloaded.
    shm_pinned: bool,
}

impl Pcie {
    /// What IRQ53 read when it saw a host reset; None while [`pcie_state`] is not `Lost`.
    pub fn lost_detail(&self) -> Option<LostDetail> {
        perstn::lost_detail()
    }
}

/// The values prepare and start read on their way (for the log).
///
/// On `Ok`, `warm` / `ltssm_off` / `link_before_scmi` (as printed) are always 0 / 1 / 0: each
/// other value makes prepare fail. They record that the checks ran; the facts a log checker
/// needs are `ok=1` and `perstn_wait_us` (u32::MAX: no fresh PERSTn release).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InitReport {
    /// false: the clocks were already running and were left untouched.
    pub clocks_programmed: bool,
    /// PCIE_MONITOR2 before the endpoint was touched (step 4).
    pub monitor2_at_start: u32,
    /// LTSSM enable read back as 0 after the quiesce (step 5).
    pub ltssm_off: bool,
    /// The link read as up after the quiesce, before the SCMI channel was cleared (step 5).
    pub link_before_scmi: bool,
    /// u32::MAX: no fresh PERSTn event; continued on the deasserted level.
    pub perstn_wait_us: u32,
    pub link_wait_us: u32,
    /// PCIE_MONITOR2 once the link was up.
    pub monitor2: u32,
    pub linux_blocks: linux_blocks::Report,
    pub detector: DetectorReport,
}

/// The step that failed. Steps after it did not run. `N` is the serving core's
/// [`ServingCore::NotReady`]: the default, `Infallible`, is that of proc0 serving.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum InitError<N = core::convert::Infallible> {
    Clocks(ColdError),
    Authority(Error),
    Log(Error),
    /// The link was already up (PCIE_MONITOR2 bit 20): not a cold start.
    Warm {
        monitor2: u32,
    },
    Quiesce(ColdError),
    /// The startup handshake with proc1, the declared SCMI serving core, failed.
    ScmiNotReady(N),
    Endpoint(ColdError),
    Syscfg(ColdError),
}

/// A failure during startup with proc1 declared as the SCMI serving core.
/// On proc0 this stops `start` at step 6, with LTSSM and the relay disabled.
/// proc1 reports its own failure through `Proc1Resources::scmi`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScmiNotReady {
    /// On proc0: proc1 reported neither ready nor a refusal by [`SCMI_READY_US`] after the
    /// entry into `start`, or proc0 decided more than [`SCMI_DECIDE_US`] after the report. On
    /// proc1: it did not observe the quiesce before its [`SCMI_QUIESCE_WAIT_US`] deadline,
    /// or proc0 did not decide in time.
    Timeout,
    /// On proc0: Go was published, but this epoch's arm report was not observed before
    /// [`SCMI_ARM_US`] elapsed. proc1 may still arm on the closed link.
    ArmTimeout,
    /// proc1 refused the line: IO_BANK1 `PROC1_INTE` was not 0, a force other than the relay's
    /// was set, or the relay's force did not clear. The values proc1 read.
    RelayLineBusy { inte: u32, intf: u32, ints: u32 },
    /// The wait itself failed (thread context, masks or the wait timer's alarm).
    Wait(crate::timer::Error),
    /// proc1's view: proc0's `prepare` failed, proc0 parked before its `start` decided, or the
    /// `start` stopped waiting for proc1, so proc1 does not serve (proc0 has its own
    /// [`InitError`]).
    Platform,
}

/// The wait for proc1's SCMI server, in µs from the entry into `start`: the R2-0 probe measured
/// 59 µs from proc1's release to its `main` (2 of 2 cold boots), under the 1 ms for which the
/// design keeps 10 ms.
pub const SCMI_READY_US: u32 = 10_000;

/// proc0 lets proc1 serve only if it decides within this many µs of proc1's ready report; proc1
/// stops waiting for the decision 1 ms later. `start` must follow `prepare` closely when proc1
/// was launched first.
pub const SCMI_DECIDE_US: u32 = 10_000;

/// Time in µs from proc0's Go decision TIMER sample to observe proc1's armed report.
/// Allows the 1 ms Go visibility premise plus 2 ms for completion. The R2-0 probe's
/// 59 µs launch-to-entry time is a sizing reference (HW), and the new path is unmeasured (HYP).
pub const SCMI_ARM_US: u32 = 3_000;

/// proc1 must observe the endpoint quiesce before this many µs elapse from its start.
pub const SCMI_QUIESCE_WAIT_US: u32 = 1_000_000;

impl<C: ServingCore> Token<C> {
    /// # Safety
    /// Issued once to proc0 by the generated resources, with `C` the serving core the
    /// declaration names and the image's vectors bound for it. `linux` is the set of blocks the
    /// declaration leaves to Linux, `sys_hz` the declared clk_sys rate, `scmi_priority` the
    /// declared SCMI priority.
    pub const unsafe fn new(
        linux: linux_blocks::LinuxBlocks,
        sys_hz: u32,
        scmi_priority: scmi::Priority,
    ) -> Self {
        Self {
            _proc0: PhantomData,
            linux,
            sys_hz,
            scmi_priority,
        }
    }

    /// Runs steps 0–5 of this module. `log` initializes the declared log (step 3).
    ///
    /// Called by the generated `rp1::platform::prepare`; use that.
    #[doc(hidden)]
    pub fn prepare(
        self,
        core: &mut rp1_rt::Proc0,
        log: impl FnOnce(&mut rp1_rt::Proc0) -> Result<(), Error>,
    ) -> Result<Prepared<C>, InitError<C::NotReady>> {
        self.prepare_with(core, log, |_| {})
    }

    /// [`Token::prepare`] that runs `before_link` right after the log step and before the
    /// endpoint: the clocks and the log are up, and Linux cannot reach RP1 yet. Lab only.
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn __prepare_before_link(
        self,
        core: &mut rp1_rt::Proc0,
        log: impl FnOnce(&mut rp1_rt::Proc0) -> Result<(), Error>,
        before_link: impl FnOnce(&Clocks),
    ) -> Result<Prepared<C>, InitError<C::NotReady>> {
        self.prepare_with(core, log, before_link)
    }

    fn prepare_with(
        self,
        core: &mut rp1_rt::Proc0,
        log: impl FnOnce(&mut rp1_rt::Proc0) -> Result<(), Error>,
        before_link: impl FnOnce(&Clocks),
    ) -> Result<Prepared<C>, InitError<C::NotReady>> {
        let mut steps = Rp1 {
            linux: self.linux,
            sys_hz: self.sys_hz,
            scmi_priority: self.scmi_priority,
            _serving: PhantomData,
        };
        let (clocks, quiesced) = prepare(&mut steps, |_| log(core), |_, c| before_link(c))?;
        Ok(Prepared {
            _proc0: PhantomData,
            steps,
            clocks,
            quiesced,
        })
    }
}

impl Prepared<rp1_rt::Proc0> {
    /// Runs steps 6–11 of this module: the SCMI server on IRQ57, the PCIe endpoint and the
    /// PERSTn detector. Returns once the link is up.
    pub fn start(self) -> Result<System, InitError> {
        let Self {
            mut steps,
            clocks,
            quiesced,
            ..
        } = self;
        let report = start(&mut steps, quiesced)?;
        Ok(System {
            clocks,
            pcie: Pcie {
                _proc0: PhantomData,
                shm_pinned: false,
            },
            scmi: Scmi::serving(),
            report,
        })
    }
}

impl Prepared<rp1_rt::Proc1> {
    /// Runs steps 6–11 of platform startup with proc1 serving SCMI. The READY wait
    /// ([`SCMI_READY_US`]) starts at this call. `launched` proves proc1 was launched.
    /// proc0 decides Go once if READY arrived by that deadline and is within
    /// [`SCMI_DECIDE_US`] of the decision.
    ///
    /// Success means proc1's server reported its line armed for this boot before proc0
    /// attempted the link. proc0 brings up the endpoint, opens IRQ57 as the relay and
    /// arms the PERSTn detector before returning. If proc1 later dies, Linux sees SCMI
    /// timeouts. proc0 never answers in its place.
    ///
    /// If the arm report misses [`SCMI_ARM_US`], this returns
    /// `InitError::ScmiNotReady(ScmiNotReady::ArmTimeout)` with LTSSM and the relay disabled.
    /// Go remains in effect. A later proc1 arm leaves the server unreachable from Linux.
    pub fn start(
        self,
        launched: rp1_rt::Launched,
        wait: &mut crate::timer::WaitTimer,
    ) -> Result<System<rp1_rt::Proc1>, InitError<ScmiNotReady>> {
        let _ = launched;
        let Self {
            mut steps,
            clocks,
            quiesced,
            ..
        } = self;
        let report = start(
            &mut relayed::Relayed {
                steps: &mut steps,
                wait,
            },
            quiesced,
        )?;
        Ok(System {
            clocks,
            pcie: Pcie {
                _proc0: PhantomData,
                shm_pinned: false,
            },
            scmi: ScmiRelay::relaying(),
            report,
        })
    }
}

/// `warm=0 ltssm_off=1 link_before_scmi=0 perstn_wait_us=… link_wait_us=… monitor2=0x…
/// clocks_programmed=1 inte=0x2 intf=0x0 intr_at_arm_bit1=0 nvic53=1 vec53_ok=1
/// intr_at_arm=0x…`: one line of `key=value` fields, flags as 0 / 1. `intr_at_arm_bit1` is the
/// PERSTn edge bit, `-` when PCIE_INTR was not read (`intf` nonzero).
impl fmt::Display for InitReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let d = &self.detector;
        write!(
            f,
            "warm={} ltssm_off={} link_before_scmi={} perstn_wait_us={} link_wait_us={} monitor2=0x{:x} clocks_programmed={} \
             inte=0x{:x} intf=0x{:x} intr_at_arm_bit1=",
            u8::from(self.monitor2_at_start & cold::LINK != 0),
            u8::from(self.ltssm_off),
            u8::from(self.link_before_scmi),
            self.perstn_wait_us,
            self.link_wait_us,
            self.monitor2,
            u8::from(self.clocks_programmed),
            d.inte,
            d.intf,
        )?;
        // `write_str`, not `{}`: a `str` argument links the formatter's padding code (~0.7 KiB).
        f.write_str(match d.perstn_edge_at_arm() {
            Some(false) => "0",
            Some(true) => "1",
            None => "-",
        })?;
        write!(
            f,
            " nvic53={} vec53_ok={} intr_at_arm=0x{:x}",
            u8::from(d.nvic53),
            u8::from(d.vec53_ok),
            d.intr_at_arm,
        )
    }
}

/// The steps of prepare, apart from their order ([`prepare`]), so the host tests can check the
/// order.
trait PrepareSteps {
    /// Sets the PERSTn detector and its `PLAT_PCIE` word to `Initializing`.
    fn pcie_initializing(&mut self);
    fn clocks(&mut self) -> Result<bool, ColdError>;
    /// clk_sys and the Linux blocks; publishes the [`Clocks`] for proc1 on success.
    fn authority(&mut self) -> Result<(Clocks, linux_blocks::Report), Error>;
    fn monitor2(&mut self) -> u32;
    /// Returns PCIE_CONTROL as read back after LTSSM enable was dropped.
    fn quiesce(&mut self) -> Result<u32, ColdError>;
    /// The end of `prepare`: when proc1 serves, publishes that the endpoint is quiesced.
    fn quiesced(&mut self);
    /// `prepare` failed: when proc1 serves, tells proc1 so that it does not wait for the
    /// quiesce without end.
    fn failed(&mut self);
}

/// The steps of start, apart from their order ([`start`]): one implementation for each serving
/// core.
trait StartSteps {
    /// Why the server may not be ready at step 6.
    type NotReady;
    /// Clears the SCMI channel (the first write to it) and sets up the server; when proc1
    /// serves, waits until proc1 did both.
    fn install_scmi(&mut self) -> Result<(), Self::NotReady>;
    /// Returns (perstn_wait_us, link_wait_us, monitor2).
    fn bring_up(&mut self) -> Result<(u32, u32, u32), ColdError>;
    fn release_syscfg(&mut self) -> Result<(), ColdError>;
    fn enable_scmi(&mut self);
    fn arm_perstn(&mut self) -> DetectorReport;
}

/// What steps 0–5 read, for the report.
struct Quiesced {
    clocks_programmed: bool,
    monitor2_at_start: u32,
    /// PCIE_CONTROL as read back after LTSSM enable was dropped.
    control: u32,
    /// PCIE_MONITOR2 read again after the quiesce.
    reread: u32,
    linux_blocks: linux_blocks::Report,
}

/// Steps 0..5 of the module documentation. Any failure is also reported with
/// [`PrepareSteps::failed`].
fn prepare<S: PrepareSteps, N>(
    s: &mut S,
    log: impl FnOnce(&mut S) -> Result<(), Error>,
    before_link: impl FnOnce(&mut S, &Clocks),
) -> Result<(Clocks, Quiesced), InitError<N>> {
    let prepared = prepare_steps(s, log, before_link);
    if prepared.is_err() {
        s.failed();
    }
    prepared
}

fn prepare_steps<S: PrepareSteps, N>(
    s: &mut S,
    log: impl FnOnce(&mut S) -> Result<(), Error>,
    before_link: impl FnOnce(&mut S, &Clocks),
) -> Result<(Clocks, Quiesced), InitError<N>> {
    s.pcie_initializing();
    let clocks_programmed = s.clocks().map_err(InitError::Clocks)?;
    let (clocks, linux_blocks) = s.authority().map_err(InitError::Authority)?;
    log(s).map_err(InitError::Log)?;
    // The hook directly follows the log: the scmi-relay probe splits its stages between the
    // log step, which holds `&mut Proc0` for the proc1 launch, and the hook, with no init step
    // between them. A warm start still fails below, so a lab log of such a boot ends in
    // `PLAT_INIT ok=0`.
    before_link(s, &clocks);
    let monitor2_at_start = s.monitor2();
    if monitor2_at_start & cold::LINK != 0 {
        return Err(InitError::Warm {
            monitor2: monitor2_at_start,
        });
    }
    let control = s.quiesce().map_err(InitError::Quiesce)?;
    // A link that came up before LTSSM enable was dropped would let Linux write the channel
    // while it is being cleared.
    let reread = s.monitor2();
    if reread & cold::LINK != 0 {
        return Err(InitError::Quiesce(ColdError::LinkUp(reread)));
    }
    s.quiesced();
    let quiesced = Quiesced {
        clocks_programmed,
        monitor2_at_start,
        control,
        reread,
        linux_blocks,
    };
    Ok((clocks, quiesced))
}

/// Steps 6..11 of the module documentation.
fn start<S: StartSteps>(s: &mut S, q: Quiesced) -> Result<InitReport, InitError<S::NotReady>> {
    s.install_scmi().map_err(InitError::ScmiNotReady)?;
    let (perstn_wait_us, link_wait_us, monitor2) = s.bring_up().map_err(InitError::Endpoint)?;
    s.release_syscfg().map_err(InitError::Syscfg)?;
    s.enable_scmi();
    let detector = s.arm_perstn();
    Ok(InitReport {
        clocks_programmed: q.clocks_programmed,
        monitor2_at_start: q.monitor2_at_start,
        ltssm_off: q.control & cold::LTSSM_ENABLE == 0,
        link_before_scmi: q.reread & cold::LINK != 0,
        perstn_wait_us,
        link_wait_us,
        monitor2,
        linux_blocks: q.linux_blocks,
        detector,
    })
}

/// The steps on RP1's registers, for serving core `C`.
struct Rp1<C> {
    linux: linux_blocks::LinuxBlocks,
    sys_hz: u32,
    scmi_priority: scmi::Priority,
    _serving: PhantomData<C>,
}

impl<C: ServingCore> PrepareSteps for Rp1<C> {
    fn pcie_initializing(&mut self) {
        perstn::initializing(&mut perstn::Mmio)
    }
    fn clocks(&mut self) -> Result<bool, ColdError> {
        cold::clocks()
    }
    fn authority(&mut self) -> Result<(Clocks, linux_blocks::Report), Error> {
        crate::clocks::init(self.linux, self.sys_hz)
    }
    fn monitor2(&mut self) -> u32 {
        cold::monitor2()
    }
    fn quiesce(&mut self) -> Result<u32, ColdError> {
        cold::quiesce()
    }
    fn quiesced(&mut self) {
        if C::PROC1 {
            scmi::proc1::publish_quiesced(
                &scmi::proc1::HANDSHAKE,
                scmi::proc1::epoch(),
                self.linux.held_clocks(),
            );
        }
    }
    fn failed(&mut self) {
        if C::PROC1 {
            scmi::proc1::publish_abort(&scmi::proc1::HANDSHAKE, scmi::proc1::epoch());
        }
    }
}

impl<C> Rp1<C> {
    fn bring_up(&mut self) -> Result<(u32, u32, u32), ColdError> {
        cold::bring_up()
    }
    fn release_syscfg(&mut self) -> Result<(), ColdError> {
        cold::release_syscfg()
    }
    fn arm_perstn(&mut self) -> DetectorReport {
        perstn::arm(&mut perstn::Mmio, perstn::Handlers::linked())
    }
}

/// Steps 6 and 9 when proc0 serves: the server on IRQ57.
impl StartSteps for Rp1<rp1_rt::Proc0> {
    type NotReady = core::convert::Infallible;
    fn install_scmi(&mut self) -> Result<(), Self::NotReady> {
        // SAFETY: The proc0 token is single-use. The link is quiesced and IRQ57 is still
        // disabled. Init has clock authority and reserves channel 0 and its shmem for SCMI.
        unsafe { irq::install::<irq::Proc0Line>(self.linux.held_clocks()) };
        Ok(())
    }
    fn bring_up(&mut self) -> Result<(u32, u32, u32), ColdError> {
        Rp1::bring_up(self)
    }
    fn release_syscfg(&mut self) -> Result<(), ColdError> {
        Rp1::release_syscfg(self)
    }
    fn enable_scmi(&mut self) {
        irq::enable(&mut irq::Mmio, self.scmi_priority)
    }
    fn arm_perstn(&mut self) -> DetectorReport {
        Rp1::arm_perstn(self)
    }
}

/// Steps 6 and 9 when proc1 serves: wait for proc1's server, open IRQ57 as the relay.
mod relayed {
    use super::*;
    use crate::timer::{Deadline, Duration, WaitTimer};

    pub(super) struct Relayed<'a> {
        pub(super) steps: &'a mut Rp1<rp1_rt::Proc1>,
        pub(super) wait: &'a mut WaitTimer,
    }

    impl StartSteps for Relayed<'_> {
        type NotReady = ScmiNotReady;
        fn install_scmi(&mut self) -> Result<(), ScmiNotReady> {
            let h = &scmi::proc1::HANDSHAKE;
            let epoch = scmi::proc1::epoch();
            scmi::proc1::refuse_forced_wait(self.wait, h, epoch)?;
            let now = || crate::timer::Timer::new().now().ticks();
            let end = Deadline::after(Duration::from_ticks(SCMI_READY_US));
            // The TIMER after the probe that saw the report: when proc0 observed it.
            let waited = end.and_then(|end| {
                let reported = || scmi::proc1::readiness(h, epoch).map(|_| now());
                self.wait.wait_until(end, reported)
            });
            let end = end.map_or(0, |end| end.instant().ticks());
            // Complete the store before unmasking. proc1's horizon assumes visibility within
            // 1 ms of this masked TIMER read.
            let (verdict, decided_at) = rp1_rt::interrupt::__primask_free(|| {
                let decision = scmi::proc1::decide(h, epoch, end, waited, now);
                rp1_rt::send_event();
                decision
            });
            verdict?;
            scmi::proc1::wait_for_arm(self.wait, h, epoch, decided_at)
        }
        fn bring_up(&mut self) -> Result<(u32, u32, u32), ColdError> {
            self.steps.bring_up()
        }
        fn release_syscfg(&mut self) -> Result<(), ColdError> {
            self.steps.release_syscfg()
        }
        fn enable_scmi(&mut self) {
            scmi::relay::enable(&mut scmi::irq::Mmio, self.steps.scmi_priority)
        }
        fn arm_perstn(&mut self) -> DetectorReport {
            self.steps.arm_perstn()
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    extern crate std;
    use super::*;
    use std::{format, vec::Vec};

    const LINK: u32 = cold::LINK;
    const CLOCKS: Clocks = Clocks::for_test(200_000_000, 50_000_000);
    const PERSTN_US: u32 = 3_062_273;
    const LINK_US: u32 = 8_204;
    const UP: u32 = 0x001b_0000 | LINK;
    /// A normal arming, with the PCIE_INTR latches expected after the bring-up.
    const ARMED: DetectorReport = DetectorReport {
        inte: 0x2,
        intf: 0,
        intr_at_arm: perstn::fake::BRING_UP_LATCHES,
        nvic53: true,
        vec53_ok: true,
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Ev {
        PcieInitializing,
        Clocks,
        Authority,
        Log,
        BeforeLink,
        /// A PCIE_MONITOR2 read and whether it showed the link.
        Monitor2(bool),
        Quiesce,
        /// The end of prepare: the quiesce published for proc1.
        Quiesced,
        /// prepare failed: told to proc1.
        Failed,
        ScmiReset,
        BringUp,
        Syscfg,
        EnableScmi,
        ArmPerstn,
    }

    /// Where a link-up is injected, relative to the quiesce.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Rise {
        Never,
        /// After the warm check, before the quiesce starts.
        BeforeQuiesce,
        /// Inside the quiesce, before LTSSM enable is dropped.
        InQuiesce,
        /// After LTSSM enable was dropped and the link was read again: only possible if H1
        /// (no link while LTSSM enable is 0) is false.
        AfterReread,
    }

    /// The init-level model of RP1 and the host. Rule H1 (DOC/HYP): while LTSSM enable is 0
    /// the link does not come up; an injection that breaks it is recorded in `h1_violated`.
    struct Fake {
        trace: Vec<Ev>,
        ltssm: bool,
        link: bool,
        rise: Rise,
        h1_violated: bool,
        authority: Result<(), Error>,
        quiesce: Result<(), ColdError>,
        /// What step 6 returns when proc1 serves.
        scmi: Result<(), ScmiNotReady>,
        link_timeout: bool,
        monitor2_reads: u32,
    }

    impl Fake {
        fn cold() -> Self {
            Self {
                trace: Vec::new(),
                ltssm: false,
                link: false,
                rise: Rise::Never,
                h1_violated: false,
                authority: Ok(()),
                quiesce: Ok(()),
                scmi: Ok(()),
                link_timeout: false,
                monitor2_reads: 0,
            }
        }
        fn raise_link(&mut self) {
            self.h1_violated |= !self.ltssm;
            self.link = true;
        }
        fn run(&mut self) -> Result<(Clocks, InitReport), InitError<ScmiNotReady>> {
            let (clocks, quiesced) = self.prepare()?;
            Ok((clocks, start(self, quiesced)?))
        }
        fn prepare(&mut self) -> Result<(Clocks, Quiesced), InitError<ScmiNotReady>> {
            prepare(
                self,
                |f| {
                    f.trace.push(Ev::Log);
                    Ok(())
                },
                |f, c| {
                    assert_eq!(*c, CLOCKS);
                    f.trace.push(Ev::BeforeLink);
                },
            )
        }
        fn has(&self, ev: Ev) -> bool {
            self.trace.contains(&ev)
        }
    }

    impl StartSteps for Fake {
        type NotReady = ScmiNotReady;
        fn arm_perstn(&mut self) -> DetectorReport {
            self.trace.push(Ev::ArmPerstn);
            ARMED
        }
        fn install_scmi(&mut self) -> Result<(), ScmiNotReady> {
            self.trace.push(Ev::ScmiReset);
            self.scmi
        }
        fn bring_up(&mut self) -> Result<(u32, u32, u32), ColdError> {
            assert!(!self.ltssm, "bring-up starts with LTSSM enable off");
            self.trace.push(Ev::BringUp);
            self.ltssm = true;
            if self.link_timeout {
                return Err(ColdError::LinkTimeout(0));
            }
            self.link = true;
            Ok((PERSTN_US, LINK_US, UP))
        }
        fn release_syscfg(&mut self) -> Result<(), ColdError> {
            self.trace.push(Ev::Syscfg);
            Ok(())
        }
        fn enable_scmi(&mut self) {
            self.trace.push(Ev::EnableScmi);
        }
    }

    impl PrepareSteps for Fake {
        fn pcie_initializing(&mut self) {
            self.trace.push(Ev::PcieInitializing);
        }
        fn clocks(&mut self) -> Result<bool, ColdError> {
            self.trace.push(Ev::Clocks);
            Ok(true)
        }
        fn authority(&mut self) -> Result<(Clocks, linux_blocks::Report), Error> {
            self.trace.push(Ev::Authority);
            self.authority.map(|()| {
                (
                    CLOCKS,
                    linux_blocks::Report {
                        released: [1, 2, 3],
                        pending: [0; 3],
                    },
                )
            })
        }
        fn monitor2(&mut self) -> u32 {
            self.monitor2_reads += 1;
            self.trace.push(Ev::Monitor2(self.link));
            let value = if self.link { UP } else { 0 };
            // Read 1 is the warm check, read 2 the one after the quiesce.
            match (self.rise, self.monitor2_reads) {
                (Rise::BeforeQuiesce, 1) | (Rise::AfterReread, 2) => self.raise_link(),
                _ => {}
            }
            value
        }
        fn quiesce(&mut self) -> Result<u32, ColdError> {
            if self.rise == Rise::InQuiesce {
                self.raise_link();
            }
            self.quiesce?;
            // Dropping LTSSM enable does not take an established link down (assumed, the
            // conservative case).
            self.ltssm = false;
            self.trace.push(Ev::Quiesce);
            Ok(0x0000_0081)
        }
        fn quiesced(&mut self) {
            self.trace.push(Ev::Quiesced);
        }
        fn failed(&mut self) {
            self.trace.push(Ev::Failed);
        }
    }

    /// I1: cold start. The SCMI channel is first written after LTSSM enable read back as 0
    /// and the link read again as down; IRQ57 follows SYSCFG release, IRQ53 comes last.
    #[test]
    fn cold_start_clears_the_channel_only_after_the_quiesce() {
        let mut f = Fake::cold();
        let (clocks, report) = f.run().unwrap();
        assert_eq!(
            f.trace,
            [
                Ev::PcieInitializing,
                Ev::Clocks,
                Ev::Authority,
                Ev::Log,
                Ev::BeforeLink,
                Ev::Monitor2(false),
                Ev::Quiesce,
                Ev::Monitor2(false),
                Ev::Quiesced,
                Ev::ScmiReset,
                Ev::BringUp,
                Ev::Syscfg,
                Ev::EnableScmi,
                Ev::ArmPerstn,
            ]
        );
        assert_eq!(clocks, CLOCKS);
        assert_eq!(
            report,
            InitReport {
                clocks_programmed: true,
                monitor2_at_start: 0,
                ltssm_off: true,
                link_before_scmi: false,
                perstn_wait_us: PERSTN_US,
                link_wait_us: LINK_US,
                monitor2: UP,
                linux_blocks: linux_blocks::Report {
                    released: [1, 2, 3],
                    pending: [0; 3],
                },
                detector: ARMED,
            }
        );
        assert!(!f.h1_violated);
    }

    /// Prepare stops after the quiesce and its second link read: the SCMI channel, the
    /// endpoint, SYSCFG and both IRQ lines are left to start.
    #[test]
    fn prepare_stops_before_the_channel_and_the_endpoint() {
        let mut f = Fake::cold();
        let (clocks, _) = f.prepare().unwrap();
        assert_eq!(clocks, CLOCKS);
        assert_eq!(
            f.trace,
            [
                Ev::PcieInitializing,
                Ev::Clocks,
                Ev::Authority,
                Ev::Log,
                Ev::BeforeLink,
                Ev::Monitor2(false),
                Ev::Quiesce,
                Ev::Monitor2(false),
                Ev::Quiesced,
            ]
        );
    }

    /// I2: the link is up when init looks: refused, and nothing reaches the SCMI channel, the
    /// endpoint (quiesce, DBI) or SYSCFG.
    #[test]
    fn warm_start_is_refused_before_the_endpoint_and_the_channel() {
        let mut f = Fake::cold();
        f.ltssm = true;
        f.link = true;
        assert_eq!(f.run().unwrap_err(), InitError::Warm { monitor2: UP });
        assert!(f.trace.ends_with(&[Ev::Monitor2(true), Ev::Failed]));
        for ev in [
            Ev::Quiesce,
            Ev::Quiesced,
            Ev::ScmiReset,
            Ev::BringUp,
            Ev::Syscfg,
        ] {
            assert!(!f.has(ev), "{ev:?}");
        }
    }

    /// I3: LTSSM enable inherited on, link down at the warm check, link up before or during
    /// the quiesce: the second read sees it and the channel is not touched.
    #[test]
    fn link_up_during_the_quiesce_is_refused_before_the_channel() {
        for rise in [Rise::BeforeQuiesce, Rise::InQuiesce] {
            let mut f = Fake::cold();
            f.ltssm = true;
            f.rise = rise;
            assert_eq!(
                f.run().unwrap_err(),
                InitError::Quiesce(ColdError::LinkUp(UP))
            );
            assert!(!f.has(Ev::Quiesced) && !f.has(Ev::ScmiReset) && !f.has(Ev::BringUp));
            assert!(!f.h1_violated);
        }
    }

    /// I3, forced variant: a link that comes up after LTSSM enable is 0 and after the second
    /// read is not seen, and the channel is cleared while Linux could reach it. The model can
    /// only produce it by breaking H1: the ordering relies on H1.
    #[test]
    fn link_up_after_the_reread_needs_a_model_violation() {
        let mut f = Fake::cold();
        f.ltssm = true;
        f.rise = Rise::AfterReread;
        assert!(f.run().is_ok());
        assert!(f.has(Ev::ScmiReset));
        assert!(f.h1_violated, "only reachable if H1 is false");
    }

    pub(crate) fn assert_relayed_start(scmi: Result<(), ScmiNotReady>, link_timeout: bool) {
        let mut f = Fake::cold();
        f.scmi = scmi;
        f.link_timeout = link_timeout;
        let result = f.run();
        assert!(f.has(Ev::Quiesced));
        assert_eq!(f.has(Ev::BringUp), scmi.is_ok());
        assert_eq!(f.ltssm, scmi.is_ok());
        let link_up = scmi.is_ok() && !link_timeout;
        assert_eq!(f.link, link_up, "Linux needs a link to reach the channel");
        assert_eq!(f.has(Ev::EnableScmi), link_up);
        assert_eq!(f.has(Ev::ArmPerstn), link_up);
        match scmi {
            Err(reason) => assert_eq!(result.unwrap_err(), InitError::ScmiNotReady(reason)),
            Ok(()) if link_timeout => {
                assert_eq!(
                    result.unwrap_err(),
                    InitError::Endpoint(ColdError::LinkTimeout(0))
                );
            }
            Ok(()) => assert!(result.is_ok()),
        }
    }

    /// Design §6.2: a failed startup handshake leaves LTSSM and IRQ57 off.
    #[test]
    fn start_waits_for_proc1() {
        for reason in [
            ScmiNotReady::Timeout,
            ScmiNotReady::ArmTimeout,
            ScmiNotReady::RelayLineBusy {
                inte: 1,
                intf: 0,
                ints: 0,
            },
            ScmiNotReady::Wait(crate::timer::Error::Masked),
        ] {
            assert_relayed_start(Err(reason), false);
        }
    }

    /// No clock step after the quiesce is published to proc1: the clocks proc1's server reads
    /// are set before it can serve (design §5, the clock-writer audit's host assertion).
    #[test]
    fn no_clock_step_after_the_quiesce_is_published() {
        let mut f = Fake::cold();
        f.run().unwrap();
        let quiesced = f.trace.iter().position(|e| *e == Ev::Quiesced).unwrap();
        assert!(
            !f.trace[quiesced..]
                .iter()
                .any(|e| matches!(e, Ev::Clocks | Ev::Authority))
        );
    }

    /// A quiesce that fails its read-back check stops init before the channel.
    #[test]
    fn failed_quiesce_stops_before_the_channel() {
        let mut f = Fake::cold();
        f.quiesce = Err(ColdError::PreState1(0x1fb));
        assert_eq!(
            f.run().unwrap_err(),
            InitError::Quiesce(ColdError::PreState1(0x1fb))
        );
        assert!(f.trace.ends_with(&[Ev::Monitor2(false), Ev::Failed]));
        assert!(!f.has(Ev::Quiesced) && !f.has(Ev::ScmiReset));
    }

    /// I4: the Linux blocks fail (inside step 2): no log, no SCMI server, nothing after. The
    /// [`Clocks`] are not published: `clocks::init` publishes only on success
    /// (`clocks::tests::init_publishes_only_on_success`).
    #[test]
    fn failed_linux_blocks_stop_before_scmi() {
        let mut f = Fake::cold();
        f.authority = Err(Error::Hardware);
        assert_eq!(f.run().unwrap_err(), InitError::Authority(Error::Hardware));
        assert_eq!(
            f.trace,
            [Ev::PcieInitializing, Ev::Clocks, Ev::Authority, Ev::Failed]
        );
    }

    /// Handover M6: every failed prepare tells proc1 (`Abort`, which proc1's start waits for
    /// next to the quiesce), once and as its last step; a prepare that succeeds does not.
    /// proc1's side is `scmi::proc1::tests::a_failed_prepare_or_a_park_tells_proc1_at_once`.
    #[test]
    fn a_failed_prepare_tells_proc1() {
        type Case = (&'static str, fn(&mut Fake));
        let cases: [Case; 5] = [
            ("authority", |f| f.authority = Err(Error::Hardware)),
            ("warm", |f| {
                f.ltssm = true;
                f.link = true;
            }),
            ("quiesce", |f| f.quiesce = Err(ColdError::PreState1(0x1fb))),
            ("link up", |f| {
                f.ltssm = true;
                f.rise = Rise::InQuiesce;
            }),
            ("none", |_| {}),
        ];
        for (name, setup) in cases {
            let mut f = Fake::cold();
            setup(&mut f);
            let failed = f.prepare().is_err();
            assert_eq!(failed, name != "none", "{name}");
            let told = f.trace.iter().filter(|e| **e == Ev::Failed).count();
            assert_eq!(told, usize::from(failed), "{name}");
            assert_eq!(f.trace.last() == Some(&Ev::Failed), failed, "{name}");
            assert_eq!(f.has(Ev::Quiesced), !failed, "{name}");
        }
    }

    #[test]
    fn report_prints_the_plat_init_fields() {
        let mut f = Fake::cold();
        let (_, report) = f.run().unwrap();
        assert_eq!(
            format!("{report}"),
            "warm=0 ltssm_off=1 link_before_scmi=0 perstn_wait_us=3062273 link_wait_us=8204 monitor2=0x1b0000 clocks_programmed=1 \
             inte=0x2 intf=0x0 intr_at_arm_bit1=0 nvic53=1 vec53_ok=1 intr_at_arm=0x49"
        );
        let warm = InitReport {
            monitor2_at_start: UP,
            perstn_wait_us: u32::MAX,
            ..report
        };
        assert!(format!("{warm}").starts_with("warm=1 "));
        assert!(format!("{warm}").contains(" perstn_wait_us=4294967295 "));
        let arm_fault = InitReport {
            detector: DetectorReport {
                inte: 0,
                intf: 0x4,
                intr_at_arm: 0,
                nvic53: false,
                vec53_ok: true,
            },
            ..report
        };
        assert!(format!("{arm_fault}").ends_with(
            " inte=0x0 intf=0x4 intr_at_arm_bit1=- nvic53=0 vec53_ok=1 intr_at_arm=0x0"
        ));
    }

    /// RP1's registers for the real `cold::quiesce_with` and `scmi::reset_channel`: the step
    /// model above cannot see a missing read-back check. Unset registers read 0; `sticky` bits
    /// of PCIE_CONTROL cannot be cleared.
    struct Regs {
        values: std::collections::BTreeMap<usize, u32>,
        sticky: u32,
        /// (write?, address) in program order.
        log: Vec<(bool, usize)>,
        now: u64,
    }
    const AUX_CTRL: usize = 0x4001_80e4;
    impl Regs {
        fn cold(control: u32, sticky: u32) -> Self {
            let values = [
                (cold::PCIE_CONTROL, control),
                (cold::RESETS_DONE0, 1 << 26),
                // PCIe AUX clock selected: XOSC.
                (0x4001_80f0, 1),
            ];
            Self {
                values: values.into_iter().collect(),
                sticky,
                log: Vec::new(),
                now: 0,
            }
        }
        fn writes_in(&self, range: core::ops::Range<usize>) -> Vec<usize> {
            let i = self.log.iter().enumerate();
            i.filter(|(_, (w, a))| *w && range.contains(a))
                .map(|(i, _)| i)
                .collect()
        }
    }
    impl cold::Io for Regs {
        fn read(&mut self, address: usize) -> u32 {
            self.log.push((false, address));
            self.values.get(&address).copied().unwrap_or(0)
        }
        fn write(&mut self, address: usize, value: u32) {
            self.log.push((true, address));
            let old = self.values.get(&address).copied().unwrap_or(0);
            let (address, value) = match address {
                // The SET alias of the AUX clock control.
                a if a == AUX_CTRL + 0x2000 => (
                    AUX_CTRL,
                    self.values.get(&AUX_CTRL).copied().unwrap_or(0) | value,
                ),
                cold::PCIE_CONTROL => (address, value | (old & self.sticky)),
                _ => (address, value),
            };
            self.values.insert(address, value);
        }
        fn now_us(&mut self) -> u64 {
            self.now += 500;
            self.now
        }
    }
    impl scmi::Transport for Regs {
        fn take_event(&mut self) -> bool {
            unreachable!()
        }
        fn read(&mut self, _: usize) -> u32 {
            unreachable!()
        }
        fn write(&mut self, word: usize, value: u32) {
            cold::Io::write(self, scmi::SHMEM + 4 * word, value);
        }
        fn barrier(&mut self) {}
        fn notify(&mut self) {
            unreachable!()
        }
    }
    /// The real quiesce, link read and channel reset on [`Regs`]; the other steps succeed.
    impl PrepareSteps for Regs {
        fn pcie_initializing(&mut self) {}
        fn clocks(&mut self) -> Result<bool, ColdError> {
            Ok(true)
        }
        fn authority(&mut self) -> Result<(Clocks, linux_blocks::Report), Error> {
            Ok((
                CLOCKS,
                linux_blocks::Report {
                    released: [0; 3],
                    pending: [0; 3],
                },
            ))
        }
        fn monitor2(&mut self) -> u32 {
            cold::Io::read(self, cold::PCIE_MONITOR2)
        }
        fn quiesce(&mut self) -> Result<u32, ColdError> {
            cold::quiesce_with(self)
        }
        fn quiesced(&mut self) {}
        fn failed(&mut self) {}
    }

    impl StartSteps for Regs {
        type NotReady = core::convert::Infallible;
        fn install_scmi(&mut self) -> Result<(), Self::NotReady> {
            scmi::reset_channel(self);
            Ok(())
        }
        fn bring_up(&mut self) -> Result<(u32, u32, u32), ColdError> {
            Ok((PERSTN_US, LINK_US, UP))
        }
        fn release_syscfg(&mut self) -> Result<(), ColdError> {
            Ok(())
        }
        fn enable_scmi(&mut self) {}
        fn arm_perstn(&mut self) -> DetectorReport {
            DetectorReport::default()
        }
    }
    const SHMEM: core::ops::Range<usize> = scmi::SHMEM..scmi::SHMEM + 256;
    /// NVIC ISER0..7 and ISPR0..7: no line is enabled or pended.
    const NVIC_SET: [core::ops::Range<usize>; 2] =
        [0xe000_e100..0xe000_e120, 0xe000_e200..0xe000_e220];

    /// I1 / I3 on the registers: LTSSM enable that stays set after the quiesce's write fails
    /// prepare with no write to the SCMI area; when it clears, the area is first written after
    /// the PCIE_CONTROL read-back and the second link read. Failed prepare leaves the NVIC alone.
    #[test]
    fn ltssm_read_back_guards_the_scmi_area() {
        let mut stuck = Regs::cold(cold::LTSSM_ENABLE, cold::LTSSM_ENABLE);
        assert_eq!(
            prepare::<_, ScmiNotReady>(&mut stuck, |_| Ok(()), |_, _| {}).err(),
            Some(InitError::Quiesce(ColdError::PreState1(0x1fb)))
        );
        assert!(
            stuck
                .writes_in(cold::PCIE_CONTROL..cold::PCIE_CONTROL + 4)
                .len()
                >= 3
        );
        assert!(stuck.writes_in(SHMEM).is_empty());

        let mut r = Regs::cold(cold::LTSSM_ENABLE, 0);
        let (_, quiesced) = prepare::<_, ScmiNotReady>(&mut r, |_| Ok(()), |_, _| {})
            .ok()
            .unwrap();
        let report = start(&mut r, quiesced).unwrap();
        assert!(report.ltssm_off);
        let first = r.writes_in(SHMEM)[0];
        let reads = |address| {
            let i = r.log.iter().enumerate();
            i.filter(move |(_, e)| **e == (false, address))
                .map(|(i, _)| i)
        };
        assert!(reads(cold::PCIE_CONTROL).all(|i| i < first));
        assert_eq!(reads(cold::PCIE_MONITOR2).count(), 2);
        assert!(reads(cold::PCIE_MONITOR2).all(|i| i < first));
        assert_eq!(r.writes_in(SHMEM).len(), 65, "64 zeroes, then FREE");
        for range in NVIC_SET {
            assert!(stuck.writes_in(range).is_empty());
        }
    }
}
