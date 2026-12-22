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
const STOP_DET_IFADDRESSED: u32 = 1 << 7;
const RX_FIFO_FULL_HLD_CTRL: u32 = 1 << 9;
const TARGET_ACTIVITY: u32 = 1 << 6;
const FIRST_DATA_BYTE: u32 = 1 << 11;
const ABRT_SLVFLUSH_TXFIFO: u32 = 1 << 13;
const ABRT_SLV_ARBLOST: u32 = 1 << 14;
const ABRT_REASON_MASK: u32 = 0x7f_ffff;
pub(super) const EVENTS: u32 =
    RX_FULL | RD_REQ | RESTART_DET | STOP_DET | GEN_CALL | RX_DONE | ERRORS;

/// Byte returned for each read request serviced without application data.
pub const TARGET_FILLER: u8 = 0xff;

/// Errors from the target event and FIFO APIs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TargetError {
    /// The operation's deadline passed.
    Timeout,
    /// A read request went unanswered. The target supplied a filler byte.
    ReadUnanswered,
    /// The wait could not run; see [`timer::Error`] for the remedy. `IrqUnavailable` also
    /// means that the managed device IRQ cannot be delivered.
    Wait(timer::Error),
    /// A controller fault or state error. Timer refusals are never reported here.
    Bus(Error),
}

impl From<Error> for TargetError {
    fn from(error: Error) -> Self {
        match error {
            Error::Timeout => Self::Timeout,
            Error::Wait(error) => Self::Wait(error),
            error => Self::Bus(error),
        }
    }
}

impl From<timer::Error> for TargetError {
    fn from(error: timer::Error) -> Self {
        match error {
            timer::Error::Timeout => Self::Timeout,
            error => Self::Wait(error),
        }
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
    /// Listen at a non-reserved seven-bit address, with general call disabled.
    pub const fn new(address: Address7) -> Result<Self, Error> {
        if address.0 < 0x08 || address.0 >= 0x78 {
            return Err(Error::Invalid);
        }
        Ok(Self {
            address: address.0 as u16,
            ten_bit: false,
            general_call: false,
        })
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
#[non_exhaustive]
pub enum Event {
    Start,
    /// The hardware observed an addressed repeated START.
    Restart,
    /// A general-call write began, with or without a preceding STOP.
    GeneralCall,
    /// The controller is reading. Call `write` promptly to release SCL.
    TransferRead,
    /// The controller is writing. Call `read` to drain the receive FIFO.
    TransferWrite,
    Stop,
}

#[derive(Clone, Copy, PartialEq, Eq)]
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
    addressed_stop: bool,
}

impl Target {
    const fn new(addressed_stop: bool) -> Self {
        Self {
            phase: Phase::Idle,
            head: None,
            received: false,
            offered_read: false,
            addressed_stop,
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
            Err(TargetError::ReadUnanswered)
        } else {
            Ok(count)
        }
    }

    fn stop(&mut self) -> Event {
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
        Ok(if self.phase == Phase::Idle {
            self.step_idle(io, raw, rx)
        } else {
            self.step_active(io, raw, rx)
        })
    }

    fn start(&mut self, io: &mut impl Io, raw: u32, ordinary: Event) -> Event {
        self.phase = Phase::Started;
        self.received = false;
        if raw & GEN_CALL != 0 {
            io.read(CLR_GEN_CALL);
            Event::GeneralCall
        } else {
            ordinary
        }
    }

    fn step_idle(&mut self, io: &mut impl Io, raw: u32, rx: Option<u32>) -> Option<Event> {
        // START_DET is bus-wide. A FIFO byte, read request or general call qualifies it.
        let addressed = rx.is_some() || raw & (GEN_CALL | RD_REQ) != 0;
        if raw & STOP_DET != 0 {
            // A bus-wide STOP or a STOP before the first byte may predate this address.
            let may_predate_address = !self.addressed_stop || rx.is_none();
            if !addressed || (may_predate_address && io.read(STATUS) & TARGET_ACTIVITY != 0) {
                io.read(CLR_STOP_DET);
            }
        }
        if raw & RESTART_DET != 0 && rx.is_none() {
            io.read(CLR_RESTART_DET);
        }
        addressed.then(|| self.start(io, raw, Event::Start))
    }

    fn step_active(&mut self, io: &mut impl Io, raw: u32, rx: Option<u32>) -> Option<Event> {
        let restart = raw & RESTART_DET != 0;
        let read_requested = raw & RD_REQ != 0;
        let stopped = raw & STOP_DET != 0;
        // Drain the preceding write before a restart or stop. FIRST_DATA_BYTE
        // also exposes the next write when its first byte is already in the FIFO.
        if let Some(word) = rx {
            let new_write =
                self.phase == Phase::Receive && self.received && word & FIRST_DATA_BYTE != 0;
            if self.phase == Phase::Transmit || new_write {
                if !restart {
                    // An inactive target may already have latched the next write's STOP.
                    // If that STOP races the clear, the next boundary still reports Stop.
                    if stopped && io.read(STATUS) & TARGET_ACTIVITY != 0 {
                        io.read(CLR_STOP_DET);
                    }
                    return Some(self.stop());
                }
                io.read(CLR_RESTART_DET);
                return Some(self.start(io, raw, Event::Restart));
            }
            self.phase = Phase::Receive;
            return Some(Event::TransferWrite);
        }
        // SCL is still held for RD_REQ, so any latched STOP predates that read.
        let write_to_read = self.phase == Phase::Receive && read_requested;
        if stopped && read_requested || !restart && (stopped || write_to_read) {
            if stopped {
                io.read(CLR_STOP_DET);
            }
            return Some(self.stop());
        }
        if restart {
            io.read(CLR_RESTART_DET);
            return Some(self.start(io, raw, Event::Restart));
        }
        // A General Call latch classifies a start or restart. It cannot end an active write.
        if raw & GEN_CALL != 0 {
            io.read(CLR_GEN_CALL);
        }
        if read_requested {
            self.phase = Phase::Transmit;
            self.offered_read = true;
            return Some(Event::TransferRead);
        }
        None
    }
}

fn target_fault(io: &mut impl Io, raw: u32) -> Result<(), Error> {
    if raw & TX_ABRT != 0 {
        let reason = io.read(ABORT_SOURCE) & ABRT_REASON_MASK;
        io.read(CLR_TX_ABRT);
        // The block flushes surplus bytes when the next read request arrives.
        if reason != ABRT_SLVFLUSH_TXFIFO {
            return Err(if reason & ABRT_SLV_ARBLOST != 0 {
                Error::ArbitrationLost
            } else {
                // SLVRD_INTX indicates a read command in the target TX FIFO.
                Error::Abort(reason)
            });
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

fn configure_target(io: &mut impl Io, config: TargetConfig, clk_sys: u32) -> Result<Target, Error> {
    let mhz = clock_mhz(clk_sys)?;
    let hold = sda_hold(mhz)?;
    // Target speed selects the FS spike filter. DesignWare suppresses
    // general-call STOPs when STOP_DET_IFADDRESSED is set.
    let mut con = (FAST_MODE << 1) | RESTART_ENABLED | RX_FIFO_FULL_HLD_CTRL;
    if config.ten_bit {
        con |= TEN_BIT_TARGET;
    }
    if !config.general_call {
        con |= STOP_DET_IFADDRESSED;
    }
    io.write(CON, con);
    io.write(SAR, u32::from(config.address));
    io.write(ACK_GENERAL_CALL, u32::from(config.general_call));
    io.write(RX_TL, 0);
    io.write(TX_TL, 0);
    io.write(SPKLEN, ns_to_cycles(SPIKE_NS, mhz).max(1));
    // The bus can run at Standard-mode speed. SDA_SETUP encodes cycles + 1.
    io.write(SDA_SETUP, ns_to_cycles(250, mhz) + 1);
    io.write(HOLD, hold);
    io.read(CLEAR);
    let con_readback = io.read(CON);
    if (con_readback != con && con_readback != con & !STOP_DET_IFADDRESSED)
        || io.read(SAR) != u32::from(config.address)
        || io.read(ACK_GENERAL_CALL) & 1 != u32::from(config.general_call)
    {
        return Err(Error::Precondition);
    }
    Ok(Target::new(con_readback & STOP_DET_IFADDRESSED != 0))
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
        let role = match result {
            Ok(role) => role,
            Err(error) => return Err(InitError::recovering(error, self)),
        };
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
            role,
            irq: self.irq,
        })
    }
}

impl<const N: u8, P: CompletePins<N>, I> I2c<N, P, Target, I> {
    /// Selects explicit polling for target events.
    pub fn polling(&mut self) -> Polling<'_, N, P, I, Target> {
        Polling {
            bus: self,
            config: WaitConfig::new(),
        }
    }

    /// Check once for a target event without waiting; [`Try::WouldBlock`] when there is none.
    ///
    /// RX-full stretches SCL until the receive FIFO has space. A read request
    /// holds SCL until `write` supplies data. Advancing the event stream
    /// without answering a read writes one filler byte and reports `ReadUnanswered`.
    pub fn try_next_event(&mut self) -> Result<Try<Event>, TargetError> {
        poll_context()?;
        self.state.ready()?;
        Ok(match self.role.step(&mut self.io())? {
            Some(event) => Try::Ready(event),
            None => Try::WouldBlock,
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
    /// `ReadUnanswered` when a request is pending.
    pub fn write(&mut self, bytes: &[u8]) -> Result<usize, TargetError> {
        poll_context()?;
        self.state.ready()?;
        self.role.write(&mut self.io(), bytes)
    }

    fn run_until(
        &mut self,
        end: Deadline,
        wait: impl FnMut(&mut Mmio, Deadline) -> Result<(), Error>,
    ) -> Result<Event, TargetError> {
        self.state.ready()?;
        let mut io = self.io();
        run_events(&mut self.role, &mut io, end, wait)
    }
}

/// A deadline that has elapsed at entry steps nothing: the first step can answer a pending
/// read with [`TARGET_FILLER`]. Later steps cannot, so the time is read before each of them
/// and an event that beat the deadline wins over `Timeout`.
fn run_events<R: Io>(
    role: &mut Target,
    io: &mut R,
    end: Deadline,
    mut wait: impl FnMut(&mut R, Deadline) -> Result<(), Error>,
) -> Result<Event, TargetError> {
    end.check(io.instant())?;
    let mut expired = Ok(());
    loop {
        if let Some(event) = role.step(io)? {
            return Ok(event);
        }
        expired?;
        match wait(io, end) {
            // The wait refuses a deadline that passed before it could probe: step once more.
            Err(Error::Timeout) => return role.step(io)?.ok_or(TargetError::Timeout),
            result => result?,
        }
        expired = end.check(io.instant());
    }
}

impl<const N: u8, P: CompletePins<N>, I> Polling<'_, N, P, I, Target> {
    /// Poll for a target event until an absolute deadline, in unmasked thread mode. An
    /// elapsed deadline returns [`TargetError::Timeout`] before the first step.
    pub fn next_event_until(&mut self, end: Deadline) -> Result<Event, TargetError> {
        poll_context()?;
        self.bus.run_until(end, |_, _| {
            core::hint::spin_loop();
            Ok(())
        })
    }
}

impl<const N: u8, P: CompletePins<N>, const CORE: u8> I2c<N, P, Target, Irq<N, CORE>> {
    /// Borrow the target for event waits using the managed I²C IRQ and wait timer.
    pub fn blocking<'a>(
        &'a mut self,
        timer: &'a mut WaitTimer,
    ) -> Blocking<'a, N, P, CORE, Target> {
        Blocking {
            bus: self,
            timer,
            config: WaitConfig::new(),
        }
    }
}

impl<const N: u8, P: CompletePins<N>, const CORE: u8> Blocking<'_, N, P, CORE, Target> {
    /// Wait in unmasked thread mode using the managed I²C IRQ and wait timer. A disabled
    /// managed line returns `Wait(IrqUnavailable)` and an elapsed deadline
    /// [`TargetError::Timeout`], both before the first step.
    pub fn next_event_until(&mut self, end: Deadline) -> Result<Event, TargetError> {
        self.timer.thread_context()?;
        // A step can consume an event, so a disabled line is refused before it.
        irq_wait::check_target_irq::<N, CORE>()?;
        let timer = &mut *self.timer;
        self.bus.run_until(end, |io, end| {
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
    pub fn free_polling_until(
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
