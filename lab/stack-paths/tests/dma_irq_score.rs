//! The scoring code of the dma-irq-parity firmware, on recorded situations.
#[path = "../../dma-irq-parity/src/score.rs"]
mod score;

use score::{AckWatch, Bench, Ends, Registers, time_ack};
use std::cell::Cell;

const FIFO: u32 = 0x4017_8010;
const ACK: u32 = 0x2000_c400;

fn counts(ends: &Ends) -> [u32; 4] {
    [ends.drain, ends.now, ends.irq, ends.expired]
}

#[test]
fn a_result_at_the_limit_is_expired_whatever_was_delivered() {
    let mut ends = Ends::default();
    // IRQ40 and the alarm arrive together, and the final probe has the result.
    for returned in [105, 106, u64::MAX] {
        assert!(!ends.wait(returned, 105, true, true));
    }
    assert_eq!(counts(&ends), [0, 0, 0, 3]);
    assert!(ends.wait(104, 105, true, true));
    assert_eq!(counts(&ends), [0, 0, 1, 3]);
}

#[test]
fn an_irq_ends_a_wait_only_after_a_first_pending() {
    let mut ends = Ends::default();
    // Delivered before the first probe, or not delivered at all.
    assert!(!ends.wait(104, 105, false, true));
    assert!(!ends.wait(104, 105, true, false));
    assert!(!ends.wait(104, 105, false, false));
    assert_eq!(counts(&ends), [0, 3, 0, 0]);
}

/// Runs one trial: what each IRQ40 reads while the measured interval is open, then later ones.
fn trial(before: u32, inside: &[Registers], after: &[Registers]) -> Option<u32> {
    let watch = AckWatch::new();
    watch.open(before, FIFO, ACK);
    let mut cycles = 100;
    let mut deliver = |channel: &Registers| {
        cycles += 10;
        let copy = Registers { ..*channel };
        watch.irq(|| copy, || cycles);
    };
    inside.iter().for_each(&mut deliver);
    let measured = watch.close();
    after.iter().for_each(&mut deliver);
    // A later delivery cannot add to a closed trial.
    assert_eq!(watch.close(), measured);
    measured
}

const fn at(source: u32, enabled: bool, done: bool) -> Registers {
    Registers {
        source,
        enabled,
        done,
    }
}

#[test]
fn an_ack_counts_once_its_own_block_has_stopped() {
    let ack = at(ACK, false, true);
    assert_eq!(trial(FIFO, &[ack, at(ACK, false, true)], &[]), Some(110));
    let early = [
        at(ACK, true, false),
        at(ACK, true, true),
        at(ACK, false, false),
    ];
    assert_eq!(trial(FIFO, &early, &[]), None);
}

#[test]
fn an_ack_that_starts_in_a_later_step_does_not_count() {
    // The payload's own delivery is late, and the ACK follows after the interval.
    let payload = at(FIFO, false, true);
    let ack = at(ACK, false, true);
    assert_eq!(trial(FIFO, &[payload], &[ack]), None);
    assert_eq!(trial(FIFO, &[], &[at(ACK, false, true)]), None);
}

#[test]
fn unknown_addresses_do_not_count() {
    for source in [0, FIFO + 4, ACK + 4] {
        assert_eq!(trial(FIFO, &[at(source, false, true)], &[]), None);
        // The channel did not hold the payload block at the start.
        assert_eq!(trial(source, &[at(ACK, false, true)], &[]), None);
    }
    assert!(!AckWatch::new().open(ACK, ACK, ACK));
}

/// A channel whose IRQ40 handler runs at once and clears the status, as `fire` does.
struct Device<'a> {
    watch: &'a AckWatch,
    source: Cell<u32>,
    /// Polls until the running block stops.
    running: Cell<Option<u32>>,
    done: Cell<bool>,
    deliveries: Cell<u32>,
    cycles: Cell<u32>,
    deferred: bool,
    delivers: bool,
    /// A delivery arrives while the payload still runs.
    early: bool,
}

impl Device<'_> {
    fn tick(&self) {
        self.cycles.set(self.cycles.get() + 10);
        match self.running.get() {
            Some(0) => {
                self.running.set(None);
                self.done.set(true);
                if self.delivers {
                    self.watch.irq(|| self.channel(), || self.cycles.get());
                    self.done.set(false);
                    self.deliveries.set(self.deliveries.get() + 1);
                }
            }
            Some(left) => self.running.set(Some(left - 1)),
            None => {}
        }
    }
}

impl Bench for Device<'_> {
    fn channel(&self) -> Registers {
        at(
            self.source.get(),
            self.running.get().is_some(),
            self.done.get(),
        )
    }
    fn deliveries(&self) -> u32 {
        self.deliveries.get()
    }
    fn cycles(&self) -> u32 {
        self.cycles.get()
    }
    fn request(&mut self, on: bool) {
        // The payload started earlier and stops two polls after its request.
        if on {
            self.running.set(Some(2));
            self.deliveries
                .set(self.deliveries.get() + u32::from(self.early));
        }
    }
    fn step(&mut self) {
        if !self.deferred {
            self.source.set(ACK);
            self.running.set(Some(3));
        }
    }
    fn until(&self, ready: impl Fn(&Self) -> bool) -> bool {
        (0..50).any(|_| {
            self.tick();
            ready(self)
        })
    }
}

fn timed(deferred: bool, delivers: bool, early: bool) -> Result<Option<(u32, u32)>, &'static str> {
    let watch = AckWatch::new();
    let mut device = Device {
        watch: &watch,
        source: Cell::new(FIFO),
        running: Cell::new(Some(u32::MAX)),
        done: Cell::new(false),
        deliveries: Cell::new(7),
        cycles: Cell::new(0),
        deferred,
        delivers,
        early,
    };
    time_ack(&mut device, &watch, 7, [FIFO, ACK])
}

#[test]
fn a_trial_runs_while_irq40_clears_every_status() {
    // The payload's stop is seen at 30 cycles and the ACK's four polls later.
    assert_eq!(timed(false, true, false), Ok(Some((30, 70))));
    assert_eq!(timed(false, true, true), Ok(Some((30, 70))));
}

#[test]
fn a_trial_without_its_ack_or_its_deliveries_does_not_count() {
    assert_eq!(timed(true, true, false), Ok(None));
    assert_eq!(timed(false, false, false), Err("ack payload"));
}
