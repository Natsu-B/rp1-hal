extern crate std;

use super::*;
use crate::dma::tests::Fake;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::Wake,
};

#[derive(Default)]
struct Count(AtomicUsize);

impl Wake for Count {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// Serializes tests that borrow the proc0 slot, which refuses contention.
pub(in crate::dma) fn slot() -> MutexGuard<'static, ()> {
    static SLOT: Mutex<()> = Mutex::new(());
    SLOT.lock().unwrap_or_else(PoisonError::into_inner)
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
        self.channel(n)
            .arm(Phase::Payload, &mut Some(Waker::from(count.clone())))
            .unwrap();
        count
    }

    fn irq(&mut self) -> u16 {
        dispatch_pending(self.io.read(BASE + common::INTSTATUS) as u8, |n| {
            let delivery =
                self.dispatch.channels[n as usize].fire(&mut self.io, channel_base(n))?;
            if let Some(waker) = delivery.waker {
                waker.wake();
            }
            delivery.phase
        })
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
        start_block::<0>(&mut io, n, &mut state, source, destination, 32),
        Err(Error::Recovering)
    );
    assert_eq!(io.read(BASE + common::INTSTATUS), 0);
    assert_eq!(Irq::<0>::status(n), 0);

    io.refuse_ack = false;
    start_block::<0>(&mut io, n, &mut state, source, destination, 32).unwrap();
    assert_eq!(
        io.read(c + ch::INTSIGNAL_ENA) & int::TERMINAL,
        int::TERMINAL
    );
    io.stop(n, int::DMA_TFR_DONE);
    assert_eq!(observe::<0>(&mut io, n, &mut state, &mut 0), Some(Ok(())));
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
    start_block::<0>(&mut io, n, &mut state, source, destination, 32).unwrap();
    assert_eq!(
        io.read(c + ch::INTSIGNAL_ENA) & int::TERMINAL,
        int::TERMINAL
    );
    assert_eq!(io.dropped_writes, 0);

    io.regs.insert(c + ch::INTSTATUS, int::SRC_DEC_ERR);
    let fault = Irq::<0>::channel(n, |channel| channel.fire(&mut io, c))
        .unwrap()
        .unwrap();
    assert!(fault.changed);
    assert_eq!(io.read(BASE + common::INTSTATUS), 0);
    assert_eq!(
        observe::<0>(&mut io, n, &mut state, &mut saved),
        Some(Err(Error::Bus(int::SRC_DEC_ERR)))
    );
    assert_eq!(state, State::Active);
    assert_eq!(saved, 0);

    assert_eq!(
        request_stop::<0>(&mut io, n, &mut state, Error::Cancelled, &mut saved),
        Err(Error::Bus(int::SRC_DEC_ERR))
    );
    assert_eq!(state, State::Stopping);
    assert_eq!(io.dropped_writes, 0);
    assert_eq!(
        io.read(c + ch::INTSIGNAL_ENA) & int::TERMINAL,
        int::TERMINAL
    );

    io.stop(n, int::CH_DISABLED);
    let stopped = Irq::<0>::channel(n, |channel| channel.fire(&mut io, c))
        .unwrap()
        .unwrap();
    assert!(stopped.changed);
    assert!(stopped.phase.is_none());

    io.refuse_ack = true;
    io.regs.insert(c + ch::INTSTATUS, int::CH_DISABLED);
    let fault_and_disable = int::SRC_DEC_ERR | int::CH_DISABLED;
    assert_eq!(
        observe::<0>(&mut io, n, &mut state, &mut saved),
        Some(Err(Error::Bus(fault_and_disable)))
    );
    assert_eq!(state, State::Stopping);
    io.refuse_ack = false;
    assert_eq!(
        observe::<0>(&mut io, n, &mut state, &mut saved),
        Some(Err(Error::Bus(fault_and_disable)))
    );
    assert_eq!(state, State::Idle);
    assert_eq!(saved, fault_and_disable);
    assert_eq!(Irq::<0>::status(n), 0);

    start_block::<0>(&mut io, n, &mut state, source, destination, 32).unwrap();
    io.stop(n, int::CH_ABORTED);
    Irq::<0>::channel(n, |channel| channel.fire(&mut io, c))
        .unwrap()
        .unwrap();
    assert_eq!(
        observe::<0>(&mut io, n, &mut state, &mut saved),
        Some(Err(Error::Aborted))
    );
    assert_eq!(state, State::Aborted);
    assert_eq!(Irq::<0>::status(n), int::CH_ABORTED);
}

#[test]
fn idle_delivery_deasserts_and_late_arm_is_ready() {
    let n = 2;
    let mut f = Fixture::new(&[n]);
    f.io.stop(n, int::DMA_TFR_DONE);
    assert_eq!(f.irq(), 1 << n);
    assert_eq!(f.io.read(BASE + common::INTSTATUS), 0);
    assert_eq!(f.irq(), 0);
    assert!(matches!(f.channel(n).notice, Notice::Latched));
    let waker = f.arm(n);
    assert!(matches!(f.channel(n).notice, Notice::Fired));
    assert_eq!(waker.0.load(Ordering::Relaxed), 0);
    assert_eq!(f.channel(n).status, int::DMA_TFR_DONE);
    assert!(f.channel(n).disarm(Phase::Payload).is_none());
    assert!(matches!(f.channel(n).notice, Notice::Latched));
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
    assert_eq!(waker.0.load(Ordering::Relaxed), 1);
    assert_eq!(f.channel(2).status, int::DMA_TFR_DONE);
}

#[test]
fn only_the_deadline_and_a_retained_notification_probe_the_device() {
    for _ in 0..10 {
        assert_eq!(
            notice_probe(false, || false, || panic!("spurious SEV")),
            None::<()>
        );
    }
    for (final_probe, progress) in [(true, false), (false, true), (true, true)] {
        assert_eq!(
            notice_probe(final_probe, || progress, || Some(42)),
            Some(42)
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
            || false,
            || observe::<POLLING>(&mut f.io, 0, &mut state, &mut status)
        ),
        Some(Ok(()))
    );
    assert_eq!(state, State::Idle);
    assert_eq!(status, int::DMA_TFR_DONE);
    assert_eq!(f.irq(), 0);
    assert_eq!(waker.0.load(Ordering::Relaxed), 0);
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
    assert_eq!(a.0.load(Ordering::Relaxed), 1);
    assert_eq!(b.0.load(Ordering::Relaxed), 1);
    assert_eq!(other.0.load(Ordering::Relaxed), 0);
    assert_eq!(
        f.io.read(channel_base(3) + ch::INTSIGNAL_ENA) & int::TERMINAL,
        int::TERMINAL
    );

    f.io.stop(3, int::DMA_TFR_DONE);
    assert_eq!(f.irq(), 1 << 3);
    assert_eq!(other.0.load(Ordering::Relaxed), 1);
    assert_eq!(f.channel(0).status, int::SRC_DEC_ERR);
}

#[test]
fn timeout_and_rearm_only_change_software_state() {
    let n = 3;
    let mut f = Fixture::new(&[n]);
    let writes = f.io.writes.len();
    let first = f.arm(n);
    for _ in 0..100 {
        assert!(matches!(
            f.channel(n).disarm(Phase::Payload),
            Some(Notice::Armed(_))
        ));
        f.arm(n);
    }
    assert_eq!(f.io.writes.len(), writes);
    assert_eq!(f.io.dropped_writes, 0);
    f.channel(n).disarm(Phase::Payload);
    let last = f.arm(n);
    f.io.stop(n, int::DMA_TFR_DONE);
    assert_eq!(f.irq(), 1 << n);
    assert_eq!(first.0.load(Ordering::Relaxed), 0);
    assert_eq!(last.0.load(Ordering::Relaxed), 1);
}

#[test]
fn disable_delivery_is_latched_and_request_ack_is_a_distinct_phase() {
    let n = 6;
    let mut f = Fixture::new(&[n]);
    f.io.write(BASE + common::CHEN, 1 << (n + 8));
    assert_eq!(f.irq(), 1 << n);
    assert_eq!(f.io.read(BASE + common::INTSTATUS), 0);
    assert_eq!(f.channel(n).status, int::CH_DISABLED);
    assert!(
        f.dispatch.channels[n as usize]
            .acknowledge(&mut f.io, channel_base(n), int::CH_DISABLED)
            .is_some()
    );
    f.channel(n).phase = Phase::RequestAck;
    f.io.write(channel_base(n) + ch::INTSIGNAL_ENA, int::TERMINAL);
    f.io.stop(n, int::DMA_TFR_DONE);
    assert_eq!(f.irq(), 1 << (n + 8));
    assert!(f.channel(n).disarm(Phase::Payload).is_none());
    assert!(matches!(f.channel(n).notice, Notice::Latched));
}
