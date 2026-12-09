use crate::{
    Error, Message, Progress, RingRx, RingTx,
    notify::{
        Notify, Poll, Wake,
        sealed::{Token, Woke},
    },
};

/// The firmware endpoint of a named request/reply pair.
///
/// ```compile_fail
/// fn split(server: rp1_link::Server<u32, u32>) {
///     let _ = server.split();
/// }
/// ```
pub struct Server<Req, Rep, N = Poll, W = Poll> {
    pub(crate) tx: RingTx<Rep, N>,
    pub(crate) rx: RingRx<Req, W>,
    pub(crate) failed: bool,
    pub(crate) reply_requested: bool,
}

impl<Req: Message, Rep: Message, N: Notify, W: Wake> Server<Req, Rep, N, W> {
    /// # Panics
    /// If the reply ring overwrites when full. An `rpc` declaration takes no `overflow`, so
    /// its reply ring rejects; the reply wake relies on that (see `HostIrq::requested_head`).
    pub(crate) fn new(tx: RingTx<Rep, N>, rx: RingRx<Req, W>) -> Self {
        assert!(
            tx.ring.overflow() == rp1_proto::shm::Overflow::Reject,
            "an RPC reply ring must reject when full"
        );
        Self {
            tx,
            rx,
            failed: false,
            reply_requested: false,
        }
    }

    /// Reply to at most eight requests in order, bounded by `max` (zero counts as one).
    /// Readiness and notification follow [`RingRx::drain`]. A reply slot is reserved before its
    /// request is taken, but publishing the reply still checks the window and the session, so it
    /// can fail after the request was consumed, or the reply's wake finds the session lost
    /// (nothing is pulsed, and the reply's delivery is unknown: its stores may have gone to the
    /// lost window). Either ends the batch: no further
    /// request is taken, the call returns the cause ([`Error::LinkLost`] for a lost session), and
    /// every later `serve` returns [`Error::ReplyFailed`]; reload RP1 and open fresh endpoints. A
    /// wait that includes this server returns `WaitError::Link(Error::ReplyFailed)` once its
    /// timer was admitted and the scan reaches this server; an expired deadline, an unavailable
    /// alarm or an earlier endpoint's error is returned first. The wake a direct request asked
    /// for runs after the drain; a session lost there returns [`Error::LinkLost`] with nothing
    /// pulsed and latches nothing, so later calls also return `LinkLost`. When Linux has not
    /// armed (`RX_WAIT` even) there is nothing to send and that wake does not check the session
    /// (no check on the ISRAM serve path); a session lost after the reply's push is then
    /// returned by the next call. An idle server with a full reply ring also rearms request
    /// notification.
    pub fn serve(
        &mut self,
        max: u32,
        mut handle: impl FnMut(Req) -> Rep,
    ) -> Result<Progress, Error> {
        if self.failed {
            return Err(Error::ReplyFailed);
        }
        // Each unreclaimed request reserves a reply index. Verify space
        // before consuming even if a caller does not honor that invariant.
        let max = max.clamp(1, 8);
        let budget = match self.tx.reserve(max)? {
            // A request racing the RX arm can already have a reclaimed reply slot.
            0 => self
                .rx
                .wake
                .reserve_after_rearm(Token(()), &mut self.rx.ring, || self.tx.reserve(max))?,
            free => free,
        };
        let progress = if budget == 0 {
            Progress::Idle
        } else {
            self.rx.try_drain_requests(budget, |request, notify| {
                let result = self.tx.send_reply(&handle(request), notify);
                self.failed = result.is_err();
                self.reply_requested = notify == Some(true);
                result
            })?
        };
        // The host can arm after the reply. Its second force runs this check
        // even if there are no requests left to drain.
        if self.reply_requested
            && self.tx.notify.wake_requested(Token(()), &self.tx.ring) == Woke::Lost
        {
            return Err(Error::LinkLost);
        }
        Ok(progress)
    }
}

impl<Req, Rep, W> Server<Req, Rep, crate::notify::HostIrq, W> {
    /// Number of failed attempts to pulse the owned host vector.
    pub fn pulse_failures(&self) -> u32 {
        self.tx.notify.pulse_failures()
    }

    /// Retry a delivery whose local pulse failed. Call from the vector owner
    /// while its SHM window is live, before blocking or after another event.
    pub fn retry_notification(&mut self) -> Result<bool, Error> {
        crate::notify::sealed::Notify::check(&self.tx.notify, Token(()))?;
        Ok(self.tx.notify.retry())
    }
}
