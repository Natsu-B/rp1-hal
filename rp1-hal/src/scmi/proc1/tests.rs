//! proc1's start against a fake: the line checks (design §3.4), the cold and repeated start, and
//! a model of the handshake with proc0 (`World`): proc0's quiesce, decision or park at every
//! step of proc1's start and at every time around its deadlines, proc0 stopping without a word,
//! and the epoch after a wrap. The model checks agreement with the step 6 verdict and that
//! proc1 publishes Serving and arms its IRQ only after Go becomes visible.
extern crate std;

use super::*;
use crate::scmi::{FREE, Registers, SHMEM, STATUS};
use rp1_proto::status::PLAT_SCMI_SERVING;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    vec::Vec,
};

const EPOCH: u32 = 6;
const HELD: u32 = 1 << 7;
/// proc1's start begins at this TIMER value.
const T0: u64 = 0x1_0000_0000 - 3_000;
const QUIESCE_WAIT: u64 = SCMI_QUIESCE_WAIT_US as u64;
const HORIZON: u64 = DECIDE_US + DECISION_SLACK_US;

const LINE_IPR: usize = 0xe000_e400 + 1;
const ISER0: usize = 0xe000_e100;
const ICPR0: usize = 0xe000_e280;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Ev {
    Read(usize),
    Write(usize, u32),
    Publish(u32),
    Priority(usize, u8),
    Barrier,
    Event,
    Install { held: u32, clear: bool },
}

/// What proc0 does, and when: at the first of proc1's steps at or after `step` whose TIMER is
/// at or after `time`.
#[derive(Clone, Copy, Debug)]
struct At {
    step: usize,
    time: u64,
}

const NOW: At = At { step: 0, time: 0 };

#[derive(Clone, Copy, Debug)]
enum Proc0Act {
    /// `prepare` ends: held clocks and `quiesced`.
    Quiesce,
    /// `start`'s decision with its deadline `end` (the TIMER then is the decision's `now`).
    Decide {
        end: u64,
    },
    /// The same, once proc1 reported (or refused): proc0's wait for the report ended.
    OnReport {
        end: u64,
    },
    /// A decision whose TIMER read, store issue and visibility occupy separate steps.
    CaptureTime,
    Issue {
        end: u64,
    },
    MakeVisible,
    /// `prepare` failed.
    Fail,
    /// A park through the generated hook.
    Park,
}

/// proc0 and the shared TIMER, seen from proc1's fakes. Each register access, event, install,
/// clock read, probe and WFE wake of proc1 is a step; proc0 acts between steps.
struct World<'h> {
    h: &'h Handshake,
    epoch: u32,
    now: Cell<u64>,
    steps: Cell<usize>,
    proc0: RefCell<Vec<(At, Proc0Act)>>,
    /// The verdict of proc0's step 6, if it decided.
    verdict: Cell<Option<Result<(), ScmiNotReady>>>,
    captured: Cell<Option<u64>>,
    issued: Cell<Option<u32>>,
    /// The arm store is pending in the observer's view until this TIMER tick.
    arm_visibility: Cell<Option<(u64, u32)>>,
}

impl<'h> World<'h> {
    fn new(h: &'h Handshake, proc0: &[(At, Proc0Act)]) -> Self {
        Self {
            h,
            epoch: EPOCH,
            now: Cell::new(T0),
            steps: Cell::new(0),
            proc0: RefCell::new(proc0.to_vec()),
            verdict: Cell::new(None),
            captured: Cell::new(None),
            issued: Cell::new(None),
            arm_visibility: Cell::new(None),
        }
    }
    fn step(&self) {
        self.steps.set(self.steps.get() + 1);
        let (step, now) = (self.steps.get(), self.now.get());
        if let Some((visible_at, word)) = self.arm_visibility.get()
            && visible_at <= now
        {
            self.h.armed.store(word);
            self.arm_visibility.set(None);
        }
        let reported = readiness(self.h, self.epoch).is_some();
        let due = |(at, act): &(At, Proc0Act)| {
            let waits = matches!(act, Proc0Act::OnReport { .. }) && !reported;
            step >= at.step && now >= at.time && !waits
        };
        let acts: Vec<_> = self
            .proc0
            .borrow()
            .iter()
            .filter(|a| due(a))
            .copied()
            .collect();
        self.proc0.borrow_mut().retain(|a| !due(a));
        for (_, act) in acts {
            match act {
                Proc0Act::Quiesce => publish_quiesced(self.h, self.epoch, HELD),
                // `Decide`: proc0's wait ended without a report; its decision reads the words.
                Proc0Act::Decide { end } => {
                    let (verdict, _) =
                        decide(self.h, self.epoch, end, Err(timer::Error::Timeout), || now);
                    self.verdict.set(Some(verdict));
                }
                // `OnReport`: proc0's wait observed the report now.
                Proc0Act::OnReport { end } => {
                    let (verdict, _) = decide(self.h, self.epoch, end, Ok(now), || now);
                    self.verdict.set(Some(verdict));
                }
                Proc0Act::CaptureTime => self.captured.set(Some(now)),
                Proc0Act::Issue { end } => {
                    // From proc0's view, READY is visible and the decision store completes
                    // locally. proc1's view still has its original decision word.
                    let view = Handshake::new();
                    for (dest, source) in view.ready_at.iter().zip(&self.h.ready_at) {
                        dest.store(source.load());
                    }
                    view.ready.store(self.h.ready.load());
                    let captured = self.captured.get().unwrap();
                    let (verdict, _) =
                        decide(&view, self.epoch, end, Err(timer::Error::Timeout), || {
                            captured
                        });
                    self.issued.set(Some(view.decision.load()));
                    self.verdict.set(Some(verdict));
                }
                Proc0Act::MakeVisible => self.h.decision.store(self.issued.take().unwrap()),
                Proc0Act::Fail => publish_abort(self.h, self.epoch),
                Proc0Act::Park => publish_parked(self.h, self.epoch),
            }
        }
    }
    /// The next TIMER value at which proc0 acts (`now` if it acts at a later step).
    fn next_time(&self) -> Option<u64> {
        let now = self.now.get();
        // A decision on a report waits for a report that may never come.
        let reported = readiness(self.h, self.epoch).is_some();
        let acts = self.proc0.borrow();
        acts.iter()
            .filter(|(_, act)| reported || !matches!(act, Proc0Act::OnReport { .. }))
            .map(|(at, _)| at.time.max(now))
            .chain(self.arm_visibility.get().map(|(at, _)| at.max(now)))
            .min()
    }
    /// proc0 keeps running while proc1 services the deadline IRQ and returns to thread mode.
    fn advance_to(&self, resume: u64) {
        while let Some(t) = self.next_time().filter(|t| *t <= resume) {
            self.now.set(t);
            self.step();
        }
        self.now.set(resume);
    }
    /// proc0 goes on after proc1's start returned.
    fn finish(&self) {
        while let Some(t) = self.next_time() {
            self.now.set(t);
            self.step();
        }
    }
}

/// proc1's registers and events.
struct Fake<'w, 'h> {
    world: &'w World<'h>,
    regs: BTreeMap<usize, u32>,
    trace: Vec<Ev>,
    /// A force that the CLR alias does not clear.
    stuck: bool,
    line_checked_at: Option<u64>,
    /// Run proc0's deadline while proc1 is stopped just after the ISER write.
    proc0_wait_at_iser: bool,
    arm_wait: Option<Result<(), ScmiNotReady>>,
}

impl<'w, 'h> Fake<'w, 'h> {
    fn new(world: &'w World<'h>) -> Self {
        Self {
            world,
            regs: BTreeMap::new(),
            trace: Vec::new(),
            stuck: false,
            line_checked_at: None,
            proc0_wait_at_iser: false,
            arm_wait: None,
        }
    }
    fn step(&mut self, ev: Ev) {
        self.world.step();
        if ev == Ev::Write(ISER0, 1 << 1) || ev == Ev::Publish(PLAT_SCMI_SERVING) {
            assert_eq!(
                self.world.h.decision(self.world.epoch),
                Some(Decision::Go),
                "proc1 arms only on Go"
            );
        }
        self.trace.push(ev);
    }
    fn get(&self, address: usize) -> u32 {
        self.regs.get(&address).copied().unwrap_or(0)
    }
    fn writes(&self) -> Vec<(usize, u32)> {
        let w = self.trace.iter().filter_map(|e| match e {
            Ev::Write(a, v) => Some((*a, *v)),
            _ => None,
        });
        w.collect()
    }
    fn position(&self, wanted: &Ev) -> usize {
        self.trace.iter().position(|e| e == wanted).unwrap()
    }
    fn armed(&self) -> bool {
        self.trace.contains(&Ev::Write(ISER0, 1 << 1))
    }
}

impl Registers for Fake<'_, '_> {
    fn read(&mut self, address: usize) -> u32 {
        self.step(Ev::Read(address));
        match address {
            PROC1_INTS => {
                if let Some(at) = self.line_checked_at {
                    self.world.now.set(at);
                }
                self.get(PROC1_INTF) | (self.get(0x400d_4100) & self.get(PROC1_INTE))
            }
            a => self.get(a),
        }
    }
    fn write(&mut self, address: usize, value: u32) {
        self.step(Ev::Write(address, value));
        match address {
            FORCE_CLR if !self.stuck => {
                let intf = self.get(PROC1_INTF) & !value;
                self.regs.insert(PROC1_INTF, intf);
            }
            FORCE_CLR => {}
            a => {
                self.regs.insert(a, value);
            }
        }
    }
}

impl Io for Fake<'_, '_> {
    fn set_priority(&mut self, ipr: usize, value: u8) {
        self.step(Ev::Priority(ipr, value));
    }
    fn publish(&mut self, word: u32) {
        self.step(Ev::Publish(word));
    }
    fn barrier(&mut self) {
        self.step(Ev::Barrier);
        if self.proc0_wait_at_iser && self.armed() {
            assert_ne!(self.world.h.armed.load(), self.world.epoch);
            let mut clock = Clock::new(self.world);
            let wait = wait_for_arm(&mut clock, self.world.h, self.world.epoch, T0);
            crate::platform::tests::assert_relayed_start(wait, false);
            self.arm_wait = Some(wait);
        }
    }
    fn relay_state(&mut self) -> u32 {
        0
    }
    fn quarantine_relay(&mut self) {
        unreachable!()
    }
}

impl Proc1Io for Fake<'_, '_> {
    fn epoch(&mut self) -> u32 {
        self.world.epoch
    }
    fn send_event(&mut self) {
        if self.armed() {
            assert_eq!(self.world.h.armed.load(), self.world.epoch);
        }
        self.step(Ev::Event);
    }
    fn install(&mut self, held: u32, clear_channel: bool) {
        assert_eq!(self.world.h.decision(self.world.epoch), Some(Decision::Go));
        self.step(Ev::Install {
            held,
            clear: clear_channel,
        });
        if clear_channel {
            self.regs.insert(SHMEM + 4 * STATUS, FREE);
        }
    }
}

/// proc1's wait timer on the world's TIMER: a WFE wakes at proc0's next act or at the deadline.
struct Clock<'w, 'h> {
    world: &'w World<'h>,
    waits: u32,
    /// The wait fails (the alarm), and proc1 holds on the TIMER instead.
    broken: bool,
    polled_until: Option<u64>,
    irq_return_delay: u64,
    /// TIMER ticks between a successful probe and the wait's return: alarm cleanup, an IRQ.
    exit_delay: u64,
    /// The wait alarm's force bit is set: its line would re-enter at the first enable.
    forced: bool,
}

impl<'w, 'h> Clock<'w, 'h> {
    fn new(world: &'w World<'h>) -> Self {
        Self {
            world,
            waits: 0,
            broken: false,
            polled_until: None,
            irq_return_delay: 0,
            exit_delay: 0,
            forced: false,
        }
    }
}

impl HandshakeClock for Clock<'_, '_> {
    fn now(&mut self) -> u64 {
        self.world.step();
        self.world.now.get()
    }
    fn wait_until<T>(
        &mut self,
        end: u64,
        mut probe: impl FnMut() -> Option<T>,
    ) -> Result<Option<(T, u64)>, timer::Error> {
        if self.broken {
            return Err(timer::Error::AlarmUnavailable);
        }
        assert!(
            !self.forced,
            "the forced alarm line re-enters before any deadline is judged"
        );
        loop {
            self.world.step();
            if let Some(value) = probe() {
                return Ok(Some(self.observed(value)));
            }
            if self.world.now.get() >= end {
                return Ok(None);
            }
            let next = self.world.next_time().map_or(end, |t| t.min(end));
            self.waits += 1;
            if next == end {
                self.world
                    .advance_to(end.saturating_add(self.irq_return_delay));
                self.world.step();
                return Ok(probe().map(|value| self.observed(value)));
            }
            self.world.now.set(next);
        }
    }
    fn poll_until<T>(&mut self, end: u64, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
        self.polled_until = Some(end);
        loop {
            self.world.step();
            if let Some(value) = probe() {
                return Some(value);
            }
            if self.world.now.get() >= end {
                return None;
            }
            // Each poll reads the TIMER; between proc0's acts nothing changes.
            let next = self.world.next_time().map_or(end, |t| t.min(end));
            self.world.now.set(next.max(self.world.now.get() + 1));
        }
    }
    fn alarm_forced(&mut self) -> bool {
        self.world.step();
        self.forced
    }
}

impl Clock<'_, '_> {
    /// The TIMER read just after a successful probe, then the wait's own return.
    fn observed<T>(&mut self, value: T) -> (T, u64) {
        self.world.step();
        let seen_at = self.world.now.get();
        self.world.advance_to(seen_at + self.exit_delay);
        (value, seen_at)
    }
}

struct Run {
    result: Result<Start, ScmiNotReady>,
    trace: Vec<Ev>,
    armed: bool,
    verdict: Option<Result<(), ScmiNotReady>>,
    end_time: u64,
    waits: u32,
}

fn run_with(
    h: &Handshake,
    proc0: &[(At, Proc0Act)],
    setup: impl FnOnce(&mut Fake, &mut Clock),
    priority: Priority,
) -> Run {
    let world = World::new(h, proc0);
    let mut f = Fake::new(&world);
    let mut clock = Clock::new(&world);
    setup(&mut f, &mut clock);
    let result = start(&mut f, &mut clock, h, priority);
    let end_time = world.now.get();
    world.finish();
    Run {
        result,
        armed: f.armed(),
        trace: f.trace,
        verdict: world.verdict.get(),
        end_time,
        waits: clock.waits,
    }
}

fn run(proc0: &[(At, Proc0Act)]) -> Run {
    run_with(&Handshake::new(), proc0, |_, _| {}, Priority::Six)
}

/// With timely visibility and IRQ return, proc1 arms when step 6 allowed it and returns by
/// its deadlines.
fn assert_agrees(r: &Run, case: &str) {
    assert_eq!(r.result.is_ok(), r.armed, "{case}: {r:?}", r = r.result);
    assert_eq!(
        r.armed,
        r.verdict == Some(Ok(())),
        "{case}: {:?} {:?}",
        r.result,
        r.verdict
    );
    assert!(r.end_time <= T0 + QUIESCE_WAIT + HORIZON, "{case}");
}

/// A normal start: proc0 quiesced first and decides as soon as proc1 reports.
const NORMAL: [(At, Proc0Act); 2] = [
    (NOW, Proc0Act::Quiesce),
    (NOW, Proc0Act::OnReport { end: T0 + 10_000 }),
];

#[test]
fn cold_start_reports_ready_then_arms_on_go() {
    let h = Handshake::new();
    let r = run_with(&h, &NORMAL, |_, _| {}, Priority::Six);
    assert_eq!(r.result, Ok(Start::Cold));
    assert_eq!(
        r.trace,
        [
            Ev::Read(PROC1_INTE),
            Ev::Read(PROC1_INTF),
            Ev::Read(PROC1_INTS),
            Ev::Event,
            Ev::Install {
                held: HELD,
                clear: true
            },
            Ev::Publish(PLAT_SCMI_SERVING),
            Ev::Barrier,
            Ev::Priority(LINE_IPR, 6 << 5),
            Ev::Write(ICPR0, 1 << 1),
            Ev::Write(ISER0, 1 << 1),
            Ev::Barrier,
            Ev::Event,
        ]
    );
    assert_eq!(readiness(&h, EPOCH), Some(Ok(T0)));
    assert_eq!(r.verdict, Some(Ok(())));
    assert_eq!(h.armed.load(), EPOCH);
}

/// A force left by an earlier image is cleared through the CLR alias and read back before the
/// server is installed; no other register of the bank is written.
#[test]
fn a_stale_force_is_cleared_before_the_install() {
    let h = Handshake::new();
    let world = World::new(&h, &NORMAL);
    let mut f = Fake::new(&world);
    f.regs.insert(PROC1_INTF, FORCE_BIT);
    assert_eq!(
        start(&mut f, &mut Clock::new(&world), &h, Priority::Six),
        Ok(Start::Cold)
    );
    let clear = f.position(&Ev::Write(FORCE_CLR, FORCE_BIT));
    let install = f.position(&Ev::Install {
        held: HELD,
        clear: true,
    });
    assert!(clear < install);
    assert_eq!(f.trace[clear + 1], Ev::Read(PROC1_INTF));
    assert_eq!(f.get(PROC1_INTF), 0);
    let bank = |(a, _): &(usize, u32)| (0x400d_4000..0x400d_8000).contains(a);
    assert_eq!(
        f.writes().into_iter().filter(bank).collect::<Vec<_>>(),
        [(FORCE_CLR, FORCE_BIT)]
    );
}

/// The refusals of §3.4: `PROC1_INTE` not 0, a force other than the relay's, a force that
/// does not clear. The line stays disabled, nothing is installed or published, proc0 reads the
/// values and decides `Abort`.
#[test]
fn a_busy_line_is_refused_and_left_alone() {
    type Case = (&'static str, fn(&mut Fake), [u32; 3]);
    let cases: [Case; 3] = [
        (
            "inte",
            |f| _ = f.regs.insert(PROC1_INTE, 1 << 3),
            [1 << 3, 0, 0],
        ),
        (
            "foreign force",
            |f| _ = f.regs.insert(PROC1_INTF, 1 << 2),
            [0, 1 << 2, 1 << 2],
        ),
        (
            "stuck force",
            |f| {
                f.regs.insert(PROC1_INTF, FORCE_BIT);
                f.stuck = true;
            },
            [0, FORCE_BIT, FORCE_BIT],
        ),
    ];
    for (name, setup, busy) in cases {
        let h = Handshake::new();
        let r = run_with(&h, &NORMAL, |f, _| setup(f), Priority::Six);
        let [inte, intf, ints] = busy;
        let refused = ScmiNotReady::RelayLineBusy { inte, intf, ints };
        assert_eq!(r.result, Err(refused), "{name}");
        assert_eq!(r.verdict, Some(Err(refused)), "{name}");
        assert_eq!(readiness(&h, EPOCH), Some(Err(refused)), "{name}");
        assert_eq!(h.ready.load(), 0, "{name}");
        assert_eq!(r.trace.last(), Some(&Ev::Event), "{name}");
        for ev in &r.trace {
            assert!(
                !matches!(ev, Ev::Install { .. } | Ev::Publish(_) | Ev::Priority(..))
                    && !matches!(ev, Ev::Write(ISER0 | PROC1_INTE, _)),
                "{name}: {ev:?}"
            );
        }
    }
}

/// A start in an epoch that proc0 already decided `Go` leaves the channel and a pending force as
/// they are: no channel clear, no line check, no second report.
#[test]
fn a_second_start_in_the_epoch_keeps_the_channel() {
    let h = Handshake::new();
    h.decision.store(Decision::Go.word(EPOCH));
    let world = World::new(&h, &[]);
    let mut f = Fake::new(&world);
    f.regs.insert(PROC1_INTF, FORCE_BIT);
    f.regs.insert(SHMEM + 4 * STATUS, 0);
    assert_eq!(
        start(&mut f, &mut Clock::new(&world), &h, Priority::Six),
        Ok(Start::Again)
    );
    assert!(f.trace.contains(&Ev::Install {
        held: 0,
        clear: false
    }));
    assert!(f.armed());
    assert_eq!(f.get(PROC1_INTF), FORCE_BIT);
    assert_eq!(f.get(SHMEM + 4 * STATUS), 0);
    assert!(!f.trace.iter().any(|e| matches!(e, Ev::Read(_))));
    assert_eq!(h.ready.load(), 0);
    assert_eq!(h.armed.load(), EPOCH);
}

/// The report of another epoch, or no report, is not one; nor is a decision of another epoch.
#[test]
fn only_this_epochs_words_count() {
    let h = Handshake::new();
    assert_eq!(readiness(&h, EPOCH), None);
    h.ready.store(EPOCH - 2);
    h.refused.store(EPOCH - 2);
    assert_eq!(readiness(&h, EPOCH), None);
    for word in [0, EPOCH - 2, EPOCH - 1, EPOCH + 2, EPOCH + 3] {
        assert_eq!(Decision::of(word, EPOCH), None, "{word}");
    }
    assert_eq!(Decision::of(EPOCH, EPOCH), Some(Decision::Go));
    assert_eq!(Decision::of(EPOCH | 1, EPOCH), Some(Decision::Abort));
}

/// The first epoch after a wrap (rp1-proto's rule from 0xffff_fffe or 0xffff_ffff) is
/// not the image-load zero of the start words: proc0 sees no report and decides `Abort` when
/// proc1 does not report, and proc1 neither reads a decision into the zero word nor serves.
#[test]
fn the_epoch_after_a_wrap_matches_no_zero_word() {
    for old in [0xffff_fffe, 0xffff_ffff] {
        let epoch = rp1_proto::status::next_epoch(old, true);
        let h = Handshake::new();
        assert_eq!(readiness(&h, epoch), None, "{old:#x}");
        assert_eq!(h.decision(epoch), None, "{old:#x}");
        assert_eq!(
            decide(&h, epoch, T0, Err(timer::Error::Timeout), || T0),
            (Err(ScmiNotReady::Timeout), T0)
        );
        // proc1 against a zero handshake in which proc0 only quiesces, then stops.
        let h = Handshake::new();
        let mut world = World::new(&h, &[(NOW, Proc0Act::Quiesce)]);
        world.epoch = epoch;
        let mut f = Fake::new(&world);
        let mut clock = Clock::new(&world);
        assert_eq!(
            start(&mut f, &mut clock, &h, Priority::Six),
            Err(ScmiNotReady::Timeout),
            "{old:#x}"
        );
        assert!(!f.armed());
        assert_eq!(readiness(&h, epoch), Some(Ok(T0)));
    }
}

/// proc0's decision at every TIMER value around proc1's report and deadlines, with
/// proc0's own deadline before, at and after the report. Both sides agree in every case: a
/// report after proc0's deadline is never `Go`, a decision more than `DECIDE_US` after the
/// report is `Abort`, and a `Go` proc1 sees is always in time.
#[test]
fn the_decision_is_the_same_on_both_cores_at_every_time() {
    let r = T0; // proc0 quiesced first, so proc1 reports at T0.
    let times = [
        r,
        r + 1,
        r + DECIDE_US - 1,
        r + DECIDE_US,
        r + DECIDE_US + 1,
        r + HORIZON - 1,
        r + HORIZON,
        r + HORIZON + 1,
        r + HORIZON + 50_000,
    ];
    for end in [r - 1, r, r + 1, r + 10_000] {
        for time in times {
            let proc0 = [
                (NOW, Proc0Act::Quiesce),
                (At { step: 0, time }, Proc0Act::OnReport { end }),
            ];
            let out = run(&proc0);
            let case = std::format!("end {end:#x} decide at {time:#x}");
            assert_agrees(&out, &case);
            // proc0's wait observes the report at `time`, which must be by its deadline.
            let go = end >= time && time - r <= DECIDE_US;
            assert_eq!(out.armed, go, "{case}");
            if time > r + DECIDE_US {
                // A late decision is `Abort`; past the horizon proc1 had already stopped waiting.
                assert_eq!(out.verdict, Some(Err(ScmiNotReady::Timeout)), "{case}");
            }
            if time > r + HORIZON {
                assert_eq!(out.result, Err(ScmiNotReady::Timeout), "{case}");
            }
        }
    }
}

/// proc0's `Abort` (its `start` timed out, or `prepare` failed, or it parked) at every
/// step of proc1's start, including between proc1's check of the quiesce and its install, and
/// proc0's `Go` at every step: proc1 never arms on anything but `Go`, and always agrees.
#[test]
fn an_abort_or_go_at_any_step_of_proc1_agrees() {
    let steps = run(&NORMAL).trace.len() + 12;
    for step in 0..steps {
        let at = At { step, time: 0 };
        for act in [
            Proc0Act::Fail,
            Proc0Act::Park,
            Proc0Act::Decide { end: T0 - 1 },
        ] {
            let out = run(&[(NOW, Proc0Act::Quiesce), (at, act)]);
            assert!(!out.armed, "{step} {act:?}");
            assert!(out.result.is_err(), "{step} {act:?}");
        }
        let out = run(&[
            (NOW, Proc0Act::Quiesce),
            (at, Proc0Act::Decide { end: T0 + 10_000 }),
        ]);
        assert_agrees(&out, &std::format!("go at {step}"));
        // A decision before proc1's report sees no report: `Abort`, which proc1 follows.
        assert_eq!(out.armed, out.verdict == Some(Ok(())), "{step}");
    }
}

/// proc0 stops on a path that cannot notify (HardFault, `status::stop`, a hang): before
/// the quiesce proc1 gives up after its quiesce wait, after the quiesce at its decision
/// horizon. It never serves, and it never needs an event from proc0 to end.
#[test]
fn proc1_ends_its_wait_when_proc0_stops_without_a_word() {
    let out = run(&[]);
    assert_eq!(out.result, Err(ScmiNotReady::Timeout));
    assert_eq!(out.end_time, T0 + QUIESCE_WAIT);
    assert!(out.trace.is_empty(), "{:?}", out.trace);

    let out = run(&[(NOW, Proc0Act::Quiesce)]);
    assert_eq!(out.result, Err(ScmiNotReady::Timeout));
    assert_eq!(out.end_time, T0 + HORIZON);
    assert!(!out.armed);
}

/// Handover M6: a failed `prepare` or a park before the decision ends proc1's wait at the next
/// wake with [`ScmiNotReady::Platform`]; nothing is installed or enabled. A park after the
/// decision changes nothing.
#[test]
fn a_failed_prepare_or_a_park_tells_proc1_at_once() {
    for act in [Proc0Act::Fail, Proc0Act::Park] {
        let out = run(&[(At { step: 3, time: 0 }, act)]);
        assert_eq!(out.result, Err(ScmiNotReady::Platform), "{act:?}");
        assert!(out.trace.is_empty(), "{act:?}: {:?}", out.trace);
        assert!(out.end_time < T0 + QUIESCE_WAIT, "{act:?}");
    }
    let h = Handshake::new();
    h.decision.store(Decision::Go.word(EPOCH));
    publish_parked(&h, EPOCH);
    assert_eq!(h.decision(EPOCH), Some(Decision::Go));
    let h = Handshake::new();
    h.decision.store(Decision::Abort.word(EPOCH - 2));
    publish_parked(&h, EPOCH);
    assert_eq!(h.decision(EPOCH), Some(Decision::Abort));
}

/// A wait whose alarm fails polls the decision word on the TIMER until the horizon and then
/// reads it a last time: a `Go` ends the poll at once, none means `Timeout`.
#[test]
fn a_failed_wait_still_reads_the_final_decision() {
    // The phase before the report has published nothing: the error is proc1's.
    let out = run_with(
        &Handshake::new(),
        &NORMAL,
        |_, c| c.broken = true,
        Priority::Six,
    );
    assert_eq!(
        out.result,
        Err(ScmiNotReady::Wait(timer::Error::AlarmUnavailable))
    );
    assert!(out.trace.is_empty());
    for (decide_at, served) in [(T0 + 5, true), (T0 + HORIZON + 1, false)] {
        let h = Handshake::new();
        publish_quiesced(&h, EPOCH, HELD);
        let world = World::new(
            &h,
            &[(
                At {
                    step: 0,
                    time: decide_at,
                },
                Proc0Act::Decide { end: T0 + 10_000 },
            )],
        );
        let mut f = Fake::new(&world);
        let mut clock = Clock::new(&world);
        // Phase one finds the quiesce at once, then the alarm breaks.
        let result = start(
            &mut f,
            &mut FailsAfterFirst(&mut clock, false),
            &h,
            Priority::Six,
        );
        assert_eq!(clock.polled_until, Some(T0 + HORIZON), "{decide_at}");
        assert_eq!(result.is_ok(), served, "{decide_at}: {result:?}");
        // A `Go` ends the poll at once, none holds proc1 until the horizon.
        let returned = if served { decide_at } else { T0 + HORIZON };
        assert_eq!(world.now.get(), returned, "{decide_at}");
        assert_eq!(f.armed(), served);
        world.finish();
        assert_eq!(world.verdict.get().map(|v| v.is_ok()), Some(served));
    }
}

/// proc0's side: the held clocks are in place before `quiesced`, which proc1 waits for.
#[test]
fn quiesced_follows_the_held_clocks() {
    let h = Handshake::new();
    publish_quiesced(&h, EPOCH, HELD);
    assert_eq!((h.held.load(), h.quiesced.load()), (HELD, EPOCH));
}

/// proc0's decision from its own wait: a failed wait without a report is reported as the
/// wait's error, and a report that the decision itself reads by the deadline is `Go` even when
/// the wait failed. One it reads only after the deadline is `Abort`.
#[test]
fn proc0_decides_from_the_words_not_from_its_wait() {
    let h = Handshake::new();
    let alarm = Err(timer::Error::AlarmUnavailable);
    assert_eq!(
        decide(&h, EPOCH, T0, alarm, || T0).0,
        Err(ScmiNotReady::Wait(timer::Error::AlarmUnavailable))
    );
    assert_eq!(h.decision(EPOCH), Some(Decision::Abort));
    for (end, verdict, decision) in [
        (T0 + DECIDE_US, Ok(()), Decision::Go),
        (
            T0 + DECIDE_US - 1,
            Err(ScmiNotReady::Timeout),
            Decision::Abort,
        ),
    ] {
        let h = Handshake::new();
        h.ready_at[0].store(T0 as u32);
        h.ready_at[1].store((T0 >> 32) as u32);
        h.ready.store(EPOCH);
        let decided = decide(&h, EPOCH, end, alarm, || T0 + DECIDE_US);
        assert_eq!(decided, (verdict, T0 + DECIDE_US), "deadline {end}");
        assert_eq!(h.decision(EPOCH), Some(decision));
    }
}

/// proc0's wait saw the report at its deadline and returned later (alarm cleanup, an IRQ): the
/// TIMER of the probe that saw it, not the decision's, says whether proc0 observed it in time.
#[test]
fn proc0_judges_the_report_by_the_time_its_probe_saw_it() {
    let end = T0;
    for (seen, verdict, decision) in [
        (end, Ok(()), Decision::Go),
        (end + 1, Err(ScmiNotReady::Timeout), Decision::Abort),
    ] {
        let h = Handshake::new();
        h.ready_at[0].store(end as u32);
        h.ready_at[1].store((end >> 32) as u32);
        h.ready.store(EPOCH);
        let decided = decide(&h, EPOCH, end, Ok(seen), || end + 9);
        assert_eq!(decided, (verdict, end + 9), "seen at {seen}");
        assert_eq!(h.decision(EPOCH), Some(decision), "seen at {seen}");
    }
}

/// The declared priority 7 is the priority of proc1's line.
#[test]
fn the_line_takes_the_declared_priority() {
    let out = run_with(&Handshake::new(), &NORMAL, |_, _| {}, Priority::Seven);
    assert_eq!(out.result, Ok(Start::Cold));
    assert!(out.trace.contains(&Ev::Priority(LINE_IPR, 7 << 5)));
}

/// proc1 waits in WFE between proc0's acts: one wake per act, none while nothing changes.
#[test]
fn proc1_sleeps_until_proc0_acts() {
    let out = run(&[
        (
            At {
                step: 0,
                time: T0 + 500,
            },
            Proc0Act::Quiesce,
        ),
        (
            At {
                step: 0,
                time: T0 + 900,
            },
            Proc0Act::Decide { end: T0 + 10_000 },
        ),
    ]);
    assert_eq!(out.result, Ok(Start::Cold));
    assert_eq!(out.waits, 2);
}

#[test]
fn quiesce_has_to_be_observed_before_the_deadline() {
    let end = T0 + QUIESCE_WAIT;
    for (at, return_delay, expected) in [
        (end - 1, 0, Ok(Start::Cold)),
        (end, 0, Err(ScmiNotReady::Timeout)),
        (end + 1, 1, Err(ScmiNotReady::Timeout)),
        (end + 1, 50, Err(ScmiNotReady::Timeout)),
    ] {
        let h = Handshake::new();
        let out = run_with(
            &h,
            &[
                (At { step: 0, time: at }, Proc0Act::Quiesce),
                (NOW, Proc0Act::OnReport { end: at + 10_000 }),
            ],
            |_, c| c.irq_return_delay = return_delay,
            Priority::Six,
        );
        assert_eq!(
            out.result, expected,
            "quiesce {at}, IRQ return +{return_delay}"
        );
        assert_eq!(out.armed, expected.is_ok());
        assert_eq!(readiness(&h, EPOCH).is_some(), expected.is_ok());
    }
}

#[test]
fn decision_visibility_and_deadline_irq_return_are_independent() {
    let capture = T0 + DECIDE_US;
    let horizon = T0 + HORIZON;
    for (visible, irq_return_delay, arms) in [
        (horizon - 1, 0, true),
        (horizon, 0, true),
        (horizon + 1, 0, false),
        (horizon + 1, 1, true),
        (horizon + 2, 1, false),
    ] {
        for issue in [capture + 1, visible - 1] {
            let when = |time| At { step: 0, time };
            let out = run_with(
                &Handshake::new(),
                &[
                    (NOW, Proc0Act::Quiesce),
                    (when(capture), Proc0Act::CaptureTime),
                    (
                        when(issue),
                        Proc0Act::Issue {
                            end: T0 + DECIDE_US,
                        },
                    ),
                    (when(visible), Proc0Act::MakeVisible),
                ],
                |_, c| c.irq_return_delay = irq_return_delay,
                Priority::Six,
            );
            // proc0 uses the captured tick, even when issue is after the decision deadline.
            assert_eq!(out.verdict, Some(Ok(())));
            assert_eq!(
                out.armed, arms,
                "store visible {visible}, IRQ return +{irq_return_delay}"
            );
            assert_eq!(
                out.result,
                if arms {
                    Ok(Start::Cold)
                } else {
                    Err(ScmiNotReady::Timeout)
                }
            );
        }
    }
}

#[test]
fn a_deadline_overflow_returns_a_wait_error_before_ready() {
    for during_line_check in [false, true] {
        let h = Handshake::new();
        let world = World::new(&h, &NORMAL);
        let mut fake = Fake::new(&world);
        if during_line_check {
            fake.line_checked_at = Some(u64::MAX);
        } else {
            world.now.set(u64::MAX);
        }
        let result = start(&mut fake, &mut Clock::new(&world), &h, Priority::Six);
        assert_eq!(
            result,
            Err(ScmiNotReady::Wait(timer::Error::InvalidDeadline))
        );
        assert_eq!((h.ready.load(), h.armed.load()), (0, 0));
        assert!(!fake.armed());
    }
}

#[test]
fn arm_visibility_and_deadline_irq_return_are_independent() {
    let completed = Handshake::new();
    let out = run_with(&completed, &NORMAL, |_, _| {}, Priority::Six);
    assert_eq!(out.result, Ok(Start::Cold));
    let end = T0 + u64::from(SCMI_ARM_US);
    for (visible, irq_return_delay, expected) in [
        (end - 1, 0, Ok(())),
        (end, 0, Err(ScmiNotReady::ArmTimeout)),
        (end + 1, 0, Err(ScmiNotReady::ArmTimeout)),
        (end + 1, 10, Err(ScmiNotReady::ArmTimeout)),
    ] {
        let observer = Handshake::new();
        let world = World::new(&observer, &[]);
        world
            .arm_visibility
            .set(Some((visible, completed.armed.load())));
        let mut clock = Clock::new(&world);
        clock.irq_return_delay = irq_return_delay;
        assert_eq!(
            wait_for_arm(&mut clock, &observer, EPOCH, T0),
            expected,
            "visible {visible}, IRQ return +{irq_return_delay}"
        );
    }
}

#[test]
fn go_then_arm_timeout_then_late_publication_keeps_linux_disconnected() {
    let h = Handshake::new();
    let world = World::new(&h, &NORMAL);
    let mut f = Fake::new(&world);
    f.proc0_wait_at_iser = true;
    assert_eq!(
        start(&mut f, &mut Clock::new(&world), &h, Priority::Six),
        Ok(Start::Cold)
    );
    assert_eq!(f.arm_wait, Some(Err(ScmiNotReady::ArmTimeout)));
    assert_eq!(h.decision(EPOCH), Some(Decision::Go));
    assert!(f.armed());
    assert_eq!(h.armed.load(), EPOCH);
}

#[test]
fn terminal_fault_after_ready_blocks_start_even_with_a_stale_arm_report() {
    for armed in [0, EPOCH - 2] {
        let h = Handshake::new();
        h.ready_at[0].store(T0 as u32);
        h.ready_at[1].store((T0 >> 32) as u32);
        h.ready.store(EPOCH);
        h.armed.store(armed);
        // proc1 took a terminal fault after READY, with no further writes for this epoch.
        assert_eq!(decide(&h, EPOCH, T0, Ok(T0), || T0), (Ok(()), T0));
        let world = World::new(&h, &[]);
        let wait = wait_for_arm(&mut Clock::new(&world), &h, EPOCH, T0);
        assert_eq!(wait, Err(ScmiNotReady::ArmTimeout));
        assert_eq!(world.now.get(), T0 + u64::from(SCMI_ARM_US));
        assert_eq!(h.decision(EPOCH), Some(Decision::Go));
        assert_eq!(h.armed.load(), armed);
        crate::platform::tests::assert_relayed_start(wait, false);
    }
}

#[test]
fn endpoint_link_timeout_follows_an_accepted_arm_report() {
    let h = Handshake::new();
    let world = World::new(&h, &NORMAL);
    let mut f = Fake::new(&world);
    assert_eq!(
        start(&mut f, &mut Clock::new(&world), &h, Priority::Six),
        Ok(Start::Cold)
    );
    let wait = wait_for_arm(&mut Clock::new(&world), &h, EPOCH, T0);
    assert!(f.armed());
    assert_eq!(wait, Ok(()));
    crate::platform::tests::assert_relayed_start(wait, true);
    crate::platform::tests::assert_relayed_start(wait, false);
}

#[test]
fn invalid_arm_deadline_or_alarm_error_stops_before_link() {
    let h = Handshake::new();
    h.armed.store(EPOCH);
    let world = World::new(&h, &[]);
    let mut clock = Clock::new(&world);
    clock.broken = true;
    for (decided_at, error) in [
        (
            u64::MAX - u64::from(SCMI_ARM_US) + 1,
            timer::Error::InvalidDeadline,
        ),
        (T0, timer::Error::AlarmUnavailable),
    ] {
        let wait = wait_for_arm(&mut clock, &h, EPOCH, decided_at);
        assert_eq!(wait, Err(ScmiNotReady::Wait(error)));
        crate::platform::tests::assert_relayed_start(wait, false);
    }
}

/// The probe reads the word before the deadline, and the wait returns after it
/// (alarm cleanup, an IRQ). The read in time counts, for proc0's arm wait and proc1's quiesce.
#[test]
fn a_word_read_before_the_deadline_counts_when_the_wait_returns_after_it() {
    let h = Handshake::new();
    let world = World::new(&h, &[]);
    let end = T0 + u64::from(SCMI_ARM_US);
    world.arm_visibility.set(Some((end - 1, EPOCH)));
    let mut clock = Clock::new(&world);
    clock.exit_delay = 10;
    assert_eq!(wait_for_arm(&mut clock, &h, EPOCH, T0), Ok(()));
    assert!(world.now.get() >= end);

    let end = T0 + QUIESCE_WAIT;
    let out = run_with(
        &Handshake::new(),
        &[
            (
                At {
                    step: 0,
                    time: end - 1,
                },
                Proc0Act::Quiesce,
            ),
            (NOW, Proc0Act::OnReport { end: end + 10_000 }),
        ],
        |_, c| c.exit_delay = 10,
        Priority::Six,
    );
    assert_eq!(out.result, Ok(Start::Cold));
}

/// proc1's decision wait fails just after READY and proc0 decides `Go` at once.
/// proc1 still arms within proc0's arm deadline.
#[test]
fn a_failed_decision_wait_still_arms_within_the_arm_deadline() {
    let h = Handshake::new();
    publish_quiesced(&h, EPOCH, HELD);
    let decide_at = T0 + 5;
    let world = World::new(
        &h,
        &[(
            At {
                step: 0,
                time: decide_at,
            },
            Proc0Act::Decide { end: T0 + 10_000 },
        )],
    );
    let mut f = Fake::new(&world);
    let mut clock = Clock::new(&world);
    let result = start(
        &mut f,
        &mut FailsAfterFirst(&mut clock, false),
        &h,
        Priority::Six,
    );
    assert_eq!(result, Ok(Start::Cold));
    assert_eq!(world.verdict.get(), Some(Ok(())));
    assert!(
        world.now.get() < decide_at + u64::from(SCMI_ARM_US),
        "armed at {}",
        world.now.get() - T0
    );
}

/// A force left on proc1's wait alarm (HYP on hardware: whether one survives into proc1's
/// start) would make its line re-enter from the first enable on, before any
/// deadline is judged. The start refuses it before its first wait.
#[test]
fn a_forced_wait_alarm_is_refused_before_the_first_wait() {
    let out = run_with(
        &Handshake::new(),
        &NORMAL,
        |_, c| c.forced = true,
        Priority::Six,
    );
    assert_eq!(
        out.result,
        Err(ScmiNotReady::Wait(timer::Error::AlarmUnavailable))
    );
    assert!(out.trace.is_empty());
    assert_eq!(out.waits, 0);
}

/// A force left on proc0's wait alarm (HYP on hardware, as for proc1): proc0 refuses before its
/// first wait and publishes `Abort`, so proc1 ends its start at once instead of at its horizon.
#[test]
fn proc0_refuses_a_forced_wait_alarm_and_tells_proc1() {
    let h = Handshake::new();
    let world = World::new(&h, &[]);
    let mut clock = Clock::new(&world);
    assert_eq!(refuse_forced_wait(&mut clock, &h, EPOCH), Ok(()));
    assert_eq!(h.decision(EPOCH), None);
    clock.forced = true;
    assert_eq!(
        refuse_forced_wait(&mut clock, &h, EPOCH),
        Err(ScmiNotReady::Wait(timer::Error::AlarmUnavailable))
    );
    assert_eq!(h.decision(EPOCH), Some(Decision::Abort));
    let out = run_with(&h, &[], |_, _| {}, Priority::Six);
    assert_eq!(out.result, Err(ScmiNotReady::Platform));
    assert!(!out.armed);
}

/// proc1 sampled `ready_at` by proc0's deadline, but proc0 observes the report
/// only after it. proc0 did not see READY by its deadline: `Abort`, which proc1 follows.
#[test]
fn a_ready_report_observed_after_the_deadline_is_aborted() {
    for (seen, go) in [(T0, true), (T0 + 1, false)] {
        let out = run(&[
            (NOW, Proc0Act::Quiesce),
            (
                At {
                    step: 0,
                    time: seen,
                },
                Proc0Act::OnReport { end: T0 },
            ),
        ]);
        assert_agrees(&out, &std::format!("seen at {seen}"));
        assert_eq!(out.armed, go, "seen at {seen}");
    }
}

/// The first wait succeeds, every later one fails (the alarm broke after the quiesce).
struct FailsAfterFirst<'c, 'w, 'h>(&'c mut Clock<'w, 'h>, bool);

impl HandshakeClock for FailsAfterFirst<'_, '_, '_> {
    fn now(&mut self) -> u64 {
        self.0.now()
    }
    fn wait_until<T>(
        &mut self,
        end: u64,
        probe: impl FnMut() -> Option<T>,
    ) -> Result<Option<(T, u64)>, timer::Error> {
        self.0.broken = self.1;
        self.1 = true;
        self.0.wait_until(end, probe)
    }
    fn poll_until<T>(&mut self, end: u64, probe: impl FnMut() -> Option<T>) -> Option<T> {
        self.0.poll_until(end, probe)
    }
    fn alarm_forced(&mut self) -> bool {
        self.0.alarm_forced()
    }
}
