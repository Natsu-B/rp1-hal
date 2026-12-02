//! Host model of the relay with proc1's server: the product's `relay` and `irq::handle` run
//! against a fake RP1 whose register accesses are the points where the rest of the system may
//! act. At each access of one core's handler, Linux may ring or the other core may run a whole
//! entry of its handler; between entries any of them may act. Every schedule up to a bound of
//! such choices is run (`explore`).
//!
//! Delivery of proc0's IRQ57: `Level` re-pends while the mailbox bit is set; `Edge` pends when
//! Linux sets the bit, also while IRQ57 is active (an NVIC latches a rising edge in that state);
//! `DropBeforeNvicWhileActive` models a hypothetical input path that drops an
//! assertion during the handler. Which of them RP1's IRQ57 is, is not documented (HYP). The last
//! choice point of a relay entry is its exception return, after its last access. proc1's line
//! is a level: the force (design §3.2).
extern crate std;

use super::super::{
    BASE_PROTOCOL, ClockHardware, FLAGS, FREE, HEADER, LENGTH, PAYLOAD, PhysicalState, RP1_CLOCKS,
    Registers, SHMEM, STATUS, Server, Status,
    event::RelayForce,
    irq::{self, Counters},
    proc1::Proc1Line,
};
use super::*;
use rp1_proto::status::{PLAT_SCMI_QUARANTINED, PLAT_SCMI_SERVING};
use std::{collections::BTreeMap, format, vec, vec::Vec};

const FREE_WORD: usize = SHMEM + 4 * STATUS;
const GATE: usize = 0xf800_0008;
const BASE_VERSION: u32 = (BASE_PROTOCOL as u32) << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    Level,
    Edge,
    DropBeforeNvicWhileActive,
}

/// Linux's view: one request in flight at a time, the next only after FREE.
#[derive(Debug, Default)]
struct Linux {
    total: usize,
    sent: usize,
    /// FREE stores seen while each request was in flight.
    answers: Vec<u32>,
    /// FREE stores with no request in flight.
    stray: u32,
}

impl Linux {
    fn in_flight(&self) -> Option<usize> {
        let last = self.sent.checked_sub(1)?;
        (self.answers[last] == 0).then_some(last)
    }
}

/// One core's interrupt line in the NVIC.
#[derive(Debug, Default)]
struct Nvic {
    enabled: bool,
    pending: bool,
    active: bool,
    entries: u32,
}

/// The schedule: a prefix of choices to replay, then the first option. Records how many options
/// each choice point had.
#[derive(Default)]
struct Chooser {
    prefix: Vec<usize>,
    taken: Vec<(usize, usize)>,
    /// Choices other than the first, at most `budget`.
    budget: usize,
}

impl Chooser {
    fn choose(&mut self, options: usize) -> usize {
        let used = self.taken.iter().filter(|(c, _)| *c != 0).count();
        let options = if used >= self.budget { 1 } else { options };
        let choice = self.prefix.get(self.taken.len()).copied().unwrap_or(0);
        assert!(choice < options);
        self.taken.push((choice, options));
        choice
    }
}

/// What the other core and Linux may do at a choice point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Ring,
    Relay,
    Serve,
}

struct Rig {
    words: BTreeMap<usize, u32>,
    events: bool,
    force: bool,
    relay_state: u32,
    plat_scmi: u32,
    p0: Nvic,
    p1: Nvic,
    delivery: Delivery,
    relay: Option<Relay>,
    server: Option<(Server<'static, NoClocks>, Counters)>,
    linux: Linux,
    chooser: Chooser,
    /// Writers of each shared status word: (word, core).
    writers: Vec<(&'static str, u8)>,
    /// Empty IRQ57 entries injected by the test, before the next ring.
    spurious: u32,
    /// What acted inside a handler: (core of the handler, act).
    inside: Vec<(u8, Act)>,
    /// The force's clear alias has no effect: a force that never drops.
    stuck_force: bool,
}

/// The base protocol needs no clock register.
struct NoClocks;

impl Registers for NoClocks {
    fn read(&mut self, _: usize) -> u32 {
        unreachable!()
    }
    fn write(&mut self, _: usize, _: u32) {
        unreachable!()
    }
}

impl ClockHardware for NoClocks {
    fn fixed_state(&mut self, _: u32) -> Result<PhysicalState, Status> {
        unreachable!()
    }
}

impl Rig {
    fn new(delivery: Delivery, requests: usize, chooser: Chooser) -> Self {
        let mut rig = Self {
            words: BTreeMap::new(),
            events: false,
            force: false,
            relay_state: 0,
            plat_scmi: 0,
            p0: Nvic::default(),
            p1: Nvic::default(),
            delivery,
            relay: Some(Relay::default()),
            server: Some((Server::new(RP1_CLOCKS, NoClocks), Counters::default())),
            linux: Linux {
                total: requests,
                answers: vec![0; requests],
                ..Linux::default()
            },
            chooser,
            writers: Vec::new(),
            spurious: 0,
            inside: Vec::new(),
            stuck_force: false,
        };
        // proc1's start (cold): the channel FREE, Serving published, line enabled.
        rig.words.insert(FREE_WORD, FREE);
        rig.plat_scmi = PLAT_SCMI_SERVING;
        rig.writers.push(("PLAT_SCMI", 1));
        rig.p1.enabled = true;
        // proc0's step 9: gate, IRQ57 enabled.
        rig.words.insert(GATE, 1);
        rig.p0.enabled = true;
        rig
    }

    fn get(&self, address: usize) -> u32 {
        self.words.get(&address).copied().unwrap_or(0)
    }

    fn free(&self) -> bool {
        self.get(FREE_WORD) & FREE != 0
    }

    /// Linux writes the next request and rings, as rp1-mailbox does.
    fn ring(&mut self) {
        let k = self.linux.sent;
        self.linux.sent += 1;
        for (word, value) in [(STATUS, 0), (HEADER, BASE_VERSION), (LENGTH, 4), (FLAGS, 0)] {
            self.words.insert(SHMEM + 4 * word, value);
        }
        self.words
            .insert(SHMEM + 4 * PAYLOAD, 0xdead_0000 | k as u32);
        let was = self.events;
        self.events = true;
        if self.get(GATE) & 1 != 0
            && !was
            && (self.delivery != Delivery::DropBeforeNvicWhileActive || !self.p0.active)
        {
            self.p0.pending = true;
        }
    }

    fn can_ring(&self) -> bool {
        self.linux.sent < self.linux.total && self.free() && self.spurious == 0
    }

    fn level0(&self) -> bool {
        self.delivery == Delivery::Level && self.events && self.get(GATE) & 1 != 0
    }

    /// The acts possible now, first the one taken without a choice.
    fn acts(&self, inside: Option<u8>) -> Vec<Act> {
        let mut acts = Vec::new();
        if self.can_ring() {
            acts.push(Act::Ring);
        }
        let idle0 = self.p0.enabled && self.p0.pending && !self.p0.active;
        let idle1 = self.p1.enabled && (self.p1.pending || self.force) && !self.p1.active;
        // The core that is in its handler cannot run another entry of it.
        if idle0 && inside != Some(0) {
            acts.push(Act::Relay);
        }
        if idle1 && inside != Some(1) {
            acts.push(Act::Serve);
        }
        acts
    }

    fn act(&mut self, act: Act) {
        match act {
            Act::Ring => self.ring(),
            Act::Relay => self.enter_relay(),
            Act::Serve => self.enter_server(),
        }
    }

    /// A register access of a handler on `core`: Linux or the other core may act first.
    fn access(&mut self, core: u8) {
        let mut acts = self.acts(Some(core));
        acts.insert(0, Act::Ring); // placeholder for "nothing"
        let choice = self.chooser.choose(acts.len());
        if choice != 0 {
            self.inside.push((core, acts[choice]));
            self.act(acts[choice]);
        }
    }

    fn enter_relay(&mut self) {
        self.p0.pending = false;
        self.p0.active = true;
        self.p0.entries += 1;
        assert!(self.p0.entries < 64, "IRQ57 does not quiesce");
        let mut relay = self.relay.take().unwrap();
        super::relay(&mut Core0(self), &mut relay);
        self.relay = Some(relay);
        // The exception return: Linux may ring after the entry's last read of the mailbox.
        self.access(0);
        self.p0.active = false;
        if self.p0.enabled && self.level0() {
            self.p0.pending = true;
        }
    }

    fn enter_server(&mut self) {
        self.p1.pending = false;
        self.p1.active = true;
        self.p1.entries += 1;
        assert!(self.p1.entries < 64, "proc1's line does not quiesce");
        let (mut server, mut counters) = self.server.take().unwrap();
        irq::handle::<Proc1Line>(
            &mut server,
            &mut counters,
            &mut Core1(self),
            &mut RelayForce,
        );
        self.server = Some((server, counters));
        self.p1.active = false;
        // A level: the force still set pends the line again.
        self.p1.pending |= self.force;
    }

    /// Runs until nothing can act. Each step is a choice among the possible acts.
    fn run(&mut self) {
        loop {
            if self.spurious != 0 && self.p0.enabled && !self.p0.pending {
                self.spurious -= 1;
                self.p0.pending = true;
            }
            let acts = self.acts(None);
            if acts.is_empty() {
                break;
            }
            let choice = self.chooser.choose(acts.len());
            self.act(acts[choice]);
        }
    }

    fn requests(&self) -> u32 {
        self.server.as_ref().unwrap().1.stats.requests
    }
}

struct Core0<'a>(&'a mut Rig);
struct Core1<'a>(&'a mut Rig);

/// The registers both cores see.
fn read(rig: &mut Rig, address: usize) -> u32 {
    match address {
        PROC_EVENTS => u32::from(rig.events),
        PROC1_INTF => u32::from(rig.force),
        a => rig.get(a),
    }
}

fn write(rig: &mut Rig, core: u8, address: usize, value: u32) {
    let line = if core == 0 { &mut rig.p0 } else { &mut rig.p1 };
    match address {
        PROC_EVENTS_CLR => rig.events &= value & CHANNEL == 0,
        FORCE_SET => rig.force |= value & FORCE_BIT != 0,
        FORCE_CLR if !rig.stuck_force => rig.force &= value & FORCE_BIT == 0,
        FORCE_CLR => {}
        a if core == 0 && a == Proc0Line::ICER => line.enabled &= value & Proc0Line::BIT == 0,
        a if core == 0 && a == Proc0Line::ISPR => line.pending |= value & Proc0Line::BIT != 0,
        a if core == 1 && a == Proc1Line::ICER => line.enabled &= value & Proc1Line::BIT == 0,
        a if core == 1 && a == Proc1Line::ISPR => line.pending |= value & Proc1Line::BIT != 0,
        FREE_WORD => {
            assert_eq!(core, 1, "only proc1 writes the channel");
            if value & FREE != 0 {
                match rig.linux.in_flight() {
                    Some(k) => rig.linux.answers[k] += 1,
                    None => rig.linux.stray += 1,
                }
            }
            rig.words.insert(address, value);
        }
        a => {
            assert!(
                (SHMEM..SHMEM + 256).contains(&a) && core == 1,
                "core {core} wrote {a:#x}"
            );
            rig.words.insert(a, value);
        }
    }
}

impl Registers for Core0<'_> {
    fn read(&mut self, address: usize) -> u32 {
        self.0.access(0);
        read(self.0, address)
    }
    fn write(&mut self, address: usize, value: u32) {
        self.0.access(0);
        write(self.0, 0, address, value);
    }
}

impl irq::Io for Core0<'_> {
    fn set_priority(&mut self, _: usize, _: u8) {
        unreachable!()
    }
    fn publish(&mut self, _: u32) {
        panic!("proc0's relay published the server's state");
    }
    fn barrier(&mut self) {}
    fn relay_state(&mut self) -> u32 {
        unreachable!()
    }
    fn quarantine_relay(&mut self) {
        self.0.access(0);
        self.0.relay_state = QUARANTINED;
        self.0.writers.push(("RELAY_STATE", 0));
    }
}

impl Registers for Core1<'_> {
    fn read(&mut self, address: usize) -> u32 {
        self.0.access(1);
        read(self.0, address)
    }
    fn write(&mut self, address: usize, value: u32) {
        self.0.access(1);
        write(self.0, 1, address, value);
    }
}

impl irq::Io for Core1<'_> {
    fn set_priority(&mut self, _: usize, _: u8) {
        unreachable!()
    }
    fn publish(&mut self, word: u32) {
        self.0.plat_scmi = word;
        self.0.writers.push(("PLAT_SCMI", 1));
    }
    fn barrier(&mut self) {}
    fn relay_state(&mut self) -> u32 {
        self.0.access(1);
        self.0.relay_state
    }
    fn quarantine_relay(&mut self) {
        unreachable!()
    }
}

/// Runs `check` on every schedule with at most `budget` choices other than the first.
/// Returns the number of schedules.
fn explore(
    budget: usize,
    mut setup: impl FnMut(Chooser) -> Rig,
    mut check: impl FnMut(&Rig),
) -> usize {
    let mut prefix = Vec::new();
    let mut runs = 0;
    loop {
        let mut rig = setup(Chooser {
            prefix: prefix.clone(),
            taken: Vec::new(),
            budget,
        });
        rig.run();
        check(&rig);
        runs += 1;
        // The next schedule: the last choice point with an option left.
        let mut taken = rig.chooser.taken;
        loop {
            let Some((choice, options)) = taken.pop() else {
                return runs;
            };
            if choice + 1 < options {
                taken.push((choice + 1, options));
                break;
            }
        }
        prefix = taken.into_iter().map(|(c, _)| c).collect();
    }
}

/// Every request is answered exactly once, nothing else writes FREE, the counts agree, and no
/// quarantine: under a level and an edge input, for every schedule (exhaustive: 14,116
/// schedules for four requests under each). Writes take effect at once here, so the relay's
/// drain read is not needed for any of these properties: without it the schedules lose one
/// choice point and only the coverage check below notices (its purpose, fewer empty entries,
/// is HYP and left to the hardware run).
#[test]
fn no_lost_request() {
    const N: usize = 4;
    for delivery in [Delivery::Level, Delivery::Edge] {
        let mut seen = Vec::new();
        let runs = explore(
            usize::MAX,
            |chooser| Rig::new(delivery, N, chooser),
            |rig| {
                let schedule: Vec<_> = rig.chooser.taken.iter().map(|(c, _)| *c).collect();
                let at = format!("{delivery:?} schedule {schedule:?}");
                assert_eq!(rig.linux.sent, N, "{at}: Linux is waiting for a reply");
                assert_eq!(rig.linux.answers, [1; N], "{at}");
                assert_eq!(rig.linux.stray, 0, "{at}");
                assert_eq!(rig.requests(), N as u32, "{at}");
                assert_eq!(rig.relay.as_ref().unwrap().relays(), N as u32, "{at}");
                assert_eq!(rig.plat_scmi, PLAT_SCMI_SERVING | (N as u32) << 16, "{at}");
                assert_eq!(rig.relay_state, 0, "{at}");
                assert!(!rig.force && !rig.events, "{at}");
                seen.extend(rig.inside.iter().copied());
            },
        );
        // Linux rings while each handler runs, and proc1 answers inside the relay.
        for case in [(0, Act::Ring), (1, Act::Ring), (0, Act::Serve)] {
            assert!(
                seen.contains(&case),
                "{delivery:?}: no schedule with {case:?}"
            );
        }
        assert!(runs > 100, "{delivery:?}: {runs} schedules");
        std::println!("{delivery:?}: {runs} schedules");
    }
}

/// r4 #2: a ring after the relay entry's last read of the mailbox, before its exception return.
/// A `Level` or `Edge` input pends IRQ57 again and the request is relayed (`no_lost_request`).
/// An input that drops the assertion while IRQ57 is active loses it: the request waits in the
/// mailbox with IRQ57 idle until Linux times out. The relay's hot path cannot close that window
/// in software (any last check leaves one before the return, and R4 has 1 instruction left), so
/// the relay relies on RP1's IRQ57 being a level or an edge (HYP; a lost ring shows on hardware
/// as a Linux SCMI timeout).
#[test]
fn a_ring_at_the_relays_return_is_lost_only_if_the_input_drops_it() {
    let mut lost = 0;
    explore(
        usize::MAX,
        |chooser| Rig::new(Delivery::DropBeforeNvicWhileActive, 2, chooser),
        |rig| {
            if rig.linux.sent == 2 && rig.linux.answers == [1, 0] {
                assert!(rig.events && !rig.p0.pending && !rig.p0.active);
                lost += 1;
            }
        },
    );
    assert!(
        lost > 0,
        "the exception return is a choice point of the model"
    );
}

/// Up to 15 empty IRQ57 entries before each of several requests: each relayed request ends the
/// streak, so the relay never quarantines (design §3.2, as the server does).
#[test]
fn every_relayed_request_ends_the_empty_streak() {
    let mut rig = Rig::new(Delivery::Level, 0, Chooser::default());
    for _ in 0..3 {
        rig.spurious = 15;
        rig.linux.total += 1;
        rig.linux.answers.push(0);
        rig.run();
    }
    assert_eq!(rig.linux.answers, [1, 1, 1]);
    assert_eq!(rig.relay_state, 0);
    assert!(rig.p0.enabled);
    assert_eq!(rig.relay.as_ref().unwrap().streak(), 0);
}

/// The 16th empty entry in a row masks IRQ57, publishes the quarantine and forces proc1 once;
/// proc1 publishes Quarantined at that entry, and stops its own line. Nothing reaches the
/// channel.
#[test]
fn sixteen_empty_entries_quarantine_the_relay_and_proc1_publishes_it() {
    let runs = explore(
        usize::MAX,
        |chooser| {
            let mut rig = Rig::new(Delivery::Level, 0, chooser);
            rig.spurious = 16;
            rig
        },
        |rig| {
            assert!(!rig.p0.enabled);
            assert_eq!(rig.relay_state, QUARANTINED);
            assert_eq!(rig.plat_scmi, PLAT_SCMI_QUARANTINED);
            assert!(!rig.p1.enabled);
            assert_eq!(rig.p1.entries, 1);
            assert_eq!(rig.linux.stray, 0);
        },
    );
    // proc1 may also enter at each access of the relay's last entry.
    assert!(runs > 1, "{runs}");
}

/// The quarantine's force can merge with the force of a request proc1 has not acknowledged yet
/// (design §3.3): proc1 answers the request and still publishes the quarantine, because it reads
/// the relay's state at every publish, not only on an entry without a request.
#[test]
fn a_quarantine_merged_with_a_request_is_still_published() {
    let mut rig = Rig::new(Delivery::Level, 1, Chooser::default());
    // The request is relayed but proc1 is held: its line is masked.
    rig.p1.enabled = false;
    rig.run();
    assert!(rig.force);
    assert_eq!(rig.linux.answers, [0]);
    rig.spurious = 16;
    rig.run();
    assert_eq!(rig.relay_state, QUARANTINED);
    // proc1's hold ends: one entry serves the request and sees the quarantine.
    rig.p1.enabled = true;
    rig.run();
    assert_eq!(rig.linux.answers, [1]);
    assert_eq!(rig.p1.entries, 1);
    assert_eq!(rig.plat_scmi, PLAT_SCMI_QUARANTINED);
}

/// Linux's requests wait while proc1's line is held for any time; the force is a level, so they
/// are answered once it is released (design §6.1, the basis of row F2).
#[test]
fn a_held_server_answers_after_the_release() {
    let mut rig = Rig::new(Delivery::DropBeforeNvicWhileActive, 2, Chooser::default());
    rig.p1.enabled = false;
    rig.run();
    assert_eq!(rig.linux.sent, 1);
    assert_eq!(rig.p0.entries, 1);
    rig.p1.enabled = true;
    rig.run();
    assert_eq!(rig.linux.answers, [1, 1]);
    // proc0 never answers in proc1's place.
    assert!(
        rig.writers
            .iter()
            .all(|(word, core)| *word != "PLAT_SCMI" || *core == 1)
    );
}

/// One writer per shared word: PLAT_SCMI only proc1, RELAY_STATE only proc0, the channel only
/// proc1 (checked in `write`), across the schedules of a quarantine with requests.
#[test]
fn one_writer_per_status_word() {
    explore(
        3,
        |chooser| {
            let mut rig = Rig::new(Delivery::DropBeforeNvicWhileActive, 2, chooser);
            rig.spurious = 16;
            rig
        },
        |rig| {
            for (word, core) in &rig.writers {
                let owner = match *word {
                    "PLAT_SCMI" => 1,
                    "RELAY_STATE" => 0,
                    other => panic!("{other}"),
                };
                assert_eq!(*core, owner, "{word}");
            }
        },
    );
}

/// Handover M5: a force that never drops (its clear does not take, or something sets it again
/// and again) makes every proc1 entry a duplicate. Duplicates add to the empty streak on proc1's
/// line, so the 16th entry in a row without a request quarantines proc1's server instead of
/// holding proc1 at the SCMI priority without end; requests answered before keep working.
#[test]
fn a_force_that_never_drops_ends_in_quarantine() {
    let mut rig = Rig::new(Delivery::Level, 2, Chooser::default());
    rig.run();
    assert_eq!(rig.linux.answers, [1, 1]);
    rig.stuck_force = true;
    rig.force = true;
    let before = rig.p1.entries;
    rig.run();
    assert_eq!(rig.p1.entries - before, 16);
    let counters = &rig.server.as_ref().unwrap().1;
    assert_eq!(counters.stats.requests, 2);
    assert!(counters.stats.duplicates >= 16);
    assert!(!rig.p1.enabled);
    assert_eq!(rig.plat_scmi, PLAT_SCMI_QUARANTINED);
    assert_eq!(rig.linux.stray, 0);
    // The relay is not what stopped: proc0 relays on.
    assert_eq!(rig.relay_state, 0);
}
