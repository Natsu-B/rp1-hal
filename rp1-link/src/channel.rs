use crate::{
    Error, Message, Progress, RingRx, RingTx,
    notify::{Notify, Poll, Wake},
};

/// A named pair of message rings.
pub struct Channel<Tx, Rx, N = Poll, W = Poll> {
    pub(crate) tx: RingTx<Tx, N>,
    pub(crate) rx: RingRx<Rx, W>,
}

impl<Tx: Message, Rx: Message, N: Notify, W: Wake> Channel<Tx, Rx, N, W> {
    /// Publish one message.
    pub fn send(&mut self, value: &Tx) -> Result<(), Error> {
        self.tx.send(value)
    }

    /// Publish a batch, returning the number written.
    pub fn send_slice(&mut self, values: &[Tx]) -> Result<usize, Error> {
        self.tx.send_slice(values)
    }

    /// Take the oldest message, if any. See [`RingRx::recv`] for IRQ context requirements.
    pub fn recv(&mut self) -> Result<Option<Rx>, Error> {
        self.rx.recv()
    }

    /// Take up to `out.len()` messages. See [`RingRx::recv`] for IRQ context requirements.
    pub fn recv_into(&mut self, out: &mut [Rx]) -> Result<usize, Error> {
        self.rx.recv_into(out)
    }

    /// Process a batch and re-arm notifications as in [`RingRx::drain`].
    pub fn drain(&mut self, max: u32, f: impl FnMut(Rx)) -> Result<Progress, Error> {
        self.rx.drain(max, f)
    }

    /// Reply to at most eight requests, bounded by `max` (zero counts as one).
    ///
    /// IRQ service arms credit when replies are full, or RX when requests
    /// are empty. Check all endpoints sharing the doorbell before sleeping. A session lost at
    /// a reply's wake ends the batch: nothing is pulsed, the reply's delivery is unknown (its
    /// stores may have gone to the lost window), no further request is taken, and the call
    /// returns [`Error::LinkLost`]. The arm of an idle return, reply credit when replies are
    /// full or RX when requests are empty, checks the session before its store and is flushed
    /// but not verified, so a loss in between returns [`Progress::Idle`] and the next call or a
    /// following [`crate::wait_any`] scan reports it. Reply credit is the channel case of the
    /// rule in [`crate::RingRx::drain`].
    pub fn respond(
        &mut self,
        max: u32,
        mut handle: impl FnMut(Rx) -> Tx,
    ) -> Result<Progress, Error> {
        let budget = self.tx.reserve(max.clamp(1, 8))?;
        if budget == 0 {
            self.rx.cancel_receive()?;
            return Ok(Progress::Idle);
        }
        self.rx
            .try_drain(budget, |request| self.tx.send_reply(&handle(request), None))
    }

    /// Take independent ownership of the two rings.
    pub fn split(self) -> (RingTx<Tx, N>, RingRx<Rx, W>) {
        (self.tx, self.rx)
    }
}

impl<Tx, Rx, N, const PIN: u8, const CORE: u8>
    Channel<Tx, Rx, N, crate::notify::WakeDoorbell<PIN, CORE>>
{
    /// Number of failed attempts to pulse the owned vector for credit.
    pub fn credit_pulse_failures(&self) -> u32 {
        self.rx.credit_pulse_failures()
    }

    /// Retry a failed local credit pulse from this channel's vector owner.
    pub fn retry_credit(&mut self) -> Result<bool, Error> {
        self.rx.retry_credit()
    }
}
