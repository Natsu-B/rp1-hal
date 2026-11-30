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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Payload,
    RequestAck,
}

struct Completion {
    phase: Phase,
    /// Terminal bits the ISR cleared from the device for the current block.
    status: u32,
    /// Counts changes of `status`, which repeats its values across blocks.
    evidence: u32,
    waker: Option<Waker>,
}

impl Completion {
    const fn new(phase: Phase) -> Self {
        Self {
            phase,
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
        let first = self.status == 0;
        let changed = terminal & !self.status != 0;
        self.status |= terminal;
        self.evidence = self.evidence.wrapping_add(u32::from(changed));
        // W1C works with CHEN set. Keep fault evidence here until thread mode proves the stop.
        io.write(c + ch::INTCLEAR, terminal);
        Some(Delivery {
            phase: first.then_some(self.phase),
            waker: if changed { self.waker.take() } else { None },
            changed,
        })
    }

    // The waker stays for the next block: a PIO payload is followed by its request ACK.
    fn acknowledge(&mut self, io: &mut impl Registers, c: usize, status: u32) -> Result<u32, u32> {
        // The slot masks IRQ40 while comparing new evidence and retiring this block.
        if (self.status | io.read(c + ch::INTSTATUS)) & !status != 0 {
            return Err(status);
        }
        // The line stays quiet on a failed clear: a stuck level would starve the thread.
        io.write_relaxed(c + ch::INTSIGNAL_ENA, 0);
        let cleared = clear_status(io, c, status);
        // Keep bits that only this thread has read and cleared.
        self.status = cleared.err().unwrap_or(0);
        cleared
    }
}

struct Delivery {
    phase: Option<Phase>,
    waker: Option<Waker>,
    changed: bool,
}

struct Dispatch {
    line: Option<SlotLine>,
    channels: [Completion; 8],
}

impl Dispatch {
    const fn new() -> Self {
        Self {
            line: None,
            channels: [const { Completion::new(Phase::Payload) }; 8],
        }
    }
}

static PROC0: Slot<Dispatch, 0> = Slot::new(Dispatch::new());
static PROC1: Slot<Dispatch, 1> = Slot::new(Dispatch::new());

/// Capability for the DMA controller's completion IRQ on its declaring core.
pub struct Irq<const CORE: u8>(PhantomData<*mut ()>);

impl<const CORE: u8> Irq<CORE> {
    #[inline(always)]
    fn with<R>(f: impl FnOnce(&mut Dispatch) -> R) -> Option<R> {
        if CORE == 0 {
            PROC0.__try_with_compact(f)
        } else if CORE == 1 {
            PROC1.__try_with_compact(f)
        } else {
            None
        }
    }

    #[inline(always)]
    fn channel<R>(n: u8, f: impl FnOnce(&mut Completion) -> R) -> Option<R> {
        Self::with(|state| f(&mut state.channels[n as usize]))
    }

    /// # Safety
    /// Bind once on the DMA owner. Its IRQ40 vector must call the dispatcher
    /// and the peer must leave IRQ40 disabled.
    #[doc(hidden)]
    pub unsafe fn __bind(
        line: Binding<BlockIrq<{ rp1_proto::BlockId::Dma as u16 }>, IRQ, CORE>,
    ) -> Self {
        Self::with(|state| state.line = Some(SlotLine::new(line)))
            .expect("DMA IRQ must bind on its owning core");
        Self(PhantomData)
    }

    pub(super) fn start(io: &mut impl Registers) -> Result<(), Error> {
        Self::with(|state| {
            let line = state.line.as_mut().ok_or_else(unavailable)?;
            line.start();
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
            channel.phase = phase;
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

    /// The ISR holds a final status, so this block raises no further interrupt.
    pub(super) fn is_final(n: u8) -> bool {
        Self::status(n) & (int::DMA_TFR_DONE | int::CH_DISABLED) != 0
    }

    pub(super) fn acknowledge(io: &mut impl Registers, n: u8, status: u32) -> Result<u32, u32> {
        Self::channel(n, |channel| {
            channel.acknowledge(io, channel_base(n), status)
        })
        .unwrap_or(Err(status))
    }

    /// # Safety
    /// Call only from the installed IRQ40 handler on CORE.
    #[doc(hidden)]
    pub unsafe fn __on_interrupt() -> u16 {
        dispatch_pending(Mmio.read(BASE + common::INTSTATUS) as u8, |n| {
            let delivery = Self::channel(n, |channel| channel.fire(&mut Mmio, channel_base(n)))??;
            if delivery.changed {
                // A fault can be followed by a disable event needed for the stop proof.
                rp1_rt::send_event();
            }
            if let Some(waker) = delivery.waker {
                waker.wake();
            }
            delivery.phase
        })
    }

    /// Waits need an unmasked thread and an enabled line.
    pub(super) fn admit() -> Result<(), Error> {
        #[cfg(test)]
        if tests::admitted() {
            return Ok(());
        }
        ThreadGuard::new().map_err(timer::Error::from)?;
        Self::with(|state| state.line.as_ref().is_some_and(DeviceLine::is_enabled))
            .ok_or(Error::Busy)?
            .then_some(())
            .ok_or_else(unavailable)
    }

    /// Run `probe` after each new piece of ISR evidence, and once at the deadline.
    #[inline(never)]
    pub(super) fn wait(
        &self,
        n: u8,
        wait: &mut timer::WaitContext<'_>,
        end: Deadline,
        probe: &mut dyn FnMut() -> Option<Result<(), Error>>,
    ) -> Result<(), Error> {
        end.check(Timer::new().now())?;
        Self::admit()?;
        let mut waiter = Waiter::<CORE>::new(n);
        wait.wait_accepted(end, |final_probe| {
            notice_probe(final_probe, || waiter.progress(), &mut *probe)
        })?
    }

    /// Run `probe` after each new piece of ISR evidence until it reports an outcome.
    pub(super) async fn completed(
        &self,
        n: u8,
        mut probe: impl FnMut() -> Option<Result<(), Error>>,
    ) -> Result<(), Error> {
        let mut waiter = Waiter::<CORE>::new(n);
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

fn dispatch_pending(mut pending: u8, mut fire: impl FnMut(u8) -> Option<Phase>) -> u16 {
    let mut fired = 0;
    while pending != 0 {
        let n = pending.trailing_zeros() as u8;
        pending &= !(1 << n);
        if let Some(phase) = fire(n) {
            // Each half is an eight-channel bitmap, payload low and request ACK high.
            fired |= 1 << (n + 8 * phase as u8);
        }
    }
    fired
}

fn notice_probe<T>(
    final_probe: bool,
    progress: impl FnOnce() -> bool,
    probe: impl FnOnce() -> Option<T>,
) -> Option<T> {
    if final_probe || progress() {
        probe()
    } else {
        None
    }
}

/// One wait on a channel, with the evidence it has already probed.
struct Waiter<const CORE: u8> {
    n: u8,
    seen: Option<u32>,
}

impl<const CORE: u8> Waiter<CORE> {
    fn new(n: u8) -> Self {
        Self { n, seen: None }
    }

    /// True once per delivery, so an unproven stop cannot keep a waiter ready.
    fn progress(&mut self) -> bool {
        let Some(evidence) = Irq::<CORE>::channel(self.n, |channel| {
            (channel.status != 0).then_some(channel.evidence)
        })
        .flatten() else {
            return false;
        };
        self.seen.replace(evidence) != Some(evidence)
    }

    fn set_waker(&self, mut waker: Option<Waker>) -> Result<(), Error> {
        // Waker clone and drop may invoke executor code. Keep them outside the slot.
        Irq::<CORE>::channel(self.n, |channel| {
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
        if self.progress()
            && let Some(result) = probe()
        {
            return Poll::Ready(result);
        }
        Poll::Pending
    }
}

impl<const CORE: u8> Drop for Waiter<CORE> {
    fn drop(&mut self) {
        let _ = self.set_waker(None);
    }
}

#[cfg(test)]
pub(super) mod tests;
