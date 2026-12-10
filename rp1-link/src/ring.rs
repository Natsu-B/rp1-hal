//! Ring endpoints with their notification built in.
//!
//! Every call that would touch the shm window first reads the window status from the link
//! page (one local load) and returns [`Error::LinkLost`] without any window access once PERSTn has
//! taken the window away. This is best effort on proc0, whose PERSTn handler can preempt the
//! call after the check (as with [`crate::flush_window`]); the mapping belongs to the current
//! cold boot. A notification step whose session no longer validates (its boot epoch or
//! generation changed) also returns [`Error::LinkLost`]: the endpoint cannot continue either way.
use crate::{
    generated,
    notify::{Notify, Poll, Wake, sealed::Token},
};
use rp1_proto::{
    Message, link,
    shm::{self, Error, Progress},
};

/// Err(LinkLost) unless the window is Ready.
#[inline(always)]
pub(crate) fn window_ready() -> Result<(), Error> {
    if generated::read_status() == link::SHM_READY {
        Ok(())
    } else {
        Err(Error::LinkLost)
    }
}

/// RP1 -> Linux ring: the single writer, which wakes Linux's reader through `N`.
pub struct RingTx<T, N = Poll> {
    pub(crate) ring: shm::RingTx<T>,
    pub(crate) notify: N,
}

impl<T: Message, N: Notify> RingTx<T, N> {
    pub(crate) fn new(ring: shm::RingTx<T>, notify: N) -> Self {
        Self { ring, notify }
    }
    #[inline(always)]
    pub(crate) fn reserve(&mut self, max: u32) -> Result<u32, Error> {
        self.notify.check(Token(()))?;
        self.notify.reserve(Token(()), &mut self.ring, max)
    }

    /// Publish one message and wake the reader if it sleeps.
    ///
    /// [`Error::LinkLost`] from the notification step comes after the push: the message may
    /// already be published and the reader may see it, so delivery is unknown.
    #[inline(always)]
    pub fn send(&mut self, value: &T) -> Result<(), Error> {
        self.notify.check(Token(()))?;
        let sent = self.ring.push(value);
        self.notify.wake_after(Token(()), &mut self.ring, sent)
    }

    /// A serving loop's reply (`Server::serve`, `Channel::respond`). `requested_wake` selects
    /// the protocol: `None` is the ordinary wake path, `Some(false)` a direct request without
    /// a reply wake, and `Some(true)` a direct request whose requested wake the server handles
    /// after the drain. On the ordinary path a session lost at the wake returns
    /// [`Error::LinkLost`] after the push, so the drain takes no further request.
    #[inline(always)]
    pub(crate) fn send_reply(
        &mut self,
        value: &T,
        requested_wake: Option<bool>,
    ) -> Result<(), Error> {
        self.notify.check(Token(()))?;
        let sent = self.ring.push(value);
        if requested_wake.is_none() && !self.notify.wake_reply(Token(()), &mut self.ring) {
            return Err(Error::LinkLost);
        }
        sent
    }
    /// Publish a batch and wake at most once. A reject ring stores `head` once for the batch;
    /// an overwrite ring publishes message by message, so a reader can see part of the batch
    /// first. Returns how many were written. It wakes also when the ring was full, so a caller
    /// retrying the rest of a batch keeps a reader that went to sleep meanwhile informed. An
    /// empty batch acts as [`Self::flush`]: it wakes only a reader with a message left to take,
    /// which also retries a pulse that failed earlier.
    ///
    /// [`Error::LinkLost`] from the notification step comes after the push: the batch may
    /// already be published and the reader may see it, so delivery is unknown.
    #[inline(always)]
    pub fn send_slice(&mut self, values: &[T]) -> Result<usize, Error> {
        self.notify.check(Token(()))?;
        let sent = self.ring.push_slice(values);
        if !values.is_empty() || !self.ring.all_consumed() {
            self.notify.wake(Token(()), &mut self.ring).result()?;
        }
        Ok(sent)
    }
    /// Publish one message without waking the reader (a caller batching by hand); follow with
    /// [`Self::flush`].
    #[inline(always)]
    pub fn push(&mut self, value: &T) -> Result<(), Error> {
        self.notify.check(Token(()))?;
        self.ring.push(value)
    }
    /// [`Self::push`] for a batch: one `head` store on a reject ring, one per message on an
    /// overwrite ring. Returns how many were written.
    #[inline(always)]
    pub fn push_slice(&mut self, values: &[T]) -> Result<usize, Error> {
        self.notify.check(Token(()))?;
        Ok(self.ring.push_slice(values))
    }
    /// Write up to `count` messages in place, `fill(k, slot)` for the k-th; see the
    /// [callback contract](shm::RingTx::push_with). Does not wake the reader.
    ///
    /// The window and session are checked once, on entry, not between messages: slot and
    /// `head` stores can reach a window lost since then. The count says how many were written,
    /// not delivered; the next call (a [`Self::flush`] included) reports such a loss.
    #[inline(always)]
    pub fn push_with(
        &mut self,
        count: usize,
        fill: impl FnMut(usize, &mut T),
    ) -> Result<usize, Error> {
        self.notify.check(Token(()))?;
        Ok(self.ring.push_with(count, fill))
    }
    /// Wake the reader if it sleeps, was not woken for this sleep yet and has a message left
    /// to take. Returns whether it did (always `false` for a `Poll` ring).
    #[inline(always)]
    pub fn flush(&mut self) -> Result<bool, Error> {
        self.notify.check(Token(()))?;
        if self.ring.all_consumed() {
            return Ok(false);
        }
        self.notify.wake(Token(()), &mut self.ring).result()
    }
    /// Lab control only: [`Self::flush`] without its consumed-ring check, as `flush` was before
    /// it skipped a ring the reader had emptied. On an empty ring this spends a waiting reader's
    /// ticket without visible data (`lab/ticket-rearm`). Returns whether it pulsed.
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn __wake_even_if_consumed(&mut self) -> Result<bool, Error> {
        self.notify.check(Token(()))?;
        self.notify.wake(Token(()), &mut self.ring).result()
    }
    /// Free slots as last seen (a local load).
    pub fn free(&self) -> u32 {
        self.ring.free()
    }
    /// Slots the next publish can fill. Reject rings reread the local `tail` when needed.
    pub fn writable(&mut self) -> u32 {
        self.ring.writable()
    }
    /// Messages published so far (the writer's `head`).
    pub fn head(&self) -> u32 {
        self.ring.head()
    }
    /// Pushes a reject ring refused with `Full` (always 0 for overwrite rings).
    pub fn dropped(&self) -> u32 {
        self.ring.dropped()
    }
}

/// Linux -> RP1 ring: the single reader, which Linux wakes through `W`.
///
/// An IRQ endpoint uses [`WakeDoorbell`](crate::notify::WakeDoorbell). The ISR
/// acknowledges its force and wakes the thread that owns the endpoint. Scan once after
/// attaching before waiting, so a force that arrived before attach has retained work.
/// Drain again when the budget returns [`Progress::More`].
pub struct RingRx<T, W = Poll> {
    pub(crate) ring: shm::RingRx<T>,
    pub(crate) wake: W,
}

impl<T: Message, W: Wake> RingRx<T, W> {
    /// Attach the endpoint to a ring just attached and make it notifiable. Fails with
    /// [`Error::LinkLost`] when its initial arm finds the session gone, so that a generated
    /// open stops before it attaches the next endpoint.
    pub(crate) fn open(mut ring: shm::RingRx<T>, mut wake: W) -> Result<Self, Error> {
        wake.opened(Token(()), &mut ring)?;
        Ok(Self { ring, wake })
    }
    /// Take the oldest message, if any.
    ///
    /// On IRQ rings, use thread mode. Publishing returned credit can
    /// perform a PCIe readback and must stay out of a control ISR.
    #[inline(always)]
    pub fn recv(&mut self) -> Result<Option<T>, Error> {
        self.wake.check(Token(()))?;
        let tail = self.ring.tail();
        let result = self.ring.pop();
        self.publish_credit(tail)?;
        result
    }
    /// Take up to `out.len()` messages with one `tail` store. Returns how many.
    /// The same IRQ context requirement as [`Self::recv`] applies.
    #[inline(always)]
    pub fn recv_into(&mut self, out: &mut [T]) -> Result<usize, Error> {
        self.wake.check(Token(()))?;
        let tail = self.ring.tail();
        let result = self.ring.pop_into(out);
        self.publish_credit(tail)?;
        result
    }

    /// Publish credit for the slots consumed since `before`, also after a failed call that
    /// consumed a prefix. Crediting fails only when the session is gone, and then its
    /// [`Error::LinkLost`] replaces the call's own error.
    #[inline(always)]
    fn publish_credit(&mut self, before: u32) -> Result<(), Error> {
        if self.ring.tail() != before {
            self.wake.publish_credit(Token(()), &self.ring)?;
        }
        Ok(())
    }

    pub(crate) fn cancel_receive(&mut self) -> Result<(), Error> {
        self.wake.cancel_receive(Token(()))
    }

    /// Messages available now (a local load).
    pub fn available(&self) -> u32 {
        self.ring.available()
    }
    /// Pass up to `max` messages to `f` (`max = 0` counts as 1). With a doorbell, handled work
    /// retires the receive ticket, and an empty ring is armed with a fresh ticket and checked
    /// again: [`Progress::Idle`] means empty and armed. [`Progress::More`] means the budget ran
    /// out with no ticket armed, so no doorbell comes for what remains: drain again, or raise
    /// the doorbell. On an error the ticket is retired and the messages already handled are
    /// credited; the error is the drain's own while the session is live. The same IRQ context
    /// requirement as [`Self::recv`] applies.
    ///
    /// The window and session are checked on entry, not between messages; `f` gets messages
    /// from local SRAM, and `tail` stores can reach a window lost since the check. Whether this
    /// call reports such a loss depends on which step runs after the batch. A credit
    /// publication (when `tail` moved; its readback is checked), the acknowledgement and cancel
    /// of a ticket armed on entry, and a new arm on an empty ring each check the session first,
    /// so a loss before that step returns [`Error::LinkLost`]. None runs on a ring without
    /// credit whose ticket was retired on entry and whose batch used up `max`: that returns
    /// [`Progress::More`]. An arm made after its session check (the receive arm here, which
    /// for [`Server::serve`](crate::Server::serve) is the request RX arm, or the reply credit
    /// arm of [`Channel::respond`](crate::Channel::respond)) is flushed but not verified: its
    /// readback orders the store, and the value read is not compared with the value written.
    /// A loss between the check and that readback therefore still returns [`Progress::Idle`].
    /// In both cases the next call, or the next scan of a wait, reports the loss. A `Poll` ring
    /// without credit leaves the loss to the next call.
    #[inline(always)]
    pub fn drain(&mut self, max: u32, mut f: impl FnMut(T)) -> Result<Progress, Error> {
        self.try_drain(max, |value| {
            f(value);
            Ok(())
        })
    }

    #[inline(always)]
    pub(crate) fn try_drain(
        &mut self,
        max: u32,
        mut f: impl FnMut(T) -> Result<(), Error>,
    ) -> Result<Progress, Error> {
        self.wake.check(Token(()))?;
        let tail = self.ring.tail();
        let result = self
            .wake
            .try_drain_plain(Token(()), &mut self.ring, max, |value, _| f(value));
        self.publish_credit(tail)?;
        result
    }

    #[inline(always)]
    pub(crate) fn try_drain_requests(
        &mut self,
        max: u32,
        f: impl FnMut(T, Option<bool>) -> Result<(), Error>,
    ) -> Result<Progress, Error> {
        self.wake.check(Token(()))?;
        let tail = self.ring.tail();
        let result = self.wake.try_drain(Token(()), &mut self.ring, max, f);
        self.publish_credit(tail)?;
        result
    }
}

impl<T, const PIN: u8, const CORE: u8> RingRx<T, crate::notify::WakeDoorbell<PIN, CORE>> {
    /// Number of failed attempts to pulse the owned vector for credit.
    pub fn credit_pulse_failures(&self) -> u32 {
        self.wake.credit_pulse_failures()
    }

    /// Retry a failed local credit pulse while the SHM window is live.
    /// Call from the vector owner before blocking or after another event.
    pub fn retry_credit(&mut self) -> Result<bool, Error> {
        self.wake.retry_credit()
    }

    /// Lab control only: with `readback == false`, later drains arm without the readback that
    /// the protocol needs. They publish credit first, so no later access in the drain completes
    /// the arm (`rp1_proto::shm::RingRx::__credit_then_arm_without_readback`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn __set_arm_readback(&mut self, readback: bool) {
        self.wake.skip_arm_readback = !readback;
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::mmio::fake::{self, Access};
    use crate::notify::{HostIrq, WakeDoorbell};
    use rp1_proto::{
        LINK_START,
        shm::{
            CONTROL_SIZE, Overflow,
            wake::{CREDIT_SEQ, CREDIT_WAIT, RX_SEQ, RX_WAIT},
        },
    };
    use std::vec::Vec;

    type Word = [u32; 4];
    const DEPTH: u32 = 8;
    const STATUS: usize = LINK_START as usize + link::SHM_STATUS;
    const MSIX_SET: usize = 0x4010_8008 + 4 * rp1_proto::irq::VECTOR as usize + 0x800;

    #[repr(align(8))]
    struct Mem([u8; 512]);
    /// One ring's memory: the data side (slots) and the control side (tail, waiting).
    struct Memory {
        data: Mem,
        ctrl: Mem,
    }
    impl Memory {
        fn new() -> Self {
            Self {
                data: Mem([0; 512]),
                ctrl: Mem([0; 512]),
            }
        }
        fn tx<N: Notify>(&mut self, notify: N) -> RingTx<Word, N> {
            self.tx_with(notify, Overflow::Reject)
        }
        fn tx_with<N: Notify>(&mut self, notify: N, overflow: Overflow) -> RingTx<Word, N> {
            let ring = unsafe {
                shm::RingTx::attach(
                    self.data.0.as_mut_ptr(),
                    512,
                    self.ctrl.0.as_ptr(),
                    512,
                    DEPTH,
                    overflow,
                )
            };
            RingTx::new(ring.unwrap(), notify)
        }
        /// A Linux writer of the ring that `rx` reads.
        fn linux_tx(&mut self) -> shm::RingTx<Word> {
            unsafe {
                shm::RingTx::attach(
                    self.data.0.as_mut_ptr(),
                    512,
                    self.ctrl.0.as_ptr(),
                    512,
                    DEPTH,
                    Overflow::Reject,
                )
            }
            .unwrap()
        }
        fn rx<W: Wake>(&mut self, wake: W) -> RingRx<Word, W> {
            let ring = unsafe {
                shm::RingRx::attach(
                    self.data.0.as_ptr(),
                    512,
                    self.ctrl.0.as_mut_ptr(),
                    512,
                    DEPTH,
                    Overflow::Reject,
                )
            };
            RingRx::open(ring.unwrap(), wake).unwrap()
        }
        fn irq_tx(&mut self) -> RingTx<Word, HostIrq> {
            self.irq_tx_with(Overflow::Reject)
        }
        fn irq_tx_with(&mut self, overflow: Overflow) -> RingTx<Word, HostIrq> {
            let notify = unsafe {
                HostIrq::attach(self.data.0.as_mut_ptr(), self.ctrl.0.as_mut_ptr(), false)
            }
            .unwrap();
            self.tx_with(notify, overflow)
        }
        fn set(mem: &mut Mem, offset: usize, value: u32) {
            mem.0[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        fn irq_rx(&mut self) -> RingRx<Word, WakeDoorbell<27, 1>> {
            let wake = unsafe {
                WakeDoorbell::attach(
                    self.data.0.as_mut_ptr(),
                    self.ctrl.0.as_mut_ptr(),
                    false,
                    false,
                )
            }
            .unwrap();
            self.rx(wake)
        }
        fn waiting(&self) -> u32 {
            u32::from_le_bytes(self.ctrl.0[RX_WAIT..RX_WAIT + 4].try_into().unwrap())
        }
        fn set_waiting(&mut self, value: u32) {
            self.ctrl.0[RX_WAIT..RX_WAIT + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
    fn ready() {
        fake::set(STATUS, link::SHM_READY);
        fake::set(LINK_START as usize + link::SHM_GENERATION, 2);
        fake::set(
            LINK_START as usize + rp1_proto::wake::mailbox::BOOT_EPOCH,
            2,
        );
        fake::alias(MSIX_SET, MSIX_SET - 0x800, true);
        fake::alias(MSIX_SET + 0x400, MSIX_SET - 0x800, false);
        fake::take();
    }
    fn writes() -> Vec<(usize, u32)> {
        fake::take()
            .into_iter()
            .filter_map(|a| match a {
                Access::Write(address, value) => Some((address, value)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn poll_notifier_takes_no_room_in_an_endpoint() {
        use core::mem::size_of;
        assert_eq!(size_of::<RingTx<Word>>(), size_of::<shm::RingTx<Word>>());
        assert_eq!(size_of::<RingRx<Word>>(), size_of::<shm::RingRx<Word>>());
    }

    #[test]
    fn irq_ring_pulses_once_per_reader_arm() {
        ready();
        let mut memory = Memory::new();
        let mut tx = memory.irq_tx();
        // Awake reader: no pulse.
        assert_eq!(tx.send(&[1; 4]), Ok(()));
        assert_eq!(writes(), []);
        memory.set_waiting(1);
        assert_eq!(tx.send_slice(&[[2; 4], [3; 4]]), Ok(2));
        assert_eq!(
            fake::take()
                .iter()
                .filter(|a| **a == Access::Write(MSIX_SET, 2))
                .count(),
            1
        );
        // Same sleep: already notified.
        assert_eq!(tx.flush(), Ok(false));
        assert_eq!(tx.head(), 3);
    }

    /// The MMIO accesses of a send that wakes a sleeping reader, so that a check on the send
    /// path cannot creep in. Ring words are memory here and not traced.
    #[test]
    fn a_waking_send_pins_its_accesses() {
        ready();
        let mut memory = Memory::new();
        memory.set_waiting(1);
        let mut tx = memory.irq_tx();
        fake::trace_reads();
        fake::take();
        assert_eq!(tx.send(&[1; 4]), Ok(()));
        let link = |offset| Access::Read(LINK_START as usize + offset);
        let check = [
            link(link::SHM_STATUS),
            link(rp1_proto::wake::mailbox::BOOT_EPOCH),
            link(link::SHM_GENERATION),
        ];
        let cfg = MSIX_SET - 0x800;
        let mut expected = [check, check].concat();
        // The entry check, the publisher's check, then one TEST pulse.
        expected.extend([
            Access::Enter,
            Access::Read(crate::notify::TIMER_INTS),
            Access::Read(cfg),
            Access::Write(MSIX_SET, 2),
            Access::Read(cfg),
            Access::Write(cfg + 0xc00, 2),
            Access::Read(cfg),
            Access::Leave,
        ]);
        assert_eq!(fake::take(), expected);
    }

    #[test]
    fn nothing_to_take_publishes_no_ticket() {
        ready();
        let mut memory = Memory::new();
        memory.set_waiting(1);
        let mut tx = memory.irq_tx();
        assert_eq!(tx.send_slice(&[]), Ok(0));
        assert_eq!(tx.flush(), Ok(false));
        assert_eq!(writes(), []);
        assert_eq!(memory.data.0[RX_SEQ..RX_SEQ + 4], [0; 4]);
    }

    /// The lab hook spends the ticket on an empty ring, as `flush` did before the fix; a later
    /// send finds no armed ticket and does not pulse.
    #[cfg(feature = "test-hooks")]
    #[test]
    fn the_lab_wake_spends_a_ticket_on_an_empty_ring() {
        ready();
        let mut memory = Memory::new();
        memory.set_waiting(1);
        let mut tx = memory.irq_tx();
        assert_eq!(tx.__wake_even_if_consumed(), Ok(true));
        assert_eq!(memory.data.0[RX_SEQ..RX_SEQ + 4], 1u32.to_le_bytes());
        assert!(writes().contains(&(MSIX_SET, 2)), "no pulse");
        // Spent: nothing to publish until the reader arms again.
        assert_eq!(tx.__wake_even_if_consumed(), Ok(false));
        assert_eq!(tx.send(&[1; 4]), Ok(()));
        assert!(
            !writes().contains(&(MSIX_SET, 2)),
            "pulsed without an armed ticket"
        );
    }

    /// An overwrite reader stopped a full 2^32 index lap behind has `tail` equal to `head` in
    /// the low word only: `flush` still wakes it.
    #[test]
    fn flush_wakes_an_overwrite_reader_a_full_lap_behind() {
        ready();
        let mut memory = Memory::new();
        // The writer wrapped once (`head_hi:head = 1:0`); the reader is at `0:0`.
        Memory::set(&mut memory.data, shm::HEAD_HI, 1);
        memory.set_waiting(1);
        let mut tx = memory.irq_tx_with(Overflow::Overwrite);
        assert_eq!(tx.flush(), Ok(true));
        assert_eq!(memory.data.0[RX_SEQ..RX_SEQ + 4], 1u32.to_le_bytes());
        // Caught up in both words: nothing to wake for.
        Memory::set(&mut memory.ctrl, shm::TAIL_HI, 1);
        memory.set_waiting(3);
        fake::take();
        assert_eq!(tx.flush(), Ok(false));
        assert_eq!(writes(), []);
    }

    /// A send whose pulse failed locally leaves the pulse pending; an empty batch retries it
    /// while the reader has the message left, without publishing a new ticket.
    #[test]
    fn an_empty_batch_retries_a_failed_pulse() {
        use crate::notify::{ALARM_BIT, TIMER_INTS};
        ready();
        let mut memory = Memory::new();
        memory.set_waiting(1);
        let mut tx = memory.irq_tx();
        fake::set(TIMER_INTS, ALARM_BIT);
        assert_eq!(tx.send(&[1; 4]), Ok(()));
        assert_eq!(memory.data.0[RX_SEQ..RX_SEQ + 4], 1u32.to_le_bytes());
        fake::set(TIMER_INTS, 0);
        fake::take();
        assert_eq!(tx.send_slice(&[]), Ok(0));
        assert!(
            writes().contains(&(MSIX_SET, 2)),
            "the pending pulse was dropped"
        );
        assert_eq!(memory.data.0[RX_SEQ..RX_SEQ + 4], 1u32.to_le_bytes());
        // Delivered: a second empty batch has nothing to retry.
        assert_eq!(tx.send_slice(&[]), Ok(0));
        assert_eq!(writes(), []);
    }

    /// PERSTn takes the window after a call's entry check: its notification step sees the
    /// session gone and the call returns `LinkLost`.
    #[test]
    fn a_window_lost_at_the_notification_is_link_lost() {
        for call in 0..3 {
            ready();
            let mut memory = Memory::new();
            memory.set_waiting(1);
            let mut tx = memory.irq_tx();
            if call == 2 {
                assert_eq!(tx.push(&[1; 4]), Ok(()));
            }
            // The entry check reads the status once; the publisher's check reads it next.
            fake::set_after_reads(STATUS, 1, link::SHM_WINDOW_LOST);
            let result = match call {
                0 => tx.send(&[1; 4]),
                1 => tx.send_slice(&[[1; 4]]).map(drop),
                _ => tx.flush().map(drop),
            };
            assert_eq!(result, Err(Error::LinkLost), "call {call}");
            // The push completed before the loss was seen: delivery is unknown.
            assert_eq!(tx.head(), 1, "call {call}");
            assert_eq!(writes(), [], "call {call} pulsed");
        }
    }

    #[test]
    fn poll_ring_never_notifies() {
        ready();
        let mut memory = Memory::new();
        memory.set_waiting(1);
        let mut tx = memory.tx(Poll);
        assert_eq!(tx.send(&[1; 4]), Ok(()));
        assert_eq!(tx.send_slice(&[[2; 4]]), Ok(1));
        assert_eq!(tx.flush(), Ok(false));
        assert_eq!(fake::take(), []);
    }

    #[test]
    fn push_does_not_wake_until_flush() {
        ready();
        let mut memory = Memory::new();
        memory.set_waiting(1);
        let mut tx = memory.irq_tx();
        assert_eq!(tx.push(&[1; 4]), Ok(()));
        assert_eq!(tx.push_slice(&[[2; 4]]), Ok(1));
        assert_eq!(tx.push_with(2, |k, v| *v = [k as u32; 4]), Ok(2));
        assert_eq!(fake::take(), []);
        assert_eq!(tx.flush(), Ok(true));
        assert_eq!(tx.free(), DEPTH - 4);
    }

    /// PERSTn (Lost) or a window not published yet: no endpoint call touches ring memory.
    #[test]
    fn a_window_not_ready_is_reset_and_untouched() {
        for status in [0, link::SHM_WINDOW_LOST] {
            ready();
            let mut memory = Memory::new();
            let mut linux = memory.linux_tx();
            linux.push(&[7; 4]).unwrap();
            let mut rx = memory.irq_rx();
            let mut tx = memory.irq_tx();
            memory.set_waiting(1);
            let before = (memory.data.0, memory.ctrl.0);
            fake::set(STATUS, status);
            fake::take();
            assert_eq!(tx.send(&[1; 4]), Err(Error::LinkLost));
            assert_eq!(tx.send_slice(&[[1; 4]]), Err(Error::LinkLost));
            assert_eq!(tx.push(&[1; 4]), Err(Error::LinkLost));
            assert_eq!(tx.push_slice(&[[1; 4]]), Err(Error::LinkLost));
            assert_eq!(
                tx.push_with(1, |_, _| panic!("filled")),
                Err(Error::LinkLost)
            );
            assert_eq!(tx.flush(), Err(Error::LinkLost));
            assert_eq!(rx.recv(), Err(Error::LinkLost));
            assert_eq!(rx.recv_into(&mut [[0; 4]; 2]), Err(Error::LinkLost));
            assert_eq!(rx.drain(4, |_| panic!("drained")), Err(Error::LinkLost));
            assert_eq!((memory.data.0, memory.ctrl.0), before);
            assert_eq!(fake::take(), []);
        }
    }

    /// The first message after open finds the reader asleep, so Linux rings the doorbell.
    #[test]
    fn an_empty_doorbell_ring_is_armed_at_open() {
        ready();
        let mut memory = Memory::new();
        let rx = memory.irq_rx();
        assert_eq!(memory.waiting() & 1, 1);
        assert_eq!(writes(), []);
        let mut linux = memory.linux_tx();
        linux.push(&[1; 4]).unwrap();
        assert_eq!(memory.waiting() & 1, 1);
        assert_eq!(rx.available(), 1);
    }

    /// The first thread drain can see messages that arrived before the reader attached.
    #[test]
    fn the_first_drain_services_preexisting_messages() {
        ready();
        let mut memory = Memory::new();
        memory.linux_tx().push(&[1; 4]).unwrap();
        let mut rx = memory.irq_rx();
        assert_eq!(writes(), []);
        let mut got = Vec::new();
        assert_eq!(rx.drain(16, |v| got.push(v)), Ok(Progress::Idle));
        assert_eq!(got, [[1; 4]]);
        assert_eq!(memory.waiting() & 1, 1);
    }

    /// A corrupt slot after a good one: the good one is handled and credited, the error is
    /// returned and the receive ticket is retired, so no writer signals a reader that failed.
    #[test]
    fn a_corrupt_slot_returns_the_error_with_the_ticket_retired() {
        ready();
        let mut memory = Memory::new();
        let wake = unsafe {
            WakeDoorbell::<27, 1>::attach(
                memory.data.0.as_mut_ptr(),
                memory.ctrl.0.as_mut_ptr(),
                false,
                true,
            )
        }
        .unwrap();
        let mut rx = memory.rx(wake);
        assert_eq!(rx.drain(4, |_| panic!("empty")), Ok(Progress::Idle));
        assert_eq!(memory.waiting() & 1, 1);
        memory.linux_tx().push_slice(&[[1; 4], [2; 4]]);
        // Linux waits for credit, and the second slot's sequence number is wrong.
        memory.data.0[CREDIT_WAIT..CREDIT_WAIT + 4].copy_from_slice(&1u32.to_le_bytes());
        let second = CONTROL_SIZE + shm::slot_size(core::mem::size_of::<Word>());
        memory.data.0[second..second + 4].copy_from_slice(&7u32.to_le_bytes());
        let mut got = Vec::new();
        assert_eq!(rx.drain(4, |v| got.push(v)), Err(Error::Corrupt));
        assert_eq!(got, [[1; 4]]);
        assert_eq!(memory.waiting() & 1, 0);
        let word = |mem: &Mem, at: usize| u32::from_le_bytes(mem.0[at..at + 4].try_into().unwrap());
        assert_eq!(word(&memory.ctrl, shm::TAIL), 1);
        assert_eq!(word(&memory.ctrl, CREDIT_SEQ), 1);
    }

    /// The `CONTROL_J2` drain still credits what it handled and arms a fresh ticket, and only
    /// the arm skips its readback (the order: rp1-proto's posted-store test).
    #[cfg(feature = "test-hooks")]
    #[test]
    fn a_drain_without_the_arm_readback_credits_and_arms() {
        ready();
        let mut memory = Memory::new();
        let wake = unsafe {
            WakeDoorbell::<27, 1>::attach(
                memory.data.0.as_mut_ptr(),
                memory.ctrl.0.as_mut_ptr(),
                false,
                true,
            )
        }
        .unwrap();
        let mut rx = memory.rx(wake);
        rx.__set_arm_readback(false);
        assert_eq!(rx.drain(4, |_| panic!("empty")), Ok(Progress::Idle));
        let first = memory.waiting();
        assert_eq!(first & 1, 1);
        memory.linux_tx().push_slice(&[[1; 4], [2; 4]]);
        memory.data.0[CREDIT_WAIT..CREDIT_WAIT + 4].copy_from_slice(&1u32.to_le_bytes());
        let mut got = Vec::new();
        assert_eq!(rx.drain(4, |v| got.push(v[0])), Ok(Progress::Idle));
        assert_eq!(got, [1, 2]);
        assert_eq!(memory.waiting() & 1, 1);
        assert_ne!(memory.waiting(), first);
        let word = |at: usize| u32::from_le_bytes(memory.ctrl.0[at..at + 4].try_into().unwrap());
        assert_eq!((word(shm::TAIL), word(CREDIT_SEQ)), (2, 1));
    }

    /// Exactly `max` messages: all handled, `More` with no ticket armed. The next drain finds
    /// the ring empty and arms a fresh ticket.
    #[test]
    fn exact_budget_exhaustion_leaves_the_ticket_retired_until_the_next_drain() {
        ready();
        let mut memory = Memory::new();
        let mut rx = memory.irq_rx();
        assert_eq!(rx.drain(2, |_| panic!("empty")), Ok(Progress::Idle));
        let armed = memory.waiting();
        assert_eq!(armed & 1, 1);
        memory.linux_tx().push_slice(&[[1; 4], [2; 4]]);
        let mut got = Vec::new();
        assert_eq!(rx.drain(2, |v| got.push(v[0])), Ok(Progress::More));
        assert_eq!(got, [1, 2]);
        assert_eq!(memory.waiting() & 1, 0);
        assert_eq!(rx.drain(2, |_| panic!("empty")), Ok(Progress::Idle));
        assert_eq!(memory.waiting() & 1, 1);
        assert_ne!(memory.waiting(), armed);
    }

    /// Two endpoints share proc1's incoming doorbell, as the irq-proof `ping` server and
    /// `down1` do. The handler acknowledges the force once, before either scan. Linux publishes
    /// on the second endpoint while the thread scans the first, and on the first endpoint
    /// (already armed again) while the thread scans the second. A scan that returns
    /// [`Progress::More`] raises the doorbell itself. Neither ring stalls.
    #[test]
    fn endpoints_sharing_one_doorbell_do_not_stall() {
        use crate::notify::Doorbell;
        use rp1_proto::shm::wake::Words;
        ready();
        const INTF: usize = 0x400d_0108 + 0xc;
        fake::alias(INTF + 0x2000, INTF, true);
        fake::alias(INTF + 0x3000, INTF, false);
        let doorbell = unsafe { Doorbell::<27, 1>::new() };
        let (mut requests, mut replies, mut down1) = (Memory::new(), Memory::new(), Memory::new());
        let mut ping = crate::Server::new(replies.tx(Poll), requests.irq_rx());
        let mut down1_rx = down1.irq_rx();
        let mut reply_rx = replies.rx(Poll);
        // Linux: commit the message, then ring the doorbell when the reader's ticket is armed.
        let scope = crate::generated::wake_session().unwrap();
        let linux = |memory: &mut Memory| {
            let tx = memory.linux_tx();
            let words =
                unsafe { Words::rx(memory.data.0.as_mut_ptr(), memory.ctrl.0.as_mut_ptr()) };
            let publisher = unsafe { words.publisher(scope, crate::generated::wake_session) };
            (tx, publisher.unwrap())
        };
        let (mut ping_tx, mut ping_bell) = linux(&mut requests);
        let (mut down1_tx, mut down1_bell) = linux(&mut down1);
        let publish = |tx: &mut shm::RingTx<Word>, bell: &mut shm::wake::Publisher<_, _>, v| {
            tx.push(&[v; 4]).unwrap();
            if bell.publish(|| ()).unwrap() {
                doorbell.raise();
            }
        };

        // Both readers start armed. The ping scan takes up to 4 requests, the down1 scan 2.
        assert_eq!(ping.serve(4, |_| panic!("empty")), Ok(Progress::Idle));
        assert_eq!(down1_rx.drain(2, |_| panic!("empty")), Ok(Progress::Idle));
        publish(&mut ping_tx, &mut ping_bell, 1);
        assert!(doorbell.is_pending());

        let (mut pings, mut down1_got) = (Vec::new(), Vec::new());
        let mut rounds = 0;
        while doorbell.is_pending() {
            rounds += 1;
            assert!(rounds <= 5, "the doorbell keeps ringing");
            doorbell.ack_and_signal();
            // Round 1: five down1 messages arrive during the ping scan. The down1 budget of 2
            // leaves `More` in rounds 1 and 2, and in round 2 only the self-kick brings the
            // thread back.
            let more_ping = ping.serve(4, |request| {
                pings.push(request[0]);
                if request[0] == 1 {
                    for v in [9, 10, 11, 12, 13] {
                        publish(&mut down1_tx, &mut down1_bell, v);
                    }
                }
                request
            });
            // Round 3: the ping reader is armed again when a request arrives during the
            // down1 scan, and no scan returns `More`. Only the force left set by Linux
            // brings the thread back for it.
            let more_down1 = down1_rx.drain(2, |v| {
                down1_got.push(v[0]);
                if v[0] == 13 {
                    publish(&mut ping_tx, &mut ping_bell, 3);
                }
            });
            assert!(more_ping.is_ok() && more_down1.is_ok());
            if more_ping == Ok(Progress::More) || more_down1 == Ok(Progress::More) {
                doorbell.raise();
            }
        }
        // Everything was served, both readers are armed again, and no force is left.
        assert_eq!(rounds, 4);
        assert_eq!(pings, [1, 3]);
        assert_eq!(down1_got, [9, 10, 11, 12, 13]);
        assert_eq!(reply_rx.recv(), Ok(Some([1; 4])));
        assert_eq!(reply_rx.recv(), Ok(Some([3; 4])));
        assert_eq!(reply_rx.recv(), Ok(None));
        assert_eq!((requests.waiting() & 1, down1.waiting() & 1), (1, 1));
        assert_eq!(ping_tx.free(), DEPTH);
        assert_eq!(down1_tx.free(), DEPTH);
    }

    #[test]
    fn server_replies_in_order_and_rearms() {
        ready();
        let mut down = Memory::new();
        let mut up = Memory::new();
        let mut server = crate::Server::new(up.tx(Poll), down.irq_rx());
        let mut replies = up.rx(Poll);
        assert_eq!(server.serve(1, |_| panic!("empty")), Ok(Progress::Idle));
        down.linux_tx().push_slice(&[[1; 4], [2; 4]]);
        assert_eq!(server.serve(0, |v| [v[0] + 10; 4]), Ok(Progress::More));
        assert_eq!(server.serve(2, |v| [v[0] + 10; 4]), Ok(Progress::Idle));
        assert_eq!(replies.recv(), Ok(Some([11; 4])));
        assert_eq!(replies.recv(), Ok(Some([12; 4])));
        assert_eq!(down.waiting() & 1, 1);
    }

    /// The reply fails on a changed session while the window still reads Ready. The request
    /// was consumed without a reply, so the server refuses every later serve.
    #[test]
    fn a_failed_reply_ends_the_server() {
        ready();
        let mut down = Memory::new();
        let mut up = Memory::new();
        let mut server = crate::Server::new(up.irq_tx(), down.irq_rx());
        let mut requests = down.linux_tx();
        requests.push_slice(&[[1; 4], [2; 4]]);
        let generation = LINK_START as usize + link::SHM_GENERATION;
        let failed = server.serve(1, |v| {
            fake::set(generation, 4);
            v
        });
        assert_eq!(failed, Err(Error::LinkLost));
        fake::set(generation, 2);
        assert_eq!(
            server.serve(1, |_| panic!("served after a failed reply")),
            Err(Error::ReplyFailed)
        );
        assert_eq!(requests.free(), DEPTH - 1);
    }

    /// A session lost at a reply's wake ends the batch: nothing is pulsed, the call returns
    /// `LinkLost`, and no further request is taken, whatever the budget or the request ring's
    /// notification.
    #[test]
    fn a_session_lost_at_a_reply_wake_ends_the_batch() {
        for (channel, budget, irq_rx) in [false, true]
            .into_iter()
            .flat_map(|c| [1, 2].map(move |b| (c, b)))
            .flat_map(|(c, b)| [false, true].map(move |r| (c, b, r)))
        {
            let case = std::format!("channel {channel} budget {budget} irq_rx {irq_rx}");
            ready();
            let mut down = Memory::new();
            let mut up = Memory::new();
            up.set_waiting(1);
            let mut requests = down.linux_tx();
            requests.push_slice(&[[1; 4], [2; 4]]);
            let calls = core::cell::Cell::new(0);
            let lose = |v| {
                calls.set(calls.get() + 1);
                fake::set_after_reads(STATUS, 1, link::SHM_WINDOW_LOST);
                v
            };
            let late = |_| -> Word { panic!("{case}: served after the loss") };
            macro_rules! run {
                ($rx:expr) => {
                    if channel {
                        let mut channel = crate::generated::channel(up.irq_tx(), $rx);
                        fake::take();
                        (channel.respond(budget, lose), channel.respond(budget, late))
                    } else {
                        let mut server = crate::Server::new(up.irq_tx(), $rx);
                        fake::take();
                        (server.serve(budget, lose), server.serve(budget, late))
                    }
                };
            }
            let (first, second) = if irq_rx {
                run!(down.irq_rx())
            } else {
                run!(down.rx(Poll))
            };
            assert_eq!(first, Err(Error::LinkLost), "{case}");
            let next = if channel {
                Error::LinkLost
            } else {
                Error::ReplyFailed
            };
            assert_eq!(second, Err(next), "{case}");
            assert_eq!(calls.get(), 1, "{case}");
            assert_eq!(writes(), [], "{case}: pulsed");
            assert_eq!(requests.free(), DEPTH - 1, "{case}: requests taken");
            // The reply was published before the wake; read it back with the window restored.
            fake::set(STATUS, link::SHM_READY);
            let mut replies = up.rx(Poll);
            assert_eq!(replies.recv(), Ok(Some([1; 4])), "{case}");
            assert_eq!(replies.recv(), Ok(None), "{case}");
        }
    }

    #[test]
    #[should_panic(expected = "an RPC reply ring must reject when full")]
    fn a_server_refuses_an_overwrite_reply_ring() {
        ready();
        let mut down = Memory::new();
        let mut up = Memory::new();
        let _ = crate::Server::new(up.irq_tx_with(Overflow::Overwrite), down.irq_rx());
    }

    #[test]
    fn full_poll_reply_ring_rearms_rpc_requests() {
        ready();
        let mut down = Memory::new();
        let mut up = Memory::new();
        let tx = up.tx(Poll);
        let mut server = crate::Server::new(tx, down.irq_rx());
        let mut requests = down.linux_tx();
        let mut replies = up.rx(Poll);
        for value in 0..DEPTH {
            requests.push(&[value; 4]).unwrap();
        }
        assert_eq!(server.serve(DEPTH, |v| v), Ok(Progress::More));
        assert_eq!(server.serve(1, |_| unreachable!()), Ok(Progress::Idle));
        assert_eq!(replies.recv(), Ok(Some([0; 4])));

        requests.push(&[DEPTH; 4]).unwrap();
        assert_eq!(down.waiting() & 1, 1);
        assert_eq!(server.serve(1, |v| v), Ok(Progress::More));
    }

    #[test]
    fn a_full_reply_ring_keeps_requests_queued() {
        ready();
        let mut down = Memory::new();
        let mut up = Memory::new();
        down.linux_tx().push_slice(&[[1; 4], [2; 4]]);
        let mut tx = up.tx(Poll);
        tx.send_slice(&[[0; 4]; DEPTH as usize]).unwrap();
        let mut server = crate::Server::new(tx, down.irq_rx());
        assert_eq!(
            server.serve(2, |_| panic!("no reservation")),
            Ok(Progress::Idle)
        );

        let mut replies = up.rx(Poll);
        assert_eq!(replies.recv(), Ok(Some([0; 4])));
        assert_eq!(
            server.serve(2, |v| {
                assert_eq!(v, [1; 4]);
                v
            }),
            Ok(Progress::More)
        );
        assert_eq!(
            server.serve(2, |_| panic!("only one slot freed")),
            Ok(Progress::Idle)
        );
        for _ in 1..DEPTH {
            assert_eq!(replies.recv(), Ok(Some([0; 4])));
        }
        assert_eq!(replies.recv(), Ok(Some([1; 4])));
        assert_eq!(server.serve(2, |v| v), Ok(Progress::Idle));
        assert_eq!(replies.recv(), Ok(Some([2; 4])));
    }

    #[test]
    fn a_poll_reader_is_never_armed() {
        ready();
        let mut memory = Memory::new();
        let mut rx = memory.rx(Poll);
        let mut linux = memory.linux_tx();
        assert_eq!(rx.drain(1, |_| panic!("empty")), Ok(Progress::Idle));
        linux.push_slice(&[[1; 4], [2; 4], [3; 4]]);
        let mut got = Vec::new();
        assert_eq!(rx.drain(2, |v| got.push(v[0])), Ok(Progress::More));
        assert_eq!(rx.drain(0, |v| got.push(v[0])), Ok(Progress::More));
        assert_eq!(rx.drain(2, |v| got.push(v[0])), Ok(Progress::Idle));
        assert_eq!(got, [1, 2, 3]);
        assert_eq!(rx.recv(), Ok(None));
        assert_eq!(memory.waiting(), 0);
        assert_eq!(fake::take(), []);
    }
}
