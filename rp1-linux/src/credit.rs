use crate::{
    Doorbell, Error, Mapping, Message, POLL, Result, RingTx, Session, WaitSet, WaitStats, Waitable,
    link_wake::{self, Ticket},
    remaining, sealed, shm,
};
use rp1_proto::wake;
use std::{
    rc::Rc,
    time::{Duration, Instant},
};

pub(crate) fn enabled(session: &Session) -> bool {
    session.wake.credit_wake
}

pub(crate) struct Publisher {
    ticket: link_wake::Publisher,
    doorbell: Doorbell,
}

impl Publisher {
    pub(crate) fn new(
        session: &Session,
        words: shm::wake::Words<wake::Session>,
        doorbell: Doorbell,
    ) -> Result<Self> {
        Ok(Self {
            ticket: link_wake::ring_publisher(session, words)?,
            doorbell,
        })
    }

    pub(crate) fn publish<T: Message>(
        &mut self,
        ring: &shm::RingRx<T>,
        link: &Mapping,
    ) -> Result<bool> {
        let rang = ring
            .publish_credit(&mut self.ticket)
            .map_err(|e| link_wake::classify_wake_session_error(link, e))?;
        if rang {
            self.doorbell.ring_flushed();
        }
        Ok(rang)
    }

    /// Finish the notification of a former reader. It may have committed the seq without
    /// ringing, and the writer can have refilled the ring and slept again under the spent
    /// ticket, so test it with the ring full too. Publish a new credit only for free slots.
    pub(crate) fn reopen<T: Message>(
        &mut self,
        ring: &shm::RingRx<T>,
        depth: u32,
        link: &Mapping,
    ) -> Result<()> {
        if self.ticket.needs_recovery_kick()? {
            self.doorbell.ring_flushed();
        } else if ring.available() < depth {
            self.publish(ring, link)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn ticket(&mut self) -> &mut link_wake::Publisher {
        &mut self.ticket
    }
}

impl<T: Message> RingTx<T> {
    fn credit_ticket(&mut self) -> Result<&mut Ticket<wake::Session>> {
        self.credit.as_mut().ok_or(Error::Unsupported)
    }

    /// [`RingTx::wait_writable_until`] `timeout` from now.
    pub fn wait_writable(&mut self, timeout: Duration) -> Result<()> {
        self.wait_writable_until(crate::deadline(timeout)?)
    }

    /// Wait for a writable slot until the absolute monotonic deadline.
    /// An IRQ reject ring sleeps on the link listener. An explicit poll ring
    /// checks at intervals. Overwrite rings always have space.
    pub fn wait_writable_until(&mut self, end: Instant) -> Result<()> {
        if self.credit.is_some() {
            let session = self.session.clone();
            let mut endpoints = [self as &mut dyn Waitable];
            return WaitSet::new(session, &mut endpoints)?
                .wait_until(end)
                .map(|_| ());
        }

        loop {
            sealed::Waitable::check(self)?;
            if self.inner.writable() != 0 {
                return Ok(());
            }
            if !self.poll {
                return Err(Error::Unsupported);
            }
            let delay = remaining(Some(end), POLL);
            if delay.is_zero() {
                return Err(Error::Timeout);
            }
            std::thread::sleep(delay);
        }
    }

    /// Publish one message, waiting for space until the original deadline: the bounded
    /// companion of the immediate `send`, which returns `Full` at once (so `send` takes no
    /// `Duration`). Either error leaves the message unsent, with the caller:
    /// - `NotifyLost` (IRQ rings): the deadline's scan after arming found space but no wake
    ///   had arrived for it;
    /// - `Timeout`: no space by the deadline, or space with its wake but only at the deadline.
    pub fn send_until(&mut self, value: &T, end: Instant) -> Result<()> {
        self.wait_writable_until(end)?;
        if Instant::now() >= end {
            return Err(Error::Timeout);
        }
        self.send(value)
    }

    /// Statistics for waits for writable space.
    pub fn wait_stats(&self) -> WaitStats {
        self.stats
    }
}

impl<T: Message> Waitable for RingTx<T> {}
impl<T: Message> sealed::Waitable for RingTx<T> {
    fn check(&self) -> Result<()> {
        self.session.check()?;
        self.session.check_peer(self.core)
    }

    fn irq_endpoint(&self, session: *const ()) -> bool {
        self.credit.is_some() && Rc::as_ptr(&self.session).cast() == session
    }

    fn core(&self) -> u8 {
        self.core
    }

    fn available(&self) -> u32 {
        self.inner.free()
    }

    fn arm(&mut self) -> Result<()> {
        Ok(self.credit_ticket()?.arm()?)
    }

    fn acknowledge(&mut self) -> Result<()> {
        self.credit_ticket()?.acknowledge()?;
        Ok(())
    }

    fn acknowledge_and_cancel(&mut self) -> Result<()> {
        Ok(self.credit_ticket()?.acknowledge_and_cancel()?)
    }

    fn cancel(&mut self) -> Result<()> {
        self.credit_ticket()?.cancel()?;
        Ok(())
    }

    fn rearm_if_spent(&mut self) -> Result<bool> {
        Ok(self.credit_ticket()?.rearm_if_spent()?)
    }

    fn stats(&mut self) -> &mut WaitStats {
        &mut self.stats
    }
}
