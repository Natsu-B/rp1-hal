//! Core-local IRQ40 delivery and retained channel status.

use super::*;
use core::{
    future::poll_fn,
    marker::PhantomData,
    task::{Context, Poll, Waker},
};
use rp1_rt::interrupt::{Binding, BlockIrq, Slot, ThreadGuard};

use crate::driver_irq::{DeviceLine, SlotLine};

const IRQ: u8 = crate::pac::Interrupt::DMA as u8;

/// The block a channel runs: its payload, or the request ACK block that follows a PIO payload.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Payload,
    RequestAck,
}

struct Completion {
    /// For the lab's fired bitmap ([`Irq::__on_interrupt_observed`]) and the host tests.
    #[cfg(any(test, feature = "test-hooks"))]
    phase: Phase,
    signal_closed: bool,
    /// Terminal bits the ISR observed for the current block.
    status: u32,
    /// Counts changes of `status`, which repeats its values across blocks.
    evidence: u32,
    waker: Option<Waker>,
}

impl Completion {
    const fn new() -> Self {
        Self {
            #[cfg(any(test, feature = "test-hooks"))]
            phase: Phase::Payload,
            signal_closed: false,
            status: 0,
            evidence: 0,
            waker: None,
        }
    }

    fn fire(&mut self, io: &mut impl Registers, c: usize) -> Option<Delivery> {
        let raw = io.read(c + ch::INTSTATUS);
        let terminal = raw & int::TERMINAL;
        if terminal == 0 {
            return None;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        let first = self.status == 0;
        let new_status = terminal & !self.status != 0;
        self.status |= terminal;
        // W1C works with CHEN set. Keep fault evidence here until thread mode proves the stop.
        io.write(c + ch::INTCLEAR, terminal);
        let stuck = io.read(c + ch::INTSTATUS) & terminal != 0;
        let unmaskable = stuck && !self.close_signal(io, c);
        let changed = new_status || stuck;
        self.evidence = self.evidence.wrapping_add(u32::from(changed));
        Some(Delivery {
            #[cfg(any(test, feature = "test-hooks"))]
            phase: first.then_some(self.phase),
            waker: if changed { self.waker.take() } else { None },
            changed,
            unmaskable,
        })
    }

    #[rp1_rt::cold]
    fn close_signal(&mut self, io: &mut impl Registers, c: usize) -> bool {
        // With CHEN set the device can drop this write.
        io.write(c + ch::INTSIGNAL_ENA, 0);
        self.signal_closed = true;
        io.read(c + ch::INTSIGNAL_ENA) & int::TERMINAL == 0
    }

    // The waker stays for the next block: a PIO payload is followed by its request ACK.
    fn acknowledge(&mut self, io: &mut impl Registers, c: usize, status: u32) -> Result<u32, u32> {
        // The slot masks IRQ40 while comparing new evidence and retiring this block.
        if (self.status | io.read(c + ch::INTSTATUS)) & !status != 0 {
            return Err(status);
        }
        // Close the signal first to contain status that survives the clear.
        io.write_relaxed(c + ch::INTSIGNAL_ENA, 0);
        let cleared = clear_status(io, c, status);
        // Keep bits that only this thread has read and cleared.
        self.status = cleared.err().unwrap_or(0);
        self.signal_closed = cleared.is_err();
        cleared
    }
}

struct Delivery {
    /// The block whose first terminal status this is.
    #[cfg(any(test, feature = "test-hooks"))]
    phase: Option<Phase>,
    waker: Option<Waker>,
    changed: bool,
    unmaskable: bool,
}

enum DispatchProgress {
    None,
    Closed,
    Terminal,
}

struct PendingChannels {
    channels: u8,
    progress: DispatchProgress,
}

impl PendingChannels {
    fn new(channels: u8) -> Self {
        Self {
            channels,
            progress: DispatchProgress::None,
        }
    }
}

struct Dispatch {
    line: Option<SlotLine>,
    line_faulted: bool,
    channels: [Completion; 8],
}

impl Dispatch {
    const fn new() -> Self {
        Self {
            line: None,
            line_faulted: false,
            channels: [const { Completion::new() }; 8],
        }
    }

    fn fire(
        &mut self,
        io: &mut impl Registers,
        n: u8,
        pending: &mut PendingChannels,
    ) -> Option<Delivery> {
        let channel = &mut self.channels[n as usize];
        if self.line_faulted {
            return Some(Delivery {
                #[cfg(any(test, feature = "test-hooks"))]
                phase: None,
                waker: Some(channel.waker.take()?),
                changed: false,
                unmaskable: false,
            });
        }
        if channel.signal_closed {
            if matches!(pending.progress, DispatchProgress::None) {
                pending.progress = DispatchProgress::Closed;
            }
        } else if let Some(delivery) = channel.fire(io, channel_base(n)) {
            pending.progress = DispatchProgress::Terminal;
            if delivery.unmaskable {
                // The delivery already takes this channel's waker.
                self.mask_line(pending, !(1 << n));
            }
            return Some(delivery);
        }
        if pending.channels == 0 && matches!(pending.progress, DispatchProgress::Closed) {
            // Signal-enable readback cannot prove the common interrupt level dropped.
            self.mask_line(pending, u8::MAX);
        }
        None
    }

    #[rp1_rt::cold]
    fn mask_line(&mut self, pending: &mut PendingChannels, notify: u8) {
        // Revisit every channel whose future may still be blocked.
        pending.channels = notify;
        if let Some(line) = &mut self.line {
            line.disable();
        }
        self.line_faulted = true;
        rp1_rt::send_event();
    }
}

static PROC0: Slot<Dispatch, 0> = Slot::new(Dispatch::new());
static PROC1: Slot<Dispatch, 1> = Slot::new(Dispatch::new());

impl<const CORE: u8, G: Gate> Irq<CORE, G> {
    /// # Safety
    /// Bind once on the DMA owner. Its IRQ40 vector must call the dispatcher
    /// and the peer must leave IRQ40 disabled.
    #[doc(hidden)]
    pub unsafe fn __bind(
        line: Binding<BlockIrq<{ rp1_proto::BlockId::Dma as u16 }>, IRQ, CORE>,
    ) -> Self {
        Line::<Self>::with(|state| state.line = Some(SlotLine::new(line)))
            .expect("DMA IRQ must bind on its owning core");
        Self(PhantomData)
    }

    /// # Safety
    /// Call only from the installed IRQ40 handler on CORE.
    #[doc(hidden)]
    #[inline(always)]
    pub unsafe fn __on_interrupt() {
        Line::<Self>::on_interrupt()
    }

    /// [`Self::__on_interrupt`] that also returns which channels it delivered a block's first
    /// terminal status for: payload blocks in the low byte, request ACK blocks in the high byte.
    /// For the lab's IRQ40 observer.
    ///
    /// # Safety
    /// As [`Self::__on_interrupt`].
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    #[inline(always)]
    pub unsafe fn __on_interrupt_observed() -> u16 {
        let mut fired = 0;
        dispatch_pending(Mmio.read(BASE + common::INTSTATUS) as u8, |n, pending| {
            fired |= fired_bit(n, Line::<Self>::deliver(n, pending)?.phase?);
            Some(())
        });
        fired
    }
}

// An initialized transfer names the same slot as the controller's owned binding.
pub(super) struct Line<M: Mode>(PhantomData<M>);

impl<M: Mode> Line<M> {
    #[inline(always)]
    fn with<R>(f: impl FnOnce(&mut Dispatch) -> R) -> Option<R> {
        if !M::INTERRUPT {
            None
        } else if M::CORE == 0 {
            PROC0.__try_with_compact(f)
        } else if M::CORE == 1 {
            PROC1.__try_with_compact(f)
        } else {
            None
        }
    }

    #[inline(always)]
    fn channel<R>(n: u8, f: impl FnOnce(&mut Completion) -> R) -> Option<R> {
        Self::with(|state| f(&mut state.channels[n as usize]))
    }

    pub(super) fn start(io: &mut impl Registers) -> Result<(), Error> {
        Self::with(|state| {
            let line = state.line.as_mut().ok_or_else(unavailable)?;
            line.start();
            state.line_faulted = false;
            Ok::<(), Error>(())
        })
        .ok_or(Error::Busy)??;
        io.write(BASE + common::COMMON_INTSIGNAL_ENA, 0);
        io.write(BASE + common::CFG, common::CFG_DMAC_EN | common::CFG_INT_EN);
        Ok(())
    }

    pub(super) fn prepare(n: u8, phase: Phase) -> Result<(), Error> {
        // A waker left by a forgotten await belongs to the previous transfer.
        let _stale = Self::channel(n, |channel| {
            if channel.status != 0 {
                return Err(Error::Busy);
            }
            channel.signal_closed = false;
            #[cfg(any(test, feature = "test-hooks"))]
            {
                channel.phase = phase;
            }
            Ok(match phase {
                Phase::Payload => channel.waker.take(),
                Phase::RequestAck => None,
            })
        })
        .ok_or(Error::Busy)??;
        Ok(())
    }

    pub(super) fn status(n: u8) -> u32 {
        Self::channel(n, |channel| channel.status).unwrap_or(0)
    }

    /// The ISR holds a final status or has closed the signal for this block.
    pub(super) fn signal_closed(n: u8) -> bool {
        Self::channel(n, |channel| {
            channel.signal_closed || channel.status & (int::DMA_TFR_DONE | int::CH_DISABLED) != 0
        })
        .unwrap_or(false)
    }

    pub(super) fn acknowledge(io: &mut impl Registers, n: u8, status: u32) -> Result<u32, u32> {
        Self::channel(n, |channel| {
            channel.acknowledge(io, channel_base(n), status)
        })
        .unwrap_or(Err(status))
    }

    #[inline(always)]
    fn on_interrupt() {
        dispatch_pending(Mmio.read(BASE + common::INTSTATUS) as u8, |n, pending| {
            Self::deliver(n, pending).map(|_| ())
        });
    }

    /// Channel `n`'s terminal status, if any: its waker woken, an event sent for new evidence.
    #[inline(always)]
    fn deliver(n: u8, pending: &mut PendingChannels) -> Option<Delivery> {
        let mut delivery = Self::with(|state| state.fire(&mut Mmio, n, pending))??;
        if delivery.changed {
            // A fault can be followed by a disable event needed for the stop proof.
            rp1_rt::send_event();
        }
        if let Some(waker) = delivery.waker.take() {
            waker.wake();
        }
        Some(delivery)
    }

    /// Waits need an unmasked thread and an enabled line.
    pub(super) fn admit() -> Result<(), Error> {
        #[cfg(test)]
        if tests::admitted() {
            return Ok(());
        }
        ThreadGuard::new().map_err(timer::Error::from)?;
        Self::admit_line()
    }

    /// Check the DMA IRQ line once the caller has already admitted thread mode.
    pub(super) fn admit_line() -> Result<(), Error> {
        #[cfg(test)]
        if tests::admitted() {
            return Ok(());
        }
        Self::with(|state| state.line.as_ref().is_some_and(DeviceLine::is_enabled))
            .ok_or(Error::Busy)?
            .then_some(())
            .ok_or_else(unavailable)
    }

    /// Run `probe` after each new piece of ISR evidence, and once at the deadline.
    /// Caller must have admitted thread mode and the DMA IRQ line first.
    #[inline(never)]
    pub(super) fn wait(
        n: u8,
        wait: &mut timer::WaitContext<'_>,
        end: Deadline,
        probe: &mut dyn FnMut() -> Option<Result<(), Error>>,
    ) -> Result<(), Error> {
        Self::wait_checked(n, end, probe, |probe| wait.wait_accepted(end, probe)?)
    }

    #[inline(always)]
    fn wait_checked(
        n: u8,
        end: Deadline,
        probe: &mut dyn FnMut() -> Option<Result<(), Error>>,
        wait: impl FnOnce(&mut dyn FnMut(bool) -> Option<Result<(), Error>>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let expired = match end.check(Timer::new().now()) {
            Ok(()) => false,
            Err(timer::Error::Timeout) => true,
            Err(error) => return Err(error.into()),
        };
        let mut waiter = Waiter::<M>::new(n);
        let mut probe = |final_probe| notice_probe(final_probe, || waiter.progress(), &mut *probe);
        if expired {
            probe(true).unwrap_or(Err(Error::Timeout))
        } else {
            wait(&mut probe)
        }
    }

    /// Run `probe` after each new piece of ISR evidence until it reports an outcome.
    pub(super) async fn completed(
        n: u8,
        mut probe: impl FnMut() -> Option<Result<(), Error>>,
    ) -> Result<(), Error> {
        let mut waiter = Waiter::<M>::new(n);
        poll_fn(|cx| {
            Self::admit()?;
            waiter.poll(cx, &mut probe)
        })
        .await
    }
}

fn unavailable() -> Error {
    timer::Error::from(rp1_rt::interrupt::ContextError::IrqUnavailable).into()
}

/// `fire` for each pending channel, lowest first; `fire` may add channels to revisit.
fn dispatch_pending(status: u8, mut fire: impl FnMut(u8, &mut PendingChannels) -> Option<()>) {
    let mut pending = PendingChannels::new(status);
    while pending.channels != 0 {
        let n = pending.channels.trailing_zeros() as u8;
        pending.channels &= !(1 << n);
        fire(n, &mut pending);
    }
}

/// Channel `n`'s bit of a fired bitmap: two eight-channel halves, payload low and request ACK
/// high.
#[cfg(any(test, feature = "test-hooks"))]
fn fired_bit(n: u8, phase: Phase) -> u16 {
    1 << (n + 8 * phase as u8)
}

fn notice_probe<T>(
    final_probe: bool,
    progress: impl FnOnce() -> Result<bool, Error>,
    probe: impl FnOnce() -> Option<Result<T, Error>>,
) -> Option<Result<T, Error>> {
    match progress() {
        Err(error) => Some(Err(error)),
        Ok(progress) if final_probe || progress => probe(),
        Ok(_) => None,
    }
}

/// One wait on a channel, with the evidence it has already probed.
struct Waiter<M: Mode> {
    n: u8,
    seen: Option<u32>,
    _mode: PhantomData<fn() -> M>,
}

impl<M: Mode> Waiter<M> {
    fn new(n: u8) -> Self {
        Self {
            n,
            seen: None,
            _mode: PhantomData,
        }
    }

    /// True once per delivery, so an unproven stop cannot keep a waiter ready.
    fn progress(&mut self) -> Result<bool, Error> {
        let evidence = Line::<M>::with(|state| {
            if state.line_faulted {
                return Err(unavailable());
            }
            let channel = &state.channels[self.n as usize];
            Ok((channel.status != 0).then_some(channel.evidence))
        })
        .ok_or(Error::Busy)??;
        Ok(evidence.is_some_and(|evidence| self.seen.replace(evidence) != Some(evidence)))
    }

    fn set_waker(&self, mut waker: Option<Waker>) -> Result<(), Error> {
        // Waker clone and drop may invoke executor code. Keep them outside the slot.
        Line::<M>::channel(self.n, |channel| {
            core::mem::swap(&mut channel.waker, &mut waker);
        })
        .ok_or(Error::Busy)
    }

    fn poll(
        &mut self,
        cx: &Context<'_>,
        probe: &mut dyn FnMut() -> Option<Result<(), Error>>,
    ) -> Poll<Result<(), Error>> {
        // Evidence that arrives after this registration wakes the task again.
        self.set_waker(Some(cx.waker().clone()))?;
        if self.progress()?
            && let Some(result) = probe()
        {
            return Poll::Ready(result);
        }
        Poll::Pending
    }
}

impl<M: Mode> Drop for Waiter<M> {
    fn drop(&mut self) {
        let _ = self.set_waker(None);
    }
}

#[cfg(test)]
pub(super) mod tests;
