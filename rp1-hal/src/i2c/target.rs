//! DesignWare target FIFO and event service. The ISR only wakes the thread.

use super::*;
use crate::pac::dw_i2c::intr::{GEN_CALL, RD_REQ, RESTART_DET, RX_DONE};
use crate::timer::WaitTimer;

offsets! {
    SAR = sar, ACK_GENERAL_CALL = ack_general_call, CLR_RD_REQ = clr_rd_req,
    CLR_RX_DONE = clr_rx_done, CLR_RESTART_DET = clr_restart_det, CLR_STOP_DET = clr_stop_det,
    CLR_GEN_CALL = clr_gen_call, CLR_RX_UNDER = clr_rx_under, CLR_RX_OVER = clr_rx_over,
    CLR_TX_OVER = clr_tx_over, CLR_TX_ABRT = clr_tx_abrt, SDA_SETUP = sda_setup,
}

const TEN_BIT_TARGET: u32 = 1 << 3;
const RESTART_ENABLED: u32 = 1 << 5;
const RX_HOLD_FULL: u32 = 1 << 9;
const TARGET_ACTIVITY: u32 = 1 << 6;
const FIRST_DATA_BYTE: u32 = 1 << 11;
const ABRT_SLVFLUSH_TXFIFO: u32 = 1 << 13;
const ABRT_REASON_MASK: u32 = 0x7f_ffff;
const EVENTS: u32 = RX_FULL | RD_REQ | RESTART_DET | STOP_DET | GEN_CALL | RX_DONE | ERRORS;

/// Byte returned for each read request serviced without application data.
pub const TARGET_FILLER: u8 = 0xff;

/// Errors from the target event and FIFO APIs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TargetError {
    Timeout,
    /// A read request went unanswered. The target supplied a filler byte.
    TxUnderflow,
    Bus(Error),
}

impl From<Error> for TargetError {
    fn from(error: Error) -> Self {
        match error {
            Error::Timeout => Self::Timeout,
            error => Self::Bus(error),
        }
    }
}

impl From<timer::Error> for TargetError {
    fn from(error: timer::Error) -> Self {
        Error::from(error).into()
    }
}

/// An unshifted ten-bit target address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Address10(u16);

impl Address10 {
    /// Rejects addresses above 0x3ff.
    pub const fn new(address: u16) -> Result<Self, Error> {
        if address < 1024 {
            Ok(Self(address))
        } else {
            Err(Error::Invalid)
        }
    }

    /// Constructs a ten-bit address with compile-time validation.
    pub const fn new_const<const ADDRESS: u16>() -> Self {
        const { assert!(ADDRESS < 1024) };
        Self(ADDRESS)
    }
}

/// Address and general-call acknowledgement for an I²C target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetConfig {
    address: u16,
    ten_bit: bool,
    general_call: bool,
}

impl TargetConfig {
    /// Listen at a seven-bit address. General call is disabled by default.
    pub const fn new(address: Address7) -> Self {
        Self {
            address: address.0 as u16,
            ten_bit: false,
            general_call: false,
        }
    }

    /// Listen at a ten-bit address. General call is disabled by default.
    pub const fn new_10bit(address: Address10) -> Self {
        Self {
            address: address.0,
            ten_bit: true,
            general_call: false,
        }
    }

    /// Choose whether to acknowledge a general call (write to address zero).
    pub const fn with_general_call(mut self, enabled: bool) -> Self {
        self.general_call = enabled;
        self
    }
}

/// Events observed while servicing addressed traffic.
///
/// The hardware can coalesce bus conditions when service is delayed across
/// several transfers. An address-only write may leave no addressed evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Start,
    Restart,
    /// The controller is reading. Call `write` promptly to release SCL.
    TransferRead,
    /// The controller is writing. Call `read` to drain the receive FIFO.
    TransferWrite,
    Stop,
}

#[derive(PartialEq, Eq)]
enum Phase {
    Idle,
    Started,
    Receive,
    Transmit,
}

/// The I²C target role.
pub struct Target {
    phase: Phase,
    head: Option<u32>,
    received: bool,
    offered_read: bool,
}

impl Target {
    const fn new() -> Self {
        Self {
            phase: Phase::Idle,
            head: None,
            received: false,
            offered_read: false,
        }
    }

    fn peek(&mut self, io: &mut impl Io) -> Option<u32> {
        if self.head.is_none() && io.read(STATUS) & RX_NOT_EMPTY != 0 {
            self.head = Some(io.read(DATA));
        }
        self.head
    }

    fn read(&mut self, io: &mut impl Io, bytes: &mut [u8]) -> usize {
        if self.phase != Phase::Receive {
            return 0;
        }
        let mut count = 0;
        for byte in bytes {
            let Some(word) = self.peek(io) else {
                break;
            };
            if self.received && word & FIRST_DATA_BYTE != 0 {
                break;
            }
            self.head = None;
            self.received = true;
            *byte = word as u8;
            count += 1;
        }
        count
    }

    fn write(&mut self, io: &mut impl Io, bytes: &[u8]) -> Result<usize, TargetError> {
        let raw = io.read(RAW);
        target_fault(io, raw)?;
        if !self.offered_read || raw & RD_REQ == 0 {
            return Ok(0);
        }
        let mut count = 0;
        if bytes.is_empty() {
            io.write(DATA, u32::from(TARGET_FILLER));
        } else {
            for byte in bytes {
                if io.read(STATUS) & TX_NOT_FULL == 0 {
                    break;
                }
                io.write(DATA, u32::from(*byte));
                count += 1;
            }
            if count == 0 {
                return Ok(0);
            }
        }
        // Queue data before acknowledging the request so SCL resumes with a byte ready.
        io.read(CLR_RD_REQ);
        self.offered_read = false;
        if bytes.is_empty() {
            Err(TargetError::TxUnderflow)
        } else {
            Ok(count)
        }
    }

    fn stop(&mut self, io: &mut impl Io) -> Event {
        io.read(CLR_STOP_DET);
        self.phase = Phase::Idle;
        self.received = false;
        Event::Stop
    }

    fn step(&mut self, io: &mut impl Io) -> Result<Option<Event>, TargetError> {
        let raw = io.read(RAW);
        target_fault(io, raw)?;
        if raw & RX_DONE != 0 {
            io.read(CLR_RX_DONE);
        }

        if self.offered_read {
            if raw & RD_REQ != 0 {
                self.write(io, &[])?;
            }
            self.offered_read = false;
        }

        let rx = if self.head.is_some() || raw & RX_FULL != 0 {
            self.peek(io)
        } else {
            None
        };
        let restart = raw & RESTART_DET != 0;
        let read_requested = raw & RD_REQ != 0;
        let general_call = raw & GEN_CALL != 0;
        let stopped = raw & STOP_DET != 0;

        // START_DET is bus-wide. A FIFO byte, read request or general call qualifies it.
        if self.phase == Phase::Idle {
            if stopped && rx.is_none() && !general_call {
                io.read(CLR_STOP_DET);
            }
            if restart && rx.is_none() {
                io.read(CLR_RESTART_DET);
            }
            if general_call {
                io.read(CLR_GEN_CALL);
            }
            if rx.is_some() || read_requested || general_call {
                self.phase = Phase::Started;
                return Ok(Some(Event::Start));
            }
            return Ok(None);
        }

        if general_call {
            io.read(CLR_GEN_CALL);
        }
        // Drain the preceding write before a restart or stop. FIRST_DATA_BYTE
        // also exposes the next write when its first byte is already in the FIFO.
        if let Some(word) = rx {
            let new_write =
                self.phase == Phase::Receive && self.received && word & FIRST_DATA_BYTE != 0;
            if self.phase == Phase::Transmit || new_write {
                if stopped && !restart {
                    return Ok(Some(self.stop(io)));
                }
                if restart {
                    io.read(CLR_RESTART_DET);
                }
                self.phase = Phase::Started;
                self.received = false;
                return Ok(Some(Event::Restart));
            }
            self.phase = Phase::Receive;
            return Ok(Some(Event::TransferWrite));
        }
        // SCL is still held for RD_REQ, so any latched STOP predates that read.
        if stopped && (read_requested || !restart) {
            return Ok(Some(self.stop(io)));
        }
        if restart || (self.phase == Phase::Receive && read_requested) {
            if restart {
                io.read(CLR_RESTART_DET);
            }
            self.phase = Phase::Started;
            self.received = false;
            return Ok(Some(Event::Restart));
        }
        if read_requested {
            self.phase = Phase::Transmit;
            self.offered_read = true;
            return Ok(Some(Event::TransferRead));
        }
        Ok(None)
    }
}

fn target_fault(io: &mut impl Io, raw: u32) -> Result<(), Error> {
    if raw & TX_ABRT != 0 {
        let reason = io.read(ABORT_SOURCE) & ABRT_REASON_MASK;
        io.read(CLR_TX_ABRT);
        // The block flushes surplus bytes when the next read request arrives.
        if reason != ABRT_SLVFLUSH_TXFIFO {
            return Err(abort_error(reason));
        }
    }
    if raw & FIFO_ERRORS != 0 {
        for (flag, clear) in [
            (RX_UNDER, CLR_RX_UNDER),
            (RX_OVER, CLR_RX_OVER),
            (TX_OVER, CLR_TX_OVER),
        ] {
            if raw & flag != 0 {
                io.read(clear);
            }
        }
        return Err(Error::Fifo);
    }
    Ok(())
}

fn configure_target(io: &mut impl Io, config: TargetConfig, clk_sys: u32) -> Result<(), Error> {
    let con =
        (2 << 1) | RESTART_ENABLED | RX_HOLD_FULL | if config.ten_bit { TEN_BIT_TARGET } else { 0 };
    io.write(CON, con);
    io.write(SAR, u32::from(config.address));
    io.write(ACK_GENERAL_CALL, u32::from(config.general_call));
    io.write(RX_TL, 0);
    io.write(TX_TL, 0);
    let mhz = clk_sys / 1_000_000;
    io.write(SPKLEN, (SPIKE_NS * mhz).div_ceil(1_000).max(1));
    // One extra cycle accounts for the DesignWare SDA_SETUP encoding.
    io.write(SDA_SETUP, (100 * mhz).div_ceil(1_000) + 1);
    io.write(HOLD, 1);
    io.read(CLEAR);
    if io.read(CON) != con
        || io.read(SAR) != u32::from(config.address)
        || io.read(ACK_GENERAL_CALL) & 1 != u32::from(config.general_call)
    {
        return Err(Error::Precondition);
    }
    Ok(())
}

impl<const N: u8, const SDA: u8, const SCL: u8, I> Parts<N, PinTuple<SDA, SCL>, I>
where
    Pin<SDA>: Sda<N>,
    Pin<SCL>: Scl<N>,
{
    /// Configure an owned block as a target and begin listening.
    ///
    /// The bus must be idle while the pins are configured. Initialize the raw
    /// timer first and keep `clk_sys` at the supplied rate while listening.
    pub fn init_target(
        self,
        clocks: &Clocks,
        config: TargetConfig,
    ) -> Result<I2c<N, PinTuple<SDA, SCL>, Target, I>, InitError<N, PinTuple<SDA, SCL>, I>> {
        let mut io = Mmio::new(N);
        if !io.sys_current_strict(clocks) {
            return Err(InitError::new(Error::Precondition, self));
        }
        let result = io.release_reset(reset_bit(N)).and_then(|()| {
            if io.read(TYPE) != COMP_TYPE {
                return Err(Error::Precondition);
            }
            mask_interrupts(&mut io);
            disable(&mut io)?;
            configure_target(&mut io, config, clocks.sys().raw())
        });
        if let Err(error) = result {
            return Err(InitError::recovering(error, self));
        }
        let (sda, scl) = self.pins.0;
        let pins = (
            sda.into_alternate(<Pin<SDA> as Sda<N>>::FUNC, PAD, PAD),
            scl.into_alternate(<Pin<SCL> as Scl<N>>::FUNC, PAD, PAD),
        );
        io.write(ENABLE, 1);
        Ok(I2c {
            pins,
            rx_depth: 0,
            state: State::Ready,
            clocks: *clocks,
            role: Target::new(),
            irq: self.irq,
        })
    }
}

impl<const N: u8, P: CompletePins<N>, I> I2c<N, P, Target, I> {
    /// Check once for a target event without waiting.
    ///
    /// RX-full stretches SCL until the receive FIFO has space. A read request
    /// holds SCL until `write` supplies data. Advancing the event stream
    /// without answering a read writes one filler byte and reports `TxUnderflow`.
    pub fn try_next_event(&mut self) -> Result<Option<Event>, TargetError> {
        poll_context()?;
        self.state.ready()?;
        self.role.step(&mut self.io())
    }

    /// Poll for a target event until an absolute deadline.
    pub fn next_event_polling_until(&mut self, end: Deadline) -> Result<Event, TargetError> {
        poll_context()?;
        self.run_until(end, |_, _| {
            core::hint::spin_loop();
            Ok(())
        })
    }

    /// Drain available RX bytes in the current write phase.
    ///
    /// This returns a short count when the FIFO empties or the next write begins.
    pub fn read(&mut self, bytes: &mut [u8]) -> Result<usize, TargetError> {
        poll_context()?;
        self.state.ready()?;
        let mut io = self.io();
        let raw = io.read(RAW);
        target_fault(&mut io, raw)?;
        Ok(self.role.read(&mut io, bytes))
    }

    /// Answer the current `TransferRead` and return the number queued.
    ///
    /// Refill on each subsequent `TransferRead`. A short count means the FIFO
    /// is full. An empty slice queues one `TARGET_FILLER` and reports
    /// `TxUnderflow` when a request is pending.
    pub fn write(&mut self, bytes: &[u8]) -> Result<usize, TargetError> {
        poll_context()?;
        self.state.ready()?;
        self.role.write(&mut self.io(), bytes)
    }

    fn run_until(
        &mut self,
        end: Deadline,
        mut wait: impl FnMut(&mut Mmio, Deadline) -> Result<(), Error>,
    ) -> Result<Event, TargetError> {
        self.state.ready()?;
        let mut io = self.io();
        loop {
            end.check(io.instant())?;
            if let Some(event) = self.role.step(&mut io)? {
                return Ok(event);
            }
            wait(&mut io, end)?;
        }
    }
}

impl<const N: u8, P: CompletePins<N>, const CORE: u8> I2c<N, P, Target, Irq<N, CORE>> {
    /// Wait in unmasked thread mode using the managed I²C IRQ and wait timer.
    pub fn next_event_until(
        &mut self,
        timer: &mut WaitTimer,
        end: Deadline,
    ) -> Result<Event, TargetError> {
        timer.thread_context()?;
        self.run_until(end, |io, end| {
            irq_wait::wait_target::<N, CORE>(timer, io, EVENTS, end)
        })
    }
}

impl<const N: u8, const SDA: u8, const SCL: u8, I> I2c<N, PinTuple<SDA, SCL>, Target, I>
where
    Pin<SDA>: Sda<N>,
    Pin<SCL>: Scl<N>,
{
    /// Poll for disable and idle, then return the parts for either role.
    ///
    /// Stop bus traffic and finish servicing any current read before releasing
    /// the block. If disable exceeds the deadline, the error retains the driver
    /// so this method can be retried with a fresh deadline.
    pub fn free_target_until(
        mut self,
        end: Deadline,
    ) -> Result<Parts<N, PinTuple<SDA, SCL>, I>, crate::FreeError<Self, Error>> {
        let result = (|| {
            poll_context()?;
            let mut io = self.io();
            end.check(io.instant())?;
            mask_interrupts(&mut io);
            self.state = State::Stopping;
            io.write(ENABLE, 0);
            while io.read(ENABLE_STATUS) & 1 != 0 || io.read(STATUS) & TARGET_ACTIVITY != 0 {
                end.check(io.instant())?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => Ok(self.into_parts()),
            Err(error) => Err(crate::FreeError {
                driver: self,
                error,
            }),
        }
    }
}

#[cfg(test)]
#[path = "target_tests.rs"]
mod tests;
