//! `gate`: the FORCE and RELEASE tables on the real store sequence, and the owner's and the
//! backstop's rules on plain memory (the model checks their races).
extern crate std;
use crate::safety::gate::*;
use crate::status::CoreState;
use std::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    Load(Word),
    Store(Word, u32),
    Write(u32, u32),
    Read(u32),
    Dsb,
    Mask,
    Unmask,
}

/// Plain memory that records every access. `latch_after` changes LATCH[0] once that many
/// accesses were made.
#[derive(Default)]
struct Bench {
    log: Vec<Access>,
    sram: std::collections::HashMap<Word, u32>,
    latch_after: Option<usize>,
    applied: Vec<u32>,
    masked: bool,
    now: u64,
}
impl Bench {
    fn running() -> Self {
        let mut bench = Self::default();
        for core in 0..2 {
            bench
                .sram
                .insert(Word::State(core), CoreState::Running.word());
        }
        bench
    }
    fn word(&self, word: Word) -> u32 {
        self.sram.get(&word).copied().unwrap_or(0)
    }
    fn writes(&self) -> Vec<(u32, u32)> {
        let writes = self.log.iter().filter_map(|a| match *a {
            Access::Write(addr, value) => Some((addr, value)),
            _ => None,
        });
        writes.collect()
    }
}
impl Io for Bench {
    fn load(&mut self, word: Word) -> u32 {
        self.log.push(Access::Load(word));
        if self.latch_after.is_some_and(|n| self.log.len() > n) {
            self.latch_after = None;
            self.sram.insert(Word::Latch(0), 7);
        }
        self.word(word)
    }
    fn store(&mut self, word: Word, value: u32) {
        self.log.push(Access::Store(word, value));
        self.sram.insert(word, value);
    }
    fn write_reg(&mut self, addr: u32, value: u32) {
        self.log.push(Access::Write(addr, value));
    }
    fn read_reg(&mut self, addr: u32) -> u32 {
        self.log.push(Access::Read(addr));
        0
    }
    fn dsb(&mut self) {
        self.log.push(Access::Dsb);
    }
    fn mask(&mut self) -> bool {
        self.log.push(Access::Mask);
        core::mem::replace(&mut self.masked, true)
    }
    fn unmask(&mut self, was: bool) {
        self.log.push(Access::Unmask);
        self.masked = was;
    }
}
impl Outputs for Bench {
    type Command = u32;
    const IDLE: u32 = 0;
    fn apply(&mut self, command: u32) {
        self.applied.push(command);
    }
    fn now(&mut self) -> u64 {
        self.now
    }
    fn settle(&self) -> u64 {
        10
    }
}

const EN: SafePin = SafePin {
    gpio: 4,
    funcsel: 5,
    safe_high: false,
    pad: 0xd6,
};
const OUT: [SafePin; 2] = [
    SafePin {
        gpio: 12,
        funcsel: 3,
        safe_high: false,
        pad: 0x56,
    },
    SafePin {
        gpio: 13,
        funcsel: 3,
        safe_high: true,
        pad: 0x56,
    },
];
const PINS: Pins = Pins {
    enable: EN,
    outputs: &OUT,
};

#[test]
fn pin_words_and_addresses() {
    let pin = OUT[1];
    assert_eq!((pin.ctrl(), pin.pad_addr()), (0x400d_006c, 0x400f_0038));
    // FUNCSEL kept, OUTOVER high (3), OEOVER enable (3); RUN is FUNCSEL alone.
    assert_eq!(pin.safe_ctrl(), 3 | 3 << 12 | 3 << 14);
    assert_eq!(OUT[0].safe_ctrl(), 3 | 2 << 12 | 3 << 14);
    assert_eq!(pin.run_ctrl(), 3);
    // OD (bit 7) cleared, the rest of the driver's pad kept.
    assert_eq!(EN.safe_pad(), 0x56);
}

#[test]
fn force_is_whole_words_with_enable_first() {
    let mut bench = Bench::running();
    force(&mut bench, &PINS);
    // Each store is read back from its own register before the next.
    let mut expected = Vec::new();
    for pin in [EN, OUT[0], OUT[1]] {
        expected.push(Access::Write(pin.ctrl(), pin.safe_ctrl()));
        expected.push(Access::Read(pin.ctrl()));
        expected.push(Access::Write(pin.pad_addr(), pin.safe_pad()));
        expected.push(Access::Read(pin.pad_addr()));
    }
    assert_eq!(bench.log, expected);
    assert!(bench.writes().iter().all(|(addr, _)| addr & SET_ALIAS == 0));
}

#[test]
fn release_writes_enable_last_and_permit_after_the_second_check() {
    let mut bench = Bench::running();
    assert!(release(&mut bench, &PINS, 9, [0, 0]));
    let run: Vec<_> = [OUT[0], OUT[1], EN]
        .iter()
        .map(|p| (p.ctrl(), p.run_ctrl()))
        .collect();
    assert_eq!(bench.writes(), run);
    for (addr, value) in run {
        let at = bench
            .log
            .iter()
            .position(|a| *a == Access::Write(addr, value))
            .unwrap();
        assert_eq!(bench.log[at + 1], Access::Read(addr));
    }
    let en = bench
        .log
        .iter()
        .position(|a| *a == Access::Write(EN.ctrl(), EN.run_ctrl()))
        .unwrap();
    // m3, then m4 loads the latches and states again, then PERMIT last, all of m2–m4 masked.
    let tail = &bench.log[en + 1..];
    assert_eq!(&tail[..2], [Access::Read(EN.ctrl()), Access::Dsb]);
    let loads = [
        Word::Latch(0),
        Word::Latch(1),
        Word::State(0),
        Word::State(1),
    ];
    assert_eq!(&tail[2..6], loads.map(Access::Load));
    assert_eq!(&tail[6..], [Access::Unmask, Access::Store(Word::Permit, 9)]);
    assert_eq!(bench.log[0], Access::Mask);
}

#[test]
fn a_report_during_the_release_forces_again() {
    // The latch moves before m2 reads it, and between the RUN words and m4.
    for after in [1, 6] {
        let mut bench = Bench::running();
        bench.latch_after = Some(after);
        assert!(!release(&mut bench, &PINS, 9, [0, 0]));
        let last = bench.writes()[bench.writes().len() - 6..].to_vec();
        assert_eq!(last[0], (EN.ctrl(), EN.safe_ctrl()));
        assert_eq!(bench.word(Word::Permit), 0);
        assert_eq!(bench.log.last(), Some(&Access::Unmask));
    }
    // A core that ended is seen at m4 too.
    let mut bench = Bench::running();
    bench.sram.insert(Word::State(1), CoreState::Fault.word());
    assert!(!release(&mut bench, &PINS, 9, [0, 0]));
}

#[test]
fn a_report_reaches_the_latch_before_the_force() {
    let mut bench = Bench::running();
    bench.sram.insert(Word::Latch(1), 4);
    report_trip(&mut bench, &PINS, 1);
    assert_eq!(
        bench.log[..5],
        [
            Access::Mask,
            Access::Load(Word::Latch(1)),
            Access::Store(Word::Latch(1), 5),
            Access::Unmask,
            Access::Dsb,
        ]
    );
    assert_eq!(bench.log[5], Access::Write(EN.ctrl(), EN.safe_ctrl()));
}

#[test]
fn the_fault_handler_stores_its_state_before_the_force() {
    let mut bench = Bench::running();
    fault(&mut bench, &PINS, 0);
    let state = bench
        .log
        .iter()
        .position(|a| *a == Access::Store(Word::State(0), CoreState::Fault.word()))
        .unwrap();
    let readback = bench
        .log
        .iter()
        .position(|a| *a == Access::Read(EN.ctrl()))
        .unwrap();
    let dsb = bench.log.iter().position(|a| *a == Access::Dsb).unwrap();
    let first_force = bench
        .log
        .iter()
        .position(|a| matches!(a, Access::Write(..)))
        .unwrap();
    assert!(state < dsb && dsb < first_force && first_force < readback);
}

#[test]
fn the_owner_prepares_after_the_settle_time() {
    let mut owner = Owner::new(1);
    let mut bench = Bench::running();
    bench.now = 100;
    owner.service(&mut bench);
    assert!(bench.applied.is_empty());
    bench.sram.insert(Word::Prep, 3);
    bench.now = 100;
    owner.service(&mut bench);
    assert_eq!(bench.applied, [0]);
    bench.now = 109;
    owner.service(&mut bench);
    assert_eq!(bench.word(Word::Prepared), 0);
    bench.now = 110;
    owner.service(&mut bench);
    assert_eq!(bench.word(Word::Prepared), 3);
    // Prepared once per arm; withdrawn, then a new arm starts over with IDLE.
    bench.now = 200;
    owner.service(&mut bench);
    assert_eq!(bench.applied, [0]);
    bench.sram.insert(Word::Prep, 0);
    bench.now = 201;
    owner.service(&mut bench);
    bench.sram.insert(Word::Prep, 4);
    bench.now = 202;
    owner.service(&mut bench);
    assert_eq!(bench.applied, [0, 0]);
    // Another arm while settling restarts the settle time.
    bench.sram.insert(Word::Prep, 5);
    bench.now = 220;
    owner.service(&mut bench);
    bench.now = 225;
    owner.service(&mut bench);
    assert_eq!(bench.word(Word::Prepared), 3);
    bench.now = 230;
    owner.service(&mut bench);
    assert_eq!(bench.word(Word::Prepared), 5);
}

#[test]
fn the_owner_drives_only_its_arm() {
    let mut owner = Owner::new(1);
    let mut bench = Bench::running();
    let tag = |arm| Tag { generation: 1, arm };
    assert_eq!(
        owner.drive(&mut bench, tag(3), || 7),
        Err(Refused::NotArmed)
    );
    bench.sram.insert(Word::Permit, 3);
    assert_eq!(owner.drive(&mut bench, tag(2), || 7), Err(Refused::Stale));
    let other_session = Tag {
        generation: 2,
        arm: 3,
    };
    assert_eq!(
        owner.drive(&mut bench, other_session, || 7),
        Err(Refused::Stale)
    );
    assert!(bench.applied.is_empty());
    assert_eq!(owner.drive(&mut bench, tag(3), || 7), Ok(()));
    assert_eq!(bench.applied, [7]);
    // PERMIT read again after the command was computed.
    let loads_before = bench.log.len();
    let result = owner.drive(&mut bench, tag(3), || 8);
    assert_eq!(result, Ok(()));
    assert_eq!(
        bench.log[loads_before..],
        [Access::Load(Word::Permit), Access::Load(Word::Permit)]
    );
}

#[test]
fn the_backstop_forces_an_unacked_report_and_a_stall() {
    let mut backstop = Backstop::new(0, 0);
    let mut bench = Bench::running();
    let forces = |bench: &Bench| {
        let writes = bench.writes();
        writes
            .iter()
            .filter(|w| **w == (EN.ctrl(), EN.safe_ctrl()))
            .count()
    };
    bench.sram.insert(Word::MonBeat, 1);
    backstop.tick(&mut bench, &PINS, 80, 10);
    assert_eq!(forces(&bench), 0);
    bench.sram.insert(Word::Latch(0), 1);
    backstop.tick(&mut bench, &PINS, 80, 20);
    assert_eq!(forces(&bench), 1);
    bench.sram.insert(Word::Acked(0), 1);
    backstop.tick(&mut bench, &PINS, 80, 30);
    assert_eq!(forces(&bench), 1);
    // MON_BEAT still since 10: at 90 one report, then a FORCE every tick until it moves.
    backstop.tick(&mut bench, &PINS, 80, 89);
    assert_eq!(forces(&bench), 1);
    backstop.tick(&mut bench, &PINS, 80, 90);
    assert_eq!((bench.word(Word::Latch(0)), forces(&bench)), (2, 2));
    backstop.tick(&mut bench, &PINS, 80, 100);
    backstop.tick(&mut bench, &PINS, 80, 110);
    assert_eq!((bench.word(Word::Latch(0)), forces(&bench)), (2, 4));
    bench.sram.insert(Word::MonBeat, 2);
    bench.sram.insert(Word::Acked(0), 2);
    backstop.tick(&mut bench, &PINS, 80, 120);
    assert_eq!(forces(&bench), 4);
}
