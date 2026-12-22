use super::{
    Block, Blocking, BusAddr, CANCEL_BOUND_US, Channel, EngineClaim, Error, LATE, Lease, Mode,
    Observed, Polling, RawTransfer, State, StopProbe, channel_base, check_wait_horizon, enabled,
    irq::Phase, mode, observe, program_block, recheck, request_stop, stop_until, terminal_status,
    wait_block,
};
use crate::{
    Try,
    linux_blocks::Mmio,
    pac::{
        PIO,
        dw_axi_dmac::{MAX_BLOCK_TS, cfg2, ch, ctl_h, ctl_l, int},
    },
    pio::{
        AUTOPULL, CTRL, FSTAT, INSTR, Machine, PINCTRL, Rx, SHIFTCTRL, SIDESET_COUNT, StateMachine,
        Stopped, Tx, control_with, fifo_level, sm_reg, tx_empty, tx_full,
    },
    scmi::Registers,
    timer::{self, Deadline, WaitTimer, read_instant},
};
use core::{marker::PhantomData, mem::ManuallyDrop};

/// Drop's polling deadline for a running request ACK (a one-word SRAM copy), after which one
/// final probe runs and, without DONE, the ACK's disable is requested. Chosen, not derived. The
/// one HW-timed ACK path, the RX0 probe of the D-IRQ recovery images, took at most 11.4 µs
/// (HW 2026-12-01, `docs/dma.md`): observed margin for that path, not a preemption bound. The
/// D-IRQ gate keeps its own 20 µs threshold.
const DROP_ACK_US: u32 = 20;
/// The SM's DREQ controls, after its own register block ([`sm_reg`]): DMATX and DMARX. Bit 31
/// opens the request; the low bits are the FIFO level at which it asserts.
const DMATX: usize = 0x18;
const DMARX: usize = 0x1c;
const DREQ_ENABLE: u32 = 1 << 31;
/// DMA peripheral (handshake) ID of SM0's TX FIFO. Each SM has a TX, RX pair: SM `n` TX is
/// `56 + 2n`, RX `57 + 2n`. The Linux RP1 device tree lists the PIO `dmas` arguments as
/// `0x138..=0x13f` in the same TX/RX order; the DMAC is programmed with their low byte,
/// 56–63.
const DREQ_SM0_TX: u32 = 56;
/// `PULL noblock`: opcode `0b100` in bits 15:13, bit 7 set for PULL, Block (bit 5) clear.
const PULL_NOBLOCK: u32 = 0x8080;
/// `MOV OSR, NULL`: opcode `0b101`, destination OSR (`0b111`, bits 7:5), source NULL (`0b011`).
const MOV_OSR_NULL: u32 = 0xa0e3;
/// Thresholds that every fill level meets, so that an idle channel latches one request: the
/// largest for TX (no FIFO, joined or not, holds 31 words), zero for RX.
const TX_ANY_LEVEL: u32 = 31;
const RX_ANY_LEVEL: u32 = 0;

/// Why a DMA-owned TX state machine could not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TxStartError {
    /// The TX SM has already been enabled.
    AlreadyRunning,
    /// This transfer is being cancelled or has been stopped.
    Stopping,
    /// A channel fault or an unproven stop prevents reuse.
    Quarantined,
    /// The SM must be reclaimed and restarted after a previous TX stop.
    NeedsRestart,
    /// No TX word has reached the FIFO yet.
    Empty,
    /// The system clock no longer matches the programmed divider.
    Clock,
    /// The group must contain two to four distinct SMs on the same PIO.
    InvalidGroup,
}

/// Diagnostic counters for TX stop progress, excluding cleanup after retirement.
/// Both counters saturate at `u16::MAX`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TxDrain {
    /// Times the stop path reopened a masked DMA request.
    pub reopens: u16,
    /// Forced PULL instructions issued to make room in a full TX FIFO. One step of a stop
    /// issues at most one per FIFO word.
    pub pulls: u16,
}

// Only this module can construct an endpoint or attach it to a DMA channel.
#[derive(Clone, Copy, Debug)]
enum Direction {
    ToPio,
    FromPio,
}

#[derive(Clone, Copy, Debug)]
struct Endpoint {
    sm: u8,
    direction: Direction,
}

impl Endpoint {
    fn is_tx(self) -> bool {
        matches!(self.direction, Direction::ToPio)
    }

    fn control(self) -> usize {
        sm_reg(
            self.sm,
            match self.direction {
                Direction::ToPio => DMATX,
                Direction::FromPio => DMARX,
            },
        )
    }

    fn block(self, memory: BusAddr, len: u32) -> Result<Block, Error> {
        let count = len / 4;
        if !len.is_multiple_of(4)
            || !memory.0.is_multiple_of(4)
            || count == 0
            || count > MAX_BLOCK_TS
        {
            return Err(Error::Invalid);
        }
        let rx = matches!(self.direction, Direction::FromPio);
        let fifo_offset = usize::from(self.sm) * 4 + usize::from(rx) * 0x10;
        let fifo = BusAddr::from_proc(PIO::PTR.wrapping_add(fifo_offset).addr())?;
        let (src, dst) = match self.direction {
            Direction::ToPio => (memory, fifo),
            Direction::FromPio => (fifo, memory),
        };
        Ok(self.block_fields(src, dst, count))
    }

    fn ack_block(self, memory: BusAddr) -> Block {
        self.block_fields(memory, memory, 1)
    }

    fn block_fields(self, src: BusAddr, dst: BusAddr, count: u32) -> Block {
        let rx = matches!(self.direction, Direction::FromPio);
        let request = DREQ_SM0_TX + u32::from(self.sm) * 2 + u32::from(rx);
        let (fixed, cfg_l, cfg_h) = match self.direction {
            Direction::ToPio => (
                ctl_l::DINC_NOINC,
                request << cfg2::DST_PER_SHIFT,
                (cfg2::TT_FC_MEM_TO_PER << cfg2::TT_FC_SHIFT) | cfg2::HS_SEL_SRC,
            ),
            Direction::FromPio => (
                ctl_l::SINC_NOINC,
                request << cfg2::SRC_PER_SHIFT,
                (cfg2::TT_FC_PER_TO_MEM << cfg2::TT_FC_SHIFT) | cfg2::HS_SEL_DST,
            ),
        };
        Block {
            src,
            dst,
            count,
            ctl_l: fixed | (2 << ctl_l::SRC_TR_WIDTH_SHIFT) | (2 << ctl_l::DST_TR_WIDTH_SHIFT),
            // A single 32-bit beat per AXI burst also handles a tail shorter than the FIFO.
            ctl_h: ctl_h::ARLEN_EN | ctl_h::AWLEN_EN,
            cfg_l,
            cfg_h,
        }
    }

    fn open(self, io: &mut impl Registers, capacity: u8) {
        let threshold = match self.direction {
            Direction::ToPio => capacity - 1,
            Direction::FromPio => 1,
        };
        io.write(self.control(), DREQ_ENABLE | u32::from(threshold));
    }

    fn request_ack(self, io: &mut impl Registers) {
        // With the channel idle, latch a burst request at any FIFO level.
        let threshold = match self.direction {
            Direction::ToPio => TX_ANY_LEVEL,
            Direction::FromPio => RX_ANY_LEVEL,
        };
        io.write(self.control(), DREQ_ENABLE | threshold);
        let _ = io.read(self.control());
    }

    fn mask(self, io: &mut impl Registers) -> Result<(), Error> {
        let control = self.control();
        io.write(control, 0);
        if io.read(control) & DREQ_ENABLE != 0 {
            return Err(Error::Recovering);
        }
        Ok(())
    }

    fn make_tx_room(self, io: &mut impl Registers, n: u8, capacity: u8, drain: &mut TxDrain) {
        // Forced instructions must not run alongside the program.
        if io.read(CTRL) & (1 << self.sm) != 0 {
            return;
        }
        if io.read(self.control()) & DREQ_ENABLE == 0 {
            self.open(io, capacity);
            drain.reopens = drain.reopens.saturating_add(1);
        }
        if io.read(FSTAT) & tx_full(self.sm) != 0 {
            let pulls = self.pull_tx(io, capacity, Some(n));
            drain.pulls = drain.pulls.saturating_add(pulls);
        }
    }

    /// Pulls words of a halted SM until its FIFO is empty. The DMA can refill it meanwhile, so
    /// the capacity bounds this. For a channel that still stops, its stop also ends it.
    /// Without one, the OSR is cleared too.
    #[rp1_rt::cold]
    fn pull_tx(self, io: &mut impl Registers, capacity: u8, stopping: Option<u8>) -> u16 {
        let shiftctrl = sm_reg(self.sm, SHIFTCTRL);
        let pinctrl = sm_reg(self.sm, PINCTRL);
        let instr = sm_reg(self.sm, INSTR);
        let shift = io.read(shiftctrl);
        let pins = io.read(pinctrl);
        if shift & AUTOPULL != 0 {
            // An occupied OSR can make an autopull-enabled PULL a no-op.
            io.write(shiftctrl, shift & !AUTOPULL);
        }
        if pins & SIDESET_COUNT != 0 {
            // Forced instructions must preserve the pin latch and directions.
            io.write(pinctrl, pins & !SIDESET_COUNT);
        }
        let mut pulls = 0;
        // JOIN changes would also discard the caller's RX FIFO.
        for _ in 0..capacity {
            if io.read(FSTAT) & tx_empty(self.sm) != 0
                || pulls != 0 && stopping.is_some_and(|n| !enabled(io, n))
            {
                break;
            }
            io.write(instr, PULL_NOBLOCK);
            pulls += 1;
        }
        if stopping.is_none() {
            io.write(instr, MOV_OSR_NULL);
        }
        if pins & SIDESET_COUNT != 0 {
            io.write(pinctrl, pins);
        }
        if shift & AUTOPULL != 0 {
            io.write(shiftctrl, shift);
        }
        pulls
    }

    fn discard_tx(self, io: &mut impl Registers, capacity: u8) -> Result<(), Error> {
        if io.read(CTRL) & (1 << self.sm) != 0 {
            return Err(Error::Recovering);
        }
        self.pull_tx(io, capacity, None);
        // SM_RESTART clears the ISR and shift counters and leaves the PC alone.
        control_with(io, 0, 0, 1 << self.sm, 0);
        if io.read(FSTAT) & tx_empty(self.sm) == 0 {
            return Err(Error::Recovering);
        }
        Ok(())
    }
}

/// DMA request capability issued when the same core declares DMA and PIO.
#[derive(Debug)]
pub struct PioRequests {
    endpoint: Option<Endpoint>,
    _local: PhantomData<*mut ()>,
}

impl PioRequests {
    pub(super) const fn new() -> Self {
        Self {
            endpoint: None,
            _local: PhantomData,
        }
    }
}

// `()` serves SRAM-only channels. PioRequests retains the last DREQ until retirement.
pub trait Gate {
    fn fresh() -> Self;

    fn check(&self) -> Result<(), Error> {
        Ok(())
    }

    fn admit(&self) -> Result<(), Error> {
        self.check().map_err(|_| Error::Busy)
    }

    fn prepare_recovery(&self, _: &mut impl Registers) -> Result<(), Error> {
        Ok(())
    }
}

impl Gate for () {
    fn fresh() -> Self {}
}

impl Gate for PioRequests {
    fn fresh() -> Self {
        Self::new()
    }

    fn check(&self) -> Result<(), Error> {
        if self.endpoint.is_some() {
            return Err(Error::Recovering);
        }
        Ok(())
    }

    fn prepare_recovery(&self, io: &mut impl Registers) -> Result<(), Error> {
        match self.endpoint {
            // Only the transfer can halt the TX SM before requesting a stop.
            Some(Endpoint {
                direction: Direction::ToPio,
                ..
            }) => Err(Error::Recovering),
            Some(endpoint) => endpoint.mask(io),
            None => Ok(()),
        }
    }
}

/// A FIFO reserved for DMA. The original FIFO is available again after proven retirement.
pub struct PioFifo<F> {
    fifo: F,
    quarantined: bool,
}

impl<F> PioFifo<F> {
    /// True if the DMA claim has not been returned.
    pub fn is_quarantined(&self) -> bool {
        self.quarantined
    }

    /// Borrow the CPU FIFO when it is available.
    pub fn try_cpu(&mut self) -> Option<&mut F> {
        (!self.quarantined).then_some(&mut self.fifo)
    }

    /// Return the CPU FIFO so it can be used to release or reconfigure the SM.
    /// A lost DMA claim keeps the FIFO reserved for the firmware epoch.
    pub fn try_into_inner(self) -> Result<F, Self> {
        if self.quarantined {
            Err(self)
        } else {
            Ok(self.fifo)
        }
    }
}

impl<const N: u8, I> Rx<N, I> {
    /// Reserve this RX FIFO for DMA.
    pub fn into_dma(self) -> PioFifo<Self> {
        PioFifo {
            fifo: self,
            quarantined: false,
        }
    }
}

/// The TX FIFO and its state machine, reserved together for DMA.
pub struct PioTx<'program, 'pio, const N: u8, I = ()> {
    fifo: PioFifo<Tx<N, I>>,
    machine: Machine<'program, 'pio>,
}

impl<const N: u8, I> Tx<N, I> {
    /// Reserve this TX FIFO and its matching SM for DMA, preserving the SM's run state.
    pub fn into_dma<'program, 'pio, S>(
        self,
        sm: StateMachine<'program, 'pio, N, S>,
    ) -> PioTx<'program, 'pio, N, I> {
        PioTx {
            fifo: PioFifo {
                fifo: self,
                quarantined: false,
            },
            machine: sm.into_machine(),
        }
    }
}

impl<'program, 'pio, const N: u8, I> PioTx<'program, 'pio, N, I> {
    /// True if the DMA claim has not been returned.
    pub fn is_quarantined(&self) -> bool {
        self.fifo.is_quarantined()
    }

    /// Borrow the CPU FIFO after reclaiming the DMA transfer.
    pub fn try_cpu(&mut self) -> Option<&mut Tx<N, I>> {
        self.fifo.try_cpu()
    }

    /// Disconnect the outputs and halt the SM, including after a forgotten transfer.
    pub fn stop(&mut self) {
        self.machine.halt();
    }

    /// Return the stopped SM and CPU FIFO after reclaiming the DMA transfer.
    /// A cancelled or failed TX returns an empty TX FIFO and requires SM restart.
    ///
    /// **STATIC.** This halts a running SM immediately, even while it is still
    /// producing a waveform. Wait for the waveform to finish if it must run
    /// to completion. The outputs disconnect and follow the pad or external
    /// pull independently of the SM's idle level. `PadConfig::OUTPUT_DEFAULT`
    /// uses a weak pull-down. With no pull, the pins float. Halting a high STEP
    /// pulse on a pin pulled low cuts it short, and a driver may still count
    /// a step. Configure a pad pull or external resistor to the inactive level
    /// for STEP and similar outputs.
    pub fn try_into_inner(
        self,
    ) -> Result<(StateMachine<'program, 'pio, N, Stopped>, Tx<N, I>), Self> {
        if self.is_quarantined() {
            return Err(self);
        }
        Ok((StateMachine::from_machine(self.machine), self.fifo.fifo))
    }
}

trait Fifo {
    const ENDPOINT: Endpoint;
    fn dma_capacity(&self) -> u8;
}

impl<const SM: u8, I> Fifo for Tx<SM, I> {
    const ENDPOINT: Endpoint = Endpoint {
        sm: SM,
        direction: Direction::ToPio,
    };

    fn dma_capacity(&self) -> u8 {
        self.capacity()
    }
}

impl<const SM: u8, I> Fifo for Rx<SM, I> {
    const ENDPOINT: Endpoint = Endpoint {
        sm: SM,
        direction: Direction::FromPio,
    };

    fn dma_capacity(&self) -> u8 {
        self.capacity()
    }
}

impl<const N: u8, M: Mode<Gate = PioRequests>> Channel<N, M> {
    /// True when a dropped or forgotten PIO transfer left a claim held.
    /// Only the original transfer can retire it. A retained claim lasts until firmware reload.
    pub fn is_quarantined(&self) -> bool {
        self.gate.endpoint.is_some()
    }

    /// Transfer the lease as 32-bit words to a TX FIFO. DMA completion means all words
    /// reached the FIFO. The caller checks SM execution and waveform completion.
    /// Reclaiming a cancelled or failed TX discards queued words. Restart the
    /// recovered SM before running it again.
    pub fn try_start_to_pio<'t, const SM: u8, I>(
        &'t mut self,
        src: &'t mut Lease<'_>,
        tx: &'t mut PioTx<'_, '_, SM, I>,
    ) -> Result<PioTxTransfer<'t, M>, Error> {
        self.start_tx_as(&mut Mmio, src, tx)
    }

    fn start_tx_as<'t, const SM: u8, I, T: Handle<'t, M>>(
        &'t mut self,
        io: &mut impl Registers,
        src: &'t mut Lease<'_>,
        tx: &'t mut PioTx<'_, '_, SM, I>,
    ) -> Result<T, Error> {
        self.start_fifo_as(io, src, &mut tx.fifo, Some(&tx.machine))
    }

    /// Fill the lease with 32-bit words from an RX FIFO. Both endpoints remain borrowed
    /// until reclamation or proven cancellation.
    pub fn try_start_from_pio<'t, const SM: u8, I>(
        &'t mut self,
        rx: &'t mut PioFifo<Rx<SM, I>>,
        dst: &'t mut Lease<'_>,
    ) -> Result<PioTransfer<'t, M>, Error> {
        self.start_fifo_as(&mut Mmio, dst, rx, None)
    }

    fn start_fifo_as<'t, F: Fifo, T: Handle<'t, M>>(
        &'t mut self,
        io: &mut impl Registers,
        lease: &'t mut Lease<'_>,
        fifo: &'t mut PioFifo<F>,
        tx: Option<&'t Machine<'t, 't>>,
    ) -> Result<T, Error> {
        let capacity = fifo.fifo.dma_capacity();
        self.start_pio_as(io, lease, &mut fifo.quarantined, capacity, F::ENDPOINT, tx)
    }

    fn start_pio_as<'t, T: Handle<'t, M>>(
        &'t mut self,
        io: &mut impl Registers,
        lease: &'t mut Lease<'_>,
        quarantined: &'t mut bool,
        capacity: u8,
        endpoint: Endpoint,
        tx: Option<&'t Machine<'t, 't>>,
    ) -> Result<T, Error> {
        let (memory, lease) = self.begin(io, lease, quarantined, capacity, endpoint)?;
        Ok(T::wrap(Retiring {
            raw: ManuallyDrop::new(RawTransfer::new(N, &mut self.state)),
            gate: &mut self.gate,
            lease,
            fifo_held: quarantined,
            endpoint,
            capacity,
            tx,
            halted: false,
            tx_drain: TxDrain::default(),
            memory,
            stage: Stage::Payload,
        }))
    }

    /// Claims the lease and the FIFO, programs the payload and opens the request. Every
    /// handle type shares this one copy; only the handle is built per type.
    #[inline(never)]
    fn begin<'t>(
        &mut self,
        io: &mut impl Registers,
        lease: &'t mut Lease<'_>,
        quarantined: &mut bool,
        capacity: u8,
        endpoint: Endpoint,
    ) -> Result<(BusAddr, EngineClaim<'t>), Error> {
        if *quarantined || self.state != State::Idle {
            return Err(Error::Busy);
        }
        if capacity == 0 {
            return Err(Error::Invalid);
        }
        self.gate.admit()?;
        let memory = lease.address()?;
        let block = endpoint.block(memory, lease.len())?;
        endpoint.mask(io).map_err(|_| Error::Busy)?;
        *quarantined = true;
        let mut lease = lease.hand_to_engine();
        self.gate.endpoint = Some(endpoint);
        if let Err(error) =
            program_block::<M, _>(io, N, &mut self.state, block, Phase::Payload, |_| Ok(()))
        {
            self.gate.endpoint = None;
            lease.return_to_cpu();
            *quarantined = false;
            return Err(error);
        }
        endpoint.open(io, capacity);
        Ok((memory, lease))
    }
}

/// The handle a start returns, built in place around its [`Retiring`] core.
trait Handle<'t, M: Mode> {
    fn wrap(inner: Retiring<'t, M>) -> Self;
}

impl<'t, M: Mode> Handle<'t, M> for Retiring<'t, M> {
    #[inline(always)]
    fn wrap(inner: Retiring<'t, M>) -> Self {
        inner
    }
}

impl<'t, M: Mode> Handle<'t, M> for PioTransfer<'t, M> {
    #[inline(always)]
    fn wrap(inner: Retiring<'t, M>) -> Self {
        Self { inner }
    }
}

impl<'t, M: Mode> Handle<'t, M> for PioTxTransfer<'t, M> {
    #[inline(always)]
    fn wrap(inner: Retiring<'t, M>) -> Self {
        Self {
            transfer: PioTransfer { inner },
        }
    }
}

/// What a PIO transfer holds until its request is retired, and the steps that retire it.
struct Retiring<'t, M: Mode> {
    // `ManuallyDrop` suppresses `RawTransfer`'s own Drop, which would stop the channel without
    // the PIO request steps. This type's Drop (`release_on_drop`) runs them instead.
    raw: ManuallyDrop<RawTransfer<'t, M>>,
    gate: &'t mut PioRequests,
    lease: EngineClaim<'t>,
    fifo_held: &'t mut bool,
    endpoint: Endpoint,
    capacity: u8,
    /// The TX SM. `None` for RX.
    tx: Option<&'t Machine<'t, 't>>,
    /// The TX SM was halted by a stop or a fault. It cannot start again, and reclaiming the
    /// transfer discards its FIFO.
    halted: bool,
    tx_drain: TxDrain,
    memory: BusAddr,
    stage: Stage,
}

/// How far the retirement of the PIO request has come. The engine's own state is `raw.state`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The payload runs, or has ended and its request is not yet ACKed.
    Payload,
    /// The one-word ACK copy runs, or is being stopped.
    Ack,
    /// The ACK engine stopped without DONE. The request is unproven, so the next step programs
    /// the ACK again under the same claims.
    AckRetry,
    /// The ACK reported DONE: the claims can return.
    Retired,
    /// The request can no longer be proven consumed. Permanent for the firmware epoch.
    Failed(Error),
}

/// A single block between a shared-SRAM lease and a PIO FIFO: an RX transfer from
/// [`Channel::try_start_from_pio`], or a TX transfer whose SM controls were given up
/// ([`PioTxTransfer`] converts into it). The TX SM controls exist only on [`PioTxTransfer`].
///
/// # Life of a transfer
///
/// 1. **Start.** The channel's DREQ is masked, the lease and the FIFO are claimed, the payload
///    block is programmed and enabled, and DREQ opens. A TX SM is not started: use
///    [`PioTxTransfer::start_sm`] once a word is queued.
/// 2. **Payload.** Each check ([`Self::try_complete`], a wait, or a cancel step) observes the
///    channel. Completion needs EN clear and a terminal status, as for every DMA block.
/// 3. **Request ACK.** With the payload engine idle, the request is masked and a one-word
///    SRAM self-copy is run on the same channel. It forces and consumes a request that RP1 can
///    still hold after the mask. DONE retires the request. An ACK engine that stops without
///    DONE leaves it unproven, and the next check runs the ACK again. A faulted or aborted ACK
///    makes the claims permanent for the firmware epoch (`Quarantined`).
/// 4. **Reclaim.** After retirement, [`Self::try_reclaim`] returns the lease and the FIFO with
///    the payload's outcome. If the TX SM was halted, its FIFO and shift state are cleared.
///
/// A cancel step halts the TX SM, masks an RX request, requests the payload stop and, for a TX
/// channel that is still enabled, makes room in a full FIFO. It then continues with step 3.
/// [`Self::try_cancel`] takes one step. [`cancel_until`](Blocking::cancel_until) repeats
/// steps until its
/// deadline. On an exit without proof (deadline, refused context) it requests disable of a
/// running ACK. That stop may still be unproven on return, with the channel enabled. The
/// claims stay held until proof, and the next check repeats the ACK once it has observed a
/// stop without DONE. Drop takes one step and then polls a running ACK for a short deadline
/// before it requests the same disable.
#[must_use]
pub struct PioTransfer<'t, M: Mode> {
    inner: Retiring<'t, M>,
}

impl<'t, M: Mode> PioTransfer<'t, M> {
    /// Observe payload completion and retirement of the PIO request once.
    /// `Ok(Try::WouldBlock)` means proof is still missing, including after a cancellation
    /// request. An error can be reported before reclamation. Use [Self::try_reclaim] to return
    /// claims. Use a bounded wait or cancel. Dropping the handle with proof still missing can
    /// leave the channel quarantined for the firmware epoch.
    pub fn try_complete(&mut self) -> Result<Try<()>, Error> {
        super::try_from(self.inner.poll(&mut Mmio))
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

    /// Halt the TX SM and make one bounded step toward a graceful stop.
    /// `Recovering` leaves the claims held. Retry or use
    /// [`blocking(timer).cancel_until`](Blocking::cancel_until).
    /// Drop also takes one step. With a full TX FIFO, this usually leaves the
    /// claims quarantined until firmware reload.
    ///
    /// **STATIC.** Halting disconnects the outputs. They follow the pad or
    /// external pull independently of the SM's idle level.
    /// `PadConfig::OUTPUT_DEFAULT` uses a weak pull-down. With no pull, the pins
    /// float. Halting a high STEP pulse on a pin pulled low cuts it short, and a
    /// driver may still count a step. Configure a pad pull or external resistor
    /// to the inactive level for STEP and similar outputs.
    pub fn try_cancel(&mut self) -> Result<(), Error> {
        self.inner.cancel_once(&mut Mmio, Error::Cancelled)
    }

    /// Await payload completion and request retirement, with the same proof as
    /// [`Self::try_complete`]. Then use [`Self::try_reclaim`] to return the claims.
    /// The SM can continue consuming TX words after this call.
    ///
    /// The device is checked once per new piece of IRQ40 evidence. `Recovering` means that
    /// no further interrupt can report this transfer although its stop or its request is
    /// unproven: recheck with [`Self::try_complete`] or cancel. An engine that never reports
    /// leaves the await pending, so bound it with a timer. Dropping the future removes its
    /// waker and leaves the transfer running. Poll in unmasked thread mode with an IRQ-safe
    /// waker.
    pub fn completed(&mut self) -> impl Future<Output = Result<(), Error>> + '_
    where
        M: mode::Interrupt,
    {
        self.inner.await_irq()
    }

    /// Channel interrupt status captured before the terminal ACK.
    pub fn terminal_status(&self) -> u32 {
        self.inner.raw.terminal_status
    }

    /// Return the endpoints and the transfer outcome after a proven stop
    /// (`Ok(outcome)`, where the outcome is `Result<(), Error>`).
    /// An unconfirmed stop returns the handle in `Err` for a bounded recheck.
    /// A normal TX returns the endpoints after DMA request retirement while the SM
    /// can still consume queued words. Verify waveform completion separately.
    /// Reclaiming a cancelled or failed TX clears the TX FIFO of the halted SM.
    pub fn try_reclaim(mut self) -> Result<Result<(), Error>, Self> {
        self.inner.reclaim(&mut Mmio).ok_or(self)
    }
}

impl<M: Mode> Blocking<'_, PioTransfer<'_, M>> {
    /// Request cancellation even when `end` has elapsed. TX polls while making FIFO space.
    /// Success requires retirement proven by a timer read before the earlier of `end` and
    /// 999 µs after the entry sample; a later proof returns `Recovering`.
    /// `Recovering` at that deadline leaves all claims held. See [PioTransfer::try_cancel].
    /// A request ACK still running at the deadline, or when the thread context is refused, is
    /// stopped, and the next call repeats it. `Wait` reports such a context. The claims stay held.
    /// `Quarantined` is permanent for the firmware epoch.
    pub fn cancel_until(&mut self, end: Deadline) -> Result<(), Error> {
        self.transfer
            .inner
            .cancel_until_with(&mut Mmio, self.timer, end)
    }

    /// Wait for payload completion and request retirement by IRQ40 in thread mode.
    ///
    /// A timeout or invalid deadline leaves the claims held and requests no stop; an elapsed
    /// `end` makes one final probe. `Recovering` leaves them held while a fault or
    /// cancellation is not yet proven stopped, or if no interrupt can report that proof.
    /// TX completion covers the DMA request, while the SM can continue consuming words after
    /// this call.
    pub fn wait_until(&mut self, end: Deadline) -> Result<(), Error>
    where
        M: mode::Interrupt,
    {
        self.transfer.inner.wait_irq(self.timer, end)
    }
}

impl<M: Mode> Polling<'_, PioTransfer<'_, M>> {
    /// Explicitly poll for completion against one absolute deadline in thread mode.
    /// The outcomes are those of [`Blocking::wait_until`]: a timeout leaves the transfer
    /// running and its claims held, and an elapsed `end` makes one final probe.
    pub fn wait_until(&mut self, end: Deadline) -> Result<(), Error>
    where
        M: mode::Polled,
    {
        rp1_rt::interrupt::ThreadGuard::new().map_err(timer::Error::from)?;
        self.0.inner.wait_accepted(&mut Mmio, end)
    }
}

/// A transfer from a lease to a TX FIFO, from [`Channel::try_start_to_pio`]. It adds the TX SM
/// controls to the operations of [`PioTransfer`], which it converts into with `From` when only
/// those are needed.
#[must_use]
pub struct PioTxTransfer<'t, M: Mode> {
    transfer: PioTransfer<'t, M>,
}

impl<'t, M: Mode> From<PioTxTransfer<'t, M>> for PioTransfer<'t, M> {
    fn from(tx: PioTxTransfer<'t, M>) -> Self {
        tx.transfer
    }
}

impl<M: Mode> PioTxTransfer<'_, M> {
    /// Snapshot the TX FIFO's fill level while the DMA claim remains held.
    pub fn tx_fifo_level(&self) -> u8 {
        let endpoint = self.transfer.inner.endpoint;
        fifo_level(
            crate::read,
            endpoint.sm,
            false,
            self.transfer.inner.capacity,
        )
    }

    /// Bind the dedicated wait timer for IRQ40 waits and timer-bounded cancellation.
    pub fn blocking<'a>(&'a mut self, timer: &'a mut WaitTimer) -> Blocking<'a, Self> {
        Blocking {
            transfer: self,
            timer,
        }
    }

    /// Select explicit polling for completion waits and prefill.
    pub fn polling(&mut self) -> Polling<'_, Self> {
        Polling(self)
    }

    /// Start the stopped TX SM once at least one word is queued.
    /// The transfer keeps the channel, lease and SM. A short transfer may
    /// have completed successfully already, provided its words are still queued.
    pub fn start_sm(&mut self) -> Result<(), TxStartError> {
        let io = &mut Mmio;
        let tx = self.transfer.inner.check_start(io)?;
        tx.enable_outputs();
        let mask = 1 << self.transfer.inner.endpoint.sm;
        control_with(io, mask, 0, 0, mask);
        Ok(())
    }

    /// Start the TX SMs of two to four prefilled transfers on one PIO block. The enable bits
    /// and divider restart bits are written together. If a transfer fails
    /// validation, no member starts.
    pub fn sync_start(transfers: &mut [&mut Self]) -> Result<(), TxStartError> {
        Self::sync_start_with(&mut Mmio, transfers)
    }

    fn sync_start_with(
        io: &mut impl Registers,
        transfers: &mut [&mut Self],
    ) -> Result<(), TxStartError> {
        let [first, rest @ ..] = transfers else {
            return Err(TxStartError::InvalidGroup);
        };
        if !(1..=3).contains(&rest.len()) {
            return Err(TxStartError::InvalidGroup);
        }
        let pio = first.transfer.inner.check_start(io)?.pio();
        let mut mask = 1 << first.transfer.inner.endpoint.sm;
        for transfer in rest {
            let tx = transfer.transfer.inner.check_start(io)?;
            let bit = 1 << transfer.transfer.inner.endpoint.sm;
            if mask & bit != 0 || !core::ptr::eq(pio, tx.pio()) {
                return Err(TxStartError::InvalidGroup);
            }
            mask |= bit;
        }
        for transfer in transfers {
            transfer.transfer.inner.tx.unwrap().enable_outputs();
        }
        control_with(io, mask, 0, 0, mask);
        Ok(())
    }

    /// Return the cumulative TX drain counters for this transfer.
    pub fn tx_drain(&self) -> TxDrain {
        self.transfer.inner.tx_drain
    }

    /// See [`PioTransfer::try_complete`].
    pub fn try_complete(&mut self) -> Result<Try<()>, Error> {
        self.transfer.try_complete()
    }

    /// See [`PioTransfer::try_cancel`].
    pub fn try_cancel(&mut self) -> Result<(), Error> {
        self.transfer.try_cancel()
    }

    /// See [`PioTransfer::completed`].
    pub fn completed(&mut self) -> impl Future<Output = Result<(), Error>> + '_
    where
        M: mode::Interrupt,
    {
        self.transfer.completed()
    }

    /// See [`PioTransfer::terminal_status`].
    pub fn terminal_status(&self) -> u32 {
        self.transfer.terminal_status()
    }

    /// See [`PioTransfer::try_reclaim`]. Reclaiming a cancelled or failed TX clears the TX FIFO
    /// of the halted SM.
    pub fn try_reclaim(self) -> Result<Result<(), Error>, Self> {
        self.transfer
            .try_reclaim()
            .map_err(|transfer| Self { transfer })
    }
}

impl<M: Mode> Blocking<'_, PioTxTransfer<'_, M>> {
    /// See [`PioTransfer`]'s [`cancel_until`](Blocking::cancel_until).
    pub fn cancel_until(&mut self, end: Deadline) -> Result<(), Error> {
        self.transfer
            .transfer
            .blocking(self.timer)
            .cancel_until(end)
    }

    /// See [`PioTransfer`]'s [`wait_until`](Blocking::wait_until). The SM can continue
    /// consuming words after this call.
    pub fn wait_until(&mut self, end: Deadline) -> Result<(), Error>
    where
        M: mode::Interrupt,
    {
        self.transfer.transfer.blocking(self.timer).wait_until(end)
    }
}

impl<M: Mode> Polling<'_, PioTxTransfer<'_, M>> {
    /// See [`PioTransfer`]'s [`wait_until`](Polling::wait_until).
    pub fn wait_until(&mut self, end: Deadline) -> Result<(), Error>
    where
        M: mode::Polled,
    {
        self.0.transfer.polling().wait_until(end)
    }

    /// Poll in thread mode for at least one queued TX word before starting the SM, in either
    /// completion mode. A timeout leaves the transfer running; an elapsed `end` makes one
    /// final probe. This only observes FIFO occupancy. Use [`PioTxTransfer::start_sm`] to
    /// check that the SM can run, or a wait to prove DMA completion.
    ///
    /// It is reached through the exclusive polling adaptor that `wait_until` also uses, so it
    /// needs `&mut` where the former `prefill_polling` took `&self`; the probe itself only
    /// reads FSTAT.
    pub fn prefill_until(&mut self, end: Deadline) -> Result<(), Error> {
        rp1_rt::interrupt::ThreadGuard::new().map_err(timer::Error::from)?;
        self.0.transfer.inner.prefill_accepted(&mut Mmio, end)
    }
}

impl<M: Mode> Retiring<'_, M> {
    fn prefill_accepted(&self, io: &mut impl Registers, end: Deadline) -> Result<(), Error> {
        check_wait_horizon(end, read_instant(io))?;
        wait_block(io, end, |io| {
            (io.read(FSTAT) & tx_empty(self.endpoint.sm) == 0).then_some(Ok(()))
        })
    }

    fn check_start(&self, io: &mut impl Registers) -> Result<&Machine<'_, '_>, TxStartError> {
        let raw = &self.raw;
        let failed = matches!(self.stage, Stage::Failed(_))
            || matches!(raw.result, Some(Err(Error::Quarantined(_) | Error::Bus(_))))
            || *raw.state == State::Aborted;
        let (enabled, status) = if self.stage == Stage::Retired {
            (false, 0)
        } else {
            (enabled(io, raw.n), terminal_status::<M>(io, raw.n))
        };
        if failed || status & (int::ALL_ERR | int::CH_ABORTED) != 0 {
            return Err(TxStartError::Quarantined);
        }
        let tx = self
            .tx
            .filter(|_| !self.halted)
            .ok_or(TxStartError::Stopping)?;
        if *raw.state == State::Stopping
            || matches!(raw.result, Some(Err(_)))
            || (status & int::CH_DISABLED != 0 && status & int::DMA_TFR_DONE == 0)
        {
            return Err(TxStartError::Stopping);
        }
        if !enabled && *raw.state == State::Active && status & int::DMA_TFR_DONE == 0 {
            return Err(TxStartError::Quarantined);
        }
        if tx.needs_restart() {
            return Err(TxStartError::NeedsRestart);
        }
        if !tx.is_stopped() {
            return Err(TxStartError::AlreadyRunning);
        }
        if !tx.clock_is_current() {
            return Err(TxStartError::Clock);
        }
        if io.read(FSTAT) & tx_empty(self.endpoint.sm) != 0 {
            return Err(TxStartError::Empty);
        }
        Ok(tx)
    }

    #[rp1_rt::cold]
    fn stop_on_error(&mut self, io: &mut impl Registers, error: Error) {
        self.halt_tx();
        if matches!(error, Error::Bus(_)) {
            let _ = self.cancel_once(io, error);
        }
    }

    /// Advance the request's retirement after the payload engine stopped: mask the request,
    /// run the one-word ACK copy and settle it (see [`PioTransfer`], step 3).
    #[rp1_rt::isram]
    fn retire(&mut self, io: &mut impl Registers) -> Result<(), Error> {
        let raw = &mut *self.raw;
        match self.stage {
            Stage::Retired => return Ok(()),
            Stage::Failed(error) => return Err(error),
            Stage::Payload | Stage::AckRetry => {
                if *raw.state == State::Aborted {
                    self.endpoint.mask(io)?;
                    return Err(Error::Quarantined(raw.terminal_status));
                }
                if *raw.state != State::Idle {
                    return Err(Error::Recovering);
                }
                self.endpoint.mask(io)?;
                // Defensive only: CH_STATUS read zero on RP1 even with prefetched data.
                if self.endpoint.is_tx() && io.read(channel_base(raw.n) + ch::STATUS_H) != 0 {
                    return Err(Error::Recovering);
                }
                let late = terminal_status::<M>(io, raw.n) & LATE;
                if late != 0 {
                    return Err(self.fail_ack(Error::Quarantined(late)));
                }
                // RP1 can retain an issued request after masking DREQ. Acknowledge
                // it with a one-word SRAM self-copy while the lease is still held.
                // Force one request before masking to cover an empty request latch.
                let endpoint = self.endpoint;
                let block = endpoint.ack_block(self.memory);
                program_block::<M, _>(io, raw.n, raw.state, block, Phase::RequestAck, |io| {
                    endpoint.request_ack(io);
                    endpoint.mask(io)
                })
                .map_err(|_| Error::Recovering)?;
                self.stage = Stage::Ack;
            }
            Stage::Ack => {}
        }
        self.settle_ack(io, false)
    }

    /// Only DONE proves the request consumed. A stop alone leaves the engine idle and
    /// the request unproven, so the next step repeats the ACK under the same claims.
    #[rp1_rt::isram]
    fn settle_ack(&mut self, io: &mut impl Registers, stop: bool) -> Result<(), Error> {
        let raw = &mut *self.raw;
        let mut status = 0;
        let observed = observe::<M>(io, raw.n, raw.state, &mut status);
        let faulted = matches!(observed, Some(Err(Error::Bus(_))));
        if *raw.state == State::Active && (stop || faulted) {
            let _ = request_stop::<M>(io, raw.n, raw.state, Error::Cancelled, &mut status);
        }
        match *raw.state {
            State::Idle if status & int::ALL_ERR != 0 => {}
            State::Idle if status & int::DMA_TFR_DONE != 0 => {
                self.stage = Stage::Retired;
                return Ok(());
            }
            State::Idle => {
                self.stage = Stage::AckRetry;
                return Err(Error::Recovering);
            }
            State::Aborted => {}
            State::Active | State::Stopping => {
                if faulted {
                    self.halt_tx();
                }
                return Err(Error::Recovering);
            }
        }
        Err(self.fail_ack(Error::Quarantined(status)))
    }

    #[rp1_rt::cold]
    fn fail_ack(&mut self, error: Error) -> Error {
        self.stage = Stage::Failed(error);
        self.halt_tx();
        error
    }

    /// Drop's last chance to return the claims: let a running ACK finish within
    /// [`DROP_ACK_US`] before stopping it.
    fn drop_ack(&mut self, io: &mut impl Registers) -> Result<(), Error> {
        if self.stage != Stage::Ack {
            return Err(Error::Recovering);
        }
        let end = Deadline::after_ticks(read_instant(io), DROP_ACK_US)?;
        match self.settle_until(io, end, false) {
            Err(Error::Recovering) => self.stop_ack(io),
            result => result,
        }
    }

    /// Repeats a step until it is no longer `Recovering` or `end` passes: cancel steps
    /// (`cancel`, for a TX `cancel_until`) or ACK checks (`!cancel`, for Drop).
    #[rp1_rt::cold]
    fn settle_until(
        &mut self,
        io: &mut impl Registers,
        end: Deadline,
        cancel: bool,
    ) -> Result<(), Error> {
        loop {
            let remaining = end.check(read_instant(io));
            // This loop's checks use `matches!`: `==` is a call at opt-level z.
            let result = if cancel {
                self.cancel_step(io, Error::Cancelled, remaining.is_ok())
            } else {
                self.settle_ack(io, false)
            };
            if !matches!(result, Err(Error::Recovering))
                || matches!(remaining, Err(timer::Error::Timeout))
            {
                return result;
            }
            remaining?;
            core::hint::spin_loop();
        }
    }

    /// Stop an ACK whose request has not arrived. The claims stay held.
    fn stop_ack(&mut self, io: &mut impl Registers) -> Result<(), Error> {
        if matches!(self.stage, Stage::Ack) {
            self.settle_ack(io, true)
        } else {
            Err(Error::Recovering)
        }
    }

    /// One cancel step under its own [`CANCEL_BOUND_US`] bound: what `try_cancel`, a fault and
    /// Drop take. A running ACK is left running for the next step.
    fn cancel_once(&mut self, io: &mut impl Registers, reason: Error) -> Result<(), Error> {
        let end = Deadline::after_ticks(read_instant(io), CANCEL_BOUND_US)?;
        let result = self.cancel_step(io, reason, true);
        self.finish_cancel(io, end, result)
    }

    /// Halt the TX SM, request the payload stop (RX masks its request first) and continue
    /// with the retirement. While the TX engine is still enabled, `drain_tx` makes room in a
    /// full FIFO so that the engine can reach its stop.
    fn cancel_step(
        &mut self,
        io: &mut impl Registers,
        reason: Error,
        drain_tx: bool,
    ) -> Result<(), Error> {
        self.halt_tx();
        if matches!(self.stage, Stage::Payload | Stage::AckRetry) {
            if !self.endpoint.is_tx() {
                self.endpoint.mask(io)?;
            }
            if let Err(error) = self.raw.stop(io, reason) {
                if drain_tx
                    && matches!(error, Error::Recovering)
                    && self.endpoint.is_tx()
                    && enabled(io, self.raw.n)
                {
                    self.endpoint
                        .make_tx_room(io, self.raw.n, self.capacity, &mut self.tx_drain);
                }
                return Err(error);
            }
        }
        self.retire(io)
    }

    fn halt_tx(&mut self) {
        if let Some(tx) = self.tx
            && !self.halted
        {
            tx.cancel_tx();
            self.halted = true;
        }
    }

    #[inline(always)]
    fn cancel_until_with(
        &mut self,
        io: &mut impl Registers,
        wait: &mut WaitTimer,
        end: Deadline,
    ) -> Result<(), Error> {
        let limit = Deadline::after_ticks(read_instant(io), CANCEL_BOUND_US)?;
        let end = end.earlier(limit);
        if self.endpoint.is_tx() {
            return self.cancel_tx(io, || wait.thread_context(), end);
        }
        self.cancel_rx(
            io,
            |end, probe| wait.thread_context()?.wait_until(end, probe),
            end,
        )
    }

    #[inline(always)]
    fn cancel_rx(
        &mut self,
        io: &mut impl Registers,
        wait: impl FnOnce(Deadline, StopProbe<'_>) -> Result<Result<(), Error>, timer::Error>,
        end: Deadline,
    ) -> Result<(), Error> {
        let result = stop_until(wait, end, || self.cancel_once(io, Error::Cancelled));
        self.finish_cancel_stopping_ack(io, end, result)
    }

    #[inline(always)]
    fn cancel_tx<C>(
        &mut self,
        io: &mut impl Registers,
        context: impl FnOnce() -> Result<C, timer::Error>,
        end: Deadline,
    ) -> Result<(), Error> {
        let result = self.cancel_step(io, Error::Cancelled, true);
        if !matches!(result, Err(Error::Recovering)) {
            return self.finish_cancel(io, end, result);
        }
        let result = match context() {
            Ok(_held) => self.settle_until(io, end, true),
            Err(error) => Err(error.into()),
        };
        self.finish_cancel_stopping_ack(io, end, result)
    }

    /// The exit of `cancel_until`: an ACK still running is stopped, then as `finish_cancel`.
    fn finish_cancel_stopping_ack(
        &mut self,
        io: &mut impl Registers,
        end: Deadline,
        mut result: Result<(), Error>,
    ) -> Result<(), Error> {
        if result.is_err() {
            // No exit leaves the ACK running. Only its own outcome replaces `Recovering`.
            let stopped = self.stop_ack(io);
            if matches!(result, Err(Error::Recovering)) {
                result = stopped;
            }
        }
        self.finish_cancel(io, end, result)
    }

    /// A cancel succeeds only with the request retired before `end`. Without that proof a TX
    /// request, which the step left open for the drain, is masked again.
    fn finish_cancel(
        &mut self,
        io: &mut impl Registers,
        end: Deadline,
        result: Result<(), Error>,
    ) -> Result<(), Error> {
        if result.is_err() && self.endpoint.is_tx() {
            self.endpoint.mask(io)?;
        }
        result?;
        end.check(read_instant(io)).map_err(|_| Error::Recovering)
    }

    fn wait_accepted(&mut self, io: &mut impl Registers, end: Deadline) -> Result<(), Error> {
        check_wait_horizon(end, read_instant(io))?;
        let result = wait_block(io, end, |io| self.poll(io));
        self.at_deadline(result)
    }

    /// The outcome, once the claims are back.
    fn reclaim(&mut self, io: &mut impl Registers) -> Option<Result<(), Error>> {
        match self.poll(io) {
            Some(result) if self.return_endpoints(io).is_ok() => Some(result),
            _ => None,
        }
    }

    fn return_endpoints(&mut self, io: &mut impl Registers) -> Result<(), Error> {
        if self.stage != Stage::Retired {
            return Err(Error::Recovering);
        }
        if self.halted {
            self.endpoint.discard_tx(io, self.capacity)?;
        }
        self.gate.endpoint = None;
        self.lease.return_to_cpu();
        *self.fifo_held = false;
        Ok(())
    }

    fn release_on_drop(&mut self, io: &mut impl Registers) {
        if *self.fifo_held
            && (self.stage == Stage::Retired
                || self.cancel_once(io, Error::Cancelled).is_ok()
                || self.drop_ack(io).is_ok())
        {
            let _ = self.return_endpoints(io);
        }
    }
}

impl<M: Mode> Observed<M> for Retiring<'_, M> {
    fn channel(&self) -> u8 {
        self.raw.n
    }

    // `poll`, `retire` and `settle_ack` run twice per transfer, after the payload and after its
    // ACK. The waits reach them through `dyn`, which automatic ISRAM placement cannot follow.
    #[rp1_rt::isram]
    fn poll(&mut self, io: &mut impl Registers) -> Option<Result<(), Error>> {
        let raw = &mut *self.raw;
        // An ACK to repeat (`AckRetry`) has an idle engine: only a payload can be observed here.
        if self.stage == Stage::Payload && *raw.state != State::Idle {
            let result = observe::<M>(io, raw.n, raw.state, &mut raw.terminal_status);
            if let Some(result) = result {
                raw.result.get_or_insert(result);
                if let Err(error) = result {
                    self.stop_on_error(io, error);
                }
            }
        }
        match self.retire(io) {
            Ok(()) => self.raw.result,
            Err(Error::Recovering) => None,
            Err(error) => {
                self.halt_tx();
                Some(Err(error))
            }
        }
    }

    /// IRQ40 can still bring new evidence for the payload or the request ACK.
    fn expects_irq(&self) -> bool {
        self.raw.expects_irq() && !matches!(self.stage, Stage::Failed(_))
    }

    fn step(&mut self, io: &mut impl Registers) -> Option<Result<(), Error>> {
        recheck(self, io)
    }

    /// A deadline that passes after the stop has begun is not a plain timeout.
    fn at_deadline(&self, result: Result<(), Error>) -> Result<(), Error> {
        match result {
            Err(Error::Timeout) if self.halted => Err(Error::Recovering),
            result => self.raw.at_deadline(result),
        }
    }
}

impl<M: Mode> Drop for Retiring<'_, M> {
    fn drop(&mut self) {
        self.release_on_drop(&mut Mmio);
    }
}

#[cfg(test)]
#[path = "pio_tests.rs"]
mod tests;
