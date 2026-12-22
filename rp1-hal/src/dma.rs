//! RP1 DMA controller (Synopsys DW AXI DMAC, eight channels): single-block transfers between
//! shared SRAM and SRAM or a PIO FIFO.
//!
//! Register evidence: [`crate::pac::dw_axi_dmac`]; address map, ownership and HW results:
//! `docs/dma.md`.
//!
//! The controller is one block (one reset, one clock, one interrupt line), so it is declared
//! whole (`dma = {}`) by one core. [`Token::init`] starts clk_dma at 100 MHz (held by the SCMI
//! server for a declared DMA block), releases the reset, soft-resets the DMAC and returns the
//! eight [`Channel`]s. Channels are independent (the channel-enable register has per-channel
//! write enables, so no read-modify-write is shared).
//!
//! # Addresses
//! The DMAC is a 40-bit bus master and does not use the processor's 32-bit map (DOC: RP1
//! Peripherals §2.2, table 1). [`BusAddr::from_proc`] translates the processor addresses it can
//! reach; processor-local ISRAM/DSRAM (stacks, ordinary `static`s) and the ROM are not visible
//! to the DMAC. Linux DDR is reached either through the outbound ATU window for shared DDR
//! (processor `0x8000_0000 + x` = bus `0x80_0000_0000 + x`) or through
//! the PCIe direct-mapped space, where host physical address `p` is bus
//! `0x10_0000_0000 + p` ([`BusAddr::host_phys`], the RP1 `dma-ranges` Linux uses).
//!
//! # Ordering
//! The Cortex-M3 has no data cache, so no cache maintenance is needed. Channel setup writes are
//! posted without `dsb`. Before the channel is armed and enabled, a compiler fence + `dsb`
//! ([`rp1_proto::barrier`]) completes every earlier CPU store to the source buffer and keeps
//! the compiler from moving buffer stores past the enable. An IRQ-backed start then reads the
//! signal enable back before CHEN. Completion is reported only after
//! `DMA_TFR_DONE` *and* the channel-enable bit cleared, followed by the same barrier.
//! All blocks set `NonPosted_LastWrite_En` and explicitly select non-bufferable `AW_CACHE`.
//! HYP: the final response covers earlier writes and establishes acceptance at the shared
//! PCIe ordering point before later CPU window stores (see `docs/dma.md` for evidence limits).
//! This does not mean a posted PCIe write has already reached host DDR.
//! Cancellation stops the engine's buffer accesses, but does not drain accepted remote writes.
//!
//! # Cancellation
//! A transfer holds both endpoints and exclusive access to the channel.
//! Cancellation requests graceful disable, then checks for a terminal state with a bounded
//! number of MMIO accesses. A running or ambiguous channel retains its endpoints. Drop requests
//! the same stop and quarantines the slots if it cannot prove quiescence. A forgotten transfer
//! leaves its pool claims and the channel's in-flight state intact.
//!
//! Declaring DMA and a wait timer on a verified core binds IRQ40 for WFE waits and
//! terminal wakers. Set `dma.irq = false` for polling-only firmware.
use crate::{
    Try,
    clocks::Clocks,
    linux_blocks::Mmio,
    pac::dw_axi_dmac::{
        BASE, CHANNEL_BASE, CHANNEL_STRIDE, MAX_BLOCK_TS, cfg2, ch, common, ctl_h, ctl_l, int,
    },
    scmi::{Generator, Kind, PhysicalState, RP1_CLOCKS, Registers, Round, id},
    timer::{self, Deadline, Timer, WaitTimer, read_instant},
};
mod irq;
use irq::Line;
mod pio;
mod pool;
use irq::Phase;
use pio::Gate;
pub use pio::{PioFifo, PioRequests, PioTransfer, PioTx, PioTxTransfer, TxDrain, TxStartError};
use pool::EngineClaim;
pub use pool::{Lease, Pool};

/// IRQ-backed waits and timer-bounded cancellation of a transfer, from
/// `transfer.blocking(&mut timer)`, which binds the dedicated wait timer once.
///
/// The adaptor exists in both completion modes; each method carries its own bound.
/// `wait_until` needs an [`Irq`] channel. `cancel_until` works in either mode: the timer
/// bounds the stop recheck, not the delivery of completion.
pub struct Blocking<'a, T> {
    transfer: &'a mut T,
    timer: &'a mut WaitTimer,
}

/// Explicitly polled operations of a channel or transfer, from `x.polling()`.
///
/// The adaptor exists in both completion modes; each method carries its own bound.
/// `wait_until` and [`Channel`]'s `copy_until` need a [`Polled`] channel, because IRQ40
/// delivery owns completion on an [`Irq`] channel; on such a channel the adaptor still
/// exists, and `PioTxTransfer`'s `prefill_until` is its only method.
pub struct Polling<'a, T>(&'a mut T);

/// Cap on a cancellation's deadline, in timer ticks (µs) after the entry sample; chosen below
/// the 1 ms stop criterion of `docs/dma.md`, which stays a hardware acceptance check (nothing
/// bounds the time from entry to the entry sample). The cap is used two ways:
/// - PIO transfers (`cancel_until`, `try_cancel`, a fault stop, Drop's step) admit a proof only
///   if a timer read after it is before the capped deadline (`Deadline::check` is strict); a
///   later proof returns `Recovering` and leaves the claims for reclaim.
/// - Raw and leased `cancel_until` use it only to end the timer-backed recheck: a stop seen by
///   the first request is accepted at once, and at the deadline one final stop check decides,
///   without a timestamp check after it.
const CANCEL_BOUND_US: u32 = 999;
/// Device looks before a wait reports that no interrupt will follow. One settles a bit that
/// latched during the last clear. The rest only bound the spin: no stall has been measured,
/// and a permanent one fails for any count.
const RECHECKS: u8 = 8;
/// IRQ40 completion on the core selected by the DMA declaration.
#[derive(Debug)]
pub struct Irq<const CORE: u8, G = ()>(core::marker::PhantomData<(*mut (), G)>);

/// Explicitly polled completion on the core selected by the DMA declaration.
#[derive(Debug)]
pub struct Polled<const CORE: u8, G = ()>(core::marker::PhantomData<G>);

impl<const CORE: u8, G> Polled<CORE, G> {
    #[doc(hidden)]
    pub const fn __new() -> Self {
        Self(core::marker::PhantomData)
    }
}

mod mode {
    use super::*;

    pub trait Sealed {}
    impl<const CORE: u8, G> Sealed for Irq<CORE, G> {}
    impl<const CORE: u8, G> Sealed for super::Polled<CORE, G> {}

    pub trait Interrupt: Mode {}
    impl<const CORE: u8, G: Gate> Interrupt for Irq<CORE, G> {}

    pub trait Polled: Mode {}
    impl<const CORE: u8, G: Gate> Polled for super::Polled<CORE, G> {}
}

/// Completion mode and request capability selected by the DMA declaration.
#[doc(hidden)]
pub trait Mode: mode::Sealed {
    type Gate: Gate;
    const CORE: u8;
    const INTERRUPT: bool;
}

impl<const CORE: u8, G: Gate> Mode for Irq<CORE, G> {
    type Gate = G;
    const CORE: u8 = CORE;
    const INTERRUPT: bool = true;
}

impl<const CORE: u8, G: Gate> Mode for Polled<CORE, G> {
    type Gate = G;
    const CORE: u8 = CORE;
    const INTERRUPT: bool = false;
}

/// clk_dma (DOC: RP1 Peripherals ch. 9, and the stock firmware's setting).
pub const CLOCK_HZ: u32 = 100_000_000;
// RESETS CTRL0 bit 3 = DMA (rp1_hal::linux_blocks::ALLOWED).
const RESETS_CLR0: usize = 0x4001_7000;
const RESETS_DONE0: usize = 0x4001_4018;
const RESET_BIT: u32 = 1 << 3;
const INIT_TIMEOUT_US: u32 = 10_000;
/// AXI burst length in beats per channel: Linux `snps,axi-max-burst-len` of rp1.dtsi, which
/// matches the datasheet's FIFO depths (8 beats on channels 0 and 1, 4 on the others). ARLEN /
/// AWLEN take `beats - 1` (AXI encoding, Linux `DWAXIDMAC_ARWLEN_*`); Linux writes the DT value
/// unchanged (one beat more than the FIFO), this driver writes `beats - 1`.
const BURST: [u32; 8] = [8, 8, 4, 4, 4, 4, 4, 4];
/// Largest transfer width: the 128-bit master (`snps,data-width = <4>`).
const MAX_WIDTH_LOG2: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// Invalid length, an overlapping range, or more than one block.
    Invalid,
    /// The complete range is outside the DMA-visible memory allowed by this API.
    NotDmaVisible,
    /// Stale clocks or a stopped DMA clock.
    Precondition,
    /// The transfer or reset deadline elapsed.
    Timeout,
    /// The channel reported a decode, slave or other bus error.
    Bus(u32),
    /// The channel, FIFO or pool slot is in use, or its last transfer is not retired.
    /// Nothing was started.
    Busy,
    /// Graceful stop or retirement is still unconfirmed.
    Recovering,
    /// The claims stay held for the firmware epoch, whatever outcome came first. The bits are
    /// every CH_INTSTATUS bit seen: an external abort sets CH_ABORTED and leaves the engine's
    /// stop unproven. Otherwise the engine stopped, and either its faulted ACK cannot prove
    /// that the PIO request was consumed or its status cannot be acknowledged.
    Quarantined(u32),
    /// Explicit cancellation interrupted a transfer.
    Cancelled,
    /// Invalid deadline or unavailable thread-mode timer context.
    Wait(timer::Error),
}

/// An address on the RP1 40-bit system bus, as the DMAC issues it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusAddr(pub u64);

impl BusAddr {
    /// Shared SRAM, 64 KiB (DOC: processor 0x2000_0000 = system 0xC0_2000_0000).
    pub const SRAM: u64 = 0xc0_2000_0000;
    /// APB / AHB peripherals (DOC: processor 0x4000_0000..0x4019_0000 = system 0xC0_4000_0000..).
    pub const PERIPHERALS: u64 = 0xc0_4000_0000;
    /// Outbound ATU space (DOC: system 0x80_0000_0000; the processor window 0x8000_0000 is its
    /// first 1 GiB).
    pub const ATU: u64 = 0x80_0000_0000;
    /// PCIe address of host physical 0 through the direct-mapped outbound space (DOC: RP1
    /// `dma-ranges` in the Linux DT).
    pub const HOST_PHYS: u64 = 0x10_0000_0000;

    /// Translates a processor address. Fails for addresses the DMAC cannot reach.
    pub const fn from_proc(address: usize) -> Result<Self, Error> {
        let a = address as u64;
        Ok(Self(match a {
            0x2000_0000..0x2001_0000 => Self::SRAM + (a - 0x2000_0000),
            0x4000_0000..0x4019_0000 => Self::PERIPHERALS + (a - 0x4000_0000),
            0x8000_0000..0xc000_0000 => Self::ATU + (a - 0x8000_0000),
            _ => return Err(Error::NotDmaVisible),
        }))
    }
    /// Host (BCM2712) physical address through the PCIe direct-mapped outbound space.
    pub const fn host_phys(phys: u64) -> Self {
        Self(Self::HOST_PHYS + phys)
    }
    fn range(self, len: u32) -> Result<Self, Error> {
        if self
            .0
            .checked_add(u64::from(len))
            .is_none_or(|end| end > 1 << 40)
        {
            return Err(Error::Invalid);
        }
        Ok(self)
    }
}

fn generator() -> Generator {
    let Kind::Linux(clk) = RP1_CLOCKS[id::DMA as usize].kind else {
        unreachable!()
    };
    clk
}
fn clock_current(io: &mut impl Registers) -> Result<(), Error> {
    if generator().state(io)
        == Some(PhysicalState {
            rate_hz: CLOCK_HZ,
            enabled: true,
        })
    {
        Ok(())
    } else {
        Err(Error::Precondition)
    }
}
impl From<timer::Error> for Error {
    fn from(error: timer::Error) -> Self {
        match error {
            timer::Error::Timeout => Self::Timeout,
            other => Self::Wait(other),
        }
    }
}

// Startup-only register handshake. The timer IRQ need not be configured at this point.
fn wait_init(io: &mut impl Registers, address: usize, mask: u32, value: u32) -> Result<(), Error> {
    let end = Deadline::after_ticks(read_instant(io), INIT_TIMEOUT_US)?;
    loop {
        let remaining = end.check(read_instant(io));
        if io.read(address) & mask == value {
            return Ok(());
        }
        remaining?;
        core::hint::spin_loop();
    }
}

/// Sole ownership of the DMA controller, issued by generated resources.
#[derive(Debug)]
pub struct Token<M: Mode> {
    _mode: M,
    _private: core::marker::PhantomData<core::cell::Cell<()>>,
}
/// `?` on a failed [`Token::init`].
impl<R> From<crate::InitError<R, Error>> for Error {
    fn from(e: crate::InitError<R, Error>) -> Self {
        e.error
    }
}
impl<M: Mode> Token<M> {
    /// # Safety
    /// Generated resources only: one core owns the DMAC, its reset and clock. Linux's
    /// `rp1_dma` node and its `dmas` consumers must be disabled; SCMI must hold clk_dma.
    pub const unsafe fn new(mode: M) -> Self {
        Self {
            _mode: mode,
            _private: core::marker::PhantomData,
        }
    }
    /// Starts clk_dma at 100 MHz, releases the DMA reset, soft-resets the DMAC, disables every
    /// channel and enables the controller. An IRQ-bound token also starts IRQ40 delivery.
    /// On error the token comes back in [`InitError`](crate::InitError) for a retry.
    #[doc(hidden)]
    pub fn init(self, clocks: &Clocks) -> Result<Dma<M>, crate::InitError<Self, Error>> {
        if !clocks.still_current() {
            return Err(crate::InitError::new(Error::Precondition, self));
        }
        match start(&mut Mmio).and_then(|()| {
            if M::INTERRUPT {
                Line::<M>::start(&mut Mmio)?;
            }
            Ok(())
        }) {
            Ok(()) => Ok(Dma { _token: self }),
            Err(error) => Err(crate::InitError::new(error, self)),
        }
    }
}

fn start(io: &mut impl Registers) -> Result<(), Error> {
    let clk = generator();
    let (aux, div, _) = clk
        .choose(CLOCK_HZ, Round::Down)
        .ok_or(Error::Precondition)?;
    if clk.state(io).is_none_or(|s| s.rate_hz != CLOCK_HZ) {
        clk.program(io, aux, div);
    }
    clk.set_enabled(io, true);
    clock_current(io)?;
    io.write(RESETS_CLR0, RESET_BIT);
    wait_init(io, RESETS_DONE0, RESET_BIT, RESET_BIT)?;
    io.write(BASE + common::RESET, 1);
    wait_init(io, BASE + common::RESET, 1, 0)?;
    for n in 0..8 {
        let c = channel_base(n);
        io.write(c + ch::INTSIGNAL_ENA, 0);
        io.write(c + ch::INTSTATUS_ENA, 0);
        io.write(c + ch::INTCLEAR, int::ALL);
    }
    // Channel enables are cleared by the soft reset; clear them explicitly as Linux does.
    io.write(BASE + common::CHEN, 0xff << common::CHEN_WE_SHIFT);
    io.write(BASE + common::CFG, common::CFG_DMAC_EN);
    Ok(())
}

const fn channel_base(n: u8) -> usize {
    BASE + CHANNEL_BASE + n as usize * CHANNEL_STRIDE
}

/// An initialized DMA controller. The generated channel set holds this owner.
pub struct Dma<M: Mode> {
    _token: Token<M>,
}

impl<M: Mode> Dma<M> {
    /// Check all hardware channel slots, including reserved channels.
    #[doc(hidden)]
    pub fn __check_idle(&self) -> Result<(), Error> {
        check_controller_idle(&mut Mmio)
    }

    /// Return the controller to the generated declaration.
    ///
    /// # Safety
    /// The caller must own all issued channels and have obtained an idle proof for each
    /// one with no intervening access. Raw users must separately retire any remote memory.
    #[doc(hidden)]
    pub unsafe fn __try_free(self) -> Result<Token<M>, crate::FreeError<Self, Error>> {
        match release_controller(&mut Mmio) {
            Ok(()) => Ok(self._token),
            Err(error) => Err(crate::FreeError {
                driver: self,
                error,
            }),
        }
    }

    /// Issue a channel named in the owning core's declaration.
    ///
    /// # Safety
    /// Generated resources only: issue each selected channel exactly once. Select the PIO
    /// request capability only on the core that also owns PIO.
    #[doc(hidden)]
    pub unsafe fn channel<const N: u8>(&mut self) -> Channel<N, M> {
        const { assert!(N < 8) };
        Channel {
            state: State::Idle,
            gate: M::Gate::fresh(),
            _local: core::marker::PhantomData,
        }
    }
}

fn check_controller_idle(io: &mut impl Registers) -> Result<(), Error> {
    if io.read(BASE + common::CHEN) & 0xff != 0 || io.read(BASE + common::CHEN_H) & 0xff != 0 {
        Err(Error::Busy)
    } else {
        Ok(())
    }
}

fn release_controller(io: &mut impl Registers) -> Result<(), Error> {
    check_controller_idle(io)?;
    for n in 0..8 {
        let c = channel_base(n);
        // An abort cannot be upgraded to a release proof by clearing its status.
        let status = io.read(c + ch::INTSTATUS);
        if status & int::CH_ABORTED != 0 {
            return Err(Error::Quarantined(status));
        }
    }
    for n in 0..8 {
        let c = channel_base(n);
        io.write_relaxed(c + ch::INTSIGNAL_ENA, 0);
        io.write_relaxed(c + ch::INTCLEAR, !int::CH_ABORTED);
        let status = io.read(c + ch::INTSTATUS);
        if status & int::CH_ABORTED != 0 {
            return Err(Error::Quarantined(status));
        }
        if status != 0 {
            return Err(Error::Recovering);
        }
    }
    io.write_relaxed(BASE + common::COMMON_INTSIGNAL_ENA, 0);
    let status = io.read(BASE + common::COMMON_INTSTATUS);
    io.write(BASE + common::COMMON_INTCLEAR, status);
    if io.read(BASE + common::COMMON_INTSTATUS) != 0 {
        return Err(Error::Recovering);
    }
    // Preserve status capture enables on a failed release so the returned driver can retry.
    for n in 0..8 {
        io.write_relaxed(channel_base(n) + ch::INTSTATUS_ENA, 0);
    }
    io.write_relaxed(BASE + common::COMMON_INTSTATUS_ENA, 0);
    io.write(BASE + common::CFG, 0);
    Ok(())
}

/// Timer-backed recheck shared by transfers and generated controller sets.
#[doc(hidden)]
pub fn __stop_until(
    wait: &mut WaitTimer,
    end: Deadline,
    stop: impl FnMut() -> Result<(), Error>,
) -> Result<(), Error> {
    stop_until(
        |end, probe| wait.thread_context()?.wait_until(end, probe),
        end,
        stop,
    )
}

type StopProbe<'a> = &'a mut dyn FnMut() -> Option<Result<(), Error>>;

#[inline(always)]
fn stop_until(
    wait: impl FnOnce(Deadline, StopProbe<'_>) -> Result<Result<(), Error>, timer::Error>,
    end: Deadline,
    mut stop: impl FnMut() -> Result<(), Error>,
) -> Result<(), Error> {
    let entered = Timer::new().now();
    // Cleanup must request the stop even if the context or deadline rules out a wait.
    match stop() {
        Err(Error::Recovering) => {}
        result => return result,
    }
    let limit = Deadline::after_ticks(entered, CANCEL_BOUND_US)?;
    let end = end.earlier(limit);
    // The timer bounds the stop recheck even if there is no DMA event. A deadline that passed
    // during the first request ends the wait at once and is rechecked like any other.
    let result = wait(end, &mut || match stop() {
        Err(Error::Recovering) => None,
        result => Some(result),
    });
    match result {
        Ok(result) => result,
        Err(timer::Error::Timeout) => stop(),
        Err(error) => Err(error.into()),
    }
}

/// One initialized channel. Linux numbering: channels 0 and 1 have 8-beat FIFOs.
#[derive(Debug)]
pub struct Channel<const N: u8, M: Mode> {
    state: State,
    gate: M::Gate,
    _local: core::marker::PhantomData<(core::cell::Cell<()>, M)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Active,
    Stopping,
    /// The stop can no longer be proven: an abort, or status lost during its acknowledge.
    Aborted,
}

/// Transfer width log2 (bytes) for a copy: the largest power of two dividing both addresses and
/// the length, at most 16 bytes (Linux `axi_chan_get_xfer_width`).
pub const fn width_log2(src: u64, dst: u64, len: u32) -> u32 {
    let w = (src | dst | len as u64 | (1 << MAX_WIDTH_LOG2)).trailing_zeros();
    if w > MAX_WIDTH_LOG2 {
        MAX_WIDTH_LOG2
    } else {
        w
    }
}
/// Bytes one block can carry at the width chosen for `src`, `dst` and `len`.
pub const fn max_block_bytes(width_log2: u32) -> u32 {
    let max = (MAX_BLOCK_TS as u64) << width_log2;
    if max > u32::MAX as u64 {
        u32::MAX
    } else {
        max as u32
    }
}

impl<const N: u8, M: Mode> Channel<N, M> {
    /// Starts one local SRAM-to-SRAM block. Admission errors leave both leases as they were.
    pub fn try_start<'t>(
        &'t mut self,
        src: &'t mut Lease<'_>,
        dst: &'t mut Lease<'_>,
    ) -> Result<Transfer<'t, M>, Error> {
        self.gate.admit()?;
        start_leased::<M>(&mut Mmio, N, &mut self.state, src, dst)
    }

    /// Select explicit polling for whole copies.
    pub fn polling(&mut self) -> Polling<'_, Self> {
        Polling(self)
    }

    /// Start a single block with caller-managed bus addresses.
    ///
    /// # Safety
    /// Keep the complete, non-overlapping ranges valid and reserved even if the transfer is
    /// dropped or forgotten. Until quiescence is proven, no Rust reference may cover the
    /// destination, nothing else may write either range, and neither range may be memory
    /// the program relies on through Rust references. If the handle is lost, maintain these
    /// requirements for the firmware epoch. The caller must independently establish remote
    /// drain and window stability before reusing or publishing remote memory. Addresses must
    /// not change this controller, its clocks, firmware state, or any concurrently accessed
    /// memory.
    pub unsafe fn start_raw(
        &mut self,
        src: BusAddr,
        dst: BusAddr,
        len: u32,
    ) -> Result<RawTransfer<'_, M>, Error> {
        self.gate.admit()?;
        start_block::<M>(&mut Mmio, N, &mut self.state, src, dst, len)?;
        Ok(RawTransfer::new(N, &mut self.state))
    }

    /// Acknowledge an externally aborted channel after an independent drain.
    /// A retained PIO request keeps the channel quarantined for the firmware epoch.
    ///
    /// # Safety
    /// The caller must establish that all outstanding operations are drained. CH_ABORTED,
    /// a cleared enable bit and a CPU barrier alone do not establish that condition.
    pub unsafe fn acknowledge_external_abort(&mut self) -> Result<(), Error> {
        self.acknowledge_abort(&mut Mmio)
    }

    fn acknowledge_abort(&mut self, io: &mut impl Registers) -> Result<(), Error> {
        self.gate.prepare_recovery(io)?;
        let status = terminal_status::<M>(io, N);
        if enabled(io, N) || status & int::CH_ABORTED == 0 {
            return Err(Error::Recovering);
        }
        self.state = State::Aborted;
        self.gate.check()?;
        if acknowledge_status::<M>(io, N, status).is_err() {
            return Err(Error::Recovering);
        }
        self.state = State::Idle;
        Ok(())
    }

    /// Recheck a stop, including one left behind by a forgotten transfer. On an idle channel
    /// it clears a fault that latched after the last transfer, which refuses starts as `Busy`.
    /// A forgotten SRAM or RX transfer can still be sent a graceful disable request.
    /// Returns success only after the channel's terminal status has been acknowledged.
    /// A retained TX claim refuses channel recovery. Use the TX endpoint to halt its SM.
    /// Only the original PIO transfer can retire its request and return the claims.
    pub fn try_recover(&mut self) -> Result<(), Error> {
        self.recover(&mut Mmio)
    }

    fn recover(&mut self, io: &mut impl Registers) -> Result<(), Error> {
        self.gate.prepare_recovery(io)?;
        recover_channel::<M>(io, N, &mut self.state)?;
        self.gate.check()
    }
}

#[inline(never)]
fn start_leased<'t, M: Mode>(
    io: &mut impl Registers,
    n: u8,
    state: &'t mut State,
    src: &'t mut Lease<'_>,
    dst: &'t mut Lease<'_>,
) -> Result<Transfer<'t, M>, Error> {
    let len = src.len();
    if len != dst.len() {
        return Err(Error::Invalid);
    }
    let (source, destination) = (src.address()?, dst.address()?);
    // Mark both slots before enable. Even an unwinding admission keeps the claim if
    // the enable may have made it to the engine. Every returned admission error precedes it.
    let mut src = src.hand_to_engine();
    let mut dst = dst.hand_to_engine();
    if let Err(error) = start_block::<M>(io, n, state, source, destination, len) {
        src.return_to_cpu();
        dst.return_to_cpu();
        return Err(error);
    }
    Ok(Transfer {
        raw: RawTransfer::new(n, state),
        src,
        dst,
    })
}

impl<const N: u8, M: Mode> Polling<'_, Channel<N, M>> {
    /// Copies equal-length pool leases using bounded polling in thread mode.
    /// An elapsed deadline returns `Timeout` before the block starts. A timeout after the start
    /// requests the stop. On an unconfirmed stop, both leases remain quarantined and yield
    /// empty slices.
    pub fn copy_until(
        &mut self,
        src: &mut Lease<'_>,
        dst: &mut Lease<'_>,
        end: Deadline,
    ) -> Result<(), Error>
    where
        M: mode::Polled,
    {
        let channel = &mut *self.0;
        channel.gate.admit()?;
        copy_leases::<M>(N, &mut channel.state, src, dst, end)
    }
}

#[inline(never)]
fn copy_leases<M: Mode>(
    n: u8,
    state: &mut State,
    src: &mut Lease<'_>,
    dst: &mut Lease<'_>,
    end: Deadline,
) -> Result<(), Error> {
    rp1_rt::interrupt::ThreadGuard::new().map_err(timer::Error::from)?;
    copy_accepted::<M, _>(&mut Mmio, n, state, src, dst, end, clock_current)
}

/// An elapsed or out-of-horizon deadline is refused before the clock check, and checked again
/// just before the block starts.
fn copy_accepted<M: Mode, R: Registers>(
    io: &mut R,
    n: u8,
    state: &mut State,
    src: &mut Lease<'_>,
    dst: &mut Lease<'_>,
    end: Deadline,
    clock: impl FnOnce(&mut R) -> Result<(), Error>,
) -> Result<(), Error> {
    if *state != State::Idle {
        return Err(Error::Busy);
    }
    end.check(read_instant(io))?;
    clock(io)?;
    end.check(read_instant(io))?;
    let mut transfer = start_leased::<M>(io, n, state, src, dst)?;
    transfer.raw.wait_or_stop(io, end)
}

/// A running or quarantined local transfer. A cancelled destination may contain a
/// prefix or the whole block. Inspect the transfer outcome before using the destination.
#[must_use]
pub struct Transfer<'t, M: Mode> {
    raw: RawTransfer<'t, M>,
    src: EngineClaim<'t>,
    dst: EngineClaim<'t>,
}

impl<M: Mode> Transfer<'_, M> {
    /// Observe completion once, issuing a graceful stop on a bus error.
    /// `Ok(Try::WouldBlock)` means no outcome is proven yet.
    pub fn try_complete(&mut self) -> Result<Try<()>, Error> {
        self.raw.try_complete()
    }

    /// Bind the dedicated wait timer for IRQ40 waits and timer-bounded cancellation.
    pub fn blocking<'a>(&'a mut self, timer: &'a mut WaitTimer) -> Blocking<'a, Self> {
        Blocking {
            transfer: self,
            timer,
        }
    }

    /// Select explicit polling for completion waits.
    pub fn polling(&mut self) -> Polling<'_, Self> {
        Polling(self)
    }

    /// Request graceful disable and make one bounded stop check.
    /// On `Recovering`, this handle still holds both slots for the engine.
    pub fn try_cancel(&mut self) -> Result<(), Error> {
        self.raw.try_cancel()
    }

    /// Await the proven outcome. See [`RawTransfer::completed`].
    pub async fn completed(&mut self) -> Result<(), Error>
    where
        M: mode::Interrupt,
    {
        self.raw.completed().await
    }

    /// CH_INTSTATUS captured before the terminal ACK, or the unacknowledged abort status.
    /// Returns zero until either is available.
    pub fn terminal_status(&self) -> u32 {
        self.raw.terminal_status
    }

    /// End the borrow after a terminal observation and ACK, returning the transfer outcome
    /// (`Ok(outcome)`, where the outcome is `Result<(), Error>`).
    /// If quiescence is unconfirmed, `Err` returns the handle, which continues to guard the slots.
    pub fn try_reclaim(self) -> Result<Result<(), Error>, Self> {
        self.reclaim(&mut Mmio)
    }

    fn reclaim(mut self, io: &mut impl Registers) -> Result<Result<(), Error>, Self> {
        match self.raw.poll(io) {
            Some(result) if *self.raw.state == State::Idle => Ok(result),
            _ => Err(self),
        }
    }

    fn release_on_drop(&mut self, io: &mut impl Registers) {
        if *self.raw.state == State::Idle || self.raw.stop(io, Error::Cancelled).is_ok() {
            self.src.return_to_cpu();
            self.dst.return_to_cpu();
        }
        // When the stop is unconfirmed or unwinds, both slots stay with the engine.
    }
}

impl<M: Mode> Blocking<'_, Transfer<'_, M>> {
    /// Request cancellation, then recheck in thread mode using the dedicated timer.
    ///
    /// A stop seen by the first request succeeds at once. Otherwise the recheck runs until the
    /// earlier of `end` and 999 µs after entry, and at that deadline one final stop check
    /// decides. An elapsed `end` still requests the stop and makes that final check. With IRQ40
    /// masked, a stop missed by the initial checks may be reported only at the alarm.
    pub fn cancel_until(&mut self, end: Deadline) -> Result<(), Error> {
        self.transfer.raw.cancel_until(self.timer, end)
    }

    /// Wait for IRQ40 in thread mode until `end`.
    ///
    /// A timeout retains the claims, and the same handle can wait again.
    /// Use cancellation to request a stop. A final deadline probe can still
    /// establish completion if the timer and DMA IRQ race; an elapsed `end` makes only
    /// that probe.
    pub fn wait_until(&mut self, end: Deadline) -> Result<(), Error>
    where
        M: mode::Interrupt,
    {
        self.transfer.raw.wait_irq(self.timer, end)
    }
}

impl<M: Mode> Polling<'_, Transfer<'_, M>> {
    /// Explicitly poll against one absolute deadline in thread mode.
    /// A timeout has the same meaning as in [`Blocking::wait_until`]; an elapsed `end`
    /// makes one final probe.
    pub fn wait_until(&mut self, end: Deadline) -> Result<(), Error>
    where
        M: mode::Polled,
    {
        self.0.raw.wait_polled(end)
    }
}

impl<M: Mode> Drop for Transfer<'_, M> {
    fn drop(&mut self) {
        self.release_on_drop(&mut Mmio);
    }
}

/// The completion step that the IRQ waits of [`RawTransfer`] and [`PioTransfer`] share. The two
/// differ only in what one look at the device proves (`poll`) and in when IRQ40 can still bring
/// evidence (`expects_irq`).
trait Observed<M: Mode> {
    fn channel(&self) -> u8;

    /// Look at the device once. `None`: no proof yet.
    fn poll(&mut self, io: &mut impl Registers) -> Option<Result<(), Error>>;

    /// IRQ40 can still bring new evidence.
    fn expects_irq(&self) -> bool;

    /// The probe a wait runs per piece of IRQ40 evidence: [`recheck`], placed by each type.
    fn step(&mut self, io: &mut impl Registers) -> Option<Result<(), Error>>;

    /// Maps a wait's result once its deadline has passed.
    fn at_deadline(&self, result: Result<(), Error>) -> Result<(), Error>;

    /// Before a wait: with no IRQ to come, the device alone decides.
    fn probe_before_irq_wait(
        &mut self,
        io: &mut impl Registers,
        end: Deadline,
    ) -> Option<Result<(), Error>> {
        if self.expects_irq() {
            return None;
        }
        if let Err(error) = check_wait_horizon(end, read_instant(io)) {
            return Some(Err(error));
        }
        self.step(io)
    }

    /// `wait`: IRQ40 in thread mode until `end`.
    fn wait_irq(&mut self, wait: &mut WaitTimer, end: Deadline) -> Result<(), Error>
    where
        M: mode::Interrupt,
    {
        let mut context = wait.thread_context()?;
        Line::<M>::admit_line()?;
        if let Some(result) = self.probe_before_irq_wait(&mut Mmio, end) {
            return result;
        }
        let n = self.channel();
        let result = Line::<M>::wait(n, &mut context, end, &mut || self.step(&mut Mmio));
        self.at_deadline(result)
    }

    /// `completed`: the async form of [`Self::wait_irq`].
    async fn await_irq(&mut self) -> Result<(), Error>
    where
        M: mode::Interrupt,
    {
        // Admission precedes every device access, including a PIO request ACK.
        Line::<M>::admit()?;
        if !self.expects_irq()
            && let Some(result) = self.step(&mut Mmio)
        {
            return result;
        }
        let n = self.channel();
        Line::<M>::completed(n, || self.step(&mut Mmio)).await
    }
}

/// Poll once for an IRQ, or a bounded number of times if no IRQ can follow.
#[inline(always)]
fn recheck<M: Mode>(
    transfer: &mut impl Observed<M>,
    io: &mut impl Registers,
) -> Option<Result<(), Error>> {
    for _ in 0..RECHECKS {
        let result = transfer.poll(io);
        if result.is_some() || transfer.expects_irq() {
            return result;
        }
    }
    Some(Err(Error::Recovering))
}

/// A block with caller-managed DMA memory. A stop here proves local engine quiescence only.
#[must_use]
pub struct RawTransfer<'a, M: Mode> {
    n: u8,
    state: &'a mut State,
    result: Option<Result<(), Error>>,
    terminal_status: u32,
    _local: core::marker::PhantomData<(core::cell::Cell<()>, M)>,
}

impl<'a, M: Mode> RawTransfer<'a, M> {
    fn new(n: u8, state: &'a mut State) -> Self {
        Self {
            n,
            state,
            result: None,
            terminal_status: 0,
            _local: core::marker::PhantomData,
        }
    }

    /// Observe completion once, issuing a graceful stop on a bus error.
    /// `Ok(Try::WouldBlock)` means no outcome is proven yet.
    pub fn try_complete(&mut self) -> Result<Try<()>, Error> {
        try_from(self.poll(&mut Mmio))
    }

    /// Bind the dedicated wait timer for IRQ40 waits and timer-bounded cancellation.
    pub fn blocking<'b>(&'b mut self, timer: &'b mut WaitTimer) -> Blocking<'b, Self> {
        Blocking {
            transfer: self,
            timer,
        }
    }

    /// Select explicit polling for completion waits.
    pub fn polling(&mut self) -> Polling<'_, Self> {
        Polling(self)
    }

    /// Await the proven outcome of this block. IRQ40 evidence alone never completes it.
    ///
    /// The device is checked once per new piece of evidence. `Recovering` means that no
    /// further interrupt can report this block although its stop is unproven: recheck with
    /// [`Self::try_complete`] or cancel. An engine that never reports leaves the await
    /// pending, so bound it with a timer. Dropping the future removes its waker and leaves
    /// the block running. Poll in unmasked thread mode with an IRQ-safe waker.
    pub fn completed(&mut self) -> impl Future<Output = Result<(), Error>> + '_
    where
        M: mode::Interrupt,
    {
        self.await_irq()
    }

    #[rp1_rt::cold]
    fn stop_on_bus_error(&mut self, io: &mut impl Registers, status: u32) {
        let _ = self.stop(io, Error::Bus(status));
    }

    #[rp1_rt::cold]
    fn stop(&mut self, io: &mut impl Registers, reason: Error) -> Result<(), Error> {
        let state = &mut *self.state;
        if *state != State::Idle {
            let result = request_stop::<M>(io, self.n, state, reason, &mut self.terminal_status);
            self.result.get_or_insert(result);
        }
        match state {
            State::Idle => Ok(()),
            State::Aborted => Err(Error::Quarantined(self.terminal_status)),
            _ => Err(Error::Recovering),
        }
    }

    /// Request graceful disable and make one bounded stop check.
    pub fn try_cancel(&mut self) -> Result<(), Error> {
        self.stop(&mut Mmio, Error::Cancelled)
    }

    #[inline(never)]
    fn cancel_until(&mut self, wait: &mut WaitTimer, end: Deadline) -> Result<(), Error> {
        __stop_until(wait, end, || self.try_cancel())
    }

    fn wait_polled(&mut self, end: Deadline) -> Result<(), Error> {
        rp1_rt::interrupt::ThreadGuard::new().map_err(timer::Error::from)?;
        self.wait_accepted(&mut Mmio, end)
    }

    fn wait_accepted(&mut self, io: &mut impl Registers, end: Deadline) -> Result<(), Error> {
        check_wait_horizon(end, read_instant(io))?;
        self.wait_until(io, end)
    }

    fn wait_until(&mut self, io: &mut impl Registers, end: Deadline) -> Result<(), Error> {
        // Retained outcomes already hold proof or need cleanup, which a completion wait
        // cannot provide. Bus errors go straight to bounded cleanup below.
        let result = self.result.unwrap_or_else(|| {
            wait_block(io, end, |io| {
                observe::<M>(io, self.n, self.state, &mut self.terminal_status)
            })
        });
        match result {
            Ok(()) => {
                self.result = Some(Ok(()));
                Ok(())
            }
            Err(error @ (Error::Timeout | Error::Wait(_))) => Err(error),
            Err(error) => self.finish_error(io, error),
        }
    }

    /// The copy checked its absolute deadline before starting the block.
    /// A timeout requests the stop because the caller never gets this handle.
    fn wait_or_stop(&mut self, io: &mut impl Registers, end: Deadline) -> Result<(), Error> {
        match self.wait_until(io, end) {
            Err(Error::Timeout) => self.finish_error(io, Error::Timeout),
            result => result,
        }
    }

    #[rp1_rt::cold]
    fn finish_error(&mut self, io: &mut impl Registers, error: Error) -> Result<(), Error> {
        // Retain the operation's error even if completion races the cleanup.
        self.result.get_or_insert(Err(error));
        self.stop(io, error)?;
        Err(error)
    }
}

impl<M: Mode> Blocking<'_, RawTransfer<'_, M>> {
    /// Request cancellation, then wait in thread mode for a timer-backed recheck.
    /// A stop seen by the first request succeeds at once. Otherwise the recheck runs until the
    /// earlier of `end` and 999 µs after entry, and at that deadline one final stop check
    /// decides. An elapsed `end` still requests the stop and makes that final check. With IRQ40
    /// masked, a stop missed by the initial checks may be reported only at the alarm.
    pub fn cancel_until(&mut self, end: Deadline) -> Result<(), Error> {
        self.transfer.cancel_until(self.timer, end)
    }

    /// Wait for this channel's IRQ40 and check the existing stop proof.
    /// Timeout and invalid deadlines leave the raw transfer available for another wait
    /// or cancellation. An elapsed `end` makes one final completion check: the bounded
    /// IRQ recheck, which may read the channel several times.
    pub fn wait_until(&mut self, end: Deadline) -> Result<(), Error>
    where
        M: mode::Interrupt,
    {
        self.transfer.wait_irq(self.timer, end)
    }
}

impl<M: Mode> Polling<'_, RawTransfer<'_, M>> {
    /// Explicitly poll against one absolute deadline in thread mode.
    /// A timeout leaves the block running, as in [`Blocking::wait_until`]. A fault
    /// requests the stop, and returns `Recovering` while that stop is unproven. An elapsed
    /// `end` makes one final probe.
    pub fn wait_until(&mut self, end: Deadline) -> Result<(), Error>
    where
        M: mode::Polled,
    {
        self.0.wait_polled(end)
    }
}

/// One observation as a non-blocking result: no outcome yet is `WouldBlock`.
#[inline(always)]
fn try_from(observed: Option<Result<(), Error>>) -> Result<Try<()>, Error> {
    match observed {
        None => Ok(Try::WouldBlock),
        Some(result) => result.map(Try::Ready),
    }
}

impl<M: Mode> Observed<M> for RawTransfer<'_, M> {
    fn channel(&self) -> u8 {
        self.n
    }

    fn poll(&mut self, io: &mut impl Registers) -> Option<Result<(), Error>> {
        let state = &mut *self.state;
        if *state != State::Idle {
            let result = observe::<M>(io, self.n, state, &mut self.terminal_status);
            if let Some(Err(Error::Bus(status))) = result {
                self.stop_on_bus_error(io, status);
            }
            if self.result.is_none() {
                self.result = result;
            }
        }
        match *self.state {
            State::Idle => self.result,
            // An abort voids whatever was recorded before it.
            State::Aborted => Some(Err(Error::Quarantined(self.terminal_status))),
            _ => None,
        }
    }

    /// IRQ40 can still bring new evidence for this block.
    fn expects_irq(&self) -> bool {
        matches!(*self.state, State::Active | State::Stopping) && !Line::<M>::signal_closed(self.n)
    }

    // The waits reach it through `dyn`, which automatic ISRAM placement cannot follow.
    #[rp1_rt::isram]
    fn step(&mut self, io: &mut impl Registers) -> Option<Result<(), Error>> {
        recheck(self, io)
    }

    /// A deadline that passes during an unproven stop is not a plain timeout.
    fn at_deadline(&self, result: Result<(), Error>) -> Result<(), Error> {
        match result {
            Err(Error::Timeout)
                if *self.state == State::Stopping || matches!(self.result, Some(Err(_))) =>
            {
                Err(Error::Recovering)
            }
            result => result,
        }
    }
}

impl<M: Mode> Drop for RawTransfer<'_, M> {
    fn drop(&mut self) {
        if *self.state == State::Active {
            let _ = self.try_cancel();
        }
    }
}

/// Status that a start may not clear.
const LATE: u32 = int::ALL_ERR | int::CH_ABORTED;

#[rp1_rt::cold]
fn disarm(io: &mut impl Registers, c: usize) -> Error {
    io.write_relaxed(c + ch::INTSIGNAL_ENA, 0);
    Error::Busy
}

/// Writes the addresses and the block size (`last` is the count minus one) of a free channel.
/// Returns the channel's register base for [`enable_block`].
#[inline(always)]
fn write_block_addresses(io: &mut impl Registers, n: u8, src: u64, dst: u64, last: u32) -> usize {
    let c = channel_base(n);
    for (offset, v) in [
        (ch::SAR, src),
        (ch::DAR, dst),
        (ch::BLOCK_TS, u64::from(last)),
    ] {
        io.write_relaxed(c + offset, v as u32);
        io.write_relaxed(c + offset + 4, (v >> 32) as u32);
    }
    c
}

/// Arms the status of a programmed channel, runs `before_enable` and sets CHEN. Nothing is
/// enabled on an error.
///
/// Size (STATIC, `opt-level = "z"`): as a function rather than a macro, `start_block` is 16 B
/// larger in ISRAM per instantiation (432 to 448 B in `dma-parity`).
#[inline(always)]
fn enable_block<M: Mode, R: Registers>(
    io: &mut R,
    n: u8,
    state: &mut State,
    c: usize,
    phase: Phase,
    before_enable: impl FnOnce(&mut R) -> Result<(), Error>,
) -> Result<(), Error> {
    // A fault or abort that latched after the last block retired is not stale. It stays
    // and refuses the start below.
    io.write_relaxed(c + ch::INTCLEAR, !LATE);
    io.write_relaxed(c + ch::INTSTATUS_ENA, int::TERMINAL | int::CH_SUSPENDED);
    // Complete CPU stores to the source before arming the channel.
    rp1_proto::barrier();
    if io.read(c + ch::INTSTATUS) != 0 {
        return Err(Error::Busy);
    }
    // Signal only a clean channel. The ISR must not latch stale status for this block.
    let signal = if M::INTERRUPT {
        Line::<M>::prepare(n, phase)?;
        int::TERMINAL
    } else {
        0
    };
    io.write_relaxed(c + ch::INTSIGNAL_ENA, signal);
    // CH_INTSIGNAL_ENA is ignored once CHEN is set, so the device must hold it first.
    if M::INTERRUPT && io.read(c + ch::INTSIGNAL_ENA) & int::TERMINAL != signal {
        return Err(disarm(io, c));
    }
    if before_enable(io).is_err() {
        return Err(disarm(io, c));
    }
    *state = State::Active;
    io.write(
        BASE + common::CHEN,
        (1 << n) | (1 << (n as u32 + common::CHEN_WE_SHIFT)),
    );
    Ok(())
}

#[rp1_rt::isram]
fn start_block<M: Mode>(
    io: &mut impl Registers,
    n: u8,
    state: &mut State,
    src: BusAddr,
    dst: BusAddr,
    len: u32,
) -> Result<(), Error> {
    let w = width_log2(src.0, dst.0, len);
    if len == 0 || len > max_block_bytes(w) {
        return Err(Error::Invalid);
    }
    src.range(len)?;
    dst.range(len)?;
    if src.0.abs_diff(dst.0) < u64::from(len) {
        return Err(Error::Invalid);
    }
    if *state != State::Idle || enabled(io, n) {
        return Err(Error::Busy);
    }
    let c = write_block_addresses(io, n, src.0, dst.0, (len >> w) - 1);
    io.write_relaxed(
        c + ch::CTL_L,
        ctl_l::NONPOSTED_LAST_WRITE_EN
            | (ctl_l::AW_CACHE_NONBUFFERABLE << ctl_l::AW_CACHE_SHIFT)
            | (ctl_l::MSIZE_4 << ctl_l::DST_MSIZE_SHIFT)
            | (ctl_l::MSIZE_4 << ctl_l::SRC_MSIZE_SHIFT)
            | (w << ctl_l::DST_TR_WIDTH_SHIFT)
            | (w << ctl_l::SRC_TR_WIDTH_SHIFT),
    );
    let burst = BURST[n as usize];
    io.write_relaxed(
        c + ch::CTL_H,
        ctl_h::ARLEN_EN
            | ((burst - 1) << ctl_h::ARLEN_SHIFT)
            | ctl_h::AWLEN_EN
            | ((burst - 1) << ctl_h::AWLEN_SHIFT),
    );
    // Single contiguous block, software handshakes and DMAC flow control.
    io.write_relaxed(c + ch::CFG_L, 0);
    io.write_relaxed(
        c + ch::CFG_H,
        (u32::from(n) << cfg2::PRIORITY_SHIFT) | cfg2::HS_SEL_SRC | cfg2::HS_SEL_DST,
    );
    enable_block::<M, _>(io, n, state, c, Phase::Payload, |_| Ok(()))
}

struct Block {
    src: BusAddr,
    dst: BusAddr,
    count: u32,
    ctl_l: u32,
    ctl_h: u32,
    cfg_l: u32,
    cfg_h: u32,
}

#[inline(always)]
fn program_block<M: Mode, R: Registers>(
    io: &mut R,
    n: u8,
    state: &mut State,
    block: Block,
    phase: Phase,
    before_enable: impl FnOnce(&mut R) -> Result<(), Error>,
) -> Result<(), Error> {
    if *state != State::Idle || enabled(io, n) {
        return Err(Error::Busy);
    }
    let c = write_block_addresses(io, n, block.src.0, block.dst.0, block.count - 1);
    io.write_relaxed(
        c + ch::CTL_L,
        ctl_l::NONPOSTED_LAST_WRITE_EN
            | (ctl_l::AW_CACHE_NONBUFFERABLE << ctl_l::AW_CACHE_SHIFT)
            | block.ctl_l,
    );
    io.write_relaxed(c + ch::CTL_H, block.ctl_h);
    io.write_relaxed(c + ch::CFG_L, block.cfg_l);
    // Priority = channel number (Linux `snps,priority`).
    io.write_relaxed(
        c + ch::CFG_H,
        (u32::from(n) << cfg2::PRIORITY_SHIFT) | block.cfg_h,
    );
    enable_block::<M, _>(io, n, state, c, phase, before_enable)
}

#[rp1_rt::isram]
fn observe<M: Mode>(
    io: &mut impl Registers,
    n: u8,
    state: &mut State,
    saved_status: &mut u32,
) -> Option<Result<(), Error>> {
    // Read EN before status. A completion is accepted only with both pieces of evidence
    // and never from an IRQ notification.
    let idle = !enabled(io, n);
    let status = terminal_status::<M>(io, n);
    if status & int::CH_ABORTED != 0 {
        // The databook's CH_ABORT field warns that AXI transactions may remain outstanding.
        *state = State::Aborted;
    }
    if *state == State::Aborted {
        // Earlier reads may hold bits that an acknowledge has cleared since.
        *saved_status |= status;
        return Some(Err(Error::Quarantined(*saved_status)));
    }

    if idle && status & (int::CH_DISABLED | int::DMA_TFR_DONE) != 0 {
        if !M::INTERRUPT {
            let left = clear_once(io, channel_base(n), status);
            if left != 0 {
                return clear_late(io, n, state, saved_status, status, left);
            }
            return Some(judge(state, saved_status, status));
        }
        if let Ok(status) = acknowledge_status::<M>(io, n, status) {
            return Some(judge(state, saved_status, status));
        }
    }
    // A failed ACK is ambiguous. A later bare EN=0 is insufficient to rearm.
    (status & int::ALL_ERR != 0).then_some(Err(Error::Bus(status)))
}

#[inline(always)]
fn judge(state: &mut State, saved_status: &mut u32, status: u32) -> Result<(), Error> {
    *saved_status = status;
    let completed = *state == State::Active && status & int::DMA_TFR_DONE != 0;
    *state = State::Idle;
    if status & int::ALL_ERR != 0 {
        Err(Error::Bus(status))
    } else if completed {
        Ok(())
    } else {
        Err(Error::Cancelled)
    }
}

/// More status latched inside the clear of a polling channel. If the acknowledge cannot finish
/// and the device no longer holds bits it has seen, the block cannot be judged again. The
/// ISR's record keeps them for an IRQ-backed channel.
#[rp1_rt::cold]
fn clear_late(
    io: &mut impl Registers,
    n: u8,
    state: &mut State,
    saved_status: &mut u32,
    status: u32,
    left: u32,
) -> Option<Result<(), Error>> {
    let c = channel_base(n);
    let seen = match clear_late_status(io, c, status | left, left) {
        Ok(status) => return Some(judge(state, saved_status, status)),
        Err(seen) => seen,
    };
    if seen & !io.read(c + ch::INTSTATUS) != 0 {
        *saved_status = seen;
        *state = State::Aborted;
        return Some(Err(Error::Quarantined(seen)));
    }
    (seen & int::ALL_ERR != 0).then_some(Err(Error::Bus(seen)))
}

fn terminal_status<M: Mode>(io: &mut impl Registers, n: u8) -> u32 {
    let status = io.read(channel_base(n) + ch::INTSTATUS);
    if M::INTERRUPT {
        // Read the hardware first so an intervening ISR can preserve what it clears.
        status | Line::<M>::status(n)
    } else {
        status
    }
}

/// `Err` holds every bit seen, some of which may be cleared already.
fn acknowledge_status<M: Mode>(io: &mut impl Registers, n: u8, status: u32) -> Result<u32, u32> {
    if M::INTERRUPT {
        Line::<M>::acknowledge(io, n, status)
    } else {
        clear_status(io, channel_base(n), status)
    }
}

/// Clear only judged bits, then judge any that latched meanwhile. Returns every bit seen.
fn clear_status(io: &mut impl Registers, c: usize, status: u32) -> Result<u32, u32> {
    match clear_once(io, c, status) {
        0 => Ok(status),
        left => clear_late_status(io, c, status | left, left),
    }
}

fn clear_once(io: &mut impl Registers, c: usize, status: u32) -> u32 {
    io.write_relaxed(c + ch::INTCLEAR, status);
    // Order the channel's earlier SRAM writes before later CPU accesses.
    rp1_proto::barrier();
    io.read(c + ch::INTSTATUS)
}

/// Every bit seen stays judged, however often another one latches during a clear.
#[rp1_rt::cold]
fn clear_late_status(
    io: &mut impl Registers,
    c: usize,
    mut status: u32,
    mut left: u32,
) -> Result<u32, u32> {
    // An abort keeps its status until it is acknowledged explicitly.
    while left & int::CH_ABORTED == 0 {
        left = clear_once(io, c, status);
        if left == 0 {
            return Ok(status);
        }
        // Each further round needs a new bit. A bit that a clear cannot remove ends it.
        if left & !status == 0 {
            break;
        }
        status |= left;
    }
    Err(status)
}

#[rp1_rt::cold]
fn recover_channel<M: Mode>(
    io: &mut impl Registers,
    n: u8,
    state: &mut State,
) -> Result<(), Error> {
    let mut seen = 0;
    if *state != State::Idle {
        let _ = request_stop::<M>(io, n, state, Error::Cancelled, &mut seen);
    } else if enabled(io, n) {
        return Err(Error::Busy);
    }
    let status = terminal_status::<M>(io, n);
    match *state {
        State::Idle => {}
        State::Aborted => return Err(Error::Quarantined(status | seen)),
        State::Active | State::Stopping => return Err(Error::Recovering),
    }
    match status {
        0 => Ok(()),
        status if status & int::CH_ABORTED != 0 => Err(Error::Quarantined(status)),
        // It latched after the last block retired.
        status => acknowledge_status::<M>(io, n, status)
            .map(drop)
            .map_err(|_| Error::Recovering),
    }
}

#[rp1_rt::cold]
fn request_stop<M: Mode>(
    io: &mut impl Registers,
    n: u8,
    state: &mut State,
    reason: Error,
    terminal_status: &mut u32,
) -> Result<(), Error> {
    let result = observe::<M>(io, n, state, terminal_status);
    if *state != State::Active {
        return result.unwrap_or(Err(reason));
    }
    // CH_EN write enable affects this channel only. HW (2026-11-27): disable-only
    // produces a terminal status and stops local SRAM accesses (see docs/dma.md).
    // Never substitute CH_ABORT: the latter can leave work in the AXI fabric.
    io.write(BASE + common::CHEN, 1 << (n as u32 + common::CHEN_WE_SHIFT));
    *state = State::Stopping;
    let stopped = observe::<M>(io, n, state, terminal_status);
    result
        .or(stopped.filter(|result| *result != Err(Error::Cancelled)))
        .unwrap_or(Err(reason))
}

fn check_wait_horizon(end: Deadline, now: timer::Instant) -> Result<(), Error> {
    // An elapsed deadline still admits the final completion probe.
    match end.check(now) {
        Err(error @ timer::Error::InvalidDeadline) => Err(error.into()),
        _ => Ok(()),
    }
}

#[rp1_rt::isram]
fn wait_block<H: Registers, T>(
    io: &mut H,
    end: Deadline,
    mut probe: impl FnMut(&mut H) -> Option<Result<T, Error>>,
) -> Result<T, Error> {
    loop {
        let remaining = end.check(read_instant(io));
        if let Some(result) = probe(io) {
            return result;
        }
        remaining?;
        core::hint::spin_loop();
    }
}

fn enabled(io: &mut impl Registers, n: u8) -> bool {
    io.read(BASE + common::CHEN) & (1 << n) != 0
}

#[cfg(test)]
mod tests;
