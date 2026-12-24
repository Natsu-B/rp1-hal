use crate::{
    Error, Firmware, Mapping, Message, NoteIndex, PairFault, Result, RingRx, RingTx, Session,
    ShmKind, ShmRegion, check_type,
    link_wake::WakeSession,
    notify::{
        Doorbell,
        listener::{poll_flag_error, poll_until},
    },
    proto,
};
#[cfg(test)]
use crate::{Note, find_region};
#[cfg(test)]
use rp1_proto::note::{RPC, rpc_name};
use rp1_proto::shm::wake::RPC_WAIT_HEAD;
use std::{
    os::fd::{AsFd, AsRawFd},
    rc::Rc,
    time::{Duration, Instant},
};

impl Firmware {
    /// Open both rings of the named channel.
    pub fn channel<Tx: Message, Rx: Message>(&self, name: &str) -> Result<Channel<Tx, Rx>> {
        self.open_pair(name, false, |session, r| self.map(session, r))
            .map(|(channel, _, _)| channel)
    }

    /// Open the named RPC for one caller at a time.
    pub fn client<Req: Message, Rep: Message>(&self, name: &str) -> Result<Client<Req, Rep>> {
        let (Channel { tx, rx }, depth, request_wake) =
            self.open_pair(name, true, |session, r| self.map(session, r))?;
        Client::new(tx, rx, depth, request_wake)
    }

    fn open_pair<Tx: Message, Rx: Message>(
        &self,
        name: &str,
        rpc: bool,
        mut map: impl FnMut(&Session, &ShmRegion<'_>) -> Result<Rc<Mapping>>,
    ) -> Result<(Channel<Tx, Rx>, u32, bool)> {
        let session = self.session()?;
        let (down, up) = pair_from_index::<Tx, Rx>(&self.index, &self.note, name, rpc)?;
        if !rpc && up.notify_irq && !up.overwrite && !crate::credit::enabled(&session) {
            return Err(Error::Unsupported);
        }
        let up_map = map(&session, &up)?;
        let down_map = map(&session, &down)?;

        let direct_rpc = rpc && down.notify_irq && up.notify_irq && session.wake.rpc_reply_wake;
        if direct_rpc {
            // Attaching resolves the route again; an unusable one must be refused before this
            // first store.
            self.index.doorbell_pin(down.core - 1)?;
            if session.wake.listener.is_some() {
                crate::link_wake::retire_rpc_wait(&session, up.sram_offset as usize)?;
            }
        }
        let rx = self.attach_rx(up, up_map, session.clone(), rpc)?;
        let tx = self.attach_tx(down, down_map, session, rpc, direct_rpc)?;
        Ok((Channel { tx, rx }, down.depth, direct_rpc))
    }
}

fn pair_from_index<'a, Tx: Message, Rx: Message>(
    index: &NoteIndex,
    note: &'a [u8],
    name: &str,
    rpc: bool,
) -> Result<(ShmRegion<'a>, ShmRegion<'a>)> {
    if name.contains('-') || rpc != index.is_rpc(name) {
        return Err(Error::NoSuchEndpoint);
    }
    let down = index.region(note, &format!("{name}-dn"));
    let up = index.region(note, &format!("{name}-up"));
    validate_pair::<Tx, Rx>(name, rpc, down, up)
}

#[cfg(test)]
fn pair<'a, Tx: Message, Rx: Message>(
    note: Note<'a>,
    name: &str,
    rpc: bool,
) -> Result<(ShmRegion<'a>, ShmRegion<'a>)> {
    if name.contains('-') {
        return Err(Error::NoSuchEndpoint);
    }
    let mut is_rpc = false;
    for record in note
        .records()
        .filter_map(std::result::Result::ok)
        .filter(|r| r.kind == RPC)
    {
        is_rpc |= rpc_name(record.value)? == name;
    }
    if rpc != is_rpc {
        return Err(Error::NoSuchEndpoint);
    }
    let down = find_region(note, &format!("{name}-dn"));
    let up = find_region(note, &format!("{name}-up"));
    validate_pair::<Tx, Rx>(name, rpc, down, up)
}

fn validate_pair<'a, Tx: Message, Rx: Message>(
    name: &str,
    rpc: bool,
    down: Option<ShmRegion<'a>>,
    up: Option<ShmRegion<'a>>,
) -> Result<(ShmRegion<'a>, ShmRegion<'a>)> {
    let invalid = |reason| {
        Err(Error::InvalidPair {
            name: name.into(),
            reason,
        })
    };
    let (down, up) = match (down, up) {
        (Some(down), Some(up)) => (down, up),
        (None, None) if !rpc => return Err(Error::NoSuchEndpoint),
        _ => return invalid(PairFault::MissingRing),
    };
    if down.kind != ShmKind::RingToRp1 || up.kind != ShmKind::RingToLinux {
        return invalid(PairFault::Direction);
    }
    if down.core != up.core {
        return invalid(PairFault::Cores);
    }
    if rpc && down.depth != up.depth {
        return invalid(PairFault::RpcDepth);
    }
    if rpc && (down.overwrite || up.overwrite) {
        return invalid(PairFault::RpcOverwrite);
    }
    check_type::<Tx>(&down)?;
    check_type::<Rx>(&up)?;
    Ok((down, up))
}

/// The Linux endpoint of a named pair of message rings.
pub struct Channel<Tx, Rx> {
    tx: RingTx<Tx>,
    rx: RingRx<Rx>,
}

impl<Tx: Message, Rx: Message> Channel<Tx, Rx> {
    /// Publish one message.
    pub fn send(&mut self, value: &Tx) -> Result<()> {
        self.tx.send(value)
    }

    /// Wait for one writable slot until `timeout` from now.
    pub fn wait_writable(&mut self, timeout: Duration) -> Result<()> {
        self.tx.wait_writable(timeout)
    }

    /// Wait for one writable slot until an absolute deadline.
    pub fn wait_writable_until(&mut self, end: Instant) -> Result<()> {
        self.tx.wait_writable_until(end)
    }

    /// Publish one message, waiting for space until an absolute deadline: the bounded
    /// companion of the immediate `send`, which returns `Full` at once.
    /// A slot first usable at the deadline returns a timeout and leaves the message unsent.
    pub fn send_until(&mut self, value: &Tx, end: Instant) -> Result<()> {
        self.tx.send_until(value, end)
    }

    /// Publish a batch, returning the number written.
    pub fn send_slice(&mut self, values: &[Tx]) -> Result<usize> {
        self.tx.send_slice(values)
    }

    /// Take the oldest message without waiting.
    pub fn try_recv(&mut self) -> Result<Option<Rx>> {
        self.rx.try_recv()
    }

    /// Take the oldest message, waiting up to `timeout` ([`RingRx::recv`]).
    pub fn recv(&mut self, timeout: Duration) -> Result<Rx> {
        self.rx.recv(timeout)
    }

    /// Take the oldest message, waiting until an absolute deadline ([`RingRx::recv_until`]).
    pub fn recv_until(&mut self, end: Instant) -> Result<Rx> {
        self.rx.recv_until(end)
    }

    /// Wait for a message until `timeout` from now, without taking it.
    pub fn wait(&mut self, timeout: Duration) -> Result<()> {
        self.rx.wait(timeout)
    }

    /// Wait for a message until an absolute deadline, without taking it.
    pub fn wait_until(&mut self, end: Instant) -> Result<()> {
        self.rx.wait_until(end)
    }

    /// Receive a batch, waiting up to `timeout` for its first message.
    pub fn recv_into(&mut self, out: &mut [Rx], timeout: Duration) -> Result<usize> {
        self.rx.recv_into(out, timeout)
    }

    /// Receive a batch, waiting until an absolute deadline for its first message.
    pub fn recv_into_until(&mut self, out: &mut [Rx], end: Instant) -> Result<usize> {
        self.rx.recv_into_until(out, end)
    }

    /// Set the receiver's spin before sleeping. It applies to a declared poll ring only; an IRQ
    /// receive sleeps on the session listener (see [`RingRx::set_spin`]).
    pub fn set_spin(&mut self, spin: Duration) {
        self.rx.set_spin(spin);
    }

    /// Take independent ownership of the two rings.
    pub fn split(self) -> (RingTx<Tx>, RingRx<Rx>) {
        (self.tx, self.rx)
    }
}

/// The Linux caller of a named request/reply pair.
pub struct Client<Req, Rep> {
    tx: RingTx<Req>,
    rx: RingRx<Rep>,
    depth: u32,
    request_wake: Option<Doorbell>,
}

impl<Req: Message, Rep: Message> Client<Req, Rep> {
    pub(crate) fn new(tx: RingTx<Req>, rx: RingRx<Rep>, depth: u32, direct: bool) -> Result<Self> {
        let request_wake = direct
            .then(|| tx.doorbell.clone().ok_or(Error::Unsupported))
            .transpose()?;
        Ok(Self {
            tx,
            rx,
            depth,
            request_wake,
        })
    }

    /// Notification statistics for replies received by this client.
    pub fn wait_stats(&self) -> crate::WaitStats {
        self.rx.wait_stats()
    }

    /// [`Client::call_until`] `timeout` from now.
    ///
    /// A timeout after the request was published leaves it outstanding. Later calls discard
    /// its reply when it arrives. The peer may already have acted on the request. A call whose
    /// deadline has already passed publishes nothing.
    pub fn call(&mut self, request: &Req, timeout: Duration) -> Result<Rep> {
        self.call_until(request, crate::deadline(timeout)?)
    }

    /// Publish a request without waiting for its reply, if there is room. Later calls discard
    /// the reply when it arrives.
    pub fn post(&mut self, request: &Req) -> Result<()> {
        self.publish(request, None).map(|_| ())
    }

    /// Publish and await a reply under a single absolute deadline. If the reply
    /// is present at the deadline, return it even if the IRQ count is delayed.
    /// After a deadline or on a shared vector, one late count may wake the
    /// next wait once with no data.
    ///
    /// On IRQ rings the reply wait needs the session's listener: while another wait holds it
    /// (an external [`WaitSet`](crate::WaitSet)), a live call returns `Busy` and publishes
    /// nothing, so a retry cannot run the request twice.
    pub fn call_until(&mut self, request: &Req, end: Instant) -> Result<Rep> {
        let session = self.rx.session.clone();
        let wake = &session.wake;
        // Claim the listener before publishing: a request that reached RP1 must not be
        // reported as `Busy`. An expired call is a timeout, whoever holds the listener. A
        // claimed listener leaves the check to `publish`, so the live path reads the clock no
        // extra time.
        let irq = self.rx.ticket.is_some();
        let listener = if irq {
            Some(match wake.claim_listener() {
                Err(Error::Busy) if Instant::now() >= end => return Err(Error::Timeout),
                listener => listener?,
            })
        } else {
            None
        };
        let index = self.publish(request, Some(end))?;
        if irq && self.request_wake.is_some() {
            return self.wait_requested_reply(wake, index, end);
        }
        // The RX-ticket wait claims the listener itself. The session is confined to this
        // thread, so no other wait can take it in between.
        drop(listener);
        self.wait_reply(index, end)
    }

    fn publish(&mut self, request: &Req, end: Option<Instant>) -> Result<u32> {
        let check_deadline = || {
            if end.is_some_and(|end| Instant::now() >= end) {
                Err(Error::Timeout)
            } else {
                Ok(())
            }
        };
        check_deadline()?;
        self.rx.session.check()?;
        self.rx.session.check_peer(self.rx.core)?;
        let index = self.tx.inner.head();
        while self.rx.tail() != index {
            check_deadline()?;
            if self.rx.try_recv()?.is_none() {
                break;
            }
        }
        // Unreclaimed requests include replies that are still being produced. Reserve their
        // slots too, so the server always has room to publish in request order.
        if index.wrapping_sub(self.rx.tail()) >= self.depth {
            return Err(Error::Busy);
        }
        check_deadline()?;
        if let Some(doorbell) = &self.request_wake {
            self.tx
                .inner
                .push_request(request, end.is_some() && self.rx.ticket.is_some())?;
            self.tx.force_request(doorbell)?;
        } else {
            self.tx.inner.push(request)?;
            self.tx.wake()?;
        }
        Ok(index)
    }

    fn wait_requested_reply(
        &mut self,
        wake: &WakeSession,
        index: u32,
        end: Instant,
    ) -> Result<Rep> {
        self.check_requested_peer(wake)?;
        // A ready-first call leaves the reply ticket idle, so RP1 sends no IRQ.
        if Instant::now() < end
            && let Some(reply) = self.take_requested_reply(index)?
        {
            return Ok(reply);
        }
        let mut ticket = self.rx.ticket.take().ok_or(Error::Unsupported)?;
        let result = self.wait_armed_reply(wake, &mut ticket, index, end);
        // A reply taken before the arm was checked against the header right after the pop.
        let cancel = if ticket.is_armed() {
            self.cancel_reply_ticket_after_wait(wake, &mut ticket, &result)
        } else {
            Ok(())
        };
        self.rx.ticket = Some(ticket);
        result.and_then(|reply| {
            cancel?;
            Ok(reply)
        })
    }

    /// Cancel the armed reply ticket after the wait ended with `result`, touching BAR2 only on
    /// a live window. A reply or a timeout comes right after the wait's checks of window,
    /// header and cores, so the cancel follows directly. A result that invalidates the session
    /// skips the cancel, as every wait does after session loss (protocol.md §3.4). Any other
    /// error checks the window first, and leaves the ticket alone if it is gone; the call
    /// still returns its own error.
    fn cancel_reply_ticket_after_wait(
        &self,
        wake: &WakeSession,
        ticket: &mut crate::link_wake::Ticket<proto::wake::Session>,
        result: &Result<Rep>,
    ) -> Result<()> {
        match result {
            Ok(_) | Err(Error::Timeout) => {}
            Err(error) if error.invalidates_session() => return Ok(()),
            Err(_) => {
                if self.check_requested_window(wake).is_err() {
                    return Ok(());
                }
            }
        }
        ticket.cancel()?;
        Ok(())
    }

    fn wait_armed_reply(
        &mut self,
        wake: &WakeSession,
        ticket: &mut crate::link_wake::Ticket<proto::wake::Session>,
        index: u32,
        end: Instant,
    ) -> Result<Rep> {
        // Unmask before asking for a pulse. The second force covers an arm
        // that landed after RP1 had already published the reply.
        let notified = wake.irq().intake()?;
        self.check_requested_window(wake)?;
        // With no new IRQ count, use the peer states from the first scan
        // for a retained reply in the same window. Check again before arming.
        if !notified
            && Instant::now() < end
            && let Some(reply) = self.take_requested_reply(index)?
        {
            return Ok(reply);
        }
        self.check_requested_cores()?;
        if Instant::now() < end {
            if let Some(reply) = self.take_requested_reply(index)? {
                return Ok(reply);
            }
            self.rx
                .session
                .link
                .write(self.rx.ctrl_offset + RPC_WAIT_HEAD, index.wrapping_add(1));
            ticket.arm()?;
            let doorbell = self.request_wake.as_ref().ok_or(Error::Unsupported)?;
            self.tx.force_request(doorbell)?;
        }
        let mut pfd = [libc::pollfd {
            fd: wake.irq().as_fd().as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        // Match WaitSet's intake, peer checks and deadline statistics.
        loop {
            let dispatch = Instant::now() < end;
            if dispatch {
                self.rx.stats.sleeps += 1;
                poll_until(&mut pfd, Some(end))?;
            }
            let woke = wake.irq().intake();
            self.check_requested_peer(wake)?;
            let woke = woke?;
            if let Some(error) = poll_flag_error(pfd[0].revents) {
                return Err(error);
            }
            let expired = Instant::now() >= end;
            self.rx.stats.woken += u64::from(dispatch && woke);
            self.rx.stats.deadline_checks += u64::from(expired);
            // Once armed, take the count for the matching reply before
            // returning. A head alone can precede the IRQ it requested.
            let notified = woke && ticket.acknowledge()?;
            if (notified || expired)
                && let Some(reply) = self.take_requested_reply(index)?
            {
                self.rx.stats.late += u64::from(expired && !notified);
                return Ok(reply);
            }
            if expired {
                return Err(Error::Timeout);
            }
        }
    }

    fn check_requested_peer(&self, wake: &WakeSession) -> Result<()> {
        self.check_requested_window(wake)?;
        self.check_requested_cores()
    }

    fn check_requested_window(&self, wake: &WakeSession) -> Result<()> {
        let session = &self.rx.session;
        wake.check_rpc_link(&session.link)?;
        session.check_header()
    }

    fn check_requested_cores(&self) -> Result<()> {
        let rx = &self.rx;
        rx.session.check_peer(0)?;
        if rx.core != 0 {
            rx.session.check_peer(rx.core)?;
        }
        Ok(())
    }

    fn take_requested_reply(&mut self, index: u32) -> Result<Option<Rep>> {
        loop {
            let ready = self.rx.available() != 0;
            if !ready {
                return Ok(None);
            }
            let tail = self.rx.tail();
            let reply = self.rx.inner.pop()?;
            self.rx.session.check_header()?;
            if tail == index || reply.is_none() {
                return Ok(reply);
            }
        }
    }

    fn wait_reply(&mut self, index: u32, end: Instant) -> Result<Rep> {
        loop {
            if self.rx.ticket.is_some() {
                self.rx.wait_rpc(end)?;
            } else {
                self.rx.wait_until(end)?;
            }
            let tail = self.rx.tail();
            let reply = if self.rx.ticket.is_some() {
                // The synchronous IRQ wait just checked link, terminal and generation.
                let reply = self.rx.inner.pop()?;
                self.rx.session.check_header()?;
                if reply.is_some() {
                    self.rx.notify_space()?;
                }
                reply
            } else {
                self.rx.try_recv()?
            };
            if let Some(reply) = reply
                && tail == index
            {
                return Ok(reply);
            }
        }
    }
}

#[cfg(test)]
mod tests;
