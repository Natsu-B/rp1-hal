//! What `ring-lap` counts, one call per `try_recv` result, and its summary line.
use crate::payload::{Lap, sequence};
use std::fmt;

/// Corrupt messages printed in full; the rest are counted only.
const SHOWN: usize = 5;

#[derive(Debug, Default)]
pub struct Tally {
    /// `try_recv` calls.
    pub pops: u64,
    /// Messages whose words all name one sequence number.
    pub messages: u64,
    /// `Ok(None)`.
    pub empty: u64,
    /// `Err(Lost(n))` results, those with `n == 1`, and the sum of `n`.
    pub lost_events: u64,
    pub lost1: u64,
    pub lost: u64,
    /// Messages whose words name two sequence numbers.
    pub corrupt: u64,
    /// Whole messages whose sequence number is not ahead of the previous one (by less than 2^31,
    /// so the step from `u32::MAX` to 0 is ahead).
    pub backwards: u64,
    /// Whole messages whose sequence number is not the previous one plus one plus the losses
    /// reported since.
    pub unaccounted: u64,
    /// Any other error (the run stops at the first).
    pub errors: u64,
    /// Sequence numbers of the first and the last whole message.
    pub first: Option<u32>,
    pub last: Option<u32>,
    /// Messages the writer sent from the first whole message to the last one, both included.
    span: u64,
    /// Losses reported between two whole messages: those before the first whole message or after
    /// the last one fall outside [`Self::writer_span`].
    bracketed: u64,
    /// Losses reported since the last whole message, or `None` before the first whole message
    /// and after a corrupt one, whose sequence number is unknown, until the next whole one.
    pending: Option<u64>,
    /// The first corrupt messages: `(word 0's sequence, index, that word's sequence)`.
    pub shown: Vec<(u32, usize, u32)>,
}

impl Tally {
    pub fn message(&mut self, message: &Lap) {
        self.pops += 1;
        let seq = match sequence(message) {
            Ok(seq) => seq,
            Err((index, other)) => {
                self.corrupt += 1;
                if self.shown.len() < SHOWN {
                    self.shown.push((message[0], index, other));
                }
                self.pending = None;
                return;
            }
        };
        self.messages += 1;
        let Some(last) = self.last else {
            (self.first, self.last, self.span, self.pending) = (Some(seq), Some(seq), 1, Some(0));
            return;
        };
        let step = seq.wrapping_sub(last);
        if step == 0 || step > i32::MAX as u32 {
            self.backwards += 1;
            return;
        }
        if let Some(pending) = self.pending {
            self.unaccounted += u64::from(u64::from(step) != pending + 1);
            self.bracketed += pending;
        }
        self.span += u64::from(step);
        (self.last, self.pending) = (Some(seq), Some(0));
    }

    pub fn lost(&mut self, n: u32) {
        self.pops += 1;
        self.lost_events += 1;
        self.lost1 += u64::from(n == 1);
        self.lost += u64::from(n);
        self.pending = self.pending.map(|p| p + u64::from(n));
    }

    pub fn empty(&mut self) {
        self.pops += 1;
        self.empty += 1;
    }

    pub fn error(&mut self) {
        self.pops += 1;
        self.errors += 1;
    }

    /// Messages the writer sent from the first whole message read to the last one.
    pub fn writer_span(&self) -> u64 {
        self.span
    }

    /// Whole messages read plus the losses reported between them: equal to
    /// [`Self::writer_span`] when every message is accounted for once (no corrupt message).
    pub fn accounted(&self) -> u64 {
        self.messages + self.bracketed
    }

    pub fn passed(&self) -> bool {
        self.messages > 0
            && self.corrupt == 0
            && self.backwards == 0
            && self.unaccounted == 0
            && self.errors == 0
            && self.accounted() == self.writer_span()
    }
}

/// `RING_LAP reader=… …`, then one `RING_LAP_CORRUPT` line per shown corrupt message.
pub struct Summary<'a> {
    pub reader: &'a str,
    pub seconds: u64,
    pub max_pause_us: u64,
    pub tally: &'a Tally,
}

impl fmt::Display for Summary<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let t = self.tally;
        let seq = |s: Option<u32>| s.map_or("-".to_string(), |s| s.to_string());
        write!(
            f,
            "RING_LAP reader={} seconds={} max_pause_us={} pops={} messages={} empty={} lost_events={} lost1={} lost={} \
             corrupt={} backwards={} unaccounted={} errors={} first_seq={} last_seq={} writer_span={} \
             accounted={} result={}",
            self.reader,
            self.seconds,
            self.max_pause_us,
            t.pops,
            t.messages,
            t.empty,
            t.lost_events,
            t.lost1,
            t.lost,
            t.corrupt,
            t.backwards,
            t.unaccounted,
            t.errors,
            seq(t.first),
            seq(t.last),
            t.writer_span(),
            t.accounted(),
            if t.passed() { "PASS" } else { "FAIL" }
        )?;
        for (seq0, index, other) in &t.shown {
            write!(
                f,
                "\nRING_LAP_CORRUPT word0_seq={seq0} index={index} word_seq={other}"
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload::{WORDS, fill};

    fn whole(seq: u32) -> Lap {
        let mut m = [0; WORDS];
        fill(seq, &mut m);
        m
    }

    #[test]
    fn losses_close_the_accounting() {
        let mut t = Tally::default();
        t.lost(7); // before the first message: not in the span
        t.message(&whole(100));
        t.message(&whole(101));
        t.lost(1);
        t.empty();
        t.lost(3);
        t.message(&whole(106));
        assert_eq!((t.pops, t.messages, t.empty), (7, 3, 1));
        assert_eq!((t.lost_events, t.lost1, t.lost), (3, 1, 11));
        assert_eq!((t.writer_span(), t.accounted()), (7, 7));
        assert!(t.passed());
        let line = Summary {
            reader: "ping-client",
            seconds: 1,
            max_pause_us: 32,
            tally: &t,
        }
        .to_string();
        assert!(line.starts_with(
            "RING_LAP reader=ping-client seconds=1 max_pause_us=32 pops=7 messages=3 "
        ));
        assert!(line.ends_with("first_seq=100 last_seq=106 writer_span=7 accounted=7 result=PASS"));
    }

    #[test]
    fn losses_after_the_last_message_are_outside_the_span() {
        let mut t = Tally::default();
        t.message(&whole(100));
        t.lost(1); // then the deadline
        assert_eq!((t.lost, t.writer_span(), t.accounted()), (1, 1, 1));
        assert!(t.passed());
    }

    #[test]
    fn the_sequence_number_may_wrap() {
        let mut t = Tally::default();
        t.message(&whole(u32::MAX - 1));
        t.lost(2);
        t.message(&whole(1));
        assert_eq!((t.backwards, t.unaccounted), (0, 0));
        assert_eq!((t.writer_span(), t.accounted()), (4, 4));
        assert!(t.passed());
    }

    #[test]
    fn a_mixed_message_fails_and_is_shown() {
        let mut t = Tally::default();
        t.message(&whole(10));
        let mut mixed = whole(11);
        mixed[60..].copy_from_slice(&whole(13)[60..]);
        t.message(&mixed);
        // Its sequence number is unknown, so the next gap is not judged.
        t.message(&whole(14));
        assert_eq!((t.corrupt, t.unaccounted), (1, 0));
        assert!(!t.passed());
        let text = Summary {
            reader: "r",
            seconds: 1,
            max_pause_us: 32,
            tally: &t,
        }
        .to_string();
        assert!(text.contains("corrupt=1 "));
        assert!(text.contains("result=FAIL\nRING_LAP_CORRUPT word0_seq=11 index=60 word_seq=13"));
    }

    #[test]
    fn backwards_and_unreported_gaps_fail() {
        let mut t = Tally::default();
        t.message(&whole(5));
        t.message(&whole(5));
        assert_eq!(t.backwards, 1);
        let mut t = Tally::default();
        t.message(&whole(5));
        t.lost(1);
        t.message(&whole(8)); // two skipped, one reported
        assert_eq!(t.unaccounted, 1);
        assert!(!t.passed());
    }

    #[test]
    fn errors_and_no_messages_fail() {
        let mut t = Tally::default();
        t.empty();
        assert!(!t.passed());
        t.message(&whole(1));
        assert!(t.passed());
        t.error();
        assert!(!t.passed());
    }
}
