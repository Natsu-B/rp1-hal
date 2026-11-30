//! Core-local IRQ40 delivery and retained channel status.

use super::*;
use core::{
    future::poll_fn,
    marker::PhantomData,
    task::{Poll, Waker},
};
use rp1_rt::interrupt::{Binding, BlockIrq, Slot, ThreadGuard};

use crate::driver_irq::{DeviceLine, SlotLine};

const IRQ: u8 = crate::pac::Interrupt::DMA as u8;

enum Notice {
    Idle,
    Armed(Option<Waker>),
    Latched,
    Fired,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Payload,
    RequestAck,
}

struct Completion {
    phase: Phase,
    status: u32,
    notice: Notice,
}

impl Completion {
    const fn new(phase: Phase) -> Self {
        Self {
            phase,
            status: 0,
            notice: Notice::Idle,
        }
    }

    fn arm(&mut self, phase: Phase, waker: &mut Option<Waker>) -> Result<(), Error> {
        if self.phase != phase {
            return Err(Error::Recovering);
        }
        self.notice = match self.notice {
            Notice::Idle => Notice::Armed(waker.take()),
            Notice::Latched => Notice::Fired,
            _ => return Err(Error::Busy),
        };
        Ok(())
    }

    fn disarm(&mut self, phase: Phase) -> Option<Notice> {
        if self.phase != phase {
            return None;
        }
        match self.notice {
            Notice::Armed(_) => Some(core::mem::replace(&mut self.notice, Notice::Idle)),
            Notice::Fired => {
                self.notice = Notice::Latched;
                None
            }
            _ => None,
        }
    }

    fn fire(&mut self, io: &mut impl Registers, c: usize) -> Option<Delivery> {
        let raw = io.read(c + ch::INTSTATUS);
        let terminal = raw & int::TERMINAL;
        if terminal == 0 {
            return None;
        }
        let changed = terminal & !self.status != 0;
        self.status |= terminal;
        // W1C works with CHEN set. Keep fault evidence here until thread mode proves the stop.
        io.write(c + ch::INTCLEAR, terminal);
        let (phase, waker) = match core::mem::replace(&mut self.notice, Notice::Fired) {
            Notice::Idle => {
                self.notice = Notice::Latched;
                (Some(self.phase), None)
            }
            Notice::Armed(waker) => (Some(self.phase), waker),
            previous => {
                self.notice = previous;
                (None, None)
            }
        };
        Some(Delivery {
            phase,
            waker,
            changed,
        })
    }

    fn acknowledge(&mut self, io: &mut impl Registers, c: usize, status: u32) -> Option<Self> {
        // The slot masks IRQ40 while comparing new evidence and retiring this block.
        if (self.status | io.read(c + ch::INTSTATUS)) & !status != 0 {
            return None;
        }
        io.write_relaxed(c + ch::INTSIGNAL_ENA, 0);
        io.write_relaxed(c + ch::INTCLEAR, int::ALL);
        rp1_proto::barrier();
        if io.read(c + ch::INTSTATUS) != 0 {
            return None;
        }
        Some(core::mem::replace(self, Self::new(self.phase)))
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
        Self::channel(n, |channel| {
            if channel.status != 0 || !matches!(channel.notice, Notice::Idle) {
                return Err(Error::Recovering);
            }
            channel.phase = phase;
            Ok(())
        })
        .ok_or(Error::Busy)?
    }

    pub(super) fn status(n: u8) -> u32 {
        Self::channel(n, |channel| channel.status).unwrap_or(0)
    }

    pub(super) fn acknowledge(io: &mut impl Registers, n: u8, status: u32) -> bool {
        Self::channel(n, |channel| {
            channel.acknowledge(io, channel_base(n), status)
        })
        .flatten()
        .is_some()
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

    fn subscribe(
        &self,
        n: u8,
        phase: Phase,
        mut waker: Option<Waker>,
    ) -> Result<Subscription<'_, CORE>, Error> {
        Self::with(|state| {
            if !state.line.as_ref().is_some_and(DeviceLine::is_enabled) {
                return Err(unavailable());
            }
            state.channels[n as usize].arm(phase, &mut waker)
        })
        .ok_or(Error::Busy)??;
        Ok(Subscription {
            _irq: self,
            n,
            phase,
            seen: 0,
        })
    }

    #[inline(never)]
    pub(super) fn wait_phase(
        &self,
        n: u8,
        phase: Phase,
        wait: &mut timer::WaitContext<'_>,
        end: Deadline,
        probe: &mut dyn FnMut() -> Option<Result<(), Error>>,
    ) -> Result<(), Error> {
        end.check(Timer::new().now())?;
        let mut subscription = self.subscribe(n, phase, None)?;
        wait.wait_accepted(end, |final_probe| {
            notice_probe(final_probe, || subscription.progress(), &mut *probe)
        })?
    }

    pub(super) async fn notified(&self, n: u8) -> Result<(), Error> {
        let mut subscription: Option<Subscription<'_, CORE>> = None;
        poll_fn(|cx| {
            // Waker clone and drop may invoke executor code. Keep them outside the slot.
            let waker = cx.waker().clone();
            let Some(active) = &subscription else {
                ThreadGuard::new().map_err(timer::Error::from)?;
                let sub = self.subscribe(n, Phase::Payload, Some(waker))?;
                let ready = sub.fired();
                subscription = Some(sub);
                return if ready {
                    Poll::Ready(Ok(()))
                } else {
                    Poll::Pending
                };
            };
            if active.update(waker)? {
                Poll::Ready(Ok(()))
            } else {
                Poll::Pending
            }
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

struct Subscription<'a, const CORE: u8> {
    _irq: &'a Irq<CORE>,
    n: u8,
    phase: Phase,
    seen: u32,
}

impl<const CORE: u8> Subscription<'_, CORE> {
    fn progress(&mut self) -> bool {
        let status = Irq::<CORE>::status(self.n);
        status != core::mem::replace(&mut self.seen, status)
    }

    fn fired(&self) -> bool {
        Irq::<CORE>::channel(self.n, |channel| matches!(channel.notice, Notice::Fired))
            .unwrap_or(false)
    }

    fn update(&self, waker: Waker) -> Result<bool, Error> {
        let mut waker = Some(waker);
        Irq::<CORE>::channel(self.n, |channel| match &mut channel.notice {
            Notice::Armed(current) => {
                core::mem::swap(current, &mut waker);
                Ok(false)
            }
            Notice::Fired => Ok(true),
            _ => Err(Error::Busy),
        })
        .ok_or(Error::Busy)?
    }
}

impl<const CORE: u8> Drop for Subscription<'_, CORE> {
    fn drop(&mut self) {
        drop(Irq::<CORE>::channel(self.n, |channel| {
            channel.disarm(self.phase)
        }));
    }
}

#[cfg(test)]
pub(super) mod tests;
