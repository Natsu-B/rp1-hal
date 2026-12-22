//! Retained observations of raw GPIO edge latches.
use super::{CLR, IRQRESET, Input, Pin, PinIrq, SET, ctrl, inte, intf, ints};
use crate::{
    InitError, Try,
    linux_blocks::Mmio,
    scmi::Registers,
    timer::{self, Deadline, Instant, Timer, WaitTimer},
};
use core::sync::atomic::{AtomicBool, Ordering};
use rp1_rt::interrupt::{Bank0Irq, Binding, ConfigurablePriority, Slot, ThreadGuard};

const FALL: u32 = 1 << 20;
const RISE: u32 = 1 << 21;
const HIGH: u32 = 1 << 17; // STATUS.INFROMPAD

/// Raw latches to enable, or the selected latches observed together in one interrupt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Edge {
    Rising,
    Falling,
    /// As a cause, both latches were set. Their order and multiplicity are unknown.
    Both,
}

/// One ISR observation. Several physical transitions can coalesce into one observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct EdgeEvent {
    /// Full 1 MHz timer sample in the handler, before reading GPIO status.
    pub at: Instant,
    /// Pad input read back after the latch reset. A transition lost to the reset is still
    /// reflected here, and a later one latches again. A short rising pulse can already be low.
    pub high: bool,
    /// Selected raw edge latches in the status read before the latch reset.
    pub cause: Edge,
    /// Observations evicted since start or the previous successful read, saturating at
    /// u32::MAX. Hardware coalescence, transitions lost to a latch reset and disabled
    /// intervals are invisible to this count.
    pub missed_at_least: u32,
}

/// Failure to start or read a GPIO edge source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EdgeError {
    /// Cell already active at start, or its state could not be borrowed.
    Busy,
    /// Context, delivery, deadline or alarm error.
    Timer(timer::Error),
}

// Store the two timer words separately to avoid u64 alignment padding in each slot.
#[derive(Clone, Copy)]
struct Sample {
    lo: u32,
    hi: u32,
    status: u32,
}

struct State {
    entries: [Sample; 8],
    lost: u32,
    head: u8,
    len: u8,
    // Selected STATUS bits 20..21, zero while inactive.
    mask: u8,
}

impl State {
    #[inline(always)]
    fn push(&mut self, at: Instant, status: u32) {
        let tail = (self.head + self.len) & 7;
        self.entries[tail as usize] = Sample {
            lo: at.ticks() as u32,
            hi: (at.ticks() >> 32) as u32,
            status,
        };
        if self.len == 8 {
            self.head = (self.head + 1) & 7;
            self.lost = self.lost.saturating_add(1);
        } else {
            self.len += 1;
        }
    }

    #[inline(always)]
    fn pop(&mut self) -> Option<EdgeEvent> {
        if self.len == 0 {
            return None;
        }
        let sample = self.entries[(self.head & 7) as usize];
        self.head = (self.head + 1) & 7;
        self.len -= 1;
        Some(EdgeEvent {
            at: Instant::from_ticks((u64::from(sample.hi) << 32) | u64::from(sample.lo)),
            high: sample.status & HIGH != 0,
            cause: match sample.status & (RISE | FALL) {
                RISE => Edge::Rising,
                FALL => Edge::Falling,
                _ => Edge::Both,
            },
            missed_at_least: core::mem::take(&mut self.lost),
        })
    }
}

type Bank<const C: u8, P> = Binding<Bank0Irq, 0, C, P>;
type Parts<const N: u8, const C: u8> = (Pin<N, Input>, PinIrq<N, C>);

/// Static, core-local storage for the last eight observations of GPIO N on core C.
/// Forward every IO_BANK0 entry to [`Self::on_interrupt`] on this same cell.
pub struct EdgeCell<const N: u8, const C: u8> {
    #[cfg(not(test))]
    state: Slot<State, C, 2>,
    // Host Slot always executes on core 0. Model both register banks there.
    #[cfg(test)]
    state: Slot<State, 0, 2>,
    ready: AtomicBool,
}

impl<const N: u8, const C: u8> Default for EdgeCell<N, C> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: u8, const C: u8> EdgeCell<N, C> {
    /// Create inactive storage. Place one cell per selected pin in an ordinary static.
    pub const fn new() -> Self {
        const { assert!(N < 28 && C < 2) };
        Self {
            state: Slot::new(State {
                entries: [Sample {
                    lo: 0,
                    hi: 0,
                    status: 0,
                }; 8],
                lost: 0,
                head: 0,
                len: 0,
                mask: 0,
            }),
            ready: AtomicBool::new(false),
        }
    }

    /// Start in unmasked thread mode after enabling the bank and completing link setup.
    /// Quiesce any previous raw user first. Capture starts at the final latch reset, just
    /// before enabling this pin. Failure returns both tokens via [`InitError::into_parts`].
    #[rp1_rt::cold]
    pub fn start<'b, P: ConfigurablePriority>(
        &'static self,
        input: Pin<N, Input>,
        irq: PinIrq<N, C>,
        bank: &'b Bank<C, P>,
        edge: Edge,
    ) -> Result<Edges<'b, N, C, P>, InitError<Parts<N, C>, EdgeError>> {
        let parts = (input, irq);
        let check = check_bank(bank)
            .map_err(EdgeError::Timer)
            .and_then(|()| self.configure(&mut Mmio, Some(edge)));
        match check {
            Ok(()) => Ok(Edges {
                active: Active(self),
                bank,
                parts,
            }),
            Err(error) => Err(InitError::new(error, parts)),
        }
    }

    #[rp1_rt::cold]
    fn configure(&self, io: &mut impl Registers, edge: Option<Edge>) -> Result<(), EdgeError> {
        self.state
            .try_with(|s| {
                if edge.is_some() && s.mask != 0 {
                    return Err(EdgeError::Busy);
                }
                io.write(CLR + inte(C), 1 << N);
                io.write(CLR + ctrl(N), 0xff << 20);
                io.write(CLR + intf(C), 1 << N);
                self.ready.store(false, Ordering::Release);
                s.head = 0;
                s.len = 0;
                s.lost = 0;
                s.mask = match edge {
                    None => 0,
                    Some(Edge::Falling) => 1,
                    Some(Edge::Rising) => 2,
                    Some(Edge::Both) => 3,
                };
                if edge.is_some() {
                    io.write(SET + ctrl(N), u32::from(s.mask) << 20);
                }
                io.write(SET + ctrl(N), IRQRESET);
                if edge.is_some() {
                    io.write(SET + inte(C), 1 << N);
                }
                Ok(())
            })
            .ok_or(EdgeError::Busy)?
    }

    /// Service this pin once. Returns true only on publication. Calls outside this
    /// core's IO_BANK0 handler are inert. Service all other bank sources separately.
    #[rp1_rt::isram]
    pub fn on_interrupt(&self) -> bool {
        self.service(&mut Mmio, core_number(), exception())
    }

    #[inline(always)]
    fn service(&self, io: &mut impl Registers, core: u8, ipsr: u32) -> bool {
        if core != C || ipsr != 16 || io.read(ints(C)) & (1 << N) == 0 {
            return false;
        }
        // Retry a torn timer sample outside the ceiling-2 critical section.
        let at = timer::read_instant(io);
        let published = self
            .state
            .try_with(|s| {
                if s.mask == 0 {
                    return None;
                }
                let mask = u32::from(s.mask) << 20;
                let status = io.read(ctrl(N) - 4);
                if status & mask == 0 {
                    return None;
                }
                io.write(SET + ctrl(N), IRQRESET);
                // Read the level after the reset: a transition the reset discarded raises no
                // further interrupt. An edge latched by now belongs to the next invocation.
                let level = io.read(ctrl(N) - 4) & HIGH;
                let wake = s.len == 0;
                s.push(at, (status & mask) | level);
                self.ready.store(true, Ordering::Release);
                Some(wake)
            })
            .flatten();
        if published == Some(true) {
            rp1_rt::send_event();
        }
        published.is_some()
    }

    #[inline(always)]
    fn probe(&self) -> Option<()> {
        self.ready.load(Ordering::Acquire).then_some(())
    }

    #[rp1_rt::isram]
    fn pop(&self) -> Result<EdgeEvent, EdgeError> {
        self.state
            .__try_with_compact(|s| {
                let event = s.pop()?;
                if s.len == 0 {
                    self.ready.store(false, Ordering::Release);
                }
                Some(event)
            })
            .flatten()
            .ok_or(EdgeError::Busy)
    }
}

#[inline(always)]
fn core_number() -> u8 {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    return (unsafe { crate::pac::core_control::CORE_ID.read_volatile() } & 1) as u8;
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    0
}

#[inline(always)]
fn exception() -> u32 {
    #[cfg(all(target_arch = "arm", target_os = "none"))]
    {
        let value;
        unsafe {
            core::arch::asm!("mrs {}, IPSR", out(reg) value, options(nomem, nostack, preserves_flags))
        };
        value
    }
    #[cfg(not(all(target_arch = "arm", target_os = "none")))]
    0
}

fn check_bank<const C: u8, P: ConfigurablePriority>(bank: &Bank<C, P>) -> Result<(), timer::Error> {
    if core_number() != C {
        return Err(timer::Error::IrqUnavailable);
    }
    ThreadGuard::new()?.check_irq(bank)?;
    Ok(())
}

// The reader owns both tokens. Its private guard closes the cell on either exit path.
struct Active<const N: u8, const C: u8>(&'static EdgeCell<N, C>);

impl<const N: u8, const C: u8> Drop for Active<N, C> {
    #[rp1_rt::cold]
    fn drop(&mut self) {
        // The sole reader stays on C. The private Slot never calls application code.
        let stopped = self.0.configure(&mut Mmio, None);
        debug_assert!(stopped.is_ok());
    }
}

/// Sole reader of a running source. Dropping it stops capture and discards the FIFO.
pub struct Edges<'b, const N: u8, const C: u8, P: ConfigurablePriority> {
    active: Active<N, C>,
    bank: &'b Bank<C, P>,
    parts: Parts<N, C>,
}

impl<const N: u8, const C: u8, P: ConfigurablePriority> Edges<'_, N, C, P> {
    /// One bounded dequeue, also usable from an ISR. No timer or GPIO access.
    #[rp1_rt::isram]
    pub fn try_wait(&mut self) -> Result<Try<EdgeEvent>, EdgeError> {
        let cell = self.active.0;
        if cell.probe().is_none() {
            return Ok(Try::WouldBlock);
        }
        cell.pop().map(Try::Ready)
    }

    /// Spin on retained readiness. GPIO interrupts must still run.
    pub fn polling(&mut self) -> EdgePolling<'_, N, C, P> {
        EdgePolling {
            cell: self.active.0,
            bank: self.bank,
        }
    }

    /// Borrow the same core's dedicated wait alarm for WFE waits.
    pub fn blocking<'a>(&'a mut self, timer: &'a mut WaitTimer) -> EdgeBlocking<'a, N, C, P> {
        EdgeBlocking {
            source: self.polling(),
            timer,
        }
    }

    /// Stop capture, discard unread observations and return the input and raw IRQ.
    #[rp1_rt::cold]
    pub fn free(self) -> Parts<N, C> {
        self.parts
    }
}

/// A bounded thread-mode polling view of [`Edges`].
pub struct EdgePolling<'a, const N: u8, const C: u8, P: ConfigurablePriority> {
    cell: &'a EdgeCell<N, C>,
    bank: &'a Bank<C, P>,
}

impl<const N: u8, const C: u8, P: ConfigurablePriority> EdgePolling<'_, N, C, P> {
    /// Reject invalid or elapsed deadlines before consuming. After admission a final
    /// ready observation wins at expiry. A timeout leaves capture active.
    #[rp1_rt::isram]
    pub fn wait_until(&mut self, end: Deadline) -> Result<EdgeEvent, EdgeError> {
        poll(self.cell, end, check_bank(self.bank), || Timer::new().now())
    }
}

#[inline(always)]
fn poll<const N: u8, const C: u8>(
    cell: &EdgeCell<N, C>,
    end: Deadline,
    admission: Result<(), timer::Error>,
    mut now: impl FnMut() -> Instant,
) -> Result<EdgeEvent, EdgeError> {
    admission
        .and_then(|()| end.check(now()))
        .map_err(EdgeError::Timer)?;
    while cell.probe().is_none() {
        if now().ticks() >= end.instant().ticks() {
            cell.probe()
                .ok_or(EdgeError::Timer(timer::Error::Timeout))?;
            break;
        }
        core::hint::spin_loop();
    }
    cell.pop()
}

/// A bounded thread-mode IRQ and WFE view of [`Edges`].
pub struct EdgeBlocking<'a, const N: u8, const C: u8, P: ConfigurablePriority> {
    source: EdgePolling<'a, N, C, P>,
    timer: &'a mut WaitTimer,
}

impl<const N: u8, const C: u8, P: ConfigurablePriority> EdgeBlocking<'_, N, C, P> {
    /// Wait with [`WaitTimer::wait_irq_until`]. The deadline bounds waiting, not
    /// the returned timestamp. A timeout leaves capture active.
    #[rp1_rt::isram]
    pub fn wait_until(&mut self, end: Deadline) -> Result<EdgeEvent, EdgeError> {
        let cell = self.source.cell;
        self.timer
            .wait_irq_until(self.source.bank, end, || cell.probe())
            .map_err(EdgeError::Timer)?;
        cell.pop()
    }
}

#[cfg(test)]
mod tests;
