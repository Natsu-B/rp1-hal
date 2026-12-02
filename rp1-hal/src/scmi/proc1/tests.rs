//! proc1's start against a fake: the line checks (design §3.4), the cold and repeated start, the
//! order of the handshake, and proc0's view of it when proc1 stops after any of its steps.
extern crate std;

use super::*;
use crate::scmi::{FREE, Registers, SHMEM, STATUS};
use rp1_proto::status::PLAT_SCMI_SERVING;
use std::{collections::BTreeMap, panic, vec::Vec};

const EPOCH: u32 = 6;
const HELD: u32 = 1 << 7;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Ev {
    Read(usize),
    Write(usize, u32),
    Publish(u32),
    Priority(usize, u8),
    Ready(u32),
    Refused(u32, [u32; 3]),
    Event,
    Install { held: u32, clear: bool },
}

/// The registers and start words proc1 sees. After `stop_after` steps proc1 stops (a panic, so
/// that the product's start ends wherever it is).
struct Fake {
    regs: BTreeMap<usize, u32>,
    quiesced: u32,
    /// What proc0 published in `failed`, and after how many waits.
    failed: u32,
    fail_at: u32,
    held: u32,
    ready: u32,
    refused: u32,
    busy: [u32; 3],
    trace: Vec<Ev>,
    stop_after: usize,
    /// Events proc1 waited for before `quiesced` was the epoch.
    waits: u32,
    /// `quiesced` becomes the epoch after this many waits.
    quiesce_at: u32,
    /// A force that the CLR alias does not clear.
    stuck: bool,
}

struct Stopped;

impl Fake {
    fn new() -> Self {
        Self {
            regs: BTreeMap::new(),
            quiesced: 0,
            failed: 0,
            fail_at: u32::MAX,
            held: HELD,
            ready: 0,
            refused: 0,
            busy: [0; 3],
            trace: Vec::new(),
            stop_after: usize::MAX,
            waits: 0,
            quiesce_at: 0,
            stuck: false,
        }
    }
    fn step(&mut self, ev: Ev) {
        if self.trace.len() == self.stop_after {
            panic::panic_any(Stopped);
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
}

impl Registers for Fake {
    fn read(&mut self, address: usize) -> u32 {
        self.step(Ev::Read(address));
        match address {
            PROC1_INTS => self.get(PROC1_INTF) | (self.get(0x400d_4100) & self.get(PROC1_INTE)),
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

impl Io for Fake {
    fn set_priority(&mut self, ipr: usize, value: u8) {
        self.step(Ev::Priority(ipr, value));
    }
    fn publish(&mut self, word: u32) {
        self.step(Ev::Publish(word));
    }
    fn barrier(&mut self) {}
    fn relay_state(&mut self) -> u32 {
        0
    }
    fn quarantine_relay(&mut self) {
        unreachable!()
    }
}

impl Proc1Io for Fake {
    fn epoch(&mut self) -> u32 {
        EPOCH
    }
    fn quiesced(&mut self) -> u32 {
        if self.waits >= self.quiesce_at {
            self.quiesced = EPOCH;
        }
        self.quiesced
    }
    fn failed(&mut self) -> u32 {
        if self.waits >= self.fail_at {
            self.failed = EPOCH;
        }
        self.failed
    }
    fn held(&mut self) -> u32 {
        self.held
    }
    fn ready(&mut self) -> u32 {
        self.ready
    }
    fn set_ready(&mut self, epoch: u32) {
        self.step(Ev::Ready(epoch));
        self.ready = epoch;
    }
    fn refuse(&mut self, epoch: u32, busy: [u32; 3]) {
        self.step(Ev::Refused(epoch, busy));
        self.busy = busy;
        self.refused = epoch;
    }
    fn send_event(&mut self) {
        self.step(Ev::Event);
    }
    fn wait_for_event(&mut self) {
        self.waits += 1;
    }
    fn install(&mut self, held: u32, clear_channel: bool) {
        self.step(Ev::Install {
            held,
            clear: clear_channel,
        });
        if clear_channel {
            self.regs.insert(SHMEM + 4 * STATUS, FREE);
        }
    }
}

/// proc0's view of the fake's start words, through the product's probe.
fn readiness_of(f: &Fake) -> Option<Result<(), ScmiNotReady>> {
    let h = Handshake::new();
    h.ready.store(f.ready);
    h.refused.store(f.refused);
    for (word, value) in h.busy.iter().zip(f.busy) {
        word.store(value);
    }
    readiness(&h, EPOCH)
}

const LINE_IPR: usize = 0xe000_e400 + 1;
const ISER0: usize = 0xe000_e100;
const ICPR0: usize = 0xe000_e280;

#[test]
fn cold_start_installs_publishes_enables_then_reports_ready() {
    let mut f = Fake::new();
    f.quiesce_at = 3;
    assert_eq!(start(&mut f, Priority::Six), Ok(Start::Cold));
    assert_eq!(
        f.waits, 3,
        "proc1 waits in WFE until the endpoint is quiesced"
    );
    assert_eq!(
        f.trace,
        [
            Ev::Read(PROC1_INTE),
            Ev::Read(PROC1_INTF),
            Ev::Read(PROC1_INTS),
            Ev::Install {
                held: HELD,
                clear: true
            },
            Ev::Publish(PLAT_SCMI_SERVING),
            Ev::Priority(LINE_IPR, 6 << 5),
            Ev::Write(ICPR0, 1 << 1),
            Ev::Write(ISER0, 1 << 1),
            Ev::Ready(EPOCH),
            Ev::Event,
        ]
    );
    assert_eq!(readiness_of(&f), Some(Ok(())));
}

/// A force left by an earlier image is cleared through the CLR alias and read back before the
/// server is installed; no other register of the bank is written.
#[test]
fn a_stale_force_is_cleared_before_the_install() {
    let mut f = Fake::new();
    f.regs.insert(PROC1_INTF, FORCE_BIT);
    assert_eq!(start(&mut f, Priority::Six), Ok(Start::Cold));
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
/// does not clear. The line stays disabled, nothing is installed or published, and proc0 reads
/// the values.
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
        let mut f = Fake::new();
        setup(&mut f);
        let [inte, intf, ints] = busy;
        let refused = ScmiNotReady::RelayLineBusy { inte, intf, ints };
        assert_eq!(start(&mut f, Priority::Six), Err(refused), "{name}");
        assert_eq!(readiness_of(&f), Some(Err(refused)), "{name}");
        assert_eq!(f.ready, 0, "{name}");
        assert_eq!(f.trace.last(), Some(&Ev::Event), "{name}");
        for ev in &f.trace {
            assert!(
                !matches!(ev, Ev::Install { .. } | Ev::Publish(_) | Ev::Priority(..))
                    && *ev != Ev::Write(ISER0, 1 << 1)
                    && !matches!(ev, Ev::Write(PROC1_INTE, _)),
                "{name}: {ev:?}"
            );
        }
    }
}

/// A start in an epoch that already reported ready leaves the channel and a pending force as
/// they are: no channel clear, no line check, no second ready.
#[test]
fn a_second_start_in_the_epoch_keeps_the_channel() {
    let mut f = Fake::new();
    f.ready = EPOCH;
    f.regs.insert(PROC1_INTF, FORCE_BIT);
    f.regs.insert(SHMEM + 4 * STATUS, 0);
    assert_eq!(start(&mut f, Priority::Six), Ok(Start::Again));
    assert!(f.trace.contains(&Ev::Install {
        held: HELD,
        clear: false
    }));
    assert_eq!(f.get(PROC1_INTF), FORCE_BIT);
    assert_eq!(f.get(SHMEM + 4 * STATUS), 0);
    assert!(
        !f.trace
            .iter()
            .any(|e| matches!(e, Ev::Ready(_) | Ev::Read(_)))
    );
}

/// The ready report of another epoch, or no report, is not ready.
#[test]
fn only_this_epochs_report_counts() {
    let mut f = Fake::new();
    assert_eq!(readiness_of(&f), None);
    f.ready = EPOCH - 2;
    f.refused = EPOCH - 2;
    assert_eq!(readiness_of(&f), None);
}

/// Design §6.2, `ltssm_waits_for_the_scmi_owner`: proc1 stops after each of its steps in turn;
/// proc0 reports ready only when proc1 got to its ready report, and by then the server is
/// installed, Serving published and the line enabled. Otherwise proc0's start fails and leaves
/// LTSSM enable at 0 (`platform::tests::start_waits_for_proc1`).
#[test]
fn proc0_sees_ready_only_after_the_whole_start() {
    let steps = {
        let mut f = Fake::new();
        start(&mut f, Priority::Six).unwrap();
        f.trace.len()
    };
    let hook = panic::take_hook();
    panic::set_hook(std::boxed::Box::new(|_| {}));
    for stop_after in 0..=steps {
        let mut f = Fake::new();
        f.stop_after = stop_after;
        let result = panic::catch_unwind(panic::AssertUnwindSafe(|| start(&mut f, Priority::Six)));
        let ready = readiness_of(&f) == Some(Ok(()));
        if ready {
            for ev in [Ev::Publish(PLAT_SCMI_SERVING), Ev::Write(ISER0, 1 << 1)] {
                assert!(f.position(&ev) < f.position(&Ev::Ready(EPOCH)));
            }
        }
        assert_eq!(
            ready,
            stop_after > f.position_or(&Ev::Ready(EPOCH)),
            "{stop_after}"
        );
        assert_eq!(result.is_ok(), stop_after == steps, "{stop_after}");
    }
    panic::set_hook(hook);
}

impl Fake {
    fn position_or(&self, wanted: &Ev) -> usize {
        self.trace
            .iter()
            .position(|e| e == wanted)
            .unwrap_or(usize::MAX)
    }
}

/// proc0's side: the held clocks are in place before `quiesced`, which proc1 waits for.
#[test]
fn quiesced_follows_the_held_clocks() {
    let h = Handshake::new();
    publish_quiesced(&h, EPOCH, HELD);
    assert_eq!((h.held.load(), h.quiesced.load()), (HELD, EPOCH));
}

/// Handover M6: proc1 waits in WFE for the quiesce only until proc0 published that it gave up
/// (`failed` = epoch, after a failed `prepare` or a `start` that stopped waiting). Then proc1
/// installs nothing, enables nothing and reports [`ScmiNotReady::Platform`]; a `failed` of
/// another epoch is not a failure. The wait ends at the first wake after the publication: each
/// publication comes with an event (`publish_failed`).
#[test]
fn proc1_does_not_wait_after_proc0_gave_up() {
    for (quiesce_at, fail_at) in [(u32::MAX, 0), (u32::MAX, 5), (0, 0), (3, 3)] {
        let mut f = Fake::new();
        f.quiesce_at = quiesce_at;
        f.fail_at = fail_at;
        assert_eq!(
            start(&mut f, Priority::Six),
            Err(ScmiNotReady::Platform),
            "{quiesce_at} {fail_at}"
        );
        assert_eq!(f.waits, fail_at);
        assert!(f.trace.is_empty(), "{:?}", f.trace);
        assert_eq!(readiness_of(&f), None);
    }
    let mut f = Fake::new();
    f.failed = EPOCH - 2;
    assert_eq!(start(&mut f, Priority::Six), Ok(Start::Cold));
    let h = Handshake::new();
    publish_failed(&h, EPOCH);
    assert_eq!(h.failed.load(), EPOCH);
}

/// Handover M6 / R2d D-5: a proc0 that parks on a panic or fault before its `prepare` published
/// `quiesced` publishes `failed` (with an event), so proc1 reports [`ScmiNotReady::Platform`]
/// instead of waiting; after the quiesce, or for the quiesce of another epoch, it publishes
/// nothing more.
#[test]
fn a_proc0_parked_before_the_quiesce_tells_proc1() {
    let h = Handshake::new();
    publish_parked(&h, EPOCH);
    assert_eq!(h.failed.load(), EPOCH);
    let mut f = Fake::new();
    f.failed = h.failed.load();
    assert_eq!(start(&mut f, Priority::Six), Err(ScmiNotReady::Platform));

    let h = Handshake::new();
    h.quiesced.store(EPOCH - 1);
    publish_parked(&h, EPOCH);
    assert_eq!(h.failed.load(), EPOCH);

    let h = Handshake::new();
    publish_quiesced(&h, EPOCH, HELD);
    publish_parked(&h, EPOCH);
    assert_eq!(h.failed.load(), 0);
}

/// The declared priority 7 is the priority of proc1's line.
#[test]
fn the_line_takes_the_declared_priority() {
    let mut f = Fake::new();
    assert_eq!(start(&mut f, Priority::Seven), Ok(Start::Cold));
    assert!(f.trace.contains(&Ev::Priority(LINE_IPR, 7 << 5)));
}
