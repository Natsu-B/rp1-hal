use crate::{
    Error, Message, RingRx, RingTx,
    notify::{
        HostIrq, LiveSession, WakeDoorbell, doorbell_events,
        sealed::{Notify, Token},
    },
};
use rp1_hal::timer::{self, Deadline, Timer, WaitContext};
use rp1_proto::{
    shm::wake::Waiter,
    wake::{Session, SessionError},
};

/// Failure of a deadline-bounded RP1 ring wait.
#[derive(Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum WaitError {
    /// The ring or its session failed.
    Link(Error),
    /// The deadline elapsed or the thread's deadline alarm was unavailable.
    Timer(timer::Error),
    /// The condition became ready during the wait without a timely wake.
    NotifyLost,
    /// The endpoint has no ticket for this wait.
    Unsupported,
}

trait WaitDriver {
    fn run<T>(
        &mut self,
        end: Deadline,
        probe: impl FnMut(bool) -> Option<T>,
    ) -> Result<T, timer::Error>;

    fn reached(&self, end: Deadline) -> bool;
}

impl WaitDriver for WaitContext<'_> {
    fn run<T>(
        &mut self,
        end: Deadline,
        probe: impl FnMut(bool) -> Option<T>,
    ) -> Result<T, timer::Error> {
        self.wait_until_with_final(end, probe)
    }

    fn reached(&self, end: Deadline) -> bool {
        Timer::new().now() >= end.instant()
    }
}

impl<T: Message> RingTx<T, HostIrq> {
    /// Wait in thread mode for one writable slot, using the core's one-shot timer.
    pub fn wait_writable(
        &mut self,
        context: &mut WaitContext<'_>,
        end: Deadline,
    ) -> Result<(), WaitError> {
        self.wait_writable_with(context, end)
    }

    fn wait_writable_with(
        &mut self,
        context: &mut impl WaitDriver,
        end: Deadline,
    ) -> Result<(), WaitError> {
        self.notify.check(Token(())).map_err(WaitError::Link)?;
        if self.ring.writable() != 0 {
            if let Some(ticket) = &mut self.notify.credit {
                ticket.acknowledge_and_cancel().map_err(link_lost)?;
            }
            return Ok(());
        }
        let ticket = self.notify.credit.as_mut().ok_or(WaitError::Unsupported)?;
        wait(context, end, ticket, || self.ring.free() != 0)
    }

    /// Send one message, waiting only until the given deadline for space. Two outcomes leave
    /// the message unsent:
    /// - [`WaitError::NotifyLost`]: the deadline's last look after arming found space but no
    ///   credit doorbell had arrived for it;
    /// - [`WaitError::Timer`] with [`timer::Error::Timeout`]: no space by the deadline, or space
    ///   with its doorbell but only at the deadline.
    ///
    /// A send stage that fails with `WaitError::Link(Error::LinkLost)` may already have
    /// published the message, as [`RingTx::send`] describes; delivery is unknown.
    pub fn send_until(
        &mut self,
        value: &T,
        context: &mut WaitContext<'_>,
        end: Deadline,
    ) -> Result<(), WaitError> {
        self.send_until_with(value, context, end)
    }

    fn send_until_with(
        &mut self,
        value: &T,
        context: &mut impl WaitDriver,
        end: Deadline,
    ) -> Result<(), WaitError> {
        self.wait_writable_with(context, end)?;
        if context.reached(end) {
            return Err(WaitError::Timer(timer::Error::Timeout));
        }
        self.send(value).map_err(WaitError::Link)
    }
}

impl<T: Message, const PIN: u8, const CORE: u8> RingRx<T, WakeDoorbell<PIN, CORE>> {
    /// Wait in thread mode for a message using the core's one-shot timer.
    pub fn wait(&mut self, context: &mut WaitContext<'_>, end: Deadline) -> Result<(), WaitError> {
        self.wait_with(context, end)
    }

    fn wait_with(&mut self, context: &mut impl WaitDriver, end: Deadline) -> Result<(), WaitError> {
        let ticket = self.wake.ticket.as_mut().ok_or(WaitError::Unsupported)?;
        wait(context, end, ticket, || self.ring.available() != 0)
    }
}

fn wait(
    context: &mut impl WaitDriver,
    end: Deadline,
    ticket: &mut Waiter<Session, LiveSession>,
    ready: impl Fn() -> bool,
) -> Result<(), WaitError> {
    let mut checked_events = doorbell_events();
    let mut prepared = false;
    let result = context.run(end, |final_probe| {
        let scanned = doorbell_events();
        match probe(ticket, &ready, &mut prepared, final_probe, checked_events) {
            Ok(false) => {
                checked_events = scanned;
                None
            }
            Ok(true) => Some(Ok(())),
            Err(error) => Some(Err(error)),
        }
    });
    let cleanup = if prepared {
        ticket.cancel().map_err(link_lost).map(|_| ())
    } else {
        Ok(())
    };
    result.map_err(WaitError::Timer)?.and(cleanup)
}

fn probe(
    ticket: &mut Waiter<Session, LiveSession>,
    ready: &impl Fn() -> bool,
    prepared: &mut bool,
    final_probe: bool,
    checked_events: u32,
) -> Result<bool, WaitError> {
    ticket.check_live().map_err(link_lost)?;
    if !*prepared {
        if ready() {
            ticket.acknowledge_and_cancel().map_err(link_lost)?;
            return Ok(true);
        }
        ticket.arm().map_err(link_lost)?;
        *prepared = true;
    }
    // A publication whose data this probe did not see spent the ticket: look again under a
    // fresh one, so that the next publication rings the doorbell. The publisher commits seq
    // before it rings, so the spend can be visible before its doorbell event is recorded but
    // not after. The check runs on a probe that sees a new event (which can be the first probe
    // after the arm) and on the final probe; a lost doorbell leaves the spend to the final probe.
    if !ready()
        && !((final_probe || doorbell_events() != checked_events)
            && ticket.rearm_if_spent().map_err(link_lost)?
            && ready())
    {
        return Ok(false);
    }
    rp1_proto::barrier();
    ticket.acknowledge_and_cancel().map_err(link_lost)?;
    if final_probe && doorbell_events() == checked_events {
        return Err(WaitError::NotifyLost);
    }
    Ok(true)
}

/// A session that no longer validates (its boot epoch or generation changed) ends the endpoint
/// as a lost window does.
fn link_lost(_: SessionError) -> WaitError {
    WaitError::Link(Error::LinkLost)
}

mod sealed {
    pub trait Ready {
        fn ready(&self) -> Result<bool, crate::Error>;
        /// After `ready` returned false: re-arm the receive and reply credit tickets that a
        /// publication spent without the scan seeing its data or space (see
        /// `rearm_spent_tickets`), and if either was re-armed, whether the endpoint's own
        /// `ready` holds now. An endpoint without tickets has nothing to re-arm.
        fn rearm_spent_and_recheck(&mut self) -> Result<bool, crate::Error> {
            Ok(false)
        }
    }
}

/// An IRQ channel or RPC server whose service returned idle.
pub trait Waitable: sealed::Ready {}

impl<Tx: Message, Rx: Message, const PIN: u8, const CORE: u8> Waitable
    for crate::Channel<Tx, Rx, HostIrq, WakeDoorbell<PIN, CORE>>
{
}

impl<Tx: Message, Rx: Message, const PIN: u8, const CORE: u8> sealed::Ready
    for crate::Channel<Tx, Rx, HostIrq, WakeDoorbell<PIN, CORE>>
{
    fn ready(&self) -> Result<bool, Error> {
        service_ready(&self.tx, &self.rx)
    }

    #[rp1_rt::cold]
    fn rearm_spent_and_recheck(&mut self) -> Result<bool, Error> {
        Ok(rearm_spent_tickets(&mut self.tx, &mut self.rx)? && sealed::Ready::ready(self)?)
    }
}

impl<Req: Message, Rep: Message, const PIN: u8, const CORE: u8> Waitable
    for crate::Server<Req, Rep, HostIrq, WakeDoorbell<PIN, CORE>>
{
}

impl<Req: Message, Rep: Message, const PIN: u8, const CORE: u8> sealed::Ready
    for crate::Server<Req, Rep, HostIrq, WakeDoorbell<PIN, CORE>>
{
    fn ready(&self) -> Result<bool, Error> {
        if self.failed {
            return Err(Error::ReplyFailed);
        }
        if self.reply_requested && self.tx.notify.reply_wake_ready(&self.tx.ring)? {
            return Ok(true);
        }
        service_ready(&self.tx, &self.rx)
    }

    #[rp1_rt::cold]
    fn rearm_spent_and_recheck(&mut self) -> Result<bool, Error> {
        Ok(rearm_spent_tickets(&mut self.tx, &mut self.rx)? && sealed::Ready::ready(self)?)
    }
}

/// Re-arm a spent receive ticket, then a spent reply credit ticket: both are checked, in
/// that order. Returns whether either was re-armed.
#[inline(always)]
fn rearm_spent_tickets<Tx: Message, Rx: Message, const PIN: u8, const CORE: u8>(
    tx: &mut RingTx<Tx, HostIrq>,
    rx: &mut RingRx<Rx, WakeDoorbell<PIN, CORE>>,
) -> Result<bool, Error> {
    let receive = rx.wake.rearm_receive_if_spent()?;
    let credit = tx.notify.rearm_credit_if_spent()?;
    Ok(receive || credit)
}

fn service_ready<Tx: Message, Rx: Message, const PIN: u8, const CORE: u8>(
    tx: &RingTx<Tx, HostIrq>,
    rx: &RingRx<Rx, WakeDoorbell<PIN, CORE>>,
) -> Result<bool, Error> {
    use crate::notify::sealed::Wake;
    tx.notify.check(Token(()))?;
    rx.wake.check(Token(()))?;
    Ok(tx.ring.can_write() && (tx.notify.waiting_for_credit() || rx.available() != 0))
}

/// Wait for one of the IRQ services on this core. Run a bounded slice of
/// each service first and call only once they all return idle. Their tickets
/// stay armed for the next slice, which observes and retires them. At the
/// deadline any observed doorbell on this core counts as a wake. A custom
/// IO_BANK0 handler must call [`crate::notify::Doorbell::ack_and_signal`].
pub fn wait_any(
    context: &mut WaitContext<'_>,
    end: Deadline,
    endpoints: &mut [&mut dyn Waitable],
) -> Result<usize, WaitError> {
    wait_any_with(context, end, endpoints)
}

fn wait_any_with(
    context: &mut impl WaitDriver,
    end: Deadline,
    endpoints: &mut [&mut dyn Waitable],
) -> Result<usize, WaitError> {
    if endpoints.is_empty() {
        return Err(WaitError::Unsupported);
    }
    let mut scanned_events = doorbell_events();
    let mut entered = false;
    context
        .run(end, |final_probe| {
            let current_events = doorbell_events();
            // A publication whose data (or, for reply credit, space) a drain or this scan did
            // not see can spend a service's receive or credit ticket: before this wait (the
            // doorbell was counted already), or during it. As in the single-ring wait, an endpoint found
            // not ready is re-armed and looked at again on the first probe, on a probe after a
            // new doorbell event, and on the final probe; other probes do not pay for it.
            let check_spent = !entered || final_probe || current_events != scanned_events;
            let mut ready = None;
            for (i, endpoint) in endpoints.iter_mut().enumerate() {
                let found = match endpoint.ready() {
                    Ok(false) if check_spent => endpoint.rearm_spent_and_recheck(),
                    found => found,
                };
                match found {
                    Ok(true) => {
                        ready.get_or_insert(i);
                    }
                    Ok(false) => {}
                    Err(error) => return Some(Err(WaitError::Link(error))),
                }
            }
            let lost = entered && final_probe && doorbell_events() == scanned_events;
            entered = true;
            scanned_events = current_events;
            ready.map(|i| {
                if lost {
                    Err(WaitError::NotifyLost)
                } else {
                    Ok(i)
                }
            })
        })
        .map_err(WaitError::Timer)?
}

#[cfg(test)]
mod tests;
