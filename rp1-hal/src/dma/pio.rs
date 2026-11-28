use super::{
    __stop_until, Block, BusAddr, CLEANUP_US, Channel, EngineClaim, Error, Lease, RawTransfer,
    State, channel_base, enabled, observe, program_block, wait_block,
};
use crate::{
    linux_blocks::Mmio,
    pac::{
        PIO,
        dw_axi_dmac::{MAX_BLOCK_TS, cfg2, ch, ctl_h, ctl_l},
    },
    pio::{CTRL, FSTAT, Machine, Rx, StateMachine, Stopped, Tx, sm_reg},
    scmi::Registers,
    timer::{self, Deadline, Timer, WaitTimer, read_instant},
};
use core::{marker::PhantomData, mem::ManuallyDrop};

const DREQ_ENABLE: u32 = 1 << 31;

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
                Direction::ToPio => 0x18,
                Direction::FromPio => 0x1c,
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
        // Linux RP1 bindings assign consecutive TX/RX request IDs to each SM.
        let request = 56 + u32::from(self.sm) * 2 + u32::from(rx);
        let (src, dst, fixed, cfg_l, cfg_h) = match self.direction {
            Direction::ToPio => (
                memory,
                fifo,
                ctl_l::DINC_NOINC,
                request << cfg2::DST_PER_SHIFT,
                (cfg2::TT_FC_MEM_TO_PER << cfg2::TT_FC_SHIFT) | cfg2::HS_SEL_SRC,
            ),
            Direction::FromPio => (
                fifo,
                memory,
                ctl_l::SINC_NOINC,
                request << cfg2::SRC_PER_SHIFT,
                (cfg2::TT_FC_PER_TO_MEM << cfg2::TT_FC_SHIFT) | cfg2::HS_SEL_DST,
            ),
        };
        Ok(Block {
            src,
            dst,
            count,
            ctl_l: fixed | (2 << ctl_l::SRC_TR_WIDTH_SHIFT) | (2 << ctl_l::DST_TR_WIDTH_SHIFT),
            // A single 32-bit beat per AXI burst also handles a tail shorter than the FIFO.
            ctl_h: ctl_h::ARLEN_EN | ctl_h::AWLEN_EN,
            cfg_l,
            cfg_h,
        })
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
            Direction::ToPio => 31,
            Direction::FromPio => 0,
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

    fn make_tx_room(self, io: &mut impl Registers, capacity: u8) {
        if io.read(CTRL) & (1 << self.sm) != 0 {
            return;
        }
        if io.read(self.control()) & DREQ_ENABLE == 0 {
            self.open(io, capacity);
        }
        if io.read(FSTAT) & (1 << (16 + self.sm)) != 0 {
            let shiftctrl = sm_reg(self.sm, 8);
            let shift = io.read(shiftctrl);
            const AUTOPULL: u32 = 1 << 17;
            if shift & AUTOPULL != 0 {
                // With autopull, an occupied OSR can make PULL a no-op.
                io.write(shiftctrl, shift & !AUTOPULL);
            }
            // Drain one FIFO slot without resuming the application program.
            io.write(sm_reg(self.sm, 16), 0x8080); // PULL NOBLOCK
            if shift & AUTOPULL != 0 {
                io.write(shiftctrl, shift);
            }
        }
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
    fn check(&self) -> Result<(), Error> {
        Ok(())
    }

    fn prepare_recovery(&self, _: &mut impl Registers) -> Result<(), Error> {
        Ok(())
    }
}

impl Gate for () {}

impl Gate for PioRequests {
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

// Erase the SM's program and PIO lifetimes from PioTransfer.
trait HaltTx {
    fn halt(&mut self);
}

impl HaltTx for Machine<'_, '_> {
    fn halt(&mut self) {
        Machine::halt(self);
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

impl<const N: u8> Channel<N, PioRequests> {
    /// True when a dropped or forgotten PIO transfer left a claim held.
    /// Only the original transfer can retire it. A retained claim lasts until firmware reload.
    pub fn is_quarantined(&self) -> bool {
        self.gate.endpoint.is_some()
    }

    /// Transfer the lease as 32-bit words to a TX FIFO. DMA completion means all words
    /// reached the FIFO. The caller checks SM execution and waveform completion.
    /// Cancellation may discard queued words. Restart the recovered SM before reuse.
    pub fn try_start_to_pio<'t, const SM: u8, I>(
        &'t mut self,
        src: &'t mut Lease<'_>,
        tx: &'t mut PioTx<'_, '_, SM, I>,
    ) -> Result<PioTransfer<'t>, Error> {
        self.start_tx(&mut Mmio, src, tx)
    }

    fn start_tx<'t, const SM: u8, I>(
        &'t mut self,
        io: &mut impl Registers,
        src: &'t mut Lease<'_>,
        tx: &'t mut PioTx<'_, '_, SM, I>,
    ) -> Result<PioTransfer<'t>, Error> {
        self.start_fifo(io, src, &mut tx.fifo, Some(&mut tx.machine))
    }

    /// Fill the lease with 32-bit words from an RX FIFO. Both endpoints remain borrowed
    /// until reclamation or proven cancellation.
    pub fn try_start_from_pio<'t, const SM: u8, I>(
        &'t mut self,
        rx: &'t mut PioFifo<Rx<SM, I>>,
        dst: &'t mut Lease<'_>,
    ) -> Result<PioTransfer<'t>, Error> {
        self.start_fifo(&mut Mmio, dst, rx, None)
    }

    fn start_fifo<'t, F: Fifo>(
        &'t mut self,
        io: &mut impl Registers,
        lease: &'t mut Lease<'_>,
        fifo: &'t mut PioFifo<F>,
        tx: Option<&'t mut dyn HaltTx>,
    ) -> Result<PioTransfer<'t>, Error> {
        let capacity = fifo.fifo.dma_capacity();
        self.start_pio(io, lease, &mut fifo.quarantined, capacity, F::ENDPOINT, tx)
    }

    fn start_pio<'t>(
        &'t mut self,
        io: &mut impl Registers,
        lease: &'t mut Lease<'_>,
        quarantined: &'t mut bool,
        capacity: u8,
        endpoint: Endpoint,
        tx: Option<&'t mut dyn HaltTx>,
    ) -> Result<PioTransfer<'t>, Error> {
        if *quarantined {
            return Err(Error::Busy);
        }
        if capacity == 0 {
            return Err(Error::Invalid);
        }
        if self.state != State::Idle {
            return Err(Error::Recovering);
        }
        self.gate.check()?;
        let memory = lease.address()?;
        let block = endpoint.block(memory, lease.len())?;
        endpoint.mask(io)?;
        *quarantined = true;
        let mut lease = lease.hand_to_engine();
        self.gate.endpoint = Some(endpoint);
        if let Err(error) = program_block(io, N, &mut self.state, block, |_| Ok(())) {
            self.gate.endpoint = None;
            lease.return_to_cpu();
            *quarantined = false;
            return Err(error);
        }
        endpoint.open(io, capacity);
        Ok(PioTransfer {
            raw: ManuallyDrop::new(RawTransfer::new(N, &mut self.state)),
            gate: &mut self.gate,
            lease,
            fifo_held: quarantined,
            endpoint,
            capacity,
            tx,
            memory,
            retirement: Retirement::Payload,
        })
    }
}

/// A single block between a shared-SRAM lease and a PIO FIFO.
#[must_use]
pub struct PioTransfer<'t> {
    // Drop must close the PIO gate before it can attempt the channel stop.
    raw: ManuallyDrop<RawTransfer<'t>>,
    gate: &'t mut PioRequests,
    lease: EngineClaim<'t>,
    fifo_held: &'t mut bool,
    endpoint: Endpoint,
    capacity: u8,
    tx: Option<&'t mut dyn HaltTx>,
    memory: BusAddr,
    retirement: Retirement,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Retirement {
    Payload,
    Ack,
    Retired,
    Failed(Error),
}

impl PioTransfer<'_> {
    /// Observe payload completion and retirement of the PIO request once.
    /// `None` means proof is still missing, including after a cancellation request.
    /// An error can be reported before reclamation. Use [Self::try_reclaim] to return claims.
    /// Use a bounded wait or cancel. Dropping the handle with proof still missing can
    /// leave the channel quarantined for the firmware epoch.
    pub fn try_complete(&mut self) -> Option<Result<(), Error>> {
        self.poll(&mut Mmio)
    }

    fn poll(&mut self, io: &mut impl Registers) -> Option<Result<(), Error>> {
        let raw = &mut *self.raw;
        if self.retirement == Retirement::Payload && *raw.state != State::Idle {
            let result = observe(io, raw.n, raw.state, &mut raw.terminal_status);
            if let Some(result) = result {
                raw.result.get_or_insert(result);
                if let Err(error) = result {
                    self.halt_tx();
                    if matches!(error, Error::Bus(_)) {
                        let _ = self.cancel(io, error);
                    }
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

    fn retire(&mut self, io: &mut impl Registers) -> Result<(), Error> {
        let raw = &mut *self.raw;
        match self.retirement {
            Retirement::Retired => return Ok(()),
            Retirement::Failed(error) => return Err(error),
            Retirement::Payload => {
                if *raw.state == State::Aborted {
                    self.endpoint.mask(io)?;
                    return Err(Error::Aborted);
                }
                if *raw.state != State::Idle {
                    return Err(Error::Recovering);
                }
                self.endpoint.mask(io)?;
                if self.endpoint.is_tx() && io.read(channel_base(raw.n) + ch::STATUS + 4) != 0 {
                    return Err(Error::Recovering);
                }
                // RP1 can retain an issued request after masking DREQ. Acknowledge
                // it with a one-word SRAM self-copy while the lease is still held.
                // Force one request before masking to cover an empty request latch.
                let endpoint = self.endpoint;
                let mut block = endpoint.block(self.memory, 4)?;
                block.src = self.memory;
                block.dst = self.memory;
                program_block(io, raw.n, raw.state, block, |io| {
                    endpoint.request_ack(io);
                    endpoint.mask(io)
                })?;
                self.retirement = Retirement::Ack;
            }
            Retirement::Ack => {}
        }
        match observe(io, raw.n, raw.state, &mut 0) {
            Some(Ok(())) => {
                self.retirement = Retirement::Retired;
                Ok(())
            }
            Some(Err(error)) => {
                self.retirement = Retirement::Failed(error);
                self.halt_tx();
                let _ = self.raw.stop(io, error);
                Err(error)
            }
            None => Err(Error::Recovering),
        }
    }

    /// Halt the TX SM and make one bounded step toward a graceful stop.
    /// `Recovering` leaves the claims held. Retry or use [Self::cancel_until].
    ///
    /// **STATIC.** Halting disconnects the outputs. They follow the pad or
    /// external pull independently of the SM's idle level.
    /// `PadConfig::OUTPUT_DEFAULT` uses a weak pull-down. With no pull, the pins
    /// float. Halting a high STEP pulse on a pin pulled low cuts it short, and a
    /// driver may still count a step. Configure a pad pull or external resistor
    /// to the inactive level for STEP and similar outputs.
    pub fn try_cancel(&mut self) -> Result<(), Error> {
        self.cancel(&mut Mmio, Error::Cancelled)
    }

    fn cancel(&mut self, io: &mut impl Registers, reason: Error) -> Result<(), Error> {
        let end = Deadline::after_ticks(read_instant(io), CLEANUP_US)?;
        let result = self.stop(io, reason);
        self.finish_cancel(io, end, result)
    }

    fn stop(&mut self, io: &mut impl Registers, reason: Error) -> Result<(), Error> {
        self.halt_tx();
        if self.retirement == Retirement::Payload {
            if !self.endpoint.is_tx() {
                self.endpoint.mask(io)?;
            }
            let result = self.raw.stop(io, reason);
            if result == Err(Error::Recovering) && self.endpoint.is_tx() && enabled(io, self.raw.n)
            {
                self.endpoint.make_tx_room(io, self.capacity);
            }
            result?;
        }
        self.retire(io)
    }

    fn halt_tx(&mut self) {
        if let Some(tx) = self.tx.take() {
            tx.halt();
        }
    }

    /// Request cancellation and recheck within 1 ms. TX polls while making FIFO space.
    /// `Recovering` at the deadline leaves all claims held. See [Self::try_cancel].
    pub fn cancel_until(&mut self, wait: &mut WaitTimer, end: Deadline) -> Result<(), Error> {
        let limit = Deadline::after_ticks(Timer::new().now(), CLEANUP_US)?;
        if self.endpoint.is_tx() {
            let io = &mut Mmio;
            let mut result = self.stop(io, Error::Cancelled);
            if result == Err(Error::Recovering) {
                let end = Deadline::at(end.instant().min(limit.instant()));
                result = (|| {
                    let _context = wait.thread_context()?;
                    self.wait_stop(io, end, Err(Error::Cancelled))
                })();
                return self.finish_cancel(io, end, result);
            }
            return self.finish_cancel(io, limit, result);
        }
        __stop_until(wait, end, || self.try_cancel())?;
        limit
            .check(Timer::new().now())
            .map_err(|_| Error::Recovering)
    }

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

    /// Explicitly poll for completion against one absolute deadline in thread mode.
    /// Stop and request retirement can take up to 1 ms after `end`.
    /// A timeout remains the outcome if DONE arrives during cleanup.
    /// A TX timeout halts the SM and attempts cancellation. `Recovering` leaves
    /// the claims held when a stop cannot be proven.
    pub fn wait_polling(&mut self, end: Deadline) -> Result<(), Error> {
        rp1_rt::interrupt::ThreadGuard::new().map_err(timer::Error::from)?;
        self.wait_accepted(&mut Mmio, end)
    }

    fn wait_accepted(&mut self, io: &mut impl Registers, end: Deadline) -> Result<(), Error> {
        let raw = &mut *self.raw;
        let result = raw.result.unwrap_or_else(|| {
            wait_block(io, end, |io| {
                observe(io, raw.n, raw.state, &mut raw.terminal_status)
            })
        });
        raw.result.get_or_insert(result);
        let cleanup = Deadline::after_ticks(read_instant(io), CLEANUP_US)?;
        let stopped = self.wait_stop(io, cleanup, result);
        if stopped.is_err() {
            self.halt_tx();
        }
        self.finish_cancel(io, cleanup, stopped)?;
        result
    }

    fn wait_stop(
        &mut self,
        io: &mut impl Registers,
        end: Deadline,
        result: Result<(), Error>,
    ) -> Result<(), Error> {
        wait_block(io, end, |io| {
            let status = match result {
                Ok(()) => self.retire(io),
                Err(error) => self.stop(io, error),
            };
            match status {
                Err(Error::Recovering) => None,
                status => Some(status),
            }
        })
        .map_err(|error| {
            if error == Error::Timeout {
                Error::Recovering
            } else {
                error
            }
        })
    }

    /// Channel interrupt status captured before the terminal ACK.
    pub fn terminal_status(&self) -> u32 {
        self.raw.terminal_status
    }

    /// Return the endpoints and the transfer outcome after a proven stop.
    /// An unconfirmed stop returns the handle for a bounded recheck.
    pub fn try_reclaim(mut self) -> Result<Result<(), Error>, Self> {
        match self.poll(&mut Mmio) {
            Some(result) if self.retirement == Retirement::Retired => {
                self.return_endpoints();
                Ok(result)
            }
            _ => Err(self),
        }
    }

    fn return_endpoints(&mut self) {
        self.gate.endpoint = None;
        self.lease.return_to_cpu();
        *self.fifo_held = false;
    }

    fn release_on_drop(&mut self, io: &mut impl Registers) {
        if *self.fifo_held
            && (self.retirement == Retirement::Retired || self.cancel(io, Error::Cancelled).is_ok())
        {
            self.return_endpoints();
        }
    }
}

impl Drop for PioTransfer<'_> {
    fn drop(&mut self) {
        self.release_on_drop(&mut Mmio);
    }
}

#[cfg(test)]
#[path = "pio_tests.rs"]
mod tests;
