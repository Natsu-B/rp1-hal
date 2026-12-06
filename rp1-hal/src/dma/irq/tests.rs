extern crate std;

use super::*;
use crate::dma::tests::Fake;
use core::{
    cell::Cell,
    future::Future,
    mem::ManuallyDrop,
    pin::pin,
    sync::atomic::{AtomicUsize, Ordering},
};
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::Wake,
};

#[derive(Default)]
pub(in crate::dma) struct Count(AtomicUsize);

impl Count {
    fn get(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

impl Wake for Count {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// Serializes tests that borrow the proc0 slot, which refuses contention, and clears it.
pub(in crate::dma) fn slot() -> MutexGuard<'static, ()> {
    static SLOT: Mutex<()> = Mutex::new(());
    let guard = SLOT.lock().unwrap_or_else(PoisonError::into_inner);
    let _previous = Line::<Irq<0>>::with(|state| core::mem::replace(state, Dispatch::new()));
    guard
}

std::thread_local! {
    static ADMITTED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn admitted() -> bool {
    ADMITTED.get()
}

/// Stands in for an unmasked thread with IRQ40 enabled, which only the target can check.
pub(in crate::dma) fn admit<R>(f: impl FnOnce() -> R) -> R {
    ADMITTED.set(true);
    let result = f();
    ADMITTED.set(false);
    result
}

fn held() -> Fake {
    let mut io = Fake::default();
    io.stuck = true;
    io
}

struct Fixture {
    io: Fake,
    dispatch: Dispatch,
}

impl Fixture {
    fn new(channels: &[u8]) -> Self {
        let mut io = held();
        for &n in channels {
            io.write(channel_base(n) + ch::INTSIGNAL_ENA, int::TERMINAL);
            let bit = 1 << n;
            io.write(BASE + common::CHEN, bit | (bit << 8));
        }
        Self {
            io,
            dispatch: Dispatch::new(),
        }
    }

    fn channel(&mut self, n: u8) -> &mut Completion {
        &mut self.dispatch.channels[usize::from(n)]
    }

    fn arm(&mut self, n: u8) -> Arc<Count> {
        let count = Arc::new(Count::default());
        self.channel(n).waker = Some(Waker::from(count.clone()));
        count
    }

    fn irq(&mut self) -> u16 {
        let mut fired = 0;
        dispatch_pending(
            self.io.read(BASE + common::INTSTATUS) as u8,
            |n, pending| {
                let delivery = self.dispatch.fire(&mut self.io, n, pending)?;
                if let Some(waker) = delivery.waker {
                    waker.wake();
                }
                fired |= fired_bit(n, delivery.phase?);
                Some(())
            },
        );
        fired
    }
}

#[test]
fn arming_after_enable_cannot_raise_the_line() {
    let mut io = held();
    let n = 0;
    let c = channel_base(n);
    io.write(BASE + common::CHEN, 0x101);
    io.write(c + ch::INTSIGNAL_ENA, int::TERMINAL);
    io.write(c + ch::INTSTATUS_ENA, int::TERMINAL);
    assert_eq!(io.read(c + ch::INTSIGNAL_ENA), ch::INTSIGNAL_RESERVED);
    assert_eq!(io.read(c + ch::INTSTATUS_ENA), 0);
    assert_eq!(io.read(c + ch::INTSTATUS), 0);
    assert_eq!(io.dropped_writes, 2);
    io.stop(n, int::DMA_TFR_DONE);
    assert_eq!(io.read(BASE + common::INTSTATUS), 0);
}

#[test]
fn a_refused_start_leaves_nothing_for_the_isr_to_latch() {
    let _slot = slot();
    let mut io = held();
    let n = 4;
    let c = channel_base(n);
    let mut state = State::Idle;
    let source = BusAddr(BusAddr::SRAM);
    let destination = BusAddr(BusAddr::SRAM + 0x100);
    io.regs.insert(c + ch::INTSTATUS, int::DMA_TFR_DONE);
    io.refuse_ack = true;
    assert_eq!(
        start_block::<Irq<0>>(&mut io, n, &mut state, source, destination, 32),
        Err(Error::Busy)
    );
    assert_eq!(io.read(BASE + common::INTSTATUS), 0);
    assert_eq!(Line::<Irq<0>>::status(n), 0);

    io.refuse_ack = false;
    start_block::<Irq<0>>(&mut io, n, &mut state, source, destination, 32).unwrap();
    assert_eq!(
        io.read(c + ch::INTSIGNAL_ENA) & int::TERMINAL,
        int::TERMINAL
    );
    io.stop(n, int::DMA_TFR_DONE);
    assert_eq!(
        observe::<Irq<0>>(&mut io, n, &mut state, &mut 0),
        Some(Ok(()))
    );
}

#[test]
fn a_start_needs_its_signal_readback_before_chen() {
    let _slot = slot();
    let mut io = held();
    io.ignore_signal = true;
    let n = 1;
    let mut state = State::Idle;
    let source = BusAddr(BusAddr::SRAM);
    let destination = BusAddr(BusAddr::SRAM + 0x100);
    assert_eq!(
        start_block::<Irq<0>>(&mut io, n, &mut state, source, destination, 32),
        Err(Error::Busy)
    );
    assert_eq!(state, State::Idle);
    assert_eq!(io.read(BASE + common::CHEN), 0);
    io.ignore_signal = false;
    start_block::<Irq<0>>(&mut io, n, &mut state, source, destination, 32).unwrap();
    io.stop(n, int::DMA_TFR_DONE);
    assert_eq!(
        observe::<Irq<0>>(&mut io, n, &mut state, &mut 0),
        Some(Ok(()))
    );
}

#[test]
fn start_arms_before_chen_and_retains_fault_until_stop_proof() {
    let _slot = slot();
    let mut io = held();
    io.refuse_stop = true;
    let n = 1;
    let c = channel_base(n);
    let mut state = State::Idle;
    let mut saved = 0;
    let source = BusAddr(BusAddr::SRAM);
    let destination = BusAddr(BusAddr::SRAM + 0x100);
    start_block::<Irq<0>>(&mut io, n, &mut state, source, destination, 32).unwrap();
    assert_eq!(
        io.read(c + ch::INTSIGNAL_ENA) & int::TERMINAL,
        int::TERMINAL
    );
    assert_eq!(io.dropped_writes, 0);

    io.regs.insert(c + ch::INTSTATUS, int::SRC_DEC_ERR);
    let fault = Line::<Irq<0>>::channel(n, |channel| channel.fire(&mut io, c))
        .unwrap()
        .unwrap();
    assert!(fault.changed);
    assert_eq!(io.read(BASE + common::INTSTATUS), 0);
    assert_eq!(
        observe::<Irq<0>>(&mut io, n, &mut state, &mut saved),
        Some(Err(Error::Bus(int::SRC_DEC_ERR)))
    );
    assert_eq!(state, State::Active);
    assert_eq!(saved, 0);

    assert_eq!(
        request_stop::<Irq<0>>(&mut io, n, &mut state, Error::Cancelled, &mut saved),
        Err(Error::Bus(int::SRC_DEC_ERR))
    );
    assert_eq!(state, State::Stopping);
    assert_eq!(io.dropped_writes, 0);
    assert_eq!(
        io.read(c + ch::INTSIGNAL_ENA) & int::TERMINAL,
        int::TERMINAL
    );

    io.stop(n, int::CH_DISABLED);
    let stopped = Line::<Irq<0>>::channel(n, |channel| channel.fire(&mut io, c))
        .unwrap()
        .unwrap();
    assert!(stopped.changed);
    assert!(stopped.phase.is_none());

    io.refuse_ack = true;
    io.regs.insert(c + ch::INTSTATUS, int::CH_DISABLED);
    let fault_and_disable = int::SRC_DEC_ERR | int::CH_DISABLED;
    assert_eq!(
        observe::<Irq<0>>(&mut io, n, &mut state, &mut saved),
        Some(Err(Error::Bus(fault_and_disable)))
    );
    assert_eq!(state, State::Stopping);
    io.refuse_ack = false;
    assert_eq!(
        observe::<Irq<0>>(&mut io, n, &mut state, &mut saved),
        Some(Err(Error::Bus(fault_and_disable)))
    );
    assert_eq!(state, State::Idle);
    assert_eq!(saved, fault_and_disable);
    assert_eq!(Line::<Irq<0>>::status(n), 0);

    start_block::<Irq<0>>(&mut io, n, &mut state, source, destination, 32).unwrap();
    io.stop(n, int::CH_ABORTED);
    Line::<Irq<0>>::channel(n, |channel| channel.fire(&mut io, c))
        .unwrap()
        .unwrap();
    saved = 0;
    assert_eq!(
        observe::<Irq<0>>(&mut io, n, &mut state, &mut saved),
        Some(Err(Error::Quarantined(int::CH_ABORTED)))
    );
    assert_eq!(state, State::Aborted);
    assert_eq!(Line::<Irq<0>>::status(n), int::CH_ABORTED);
}

#[test]
fn delivery_without_a_waiter_deasserts_and_keeps_the_evidence() {
    let n = 2;
    let mut f = Fixture::new(&[n]);
    f.io.stop(n, int::DMA_TFR_DONE);
    assert_eq!(f.irq(), 1 << n);
    assert_eq!(f.io.read(BASE + common::INTSTATUS), 0);
    assert_eq!(f.irq(), 0);
    let waker = f.arm(n);
    assert_eq!(waker.get(), 0);
    assert_eq!(f.channel(n).status, int::DMA_TFR_DONE);
}

#[test]
fn terminal_after_arm_wakes_the_subscriber() {
    let mut f = Fixture::new(&[2]);
    let waker = f.arm(2);
    assert_eq!(f.irq(), 0);
    f.io.stop(2, int::DMA_TFR_DONE);
    assert_eq!(f.irq(), 1 << 2);
    assert_eq!(f.io.read(BASE + common::INTSTATUS), 0);
    assert_eq!(f.irq(), 0);
    assert_eq!(waker.get(), 1);
    assert_eq!(f.channel(2).status, int::DMA_TFR_DONE);
}

#[test]
fn only_the_deadline_and_a_retained_notification_probe_the_device() {
    for _ in 0..10 {
        assert_eq!(
            notice_probe(false, || Ok(false), || panic!("spurious SEV")),
            None::<Result<(), Error>>
        );
    }
    for (final_probe, progress) in [(true, false), (false, true), (true, true)] {
        assert_eq!(
            notice_probe(final_probe, || Ok(progress), || Some(Ok(42))),
            Some(Ok(42))
        );
    }
}

#[test]
fn deadline_observation_can_retire_a_racing_completion() {
    let mut f = Fixture::new(&[0]);
    let waker = f.arm(0);
    f.io.stop(0, int::DMA_TFR_DONE);
    let mut state = State::Active;
    let mut status = 0;
    assert_eq!(
        notice_probe(
            true,
            || Ok(false),
            || observe::<Polled<1>>(&mut f.io, 0, &mut state, &mut status)
        ),
        Some(Ok(()))
    );
    assert_eq!(state, State::Idle);
    assert_eq!(status, int::DMA_TFR_DONE);
    assert_eq!(f.irq(), 0);
    assert_eq!(waker.get(), 0);
}

#[test]
fn simultaneous_delivery_and_fault_handling_are_per_channel() {
    let mut f = Fixture::new(&[0, 3, 7]);
    let a = f.arm(0);
    let b = f.arm(7);
    let other = f.arm(3);
    f.io.regs
        .insert(channel_base(0) + ch::INTSTATUS, int::SRC_DEC_ERR);
    f.io.stop(7, int::DMA_TFR_DONE);
    assert_eq!(f.irq(), 0b1000_0001);
    assert_eq!(f.io.read(BASE + common::INTSTATUS), 0);
    assert_eq!(f.io.read(BASE + common::CHEN) & 1, 1);
    assert_eq!(f.irq(), 0);
    assert_eq!(a.get(), 1);
    assert_eq!(b.get(), 1);
    assert_eq!(other.get(), 0);
    assert_eq!(
        f.io.read(channel_base(3) + ch::INTSIGNAL_ENA) & int::TERMINAL,
        int::TERMINAL
    );

    f.io.stop(3, int::DMA_TFR_DONE);
    assert_eq!(f.irq(), 1 << 3);
    assert_eq!(other.get(), 1);
    assert_eq!(f.channel(0).status, int::SRC_DEC_ERR);
}

#[test]
fn abandoned_awaits_only_change_software_state() {
    let _slot = slot();
    let n = 3;
    let mut io = held();
    let mut state = State::Idle;
    start(&mut io, n, &mut state);
    let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
    let writes = io.writes.len();
    let mut last = Await::new(n);
    for _ in 0..100 {
        assert_eq!(last.poll(|| raw.step(&mut io)), Poll::Pending);
        let abandoned = core::mem::replace(&mut last, Await::new(n));
        let count = abandoned.count.clone();
        drop(abandoned);
        assert!(Line::<Irq<0>>::channel(n, |channel| channel.waker.is_none()).unwrap());
        assert_eq!(count.get(), 0);
    }
    assert_eq!(last.poll(|| raw.step(&mut io)), Poll::Pending);
    assert_eq!(io.writes.len(), writes);
    assert_eq!(io.dropped_writes, 0);
    io.stop(n, int::DMA_TFR_DONE);
    isr(&mut io, n).unwrap();
    assert_eq!(last.wakes(), 1);
    assert_eq!(last.poll(|| raw.step(&mut io)), Poll::Ready(Ok(())));
}

#[test]
fn disable_delivery_is_latched_and_request_ack_is_a_distinct_phase() {
    let n = 6;
    let mut f = Fixture::new(&[n]);
    f.io.write(BASE + common::CHEN, 1 << (n + 8));
    assert_eq!(f.irq(), 1 << n);
    assert_eq!(f.io.read(BASE + common::INTSTATUS), 0);
    assert_eq!(f.channel(n).status, int::CH_DISABLED);
    assert_eq!(
        f.dispatch.channels[n as usize].acknowledge(&mut f.io, channel_base(n), int::CH_DISABLED),
        Ok(int::CH_DISABLED)
    );
    f.channel(n).phase = Phase::RequestAck;
    f.io.write(channel_base(n) + ch::INTSIGNAL_ENA, int::TERMINAL);
    f.io.stop(n, int::DMA_TFR_DONE);
    assert_eq!(f.irq(), 1 << (n + 8));
}

/// One `completed` await driven without an executor. The target-only context checks
/// precede this state machine in the real future.
pub(in crate::dma) struct Await {
    waiter: Waiter<Irq<0>>,
    pub(in crate::dma) count: Arc<Count>,
    pub(in crate::dma) probes: usize,
}

impl Await {
    pub(in crate::dma) fn new(n: u8) -> Self {
        Self {
            waiter: Waiter::new(n),
            count: Arc::default(),
            probes: 0,
        }
    }

    pub(in crate::dma) fn poll(
        &mut self,
        mut probe: impl FnMut() -> Option<Result<(), Error>>,
    ) -> Poll<Result<(), Error>> {
        let waker = Waker::from(self.count.clone());
        let probes = &mut self.probes;
        self.waiter.poll(&Context::from_waker(&waker), &mut || {
            *probes += 1;
            probe()
        })
    }

    pub(in crate::dma) fn wakes(&self) -> usize {
        self.count.get()
    }
}

fn start(io: &mut Fake, n: u8, state: &mut State) {
    let (src, dst) = (BusAddr(BusAddr::SRAM), BusAddr(BusAddr::SRAM + 0x100));
    start_block::<Irq<0>>(io, n, state, src, dst, 32).unwrap();
}

/// Run the ISR for one channel and return what it reports to the fixture hook.
pub(in crate::dma) fn isr(io: &mut Fake, n: u8) -> Option<Phase> {
    let delivery = Line::<Irq<0>>::with(|state| state.fire(io, n, &mut PendingChannels::new(0)))??;
    if let Some(waker) = delivery.waker {
        waker.wake();
    }
    delivery.phase
}

#[test]
fn a_copy_await_completes_on_its_delivery_before_or_after_the_first_poll() {
    let _slot = slot();
    let n = 2;
    for early in [true, false] {
        let mut io = held();
        let mut state = State::Idle;
        let (src, dst) = (BusAddr(BusAddr::SRAM), BusAddr(BusAddr::SRAM + 0x100));
        start_block::<Irq<0>>(&mut io, n, &mut state, src, dst, 32).unwrap();
        let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
        let mut waiting = Await::new(n);
        if early {
            io.stop(n, int::DMA_TFR_DONE);
            isr(&mut io, n).unwrap();
        } else {
            assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
            // A wake from elsewhere must not read the device.
            assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
            assert_eq!(waiting.probes, 0);
            io.stop(n, int::DMA_TFR_DONE);
            isr(&mut io, n).unwrap();
        }
        assert_eq!(waiting.wakes(), usize::from(!early));
        assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Ready(Ok(())));
        assert!(!raw.expects_irq());
    }
}

#[test]
fn an_unproven_stop_stays_pending_until_new_evidence() {
    let _slot = slot();
    let mut io = held();
    io.refuse_stop = true;
    let n = 3;
    let mut state = State::Idle;
    let (src, dst) = (BusAddr(BusAddr::SRAM), BusAddr(BusAddr::SRAM + 0x100));
    start_block::<Irq<0>>(&mut io, n, &mut state, src, dst, 32).unwrap();
    // A rejected mutation must unwind without touching real MMIO.
    let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
    let mut waiting = Await::new(n);
    assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
    io.regs
        .insert(channel_base(n) + ch::INTSTATUS, int::SRC_DEC_ERR);
    isr(&mut io, n).unwrap();
    for _ in 0..1000 {
        assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
    }
    // The same fault latching again changes nothing.
    io.regs
        .insert(channel_base(n) + ch::INTSTATUS, int::SRC_DEC_ERR);
    assert!(isr(&mut io, n).is_none());
    assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
    assert_eq!((waiting.wakes(), waiting.probes), (1, 1));
    drop(waiting);

    // Each new await may look once at what the ISR already holds, and never spins on it.
    let mut waiting = Await::new(n);
    for _ in 0..1000 {
        assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
    }
    assert_eq!((waiting.wakes(), waiting.probes), (0, 1));

    io.stop(n, int::CH_DISABLED);
    assert!(isr(&mut io, n).is_none());
    assert_eq!(waiting.wakes(), 1);
    assert_eq!(
        waiting.poll(|| raw.step(&mut io)),
        Poll::Ready(Err(Error::Bus(int::SRC_DEC_ERR)))
    );
}

#[test]
fn a_dropped_await_is_not_woken_and_a_forgotten_one_is_replaced() {
    let _slot = slot();
    let mut io = held();
    let n = 4;
    let mut state = State::Idle;
    let (src, dst) = (BusAddr(BusAddr::SRAM), BusAddr(BusAddr::SRAM + 0x100));
    start_block::<Irq<0>>(&mut io, n, &mut state, src, dst, 32).unwrap();
    let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
    let mut dropped = Await::new(n);
    assert_eq!(dropped.poll(|| raw.step(&mut io)), Poll::Pending);
    let dropped_count = dropped.count.clone();
    drop(dropped);
    assert!(Line::<Irq<0>>::channel(n, |channel| channel.waker.is_none()).unwrap());
    let mut forgotten = Await::new(n);
    assert_eq!(forgotten.poll(|| raw.step(&mut io)), Poll::Pending);
    let forgotten_count = forgotten.count.clone();
    core::mem::forget(forgotten);

    let mut waiting = Await::new(n);
    assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
    io.stop(n, int::DMA_TFR_DONE);
    isr(&mut io, n).unwrap();
    assert_eq!((dropped_count.get(), forgotten_count.get()), (0, 0));
    assert_eq!(waiting.wakes(), 1);
    assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Ready(Ok(())));
}

#[test]
fn a_stuck_first_w1c_cannot_keep_irq40_asserted() {
    let _slot = slot();
    let mut io = held();
    let (n, peer) = (6, 7);
    let mut state = State::Idle;
    let mut peer_state = State::Idle;
    start(&mut io, n, &mut state);
    start(&mut io, peer, &mut peer_state);
    let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
    let mut peer_raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(peer, &mut peer_state));
    let mut waiting = Await::new(n);
    let mut peer_wait = Await::new(peer);
    assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
    assert_eq!(peer_wait.poll(|| peer_raw.step(&mut io)), Poll::Pending);

    io.refuse_ack = true;
    io.stop(n, int::DMA_TFR_DONE);
    assert_eq!(io.read(BASE + common::INTSTATUS), 1 << n);
    assert!(isr(&mut io, n) == Some(Phase::Payload));
    assert_eq!(
        io.read(BASE + common::INTSTATUS),
        0,
        "IRQ40 would re-enter before thread mode"
    );
    assert_eq!(waiting.wakes(), 1);
    assert_eq!(
        waiting.poll(|| raw.step(&mut io)),
        Poll::Ready(Err(Error::Recovering))
    );
    assert_eq!(*raw.state, State::Active);

    // The failing channel still holds DONE when the other channel completes.
    io.refuse_ack = false;
    io.stop(peer, int::DMA_TFR_DONE);
    assert_eq!(io.read(BASE + common::INTSTATUS), 1 << peer);
    assert!(isr(&mut io, peer) == Some(Phase::Payload));
    assert_eq!(peer_wait.wakes(), 1);
    assert_eq!(
        peer_wait.poll(|| peer_raw.step(&mut io)),
        Poll::Ready(Ok(()))
    );
    assert_eq!(raw.step(&mut io), Some(Ok(())));
}

#[test]
fn an_unmaskable_stuck_channel_disables_irq40_and_notifies_waiters() {
    let _slot = slot();
    for active in [true, false] {
        let mut f = Fixture::new(&[2, 5]);
        let faulted = f.arm(2);
        let other = f.arm(5);
        f.io.refuse_ack = true;
        if active {
            f.io.regs
                .insert(channel_base(2) + ch::INTSTATUS, int::SRC_DEC_ERR);
        } else {
            f.io.ignore_signal = true;
            f.io.stop(2, int::DMA_TFR_DONE);
        }
        assert_eq!(f.irq(), 1 << 2);
        assert_ne!(f.io.read(BASE + common::INTSTATUS), 0);
        assert!(f.dispatch.line_faulted);
        assert_ne!(f.channel(2).status, 0);
        assert_eq!((faulted.get(), other.get()), (1, 1));
        Line::<Irq<0>>::with(|state| *state = f.dispatch);
        for n in [2, 5] {
            let mut waiter = Waiter::<Irq<0>>::new(n);
            assert_eq!(
                notice_probe(false, || waiter.progress(), || panic!("IRQ40 disabled")),
                Some(Err::<(), _>(unavailable()))
            );
        }
    }
}

#[test]
fn only_closed_pending_channels_disable_irq40_even_with_successful_signal_readback() {
    let _slot = slot();
    for peer_ready in [false, true] {
        let (closed, peer, blocked) = (2, 7, 5);
        let c = channel_base(closed);
        let mut f = Fixture::new(&[closed, peer, blocked]);
        let first = f.arm(closed);
        let other = f.arm(peer);
        let remaining = f.arm(blocked);
        f.io.ungated_pending = true;
        f.io.refuse_ack = true;
        f.io.stop(closed, int::DMA_TFR_DONE);
        assert_eq!(f.irq(), 1 << closed);
        assert_eq!(f.io.read(c + ch::INTSIGNAL_ENA) & int::TERMINAL, 0);
        assert_eq!(f.io.read(BASE + common::INTSTATUS), 1 << closed);
        assert!(!f.dispatch.line_faulted);
        assert_eq!(first.get(), 1);
        let evidence = f.channel(closed).evidence;

        // An ISR entry shared with an open peer still delivers that peer.
        if peer_ready {
            let before = f.io.writes.len();
            f.io.refuse_ack = false;
            f.io.stop(peer, int::DMA_TFR_DONE);
            assert_eq!(
                f.io.read(BASE + common::INTSTATUS),
                (1 << closed) | (1 << peer)
            );
            assert_eq!(f.irq(), 1 << peer);
            assert!(!f.dispatch.line_faulted);
            assert_eq!((other.get(), remaining.get()), (1, 0));
            assert_eq!(
                &f.io.writes[before..],
                &[(channel_base(peer) + ch::INTCLEAR, int::DMA_TFR_DONE)]
            );
        }
        let before = f.io.writes.len();

        assert_eq!(f.io.read(BASE + common::INTSTATUS), 1 << closed);
        let retry = f.arm(closed);
        assert_eq!(f.irq(), 0);
        assert!(f.dispatch.line_faulted);
        assert_eq!((retry.get(), remaining.get()), (1, 1));
        assert_eq!(f.channel(closed).evidence, evidence);
        assert_eq!(f.channel(closed).status, int::DMA_TFR_DONE);
        assert_eq!(f.io.read(BASE + common::INTSTATUS), 1 << closed);
        assert!(f.io.writes[before..].is_empty());

        Line::<Irq<0>>::with(|state| *state = f.dispatch);
        assert_eq!(
            Waiter::<Irq<0>>::new(blocked).progress(),
            Err(unavailable())
        );
    }
}

#[test]
fn closed_pending_with_a_suspended_peer_cannot_reenter_irq40() {
    let mut outcomes = std::vec::Vec::new();
    for (closed, peer) in [(2, 7), (7, 2)] {
        for ungated in [false, true] {
            let mut f = Fixture::new(&[closed, peer]);
            let peer_waker = f.arm(peer);
            f.io.ungated_pending = ungated;
            f.io.refuse_ack = true;
            f.io.stop(closed, int::DMA_TFR_DONE);
            assert_eq!(f.irq(), 1 << closed);
            assert!(!f.dispatch.line_faulted);
            assert!(f.channel(closed).signal_closed);

            f.io.regs
                .insert(channel_base(peer) + ch::INTSTATUS, int::CH_SUSPENDED);
            let expected_pending = if ungated {
                (1 << closed) | (1 << peer)
            } else {
                0
            };
            assert_eq!(f.io.read(BASE + common::INTSTATUS), expected_pending);
            assert_eq!(f.irq(), 0);
            outcomes.push((closed, ungated, f.dispatch.line_faulted, peer_waker.get()));
            assert_eq!(f.channel(peer).status, 0);
        }
    }
    assert_eq!(
        outcomes,
        [
            (2, false, false, 0),
            (2, true, true, 1),
            (7, false, false, 0),
            (7, true, true, 1)
        ]
    );
}

#[test]
fn irq_wait_admission_probes_a_completion_at_the_deadline() {
    use crate::test_mmio::{Trace, record, set};
    use crate::timer::Instant;

    let _slot = slot();
    let n = 2;
    let mut io = held();
    let mut state = State::Idle;
    start(&mut io, n, &mut state);
    let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
    let end = Deadline::at(Instant::from_ticks(10));

    assert!(raw.probe_before_irq_wait(&mut io, end).is_none());
    io.stop(n, int::DMA_TFR_DONE);
    isr(&mut io, n).unwrap();
    assert_eq!(io.read(channel_base(n) + ch::INTSTATUS), 0);
    assert_eq!(Line::<Irq<0>>::status(n), int::DMA_TFR_DONE);
    record(Trace::default(), || {
        set(crate::TIMER_RAWL, end.instant().ticks() as u32);
        let no_alarm = |_: &mut dyn FnMut(bool) -> Option<Result<(), Error>>| {
            panic!("an elapsed or invalid deadline must not arm the timer")
        };
        let invalid = Deadline::at(Instant::from_ticks(u64::MAX));
        assert_eq!(
            admit(|| Line::<Irq<0>>::wait_checked(
                n,
                invalid,
                &mut || panic!("invalid horizon"),
                no_alarm
            )),
            Err(timer::Error::InvalidDeadline.into())
        );
        let mut probes = 0;
        assert_eq!(
            admit(|| Line::<Irq<0>>::wait_checked(
                n,
                end,
                &mut || {
                    probes += 1;
                    raw.step(&mut io)
                },
                no_alarm
            )),
            Ok(())
        );
        assert_eq!(probes, 1);
        assert_eq!(
            admit(|| Line::<Irq<0>>::wait_checked(n, end, &mut || None, no_alarm)),
            Err(Error::Timeout)
        );
    });
    assert_eq!(*raw.state, State::Idle);
}

#[test]
fn a_failed_acknowledge_is_rechecked_and_never_left_pending() {
    let _slot = slot();
    let n = 6;
    let c = channel_base(n);
    for late in [0, int::CH_DISABLED] {
        let mut io = held();
        let mut state = State::Idle;
        start(&mut io, n, &mut state);
        let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
        let mut waiting = Await::new(n);
        assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
        io.stop(n, int::DMA_TFR_DONE);
        isr(&mut io, n).unwrap();
        io.refuse_ack = true;
        io.regs.insert(c + ch::INTSTATUS, int::DMA_TFR_DONE | late);
        let (before, probes) = (io.writes.len(), waiting.probes);
        assert_eq!(
            waiting.poll(|| raw.step(&mut io)),
            Poll::Ready(Err(Error::Recovering))
        );
        assert_eq!(waiting.probes, probes + 1);
        // A stuck level must not re-enter the ISR while the thread decides.
        assert_eq!(io.read(BASE + common::INTSTATUS), 0);
        let clears = io.writes[before..]
            .iter()
            .filter(|write| write.0 == c + ch::INTCLEAR)
            .count();
        assert!((1..=2 * usize::from(RECHECKS)).contains(&clears));
        assert_eq!(*raw.state, State::Active);
        drop(waiting);

        io.refuse_ack = false;
        assert!(!raw.expects_irq());
        assert_eq!(raw.step(&mut io), Some(Ok(())));
    }
}

#[test]
fn a_clear_that_takes_effect_during_the_recheck_completes_the_await() {
    let _slot = slot();
    let n = 6;
    let c = channel_base(n);
    let mut io = held();
    let mut state = State::Idle;
    start(&mut io, n, &mut state);
    let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
    let mut waiting = Await::new(n);
    assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
    io.stop(n, int::DMA_TFR_DONE);
    isr(&mut io, n).unwrap();
    io.regs.insert(c + ch::INTSTATUS, int::DMA_TFR_DONE);
    io.refused_acks = 5;
    assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Ready(Ok(())));
    assert_eq!(io.refused_acks, 0);
}

#[test]
fn a_final_status_with_the_channel_still_enabled_is_not_left_pending() {
    let _slot = slot();
    let n = 6;
    let mut io = held();
    let mut state = State::Idle;
    start(&mut io, n, &mut state);
    let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
    let mut waiting = Await::new(n);
    assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
    io.regs
        .insert(channel_base(n) + ch::INTSTATUS, int::DMA_TFR_DONE);
    isr(&mut io, n).unwrap();
    assert_eq!(
        waiting.poll(|| raw.step(&mut io)),
        Poll::Ready(Err(Error::Recovering))
    );
    drop(waiting);
    io.stop(n, 0);
    assert_eq!(raw.step(&mut io), Some(Ok(())));
}

#[test]
fn a_forgotten_await_is_not_woken_by_the_next_transfer() {
    let _slot = slot();
    let n = 7;
    let mut io = held();
    let mut state = State::Idle;
    start(&mut io, n, &mut state);
    let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
    let mut waiting = Await::new(n);
    assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
    let count = waiting.count.clone();
    core::mem::forget(waiting);
    io.stop(n, int::DMA_TFR_DONE);
    assert_eq!(raw.poll(&mut io), Some(Ok(())));
    start(&mut io, n, &mut state);
    io.stop(n, int::DMA_TFR_DONE);
    isr(&mut io, n).unwrap();
    assert_eq!(count.get(), 0);
    assert_eq!(
        observe::<Irq<0>>(&mut io, n, &mut state, &mut 0),
        Some(Ok(()))
    );
}

#[test]
fn the_public_await_uses_its_own_channel_and_stop_proof() {
    use crate::test_mmio::{Trace, record};
    let _slot = slot();
    let n = 2;
    let mut io = held();
    let mut state = State::Idle;
    start(&mut io, n, &mut state);
    let count = Arc::new(Count::default());
    let waker = Waker::from(count.clone());
    let mut cx = Context::from_waker(&waker);
    let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
    let mut trace = Trace::default();
    trace.registers.insert(BASE + common::CHEN, 1 << n);
    record(trace, || {
        let mut future = pin!(raw.completed());
        // A masked or handler context is refused before the device is touched.
        assert!(matches!(
            future.as_mut().poll(&mut cx),
            Poll::Ready(Err(Error::Wait(_)))
        ));
    });
    // Not even when the ISR already holds a final status.
    Line::<Irq<0>>::channel(n, |channel| channel.status = int::DMA_TFR_DONE);
    let refused = record(Trace::default(), || {
        let mut future = pin!(raw.completed());
        assert!(matches!(
            future.as_mut().poll(&mut cx),
            Poll::Ready(Err(Error::Wait(_)))
        ));
    });
    assert_eq!(refused.writes, []);
    Line::<Irq<0>>::channel(n, |channel| channel.status = 0);
    let mut trace = Trace::default();
    trace.registers.insert(BASE + common::CHEN, 1 << n);
    record(trace, || {
        admit(|| {
            let mut future = pin!(raw.completed());
            assert!(future.as_mut().poll(&mut cx).is_pending());
            io.stop(n, int::DMA_TFR_DONE);
            isr(&mut io, n).unwrap();
            assert_eq!(count.get(), 1);
            crate::write(BASE + common::CHEN, 0);
            assert_eq!(future.as_mut().poll(&mut cx), Poll::Ready(Ok(())));
        });
    });
    assert_eq!(*raw.state, State::Idle);
}

#[test]
fn a_late_abort_is_awaited_as_quarantined() {
    let _slot = slot();
    let n = 3;
    for fault in [0, int::SRC_DEC_ERR] {
        let mut io = held();
        io.refuse_stop = true;
        let mut state = State::Idle;
        start(&mut io, n, &mut state);
        let mut raw = ManuallyDrop::new(RawTransfer::<Irq<0>>::new(n, &mut state));
        if fault == 0 {
            assert_eq!(raw.stop(&mut io, Error::Cancelled), Err(Error::Recovering));
        } else {
            io.regs.insert(channel_base(n) + ch::INTSTATUS, fault);
            isr(&mut io, n).unwrap();
        }
        let mut waiting = Await::new(n);
        assert_eq!(waiting.poll(|| raw.step(&mut io)), Poll::Pending);
        io.stop(n, int::CH_ABORTED);
        isr(&mut io, n);
        let quarantined = Error::Quarantined(fault | int::CH_ABORTED);
        assert_eq!(
            waiting.poll(|| raw.step(&mut io)),
            Poll::Ready(Err(quarantined))
        );
        assert_eq!(raw.step(&mut io), Some(Err(quarantined)));
        Line::<Irq<0>>::channel(n, |channel| channel.status = 0);
    }
}
