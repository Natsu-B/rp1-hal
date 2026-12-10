use crate::{
    Error, Firmware, PeerDown, Result, RingRx, Session, Waitable,
    link_wake::WakeSession,
    notify::listener::{poll_flag_error, poll_until},
};
use rp1_proto::Message;
use std::{
    os::fd::{AsFd, AsRawFd, BorrowedFd},
    rc::Rc,
    time::{Duration, Instant},
};

/// Result of preparing or dispatching an IRQ wait.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitState {
    /// All tickets are armed. Poll the fd until the original deadline.
    Armed,
    /// The first ready endpoint in input order. Other endpoints may be ready too.
    Ready(usize),
}

/// A wait over one or more IRQ endpoints sharing an exclusive UIO listener.
///
/// For external polling, call [`prepare`](Self::prepare), poll `POLLIN` on
/// [`as_fd`](Self::as_fd), and call [`dispatch`](Self::dispatch) after every poll
/// return, including timeout and readiness on unrelated fds. Use level-triggered
/// polling. Service any other ready fds after dispatch. Direct reads, irqcontrol
/// writes and use after fork violate the listener's ownership contract.
pub struct WaitSet<'a, 'endpoints> {
    session: Rc<Session>,
    endpoints: &'a mut [&'endpoints mut dyn Waitable],
    armed: Option<Armed>,
    cores: u8,
    tickets_armed: bool,
    cleanup_checked: bool,
    rpc: bool,
    mailbox_armed: bool,
    #[cfg(test)]
    before_arm: Option<Box<dyn FnOnce()>>,
}

#[derive(Clone, Copy)]
struct Armed {
    end: Option<Instant>,
    report_lost: bool,
}

impl Firmware {
    /// Borrow one or more IRQ endpoints from this session. At most one wait
    /// may be armed at a time. Drop the set before receiving from its endpoints.
    pub fn wait_set<'a, 'endpoints>(
        &self,
        endpoints: &'a mut [&'endpoints mut dyn Waitable],
    ) -> Result<WaitSet<'a, 'endpoints>> {
        WaitSet::new(self.session()?, endpoints)
    }

    /// [`Firmware::wait_any_until`] `timeout` from now.
    pub fn wait_any(
        &self,
        endpoints: &mut [&mut dyn Waitable],
        timeout: Duration,
    ) -> Result<usize> {
        self.wait_any_until(endpoints, crate::deadline(timeout)?)
    }

    /// Block until an endpoint is ready or the absolute deadline is reached; the index of a
    /// ready endpoint. `NotifyLost` leaves the data available to receive.
    pub fn wait_any_until(
        &self,
        endpoints: &mut [&mut dyn Waitable],
        end: Instant,
    ) -> Result<usize> {
        self.wait_set(endpoints)?.wait_until(end)
    }
}

impl<T: Message> RingRx<T> {
    /// [`RingRx::wait_until`] `timeout` from now.
    pub fn wait(&mut self, timeout: Duration) -> Result<()> {
        self.wait_until(crate::deadline(timeout)?)
    }

    /// Wait for data until the absolute monotonic deadline, without taking any. The default
    /// IRQ wait blocks on the session listener. A declared poll ring uses periodic checks.
    /// `NotifyLost` may reflect a late count and leaves the data in the ring.
    pub fn wait_until(&mut self, end: Instant) -> Result<()> {
        if self.ticket.is_none() {
            return self.ready_by(end)?.then_some(()).ok_or(Error::Timeout);
        }
        self.wait_irq(Some(end), true)
    }

    pub(crate) fn wait_irq(&mut self, end: Option<Instant>, report_lost: bool) -> Result<()> {
        self.wait_irq_inner(end, report_lost, false)
    }

    pub(crate) fn wait_rpc(&mut self, end: Instant) -> Result<()> {
        self.wait_irq_inner(Some(end), false, true)
    }

    fn wait_irq_inner(&mut self, end: Option<Instant>, report_lost: bool, rpc: bool) -> Result<()> {
        let session = self.session.clone();
        let mut endpoints = [self as &mut dyn Waitable];
        let mut wait = WaitSet::new(session, &mut endpoints)?;
        wait.rpc = rpc;
        wait.wait_inner(end, report_lost)?;
        Ok(())
    }
}

impl<'a, 'endpoints> WaitSet<'a, 'endpoints> {
    pub(crate) fn new(
        session: Rc<Session>,
        endpoints: &'a mut [&'endpoints mut dyn Waitable],
    ) -> Result<Self> {
        if !endpoints
            .iter()
            .all(|ep| ep.irq_endpoint(Rc::as_ptr(&session).cast()))
            || endpoints.is_empty()
        {
            return Err(Error::Unsupported);
        }
        let cores = endpoints.iter().fold(1, |mask, ep| mask | (1 << ep.core()));
        Ok(Self {
            session,
            endpoints,
            armed: None,
            cores,
            tickets_armed: false,
            cleanup_checked: false,
            rpc: false,
            mailbox_armed: false,
            #[cfg(test)]
            before_arm: None,
        })
    }

    fn wake(&self) -> &WakeSession {
        &self.session.wake
    }

    /// The borrowed link fd for level-triggered polling. Only dispatch consumes it.
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.wake().listener.as_fd()
    }

    /// Set up a wait for an external poll loop: arm every endpoint and return `Ready` if one
    /// is already ready (no poll needed), or `Armed`. Then poll [`WaitSet::as_fd`] and call
    /// [`WaitSet::dispatch`] until it returns `Ready` or an error; `end` is the deadline the
    /// dispatch checks. [`WaitSet::wait_until`] does all of this with ppoll. If arming takes
    /// the wait past `end`, so that the scan after arming starts at or after `end`, `prepare`
    /// returns what a dispatch at the deadline does (`Timeout`, `NotifyLost` or `Ready`), not
    /// `Armed`. A scan that starts before `end` and ends after it can still return `Armed`;
    /// polling with the same `end` then makes the next dispatch the deadline's final scan.
    pub fn prepare(&mut self, end: Instant) -> Result<WaitState> {
        self.prepare_wait(Some(end), true)
    }

    fn prepare_wait(&mut self, end: Option<Instant>, report_lost: bool) -> Result<WaitState> {
        if self.wake().busy.replace(true) {
            return Err(Error::Busy);
        }
        let armed = Armed { end, report_lost };
        self.armed = Some(armed);
        let result = self.prepare_inner(armed);
        self.finish(result)
    }

    fn prepare_inner(&mut self, armed: Armed) -> Result<WaitState> {
        let end = armed.end;
        self.intake(0)?;
        // The local DDR head may already hold the reply.
        if let Some(index) = self.endpoints.iter().position(|ep| ep.available() != 0) {
            self.check()?;
            return Ok(WaitState::Ready(index));
        }
        if end.is_some_and(|end| now() >= end) {
            return self
                .scan(false)?
                .map(WaitState::Ready)
                .ok_or(Error::Timeout);
        }
        self.session.check_header()?;
        #[cfg(test)]
        if let Some(hook) = self.before_arm.take() {
            hook();
        }
        self.tickets_armed = true;
        if !self.rpc {
            self.arm_mailbox()?;
        }
        for ep in self.endpoints.iter_mut() {
            ep.arm()?;
        }
        if self.rpc {
            // A solicited reply can arrive while we arm its receive ticket and
            // verify liveness. A ready reply needs no terminal mailbox arm.
            if let ready @ WaitState::Ready(_) = self.armed_scan(armed)? {
                return Ok(ready);
            }
            self.cleanup_checked = false;
            self.arm_mailbox()?;
        }
        self.armed_scan(armed)
    }

    /// The scan after arming. Arming can take the wait past its deadline: a scan that starts
    /// at or after it is the deadline's final scan, as in `dispatch`. It takes a queued count,
    /// looks for a spent ticket, reports data found without a count as late (`NotifyLost`
    /// where the wait reports it), and nothing as `Timeout`, never `Armed`. A scan that starts
    /// before the deadline is an ordinary one, even if it ends after it.
    fn armed_scan(&mut self, armed: Armed) -> Result<WaitState> {
        if armed.end.is_some_and(|end| now() >= end) {
            return self.dispatch_inner(0, armed);
        }
        Ok(self.scan(false)?.map_or(WaitState::Armed, WaitState::Ready))
    }

    fn arm_mailbox(&mut self) -> Result<()> {
        let link = &self.session.link;
        self.wake().with_mailbox(link, |t| t.arm())?;
        self.mailbox_armed = true;
        Ok(())
    }

    /// Take a queued count, re-enable and scan every condition. Pass the link fd's
    /// poll flags, or zero if only another fd or the deadline fired. After `Armed`,
    /// poll again with the original deadline and keep calling `dispatch` on this wait; do not
    /// call `prepare` again. A dispatch that takes a count, or runs at the deadline, and finds
    /// an endpoint empty under a spent ticket replaces that ticket itself and keeps the deadline.
    pub fn dispatch(&mut self, revents: libc::c_short) -> Result<WaitState> {
        let armed = self.armed.ok_or(Error::Unsupported)?;
        let result = self.dispatch_inner(revents, armed);
        self.finish(result)
    }

    /// Report a confirmed disconnect from an independent supervisor polled alongside
    /// the link fd. If both are ready, handle the supervisor first. This invalidates
    /// the session without touching BAR2, which may already be inaccessible.
    pub fn dispatch_supervisor(&mut self) -> Result<WaitState> {
        self.wake().supervisor_down.set(true);
        self.cleanup_checked = false;
        self.finish(Err(Error::PeerDown(PeerDown::Supervisor)))
    }

    fn dispatch_inner(&mut self, revents: libc::c_short, armed: Armed) -> Result<WaitState> {
        let woke = self.intake(revents)?;
        let expired = armed.end.is_some_and(|end| now() >= end);
        if woke || expired {
            for ep in self.endpoints.iter_mut() {
                let stats = ep.stats();
                stats.woken += u64::from(woke);
                stats.deadline_checks += u64::from(expired);
            }
        }
        match self.scan(woke || expired)? {
            Some(index) if expired && !woke => {
                self.endpoints[index].stats().late += 1;
                if armed.report_lost {
                    Err(Error::NotifyLost)
                } else {
                    Ok(WaitState::Ready(index))
                }
            }
            Some(index) => Ok(WaitState::Ready(index)),
            None if expired => Err(Error::Timeout),
            None => Ok(WaitState::Armed),
        }
    }

    /// [`WaitSet::wait_until`] `now + timeout`.
    pub fn wait(&mut self, timeout: Duration) -> Result<usize> {
        self.wait_until(crate::deadline(timeout)?)
    }

    /// Block with ppoll and retain the same deadline across spurious wakes and signals.
    pub fn wait_until(&mut self, end: Instant) -> Result<usize> {
        self.wait_inner(Some(end), true)
    }

    pub(crate) fn wait_inner(&mut self, end: Option<Instant>, report_lost: bool) -> Result<usize> {
        let mut state = self.prepare_wait(end, report_lost)?;
        loop {
            match state {
                WaitState::Ready(index) => return Ok(index),
                WaitState::Armed => {
                    let mut pfd = [libc::pollfd {
                        fd: self.as_fd().as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    }];
                    for ep in self.endpoints.iter_mut() {
                        ep.stats().sleeps += 1;
                    }
                    #[cfg(test)]
                    tests::run_before_poll();
                    if let Err(error) = poll_until(&mut pfd, end) {
                        let _ = self.cancel();
                        return Err(error.into());
                    }
                    state = self.dispatch(pfd[0].revents)?;
                }
            }
        }
    }

    fn intake(&self, revents: libc::c_short) -> Result<bool> {
        self.wake().check_supervisor()?;
        let listener = &self.wake().listener;
        match (poll_flag_error(revents), listener.intake()) {
            (None, Ok(woke)) => Ok(woke),
            (flags, result) => {
                // A kernel error flag alone does not identify the RP1 session state.
                self.check()?;
                let woke = result?;
                match flags {
                    Some(error) => Err(error),
                    None => Ok(woke),
                }
            }
        }
    }

    fn check(&self) -> Result<()> {
        let wake = self.wake();
        wake.check_link(&self.session.link)?;
        self.session.check_header()?;
        for core in 0..2 {
            if self.cores & (1 << core) != 0 {
                match self.session.check_peer(core) {
                    Err(e @ Error::PeerDown(PeerDown::Terminal { .. })) => {
                        if self.mailbox_armed {
                            wake.with_mailbox(&self.session.link, |t| t.acknowledge())?;
                        }
                        return Err(e);
                    }
                    result => result?,
                }
            }
        }
        Ok(())
    }

    /// `spent_check`: look for a ticket spent without visible data on an empty endpoint. The
    /// publisher commits seq before the pulse that queues the count, so the spend can be visible
    /// before its count arrives but not after: checking on the scan that takes a count, and on
    /// the final scan at the deadline, finds every spend whose count reaches this wait. The
    /// scans before the sleep skip the check. A count that is lost leaves the spend to the
    /// final scan.
    fn scan(&mut self, spent_check: bool) -> Result<Option<usize>> {
        self.check()?;
        self.cleanup_checked = true;
        let mut ready = None;
        for (index, ep) in self.endpoints.iter_mut().enumerate() {
            let mut available = ep.available() != 0;
            if !available && spent_check && self.tickets_armed && ep.rearm_if_spent()? {
                // A publication whose data this scan did not see (an empty batch, or an
                // overwrite `head` read mid-wrap) spent the ticket. Look again under the new one.
                available = ep.available() != 0;
            }
            if available {
                rp1_proto::barrier();
                ready.get_or_insert(index);
                // ACK only a ticket with an observed, sticky readiness condition.
                // Another endpoint may have caused the wake on this shared vector.
                if self.tickets_armed {
                    if self.rpc {
                        ep.acknowledge_and_cancel()?;
                    } else {
                        ep.acknowledge()?;
                    }
                }
            }
        }
        Ok(ready)
    }

    fn finish(&mut self, result: Result<WaitState>) -> Result<WaitState> {
        if matches!(result, Ok(WaitState::Armed)) {
            self.cleanup_checked = false;
            return result;
        }
        let cleanup = match &result {
            Err(error) if error.invalidates_session() => {
                self.release_after_session_loss();
                Ok(())
            }
            _ => self.cancel(),
        };
        match result {
            // Late data is still readiness: a failed cleanup outranks it, as it does `Ok`.
            Err(Error::NotifyLost) => cleanup.and(result),
            result => result.and_then(|value| cleanup.map(|()| value)),
        }
    }

    /// End this wait after a result that invalidates the session: release the listener and
    /// forget the arms on the host only, without the ticket writes of [`Self::cancel`]. BAR2
    /// may be inaccessible, or its words may belong to the next boot. A reopen retires the arms
    /// that stay behind (protocol.md §3.4).
    fn release_after_session_loss(&mut self) {
        if self.armed.take().is_some() {
            self.wake().busy.set(false);
        }
        self.tickets_armed = false;
        self.mailbox_armed = false;
        self.cleanup_checked = false;
    }

    /// Cancel this wait, leaving the listener enabled for the next wait.
    pub fn cancel(&mut self) -> Result<()> {
        if self.armed.take().is_none() {
            return Ok(());
        }
        self.wake().busy.set(false);
        // An immediate ready result held the listener but did not arm anything.
        if !self.tickets_armed {
            self.cleanup_checked = false;
            return Ok(());
        }
        self.tickets_armed = false;
        let mailbox_armed = std::mem::take(&mut self.mailbox_armed);
        if !std::mem::take(&mut self.cleanup_checked) {
            self.session.check()?;
        }
        for ep in self.endpoints.iter_mut() {
            ep.cancel()?;
        }
        if mailbox_armed {
            let link = &self.session.link;
            self.wake().with_mailbox(link, |t| t.cancel())?;
        }
        Ok(())
    }
}

impl Drop for WaitSet<'_, '_> {
    fn drop(&mut self) {
        let _ = self.cancel();
    }
}

/// The clock of the deadline checks. Tests move it forward instead of sleeping.
#[cfg(not(test))]
fn now() -> Instant {
    Instant::now()
}

#[cfg(test)]
use tests::now;

#[cfg(test)]
mod tests;
