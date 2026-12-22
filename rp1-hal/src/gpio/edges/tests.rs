extern crate std;

use super::*;
use crate::timer::{Error, WaitAlarm, test_wait};
use rp1_rt::interrupt::Configurable;
use std::{boxed::Box, collections::VecDeque, vec::Vec};

#[derive(Default)]
struct Io {
    reads: VecDeque<(usize, u32)>,
    writes: Vec<(usize, u32)>,
}

impl Registers for Io {
    fn read(&mut self, address: usize) -> u32 {
        let (expected, value) = self.reads.pop_front().expect("unexpected read");
        assert_eq!(address, expected);
        value
    }
    fn write(&mut self, address: usize, value: u32) {
        self.writes.push((address, value));
    }
}

const PIN: u32 = 1 << 23;
const OTHER: u32 = (1 << 22) | (1 << 27); // raw pin and doorbell
const HI: usize = 0x400a_c024;
const LO: usize = HI + 4;

fn registers<const C: u8>() {
    let cell = EdgeCell::<23, C>::new();
    let mut io = Io::default();
    for (core, ipsr) in [(C ^ 1, 16), (C, 0), (C, 17)] {
        assert!(!cell.service(&mut io, core, ipsr));
    }
    assert!(!cell.on_interrupt());
    io.reads.push_back((ints(C), OTHER));
    assert!(!cell.service(&mut io, C, 16));
    let hit = [(ints(C), OTHER | PIN), (HI, 0), (LO, 42), (HI, 0)];
    io.reads.extend(hit);
    assert!(!cell.service(&mut io, C, 16)); // inactive
    assert!(io.writes.is_empty());
    cell.configure(&mut io, Some(Edge::Rising)).unwrap();
    assert_eq!(
        cell.configure(&mut io, Some(Edge::Both)),
        Err(EdgeError::Busy)
    );
    let gate = [
        (CLR + inte(C), PIN),
        (CLR + ctrl(23), 0xff << 20),
        (CLR + intf(C), PIN),
    ];
    let reset = (SET + ctrl(23), IRQRESET);
    assert_eq!(
        core::mem::take(&mut io.writes),
        [
            gate[0],
            gate[1],
            gate[2],
            (SET + ctrl(23), RISE),
            reset,
            (SET + inte(C), PIN)
        ]
    );
    // Force without a selected latch, and a disabled polarity, cannot publish or ack.
    for status in [0, FALL] {
        io.reads.extend(hit);
        io.reads.push_back((ctrl(23) - 4, status));
        assert!(!cell.service(&mut io, C, 16));
    }
    io.reads.extend(hit);
    cell.state
        .try_with(|_| assert!(!cell.service(&mut io, C, 16)))
        .unwrap();
    assert!(io.writes.is_empty());
    // Torn high, both latches, already low and re-pending at the readback. Then the reverse
    // level change. The cause comes from the first status read and the level from the second.
    io.reads.extend([
        (ints(C), OTHER | PIN),
        (HI, 0),
        (LO, u32::MAX),
        (HI, 1),
        (HI, 1),
        (LO, 0),
        (HI, 1),
        (ctrl(23) - 4, RISE | FALL | HIGH),
        (ctrl(23) - 4, RISE | FALL),
    ]);
    assert!(cell.service(&mut io, C, 16));
    assert_eq!(io.writes, [reset]);
    io.reads.extend([
        (ints(C), PIN),
        (HI, 1),
        (LO, 0),
        (HI, 1),
        (ctrl(23) - 4, RISE),
        (ctrl(23) - 4, HIGH),
    ]);
    assert!(cell.service(&mut io, C, 16));
    assert_eq!(io.writes, [reset, reset]);
    let first = cell.pop().unwrap();
    assert_eq!(
        first,
        EdgeEvent {
            at: Instant::from_ticks(1 << 32),
            high: false,
            cause: Edge::Rising,
            missed_at_least: 0
        }
    );
    assert_eq!(cell.probe(), Some(()));
    assert_eq!(
        cell.pop().unwrap(),
        EdgeEvent {
            high: true,
            ..first
        }
    );
    assert_eq!(cell.probe(), None);
    io.writes.clear();
    cell.configure(&mut io, None).unwrap();
    assert_eq!(io.writes, [gate[0], gate[1], gate[2], reset]);
    cell.configure(&mut io, Some(Edge::Both)).unwrap();
    io.reads.extend(hit);
    io.reads
        .extend([(ctrl(23) - 4, RISE | FALL | HIGH), (ctrl(23) - 4, 0)]);
    assert!(cell.service(&mut io, C, 16));
    assert_eq!(cell.pop().unwrap().cause, Edge::Both);
    assert_eq!(cell.probe(), None);
    assert!(io.reads.is_empty());
}

#[test]
fn shared_bank_isolation_and_coherent_snapshots() {
    registers::<0>();
    registers::<1>();
}

#[test]
fn latches_on_either_side_of_start_reset_and_teardown() {
    struct Race {
        status: u32,
        after_reset: u32,
        enabled: bool,
    }
    impl Registers for Race {
        fn write(&mut self, addr: usize, value: u32) {
            match addr {
                a if a == CLR + inte(0) => self.enabled = false,
                a if a == SET + inte(0) => self.enabled = true,
                a if a == SET + ctrl(23) && value == IRQRESET => {
                    self.status = core::mem::take(&mut self.after_reset);
                }
                _ => {}
            }
        }
        fn read(&mut self, addr: usize) -> u32 {
            match addr {
                a if a == ints(0) && self.enabled && self.status & (RISE | FALL) != 0 => PIN,
                a if a == ctrl(23) - 4 => self.status,
                _ => 0,
            }
        }
    }
    let mut io = Race {
        status: RISE,
        after_reset: FALL,
        enabled: true,
    };
    let cell = EdgeCell::<23, 0>::new();
    cell.configure(&mut io, Some(Edge::Both)).unwrap();
    assert!(cell.service(&mut io, 0, 16));
    assert_eq!(cell.pop().unwrap().cause, Edge::Falling);
    // The pin falls between the status read and the reset, which discards the latch, or just
    // after the reset, which latches again. Both report the final low level.
    for (after_reset, again) in [(0, false), (FALL, true)] {
        io.status = RISE | HIGH;
        io.after_reset = after_reset;
        assert!(cell.service(&mut io, 0, 16));
        let event = cell.pop().unwrap();
        assert_eq!((event.cause, event.high), (Edge::Rising, false));
        assert_eq!(cell.service(&mut io, 0, 16), again);
        assert_eq!(cell.pop().is_ok_and(|e| e.cause == Edge::Falling), again);
    }
    for _ in 0..10 {
        io.status = FALL;
        assert!(cell.service(&mut io, 0, 16));
    }
    io.after_reset = RISE;
    cell.configure(&mut io, None).unwrap();
    assert!(!cell.service(&mut io, 0, 16));
    assert!(cell.probe().is_none());
    cell.configure(&mut io, Some(Edge::Falling)).unwrap();
    assert!(!cell.service(&mut io, 0, 16));
    io.status = FALL;
    assert!(cell.service(&mut io, 0, 16));
    assert_eq!(cell.pop().unwrap().missed_at_least, 0);
}

type Cell = EdgeCell<23, 0>;

fn publish(cell: &Cell, tick: u64) {
    cell.state
        .try_with(|s| {
            s.push(Instant::from_ticks(tick), RISE);
            cell.ready.store(true, Ordering::Release);
        })
        .unwrap();
}

#[test]
fn independent_fifos_conserve_observations_across_laps() {
    let cells = [Cell::new(), Cell::new()];
    let mut queues = [VecDeque::new(), VecDeque::new()];
    let mut lost = [0; 2];
    let mut delivered = [0; 2];
    for i in 1..=512u64 {
        for k in 0..2 {
            let cell = &cells[k];
            let q = &mut queues[k];
            let tick = (i << 34) + k as u64;
            publish(cell, tick);
            if q.len() == 8 {
                q.pop_front();
                lost[k] += 1;
            }
            q.push_back(tick);
            if i == 512 || i % [10, 37][k] == 0 {
                let count = if i == 512 { q.len() } else { k + 1 };
                for _ in 0..count {
                    let event = cell.pop().unwrap();
                    assert_eq!(event.at.ticks(), q.pop_front().unwrap());
                    assert_eq!(event.missed_at_least, core::mem::take(&mut lost[k]));
                    delivered[k] += 1 + u64::from(event.missed_at_least);
                }
            }
            assert_eq!(cell.probe().is_some(), !q.is_empty());
            assert_eq!(i, delivered[k] + q.len() as u64 + u64::from(lost[k]));
        }
    }
}

#[test]
fn saturation_contention_and_overwrite_between_probe_and_pop() {
    for extra in 0..=2 {
        let cell = Cell::new();
        for i in 1..=8 {
            publish(&cell, i);
        }
        cell.state
            .try_with(|s| {
                s.lost = u32::MAX - 1;
                assert_eq!(cell.pop(), Err(EdgeError::Busy));
            })
            .unwrap();
        assert!(cell.probe().is_some());
        for i in 0..extra {
            publish(&cell, 9 + i);
        }
        let event = cell.pop().unwrap();
        assert_eq!(event.at.ticks(), 1 + extra);
        assert_eq!(
            event.missed_at_least,
            (u32::MAX - 1).saturating_add(extra as u32)
        );
        assert_eq!(cell.pop().unwrap().missed_at_least, 0);
    }
}

#[test]
fn start_returns_parts_and_drop_or_free_gates_only_this_pin() {
    let cell = Box::leak(Box::new(Cell::new()));
    let bank = unsafe { Bank::<0, Configurable>::new() };
    let pin = unsafe { Pin::new() }.assume();
    let irq = unsafe { PinIrq::new() };
    let err = cell.start(pin, irq, &bank, Edge::Both).err().unwrap();
    assert_eq!(*err.error(), EdgeError::Timer(Error::WrongContext));
    let mut parts = err.into_parts();
    let mut wait =
        unsafe { WaitTimer::__bind(timer::Alarm::<0>::new(), Binding::<_, 26, 0>::new()) };
    let trace = crate::test_mmio::record(Default::default(), || {
        for _ in 0..2 {
            cell.configure(&mut Mmio, Some(Edge::Rising)).unwrap();
            let mut stream = Edges {
                active: Active(cell),
                bank: &bank,
                parts,
            };
            assert_eq!(stream.try_wait(), Ok(Try::WouldBlock));
            publish(cell, 7);
            // On the host both public views refuse thread admission, even with data ready.
            let end = Deadline::at(Instant::from_ticks(10));
            let refused = Err(EdgeError::Timer(Error::WrongContext));
            assert_eq!(stream.polling().wait_until(end), refused);
            assert_eq!(stream.blocking(&mut wait).wait_until(end), refused);
            assert!(matches!(stream.try_wait(), Ok(Try::Ready(_))));
            publish(cell, 8);
            parts = stream.free();
            assert!(cell.probe().is_none());
        }
        cell.configure(&mut Mmio, Some(Edge::Both)).unwrap();
        drop(Edges {
            active: Active(cell),
            bank: &bank,
            parts,
        });
    });
    assert_eq!(trace.registers[&inte(0)], 0);
    assert_eq!(
        trace
            .writes
            .iter()
            .filter(|&&(a, _)| a == CLR + inte(0))
            .count(),
        6
    );
}

#[test]
fn polling_admission_final_probe_and_loss_survive_refusal() {
    let cell = Cell::new();
    let end = Deadline::at(Instant::from_ticks(10));
    for i in 1..=10 {
        publish(&cell, i);
    }
    for error in [Error::WrongContext, Error::Masked, Error::IrqUnavailable] {
        assert_eq!(
            poll(&cell, end, Err(error), || unreachable!()),
            Err(EdgeError::Timer(error))
        );
    }
    for (deadline, error) in [(10, Error::Timeout), (u64::MAX, Error::InvalidDeadline)] {
        assert_eq!(
            poll(
                &cell,
                Deadline::at(Instant::from_ticks(deadline)),
                Ok(()),
                || Instant::from_ticks(10)
            ),
            Err(EdgeError::Timer(error))
        );
    }
    for i in 3..=10 {
        let event = poll(&cell, end, Ok(()), || Instant::from_ticks(0)).unwrap();
        assert_eq!(
            (event.at.ticks(), event.missed_at_least),
            (i, if i == 3 { 2 } else { 0 })
        );
    }
    let mut tick = 8;
    let event = poll(&cell, end, Ok(()), || {
        tick += 1;
        if tick == 10 {
            publish(&cell, 11);
        }
        Instant::from_ticks(tick)
    })
    .unwrap();
    assert_eq!(event.at.ticks(), 11);
    let mut tick = 8;
    assert_eq!(
        poll(&cell, end, Ok(()), || {
            tick += 1;
            Instant::from_ticks(tick)
        }),
        Err(EdgeError::Timer(Error::Timeout))
    );
}

#[test]
fn alarm_probes_retain_until_dequeue_even_across_unrelated_wakes() {
    struct Alarm<'a> {
        cell: &'a Cell,
        when: u8,
        sleeps: u8,
    }
    impl WaitAlarm for Alarm<'_> {
        fn arm(&mut self, _: Deadline) -> Result<(), Error> {
            assert_ne!(self.when, 0);
            if self.when == 1 {
                publish(self.cell, 1);
            }
            Ok(())
        }
        fn elapsed_after_arm(&self, _: Deadline) -> bool {
            if self.when == 2 {
                publish(self.cell, 2);
            }
            false
        }
        fn sleep(&mut self) {
            self.sleeps += 1;
            if self.sleeps == 2 && self.when == 3 {
                publish(self.cell, 3);
            }
        }
        fn deadline_signaled(&self) -> bool {
            self.sleeps == 3
        }
        fn elapsed(&self, _: Deadline) -> bool {
            false
        }
    }
    for when in 0..=5 {
        let cell = Cell::new();
        let mut alarm = Alarm {
            cell: &cell,
            when,
            sleeps: 0,
        };
        if when == 0 {
            publish(&cell, 0);
        }
        let result = test_wait(&mut alarm, Deadline::at(Instant::from_ticks(4)), |last| {
            if last && when == 4 {
                publish(&cell, 4);
            }
            let ready = cell.probe();
            if last && when == 5 {
                publish(&cell, 5);
            }
            ready
        });
        assert_eq!(
            result,
            if when == 5 {
                Err(Error::Timeout)
            } else {
                Ok(())
            }
        );
        assert_eq!(alarm.sleeps, [0, 0, 1, 2, 3, 3][when as usize]);
        assert_eq!(cell.pop().unwrap().at.ticks(), u64::from(when));
    }
}

// Type-check both managed pins and a raw source sharing the generated doorbell bank.
#[test]
fn shared_bank_accepts_multiple_readers_and_a_raw_irq() {
    use rp1_rt::interrupt::SharedDoorbell;
    fn bind(
        bank: &Bank<1, SharedDoorbell>,
        a: Parts<22, 1>,
        b: Parts<23, 1>,
        raw: &mut PinIrq<24, 1>,
    ) {
        static A: EdgeCell<22, 1> = EdgeCell::new();
        static B: EdgeCell<23, 1> = EdgeCell::new();
        let mut left = A.start(a.0, a.1, bank, Edge::Both).unwrap();
        let mut right = B.start(b.0, b.1, bank, Edge::Falling).unwrap();
        raw.clear();
        let _ = (left.try_wait(), right.try_wait());
    }
    let _ = bind;
}
