//! Proc1's side of the qualification: it watches the block `q` and answers one numbered command
//! at a time through the LAB words. `lab/takeover-q/README.md` describes the protocol.
//!
//! The client includes this file too: it takes the constants from here, and its host tests run
//! the same [`Observer`] on a thread against ordinary memory.

/// LAB words, as an index from the start of the window. Each has one writer.
pub mod word {
    /// Linux: the owner word under test, 0, 1 (DIRTY) or 2 (CLEAN).
    #[allow(dead_code)] // The client's alone.
    pub const OWNER: usize = 0;
    /// Linux: `id << 3 | op`, with `id` = 1, 2, 3, … without gaps.
    pub const CMD: usize = 1;
    /// RP1: the `CMD` just answered.
    pub const DONE: usize = 2;
    /// RP1: normal reads since `ARM`.
    pub const ACCEPTED: usize = 3;
    /// RP1: those of them with a wrong value.
    pub const BAD: usize = 4;
    /// RP1: nine words of answer.
    pub const ANSWER: usize = 5;
    /// Nobody stores here. Linux checks that it stays 0.
    #[allow(dead_code)] // The client's alone.
    pub const UNUSED: usize = 14;
}

/// Commands, the low three bits of `CMD`.
pub mod op {
    pub const ARM: u32 = 1;
    pub const FENCE: u32 = 3;
    pub const FREEZE: u32 = 4;
    pub const EVID: u32 = 5;
}

/// Results of [`op::FENCE`], in the second word of the answer.
pub mod fence {
    pub const GOOD: u32 = 0;
    pub const WRONG: u32 = 1;
    pub const ODD: u32 = 2;
    pub const UNSTABLE: u32 = 3;
}

/// Payload words of `q`.
pub const WORDS: usize = 8;
/// Words of a raw answer: the sequence, then the payload.
pub const RAW: usize = WORDS + 1;
/// How long `FENCE` looks for a stable value.
const FENCE_US: u32 = 1_000;
/// Without a command for this long the client is gone, and proc1 stops reading the block.
const ABANDONED_US: u32 = 2_000_000;

/// A bijection of `u32`: every value stored in the qualification names its writer and place.
#[inline(always)]
pub const fn mix(mut x: u32) -> u32 {
    x = (x ^ (x >> 16)).wrapping_mul(0x85eb_ca6b);
    x = (x ^ (x >> 13)).wrapping_mul(0xc2b2_ae35);
    x ^ (x >> 16)
}

/// Payload word `i` of the write section that ends with `even`.
#[inline(always)]
pub const fn payload(even: u32, i: u32) -> u32 {
    mix(even << 3 | i)
}

/// What the observer can reach: aligned 32-bit volatile accesses, each to its own word.
pub trait Bus {
    fn pcie_up(&self) -> bool;
    fn now_us(&self) -> u32;
    fn lab(&self, word: usize) -> u32;
    fn set_lab(&mut self, word: usize, value: u32);
    /// Item 0 is the block's sequence, 1 to 8 are its payload words.
    fn block(&self, item: usize) -> u32;
    fn barrier(&self);
}

/// Why the observer stopped for good. No answer follows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Parked {
    PcieDown,
    /// `CMD` did not carry the next number.
    Number,
    /// The command is unknown or not allowed in this state.
    State,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum State {
    Idle,
    Run,
    Frozen,
}

enum Read {
    Good(u32),
    Wrong(u32),
    Odd(u32),
    Unstable(u32),
}

pub struct Observer<B> {
    bus: B,
    state: State,
    last: u32,
    accepted: u32,
    bad: u32,
    /// The first wrong value since `ARM`.
    evidence: [u32; RAW],
    commanded_us: u32,
}

impl<B: Bus> Observer<B> {
    #[inline(always)]
    pub fn new(bus: B) -> Self {
        Self {
            bus,
            state: State::Idle,
            last: 0,
            accepted: 0,
            bad: 0,
            evidence: [0; RAW],
            commanded_us: 0,
        }
    }

    /// One pass: answer a new command, then look at the block once if it is being watched.
    #[inline(always)]
    pub fn step(&mut self) -> Result<(), Parked> {
        if !self.bus.pcie_up() {
            return Err(Parked::PcieDown);
        }
        let command = self.bus.lab(word::CMD);
        if command != self.last {
            self.answer(command)?;
        }
        if self.state == State::Run {
            if self.bus.now_us().wrapping_sub(self.commanded_us) > ABANDONED_US {
                self.state = State::Frozen;
                return Ok(());
            }
            self.read();
        }
        Ok(())
    }

    #[inline(always)]
    fn answer(&mut self, command: u32) -> Result<(), Parked> {
        self.bus.barrier();
        if command >> 3 != (self.last >> 3) + 1 {
            return Err(Parked::Number);
        }
        let mut answer = [0; RAW];
        match (command & 7, self.state) {
            (op::ARM, State::Idle | State::Frozen) => {
                self.accepted = 0;
                self.bad = 0;
                self.evidence = [0; RAW];
                answer = self.raw(command >> 3);
                self.state = State::Run;
            }
            (op::FENCE, State::Run) => {
                let start = self.bus.now_us();
                (answer[0], answer[1]) = loop {
                    let result = match self.read() {
                        Read::Good(seq) => break (seq, fence::GOOD),
                        Read::Wrong(seq) => break (seq, fence::WRONG),
                        Read::Odd(seq) => (seq, fence::ODD),
                        Read::Unstable(seq) => (seq, fence::UNSTABLE),
                    };
                    if self.bus.now_us().wrapping_sub(start) > FENCE_US {
                        break result;
                    }
                };
            }
            (op::FREEZE, State::Run) => self.state = State::Frozen,
            (op::EVID, State::Frozen) => answer = self.evidence,
            _ => return Err(Parked::State),
        }
        self.bus.set_lab(word::BAD, self.bad);
        self.bus.set_lab(word::ACCEPTED, self.accepted);
        let mut i = 0;
        while i < RAW {
            self.bus.set_lab(word::ANSWER + i, answer[i]);
            i += 1;
        }
        self.bus.barrier();
        self.bus.set_lab(word::DONE, command);
        self.bus.barrier();
        self.last = command;
        self.commanded_us = self.bus.now_us();
        Ok(())
    }

    /// Every item once, from a start that moves with the command number. An odd sequence is a
    /// valid answer.
    #[inline(always)]
    fn raw(&self, id: u32) -> [u32; RAW] {
        let mut out = [0; RAW];
        let mut item = (id % RAW as u32) as usize;
        let mut left = RAW;
        while left != 0 {
            out[item] = self.bus.block(item);
            item = if item + 1 == RAW { 0 } else { item + 1 };
            left -= 1;
        }
        out
    }

    #[inline(always)]
    fn value(&self) -> [u32; WORDS] {
        let mut out = [0; WORDS];
        let mut i = 0;
        while i < WORDS {
            out[i] = self.bus.block(1 + i);
            i += 1;
        }
        out
    }

    #[inline(always)]
    fn matches(seq: u32, value: &[u32; WORDS]) -> bool {
        let mut i = 0;
        while i < WORDS {
            if value[i] != payload(seq, i as u32) {
                return false;
            }
            i += 1;
        }
        true
    }

    /// A SeqLock read that checks the payload against the sequence.
    #[inline(always)]
    fn read(&mut self) -> Read {
        let seq = self.bus.block(0);
        if seq & 1 != 0 {
            return Read::Odd(seq);
        }
        self.bus.barrier();
        let value = self.value();
        self.bus.barrier();
        if self.bus.block(0) != seq {
            return Read::Unstable(seq);
        }
        self.accepted += 1;
        let good = Self::matches(seq, &value);
        if !good {
            self.bad += 1;
            if self.bad == 1 {
                self.evidence[0] = seq;
                let mut i = 0;
                while i < WORDS {
                    self.evidence[1 + i] = value[i];
                    i += 1;
                }
            }
        }
        // The error is visible before the read is counted.
        self.bus.set_lab(word::BAD, self.bad);
        self.bus.barrier();
        self.bus.set_lab(word::ACCEPTED, self.accepted);
        if good {
            Read::Good(seq)
        } else {
            Read::Wrong(seq)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// Words that a test changes while the observer runs.
    struct Words {
        up: Cell<bool>,
        now: Cell<u32>,
        lab: RefCell<[u32; 16]>,
        block: RefCell<[u32; RAW]>,
    }
    impl Bus for &Words {
        fn pcie_up(&self) -> bool {
            self.up.get()
        }
        fn now_us(&self) -> u32 {
            self.now.set(self.now.get().wrapping_add(1));
            self.now.get()
        }
        fn lab(&self, word: usize) -> u32 {
            self.lab.borrow()[word]
        }
        fn set_lab(&mut self, word: usize, value: u32) {
            self.lab.borrow_mut()[word] = value;
        }
        fn block(&self, item: usize) -> u32 {
            self.block.borrow()[item]
        }
        fn barrier(&self) {}
    }
    impl Words {
        fn new() -> Self {
            let words = Self {
                up: Cell::new(true),
                now: Cell::new(u32::MAX - 100),
                lab: RefCell::new([0; 16]),
                block: RefCell::new([0; RAW]),
            };
            words.publish(2);
            words
        }
        fn publish(&self, even: u32) {
            let value = |i| if i == 0 { even } else { payload(even, i - 1) };
            *self.block.borrow_mut() = std::array::from_fn(|i| value(i as u32));
        }
        fn set(&self, word: usize, value: u32) {
            self.lab.borrow_mut()[word] = value;
        }
        fn get(&self, word: usize) -> u32 {
            self.lab.borrow()[word]
        }
        fn answer(&self) -> [u32; RAW] {
            std::array::from_fn(|i| self.get(word::ANSWER + i))
        }
        /// Give the command and check that it is answered.
        fn command(&self, observer: &mut Observer<&Self>, id: u32, op: u32) -> [u32; RAW] {
            self.set(word::CMD, id << 3 | op);
            assert_eq!(observer.step(), Ok(()));
            assert_eq!(self.get(word::DONE), id << 3 | op);
            self.answer()
        }
    }

    #[test]
    fn a_trial_counts_reads_and_keeps_the_first_wrong_value() {
        let words = Words::new();
        let mut observer = Observer::new(&words);
        observer.step().unwrap();
        assert_eq!(words.get(word::ACCEPTED), 0, "nothing is read before ARM");
        let baseline = *words.block.borrow();
        assert_eq!(words.command(&mut observer, 1, op::ARM), baseline);
        assert_eq!(words.command(&mut observer, 2, op::FENCE)[..2], [2, 0]);
        words.block.borrow_mut()[4] ^= 1;
        let wrong = *words.block.borrow();
        observer.step().unwrap();
        words.block.borrow_mut()[5] ^= 1;
        assert_eq!(words.command(&mut observer, 3, op::FENCE)[1], fence::WRONG);
        words.command(&mut observer, 4, op::FREEZE);
        let read = words.get(word::ACCEPTED);
        assert_eq!(words.command(&mut observer, 5, op::EVID), wrong);
        assert!(words.get(word::BAD) >= 2);
        observer.step().unwrap();
        assert_eq!(words.get(word::ACCEPTED), read, "frozen");
        // The next trial starts from nothing.
        words.publish(4);
        words.command(&mut observer, 6, op::ARM);
        assert_eq!(words.get(word::BAD), 0);
        words.command(&mut observer, 7, op::FREEZE);
        assert_eq!(words.command(&mut observer, 8, op::EVID), [0; RAW]);
    }

    #[test]
    fn an_odd_sequence_is_reported_and_never_counted() {
        let words = Words::new();
        let mut observer = Observer::new(&words);
        words.block.borrow_mut()[0] = 3;
        assert_eq!(words.command(&mut observer, 1, op::ARM)[0], 3);
        assert_eq!(words.command(&mut observer, 2, op::FENCE)[..2], [3, 2]);
        assert_eq!(words.get(word::ACCEPTED), 0);
    }

    #[test]
    fn it_parks_on_a_wrong_command_and_without_pcie() {
        for (command, why) in [
            (2 << 3 | op::ARM, Parked::Number),
            (1 << 3 | op::FENCE, Parked::State),
            (1 << 3 | op::EVID, Parked::State),
            (1 << 3 | 7, Parked::State),
        ] {
            let words = Words::new();
            words.set(word::CMD, command);
            assert_eq!(Observer::new(&words).step(), Err(why));
            assert_eq!(words.get(word::DONE), 0);
        }
        let words = Words::new();
        words.up.set(false);
        assert_eq!(Observer::new(&words).step(), Err(Parked::PcieDown));
    }

    #[test]
    fn it_stops_reading_when_the_client_is_gone() {
        let words = Words::new();
        let mut observer = Observer::new(&words);
        words.command(&mut observer, 1, op::ARM);
        words.now.set(words.now.get().wrapping_add(ABANDONED_US));
        observer.step().unwrap();
        let read = words.get(word::ACCEPTED);
        observer.step().unwrap();
        assert_eq!(words.get(word::ACCEPTED), read);
        words.command(&mut observer, 2, op::EVID);
    }
}
