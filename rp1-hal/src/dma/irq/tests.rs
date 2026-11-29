extern crate std;

use super::*;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::{sync::Arc, task::Wake};

#[derive(Default)]
struct RegistersModel {
    enabled: u32,
    status: [u32; 8],
    signal: [u32; 8],
    status_on_unmask: u32,
}

impl RegistersModel {
    fn terminal(&mut self, channel: u8, status: u32) {
        self.enabled &= !(1 << channel);
        self.status[channel as usize] |= status;
    }

    fn channel(address: usize) -> (usize, usize) {
        let offset = address - channel_base(0);
        (offset / CHANNEL_STRIDE, offset % CHANNEL_STRIDE)
    }
}

impl Registers for RegistersModel {
    fn read(&mut self, address: usize) -> u32 {
        match address - BASE {
            common::INTSTATUS => self
                .status
                .iter()
                .zip(&self.signal)
                .enumerate()
                .fold(0, |bits, (n, (status, signal))| {
                    bits | (u32::from(status & signal != 0) << n)
                }),
            common::CHEN => self.enabled,
            _ => {
                let (n, offset) = Self::channel(address);
                assert_eq!(offset, ch::INTSTATUS);
                self.status[n]
            }
        }
    }

    fn write(&mut self, address: usize, value: u32) {
        match address - BASE {
            common::CFG => assert_eq!(value, common::CFG_DMAC_EN | common::CFG_INT_EN),
            common::COMMON_INTSIGNAL_ENA => assert_eq!(value, 0),
            common::CHEN => {
                let n = (value >> common::CHEN_WE_SHIFT).trailing_zeros() as u8;
                self.terminal(n, int::CH_DISABLED);
            }
            _ => {
                let (n, offset) = Self::channel(address);
                match offset {
                    ch::INTSIGNAL_ENA => {
                        self.signal[n] = value;
                        if value != 0 && self.status_on_unmask != 0 {
                            let status = core::mem::take(&mut self.status_on_unmask);
                            self.terminal(n as u8, status);
                        }
                    }
                    ch::INTCLEAR => {
                        assert_eq!(self.signal[n], 0, "mask before W1C");
                        self.status[n] &= !value;
                    }
                    _ => panic!("unexpected write"),
                }
            }
        }
    }
}

#[derive(Default)]
struct Count(AtomicUsize);

impl Wake for Count {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

struct Fixture {
    io: RegistersModel,
    dispatch: Dispatch,
}

impl Fixture {
    fn new() -> Self {
        Self {
            io: RegistersModel::default(),
            dispatch: Dispatch::new(),
        }
    }

    fn arm(&mut self, n: u8) -> Arc<Count> {
        let count = Arc::new(Count::default());
        self.dispatch
            .arm(
                &mut self.io,
                n,
                Phase::Payload,
                &mut Some(Waker::from(count.clone())),
            )
            .unwrap();
        count
    }

    fn service(&mut self) -> u16 {
        dispatch_pending(self.io.read(BASE + common::INTSTATUS) as u8, |n| {
            let (phase, waker) = self.dispatch.fire(&mut self.io, n)?;
            waker.unwrap().wake();
            Some(phase)
        })
    }
}

#[test]
fn terminal_before_or_during_arm() {
    for phase in 0..2 {
        let mut f = Fixture::new();
        if phase == 0 {
            f.io.terminal(2, int::DMA_TFR_DONE);
        } else if phase == 1 {
            f.io.status_on_unmask = int::DMA_TFR_DONE;
        }
        let waker = f.arm(2);
        assert_eq!(f.service(), 1 << 2);
        // Even a stale NVIC entry leaves the evidence intact.
        assert!(f.dispatch.fire(&mut f.io, 2).is_none());
        assert_eq!(waker.0.load(Ordering::Relaxed), 1);
        assert_eq!(f.io.status[2], int::DMA_TFR_DONE);
        assert_eq!(f.io.signal[2], 0);
    }
}

#[test]
fn terminal_after_arm_wakes_the_subscriber() {
    let mut f = Fixture::new();
    let waker = f.arm(2);
    assert_eq!(f.service(), 0);
    f.io.terminal(2, int::DMA_TFR_DONE);
    assert_eq!(f.service(), 1 << 2);
    assert_eq!(f.service(), 0);
    assert_eq!(waker.0.load(Ordering::Relaxed), 1);
    assert_eq!(f.io.status[2], int::DMA_TFR_DONE);
}

#[test]
fn only_the_deadline_and_a_retained_notification_probe_the_device() {
    let mut active = Some(false);
    for _ in 0..10 {
        assert_eq!(
            notice_probe(
                false,
                &mut active,
                |fired| *fired,
                || panic!("spurious SEV")
            ),
            None::<()>
        );
    }
    assert_eq!(active, Some(false));
    for (final_probe, fired) in [(true, false), (false, true), (true, true)] {
        let mut active = Some(fired);
        assert_eq!(
            notice_probe(final_probe, &mut active, |fired| *fired, || Some(42)),
            Some(42)
        );
        assert!(active.is_none());
    }
}

#[test]
fn deadline_observation_can_retire_a_racing_completion() {
    let mut f = Fixture::new();
    let waker = f.arm(0);
    f.io.terminal(0, int::DMA_TFR_DONE);
    // Model the cancellation of the software registration before the device probe.
    assert!(matches!(f.dispatch.disarm(&mut f.io, 0), Notice::Armed(..)));
    let mut state = State::Active;
    let mut status = 0;
    let mut active = Some(false);
    assert_eq!(
        notice_probe(
            true,
            &mut active,
            |fired| *fired,
            || { observe(&mut f.io, 0, &mut state, &mut status) }
        ),
        Some(Ok(()))
    );
    assert_eq!(state, State::Idle);
    assert_eq!(status, int::DMA_TFR_DONE);
    assert_eq!(f.service(), 0);
    assert_eq!(waker.0.load(Ordering::Relaxed), 0);
}

#[test]
fn simultaneous_channels_never_consume_other_status_or_wakers() {
    let mut f = Fixture::new();
    let a = f.arm(0);
    let b = f.arm(7);
    let other = f.arm(3);
    f.io.terminal(0, int::DMA_TFR_DONE);
    f.io.terminal(7, int::DMA_TFR_DONE);
    f.io.terminal(4, int::DMA_TFR_DONE);
    assert_eq!(f.service(), 0b1000_0001);
    assert_eq!(f.service(), 0);
    assert_eq!(a.0.load(Ordering::Relaxed), 1);
    assert_eq!(b.0.load(Ordering::Relaxed), 1);
    assert_eq!(other.0.load(Ordering::Relaxed), 0);
    assert_eq!(f.io.signal[3], TERMINAL);
    assert_eq!(f.io.status[4], int::DMA_TFR_DONE);

    // Servicing one of two subscriptions cannot mask the other channel.
    let mut f = Fixture::new();
    let first = f.arm(0);
    let second = f.arm(7);
    f.io.terminal(0, int::DMA_TFR_DONE);
    assert_eq!(f.service(), 1);
    assert_eq!(f.io.signal[0], 0);
    assert_eq!(f.io.signal[7], TERMINAL);
    assert_eq!(first.0.load(Ordering::Relaxed), 1);
    assert_eq!(second.0.load(Ordering::Relaxed), 0);
}

#[test]
fn timeout_rearm_delivers_late_completion_only_to_the_new_waiter() {
    let mut f = Fixture::new();
    let first = f.arm(3);
    assert!(matches!(f.dispatch.disarm(&mut f.io, 3), Notice::Armed(..)));
    assert_eq!(f.io.signal[3], 0);
    f.io.terminal(3, int::DMA_TFR_DONE);
    assert_eq!(f.service(), 0);
    let second = f.arm(3);
    assert_eq!(f.service(), 1 << 3);
    assert_eq!(first.0.load(Ordering::Relaxed), 0);
    assert_eq!(second.0.load(Ordering::Relaxed), 1);
}

#[test]
fn fault_and_cancel_after_irq_still_require_the_stop_proof() {
    for (status, outcome, idle) in [
        (int::SRC_DEC_ERR, Err(Error::Bus(int::SRC_DEC_ERR)), true),
        (int::CH_ABORTED, Err(Error::Aborted), false),
        (int::DMA_TFR_DONE, Ok(()), true),
    ] {
        let mut f = Fixture::new();
        let waker = f.arm(6);
        f.io.enabled = 1 << 6;
        f.io.status[6] = status;
        assert_eq!(f.service(), 1 << 6);
        assert!(matches!(f.dispatch.disarm(&mut f.io, 6), Notice::Fired));
        let mut state = State::Active;
        let mut saved = 0;
        if status == int::DMA_TFR_DONE {
            assert_eq!(observe(&mut f.io, 6, &mut state, &mut saved), None);
            assert_eq!(saved, 0);
            f.io.terminal(6, int::DMA_TFR_DONE);
        }
        assert_eq!(
            request_stop(&mut f.io, 6, &mut state, Error::Cancelled, &mut saved),
            outcome
        );
        assert_eq!(state == State::Idle, idle);
        assert_eq!(f.service(), 0);
        assert_eq!(waker.0.load(Ordering::Relaxed), 1);
    }
}
