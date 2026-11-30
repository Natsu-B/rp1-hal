//! The scoring code of the dma-irq-parity firmware, on recorded situations.
#[path = "../../dma-irq-parity/src/score.rs"]
mod score;

use score::{AckWatch, Ends, Registers};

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
