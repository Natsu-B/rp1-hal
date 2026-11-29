//! Core-local IRQ40 delivery. The ISR leaves terminal evidence for the stop proof.

use super::*;
use core::{
    future::poll_fn,
    marker::PhantomData,
    task::{Poll, Waker},
};
use rp1_rt::interrupt::{Binding, BlockIrq, Slot, ThreadGuard};

use crate::driver_irq::{DeviceLine, SlotLine};

const IRQ: u8 = crate::pac::Interrupt::DMA as u8;
const TERMINAL: u32 = int::DMA_TFR_DONE | int::ALL_ERR | int::CH_DISABLED | int::CH_ABORTED;

enum Notice {
    Idle,
    Armed(Phase, Option<Waker>),
    Fired,
}

#[derive(Clone, Copy)]
pub(super) enum Phase {
    Payload,
    RequestAck,
}

struct Dispatch {
    line: Option<SlotLine>,
    started: bool,
    notices: [Notice; 8],
}

impl Dispatch {
    const fn new() -> Self {
        Self {
            line: None,
            started: false,
            notices: [const { Notice::Idle }; 8],
        }
    }

    fn arm(
        &mut self,
        io: &mut impl Registers,
        n: u8,
        phase: Phase,
        waker: &mut Option<Waker>,
    ) -> Result<(), Error> {
        if !matches!(self.notices[n as usize], Notice::Idle) {
            return Err(Error::Busy);
        }
        self.notices[n as usize] = Notice::Armed(phase, waker.take());
        io.write(BASE + common::COMMON_INTSIGNAL_ENA, 0);
        io.write(BASE + common::CFG, common::CFG_DMAC_EN | common::CFG_INT_EN);
        // Status was enabled at transfer start. Unmask even if it is already latched.
        io.write(channel_base(n) + ch::INTSIGNAL_ENA, TERMINAL);
        Ok(())
    }

    fn fire(&mut self, io: &mut impl Registers, n: u8) -> Option<(Phase, Option<Waker>)> {
        let notice = &mut self.notices[n as usize];
        let c = channel_base(n);
        if !matches!(notice, Notice::Armed(..)) || io.read(c + ch::INTSTATUS) & TERMINAL == 0 {
            return None;
        }
        io.write(c + ch::INTSIGNAL_ENA, 0);
        let Notice::Armed(phase, waker) = core::mem::replace(notice, Notice::Fired) else {
            unreachable!()
        };
        Some((phase, waker))
    }

    fn disarm(&mut self, io: &mut impl Registers, n: u8) -> Notice {
        let old = core::mem::replace(&mut self.notices[n as usize], Notice::Idle);
        if matches!(old, Notice::Armed(..)) {
            io.write(channel_base(n) + ch::INTSIGNAL_ENA, 0);
        }
        old
    }
}

static PROC0: Slot<Dispatch, 0> = Slot::new(Dispatch::new());
static PROC1: Slot<Dispatch, 1> = Slot::new(Dispatch::new());

/// Capability for the DMA controller's completion IRQ on its declaring core.
pub struct Irq<const CORE: u8>(PhantomData<*mut ()>);

impl<const CORE: u8> Irq<CORE> {
    #[inline(always)]
    fn with<R>(f: impl FnOnce(&mut Dispatch) -> R) -> Option<R> {
        const { assert!(CORE < 2) };
        if CORE == 0 {
            PROC0.__try_with_compact(f)
        } else {
            PROC1.__try_with_compact(f)
        }
    }

    /// # Safety
    /// Bind once, on the core that exclusively owns DMA. Its IRQ40 vector must
    /// dispatch to [`Self::__on_interrupt`] and the peer must leave IRQ40 disabled.
    #[doc(hidden)]
    pub unsafe fn __bind(
        line: Binding<BlockIrq<{ rp1_proto::BlockId::Dma as u16 }>, IRQ, CORE>,
    ) -> Self {
        Self::with(|state| state.line = Some(SlotLine::new(line)))
            .expect("DMA IRQ must bind on its owning core");
        Self(PhantomData)
    }

    /// # Safety
    /// Call only from the installed IRQ40 handler on CORE.
    #[doc(hidden)]
    pub unsafe fn __on_interrupt() -> u16 {
        dispatch_pending(Mmio.read(BASE + common::INTSTATUS) as u8, |n| {
            let (phase, waker) = Self::with(|state| state.fire(&mut Mmio, n))??;
            rp1_rt::send_event();
            if let Some(waker) = waker {
                waker.wake();
            }
            Some(phase)
        })
    }

    fn subscribe(
        &self,
        n: u8,
        phase: Phase,
        mut waker: Option<Waker>,
    ) -> Result<Subscription<'_, CORE>, Error> {
        Self::with(|state| {
            let unavailable =
                || timer::Error::from(rp1_rt::interrupt::ContextError::IrqUnavailable);
            let line = state.line.as_mut().ok_or_else(unavailable)?;
            if !state.started {
                // The DMA owner has finished reset and masked the controller's sources.
                line.start();
                state.started = true;
            } else if !line.is_enabled() {
                return Err(unavailable().into());
            }
            state.arm(&mut Mmio, n, phase, &mut waker)
        })
        .ok_or(Error::Busy)??;
        Ok(Subscription { _irq: self, n })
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
        let mut subscription = Some(self.subscribe(n, phase, None)?);
        wait.wait_accepted(end, |final_probe| {
            notice_probe(
                final_probe,
                &mut subscription,
                Subscription::fired,
                &mut *probe,
            )
        })?
    }

    pub(super) async fn notified(&self, n: u8) -> Result<(), Error> {
        let mut subscription: Option<Subscription<'_, CORE>> = None;
        poll_fn(|cx| {
            // Waker clone and drop may invoke executor code. Keep them outside the slot.
            let waker = cx.waker().clone();
            let Some(active) = &subscription else {
                ThreadGuard::new().map_err(timer::Error::from)?;
                subscription = Some(self.subscribe(n, Phase::Payload, Some(waker))?);
                return Poll::Pending;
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

fn dispatch_pending(mut pending: u8, mut fire: impl FnMut(u8) -> Option<Phase>) -> u16 {
    let mut fired = 0;
    while pending != 0 {
        let n = pending.trailing_zeros() as u8;
        pending &= !(1 << n);
        if let Some(phase) = fire(n) {
            // Low bits are payload notifications. The high bits mark request ACKs.
            fired |= 1 << (n + 8 * phase as u8);
        }
    }
    fired
}

fn notice_probe<T, S>(
    final_probe: bool,
    subscription: &mut Option<S>,
    fired: impl FnOnce(&S) -> bool,
    probe: impl FnOnce() -> Option<T>,
) -> Option<T> {
    if final_probe || subscription.as_ref().is_some_and(fired) {
        // Mask before a deadline probe can acknowledge the terminal bits.
        *subscription = None;
        probe()
    } else {
        None
    }
}

struct Subscription<'a, const CORE: u8> {
    _irq: &'a Irq<CORE>,
    n: u8,
}

impl<const CORE: u8> Subscription<'_, CORE> {
    fn fired(&self) -> bool {
        Irq::<CORE>::with(|state| matches!(state.notices[self.n as usize], Notice::Fired))
            .unwrap_or(false)
    }

    fn update(&self, waker: Waker) -> Result<bool, Error> {
        let mut waker = Some(waker);
        Irq::<CORE>::with(|state| match &mut state.notices[self.n as usize] {
            Notice::Armed(_, current) => {
                core::mem::swap(current, &mut waker);
                Ok(false)
            }
            Notice::Fired => Ok(true),
            Notice::Idle => Err(Error::Busy),
        })
        .ok_or(Error::Busy)?
    }
}

impl<const CORE: u8> Drop for Subscription<'_, CORE> {
    fn drop(&mut self) {
        drop(Irq::<CORE>::with(|state| state.disarm(&mut Mmio, self.n)));
    }
}

#[cfg(test)]
mod tests;
