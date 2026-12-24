//! The lease against a fake RP1: `rp1_proto`'s monitor over an anonymous link page, ticked by a
//! fake clock. Every access of the client is traced.
use super::*;
use crate::tests::{
    anon_with_file, firmware, note,
    trace::{self, Op},
};
use clock::Peer;
use rp1_proto::{
    note::{Note, SAFETY, SafetyRecord, crc32},
    safety::lease::{State, Timing, Watch, Watcher},
    status, wake,
};
use std::{cell::RefCell, os::unix::net::UnixStream};

/// The client's clock. It moves only in a sleep; `peer` runs at each multiple of S it passes.
pub(super) mod clock {
    use std::cell::RefCell;

    pub(super) type Peer = Box<dyn FnMut(u64)>;
    struct Fake {
        now: u64,
        next_tick: u64,
        peer: Peer,
    }
    thread_local! {
        static FAKE: RefCell<Option<Fake>> = const { RefCell::new(None) };
    }
    pub(super) const PERIOD: u64 = 5_000;

    pub(super) fn start(peer: Peer) {
        let fake = Fake {
            now: 0,
            next_tick: 0,
            peer,
        };
        FAKE.with(|slot| *slot.borrow_mut() = Some(fake));
        sleep(0);
    }
    pub(in crate::lease) fn now() -> Option<u64> {
        FAKE.with(|slot| slot.borrow().as_ref().map(|fake| fake.now))
    }
    pub(in crate::lease) fn sleep(us: u64) -> bool {
        FAKE.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(fake) = slot.as_mut() else {
                return false;
            };
            let end = fake.now + us;
            while fake.next_tick <= end {
                let at = fake.next_tick;
                crate::tests::trace::paused(|| (fake.peer)(at));
                fake.next_tick += PERIOD;
            }
            fake.now = end;
            true
        })
    }
}

const RECORD: LeaseRecord = LeaseRecord {
    monitor: 0,
    lease_ms: 100,
    period_us: clock::PERIOD as u32,
};
const SECOND: Duration = Duration::from_secs(1);
const LEASE: usize = Word::Lease.offset();
const SAFE_STATE: usize = Word::SafeState.offset();

/// RP1's monitor and an owner that prepares at once.
struct Rp1 {
    page: Rc<Mapping>,
    watcher: Watcher,
    prep: u32,
    /// Trips a core reported.
    latch: u32,
    /// Every arm the outputs were released for.
    released: Rc<RefCell<Vec<u32>>>,
}
impl Rp1 {
    fn tick(&mut self, now: u64) {
        let timing = Timing {
            period: clock::PERIOD,
            lease: 1_000 * u64::from(RECORD.lease_ms),
            prepare: 60_000,
            offer_gap: Timing::OFFER_GAP,
        };
        let mut watcher = self.watcher.clone();
        watcher.tick(&timing, self, now);
        self.watcher = watcher;
    }
}
impl Watch for Rp1 {
    fn lease(&mut self) -> u32 {
        self.page.read(LEASE)
    }
    fn local_arm(&mut self) -> u32 {
        unreachable!()
    }
    fn latch(&mut self, core: usize) -> u32 {
        if core == 0 { self.latch } else { 0 }
    }
    fn conditions(&mut self) -> bool {
        true
    }
    fn prepared(&mut self) -> u32 {
        self.prep
    }
    fn set_acked(&mut self, _: usize, _: u32) {}
    fn set_prep(&mut self, arm: u32) {
        self.prep = arm;
    }
    fn publish(&mut self, word: Word, value: u32) {
        self.page.write(word.offset(), value);
    }
    fn barrier(&mut self) {}
    fn force(&mut self) {}
    fn release(&mut self, arm: u32, _: [u32; 2]) -> bool {
        self.released.borrow_mut().push(arm);
        true
    }
}

/// `note` with a lease in its SAFETY record. The region is on the owner's core: a monitor has none.
fn leased_note() -> Vec<u8> {
    let mut bytes = note([Some(27), None], &[("target", 2, false)]);
    let value = Note::parse(&bytes).unwrap().get(SAFETY).unwrap().value;
    let start = value.as_ptr() as usize - bytes.as_ptr() as usize;
    let safety = SafetyRecord {
        outputs: true,
        lease: Some(RECORD),
    };
    bytes[start..start + SafetyRecord::LEN].copy_from_slice(&safety.encode());
    let crc = crc32(&bytes[32..]).to_le_bytes();
    bytes[20..24].copy_from_slice(&crc);
    bytes
}

struct Rig {
    firmware: Firmware,
    page: Rc<Mapping>,
    released: Rc<RefCell<Vec<u32>>>,
    _irq: UnixStream,
}
impl Rig {
    /// Both cores running; `peer` instead of RP1's monitor.
    fn with_peer(peer: impl FnOnce(&Rc<Mapping>, Rc<RefCell<Vec<u32>>>) -> Peer) -> Self {
        let page = anon_with_file(crate::LINK_PAGE, tempfile::tempfile().unwrap());
        for block in status::BLOCKS {
            page.write(block + status::STATE, status::CoreState::Running.word());
        }
        let released = Rc::default();
        clock::start(peer(&page, Rc::clone(&released)));
        let (session, irq) = crate::tests::session_on(page.clone(), wake::LATCHED_WAKE);
        Self {
            firmware: firmware(leased_note(), Some(session)),
            page,
            released,
            _irq: irq,
        }
    }
    /// RP1 with its monitor. `before` runs ahead of each tick. The monitor offers
    /// arm 1 by the time a client looks.
    fn with(mut before: impl FnMut(&mut Rp1, u64) + 'static) -> Self {
        let rig = Self::with_peer(|page, released| {
            let mut rp1 = Rp1 {
                page: page.clone(),
                watcher: Watcher::new(),
                prep: 0,
                latch: 0,
                released,
            };
            Box::new(move |now| {
                before(&mut rp1, now);
                rp1.tick(now);
            })
        });
        Clock::sleep(20_000);
        rig
    }
    fn new() -> Self {
        Self::with(|_, _| {})
    }
    fn lease(&self) -> Lease {
        self.firmware.lease().unwrap()
    }
    fn armed(&self) -> (Lease, Arm) {
        let mut lease = self.lease();
        let arm = lease.arm(3 * SECOND).unwrap();
        (lease, arm)
    }
    fn state(&self) -> SafeState {
        SafeState::from_word(self.page.read(SAFE_STATE)).unwrap()
    }
}

/// The client's stores while `f` runs, and its result.
fn stores<T>(f: impl FnOnce() -> T) -> (T, Vec<usize>) {
    trace::start(None);
    let result = f();
    let log = trace::stop().into_iter();
    let stores = log.filter(|a| a.1 == Op::Write).map(|a| a.2).collect();
    (result, stores)
}
fn lease_error<T>(result: Result<T>) -> LeaseError {
    match result.err() {
        Some(Error::Lease(error)) => error,
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_arm_lives_as_long_as_it_is_fed() {
    let rig = Rig::new();
    assert_eq!(rig.firmware.trip().unwrap(), None);
    let (mut lease, arm) = rig.armed();
    // `take` cancelled arm 1.
    assert_eq!(arm.number(), 2);
    for _ in 0..100 {
        Clock::sleep(20_000);
        lease.feed().unwrap();
    }
    assert_eq!(*rig.released.borrow(), [2]);
    // The budget is within the lease; past it RP1 ends the arm by itself.
    assert_eq!(lease.feed_budget(), Duration::from_micros(93_375));
    Clock::sleep(120_000);
    // The next offer is out already: the last one is more than a second old.
    assert_eq!((rig.state().arm, rig.state().state), (3, State::Idle));
    assert_eq!(lease_error(lease.feed()), LeaseError::Lost);
    let trip = rig.firmware.trip().unwrap().unwrap();
    assert_eq!((trip.arm, trip.reason), (2, Some(Reason::Expired)));
    assert_eq!(trip.raw_reason, 1);
    assert!(trip.at_us > 100_000);
    // Nothing arms again without a call.
    let (result, stores) = stores(|| lease.feed());
    assert_eq!(lease_error(result), LeaseError::NotArmed);
    assert_eq!(stores, []);
    Clock::sleep(5_000_000);
    assert_eq!(*rig.released.borrow(), [2]);
    assert_eq!(lease.arm(3 * SECOND).unwrap().number(), 3);
}

/// `feed` stores at most once per S / 8 and looks every time, after the checks.
#[test]
fn feed_checks_then_stores_then_looks() {
    let rig = Rig::new();
    let (mut lease, _) = rig.armed();
    Clock::sleep(625);
    let feed = |lease: &mut Lease| {
        trace::start(None);
        lease.feed().unwrap();
        let log: Vec<_> = trace::stop().into_iter().map(|a| (a.1, a.2)).collect();
        log
    };
    let log = feed(&mut lease);
    let at = |access| log.iter().position(|a| *a == access).unwrap();
    let store = at((Op::Write, LEASE));
    for block in status::BLOCKS {
        assert!(at((Op::Read, block + status::STATE)) < store);
    }
    assert!(at((Op::Read, status::EPOCH)) < store);
    assert_eq!(log[store + 1..], [(Op::Read, SAFE_STATE)]);
    Clock::sleep(624);
    let log = feed(&mut lease);
    assert!(log.iter().all(|a| a.0 == Op::Read));
    assert_eq!(log.last(), Some(&(Op::Read, SAFE_STATE)));
    Clock::sleep(1);
    assert!(feed(&mut lease).contains(&(Op::Write, LEASE)));
}

#[test]
fn disarm_and_drop_cancel_the_arm() {
    for drop_it in [false, true] {
        let rig = Rig::new();
        let (mut lease, arm) = rig.armed();
        let ((), stores) = stores(|| {
            if drop_it {
                drop(lease);
            } else {
                lease.disarm().unwrap();
                // The second has nothing to cancel.
                lease.disarm().unwrap();
                assert_eq!(lease_error(lease.feed()), LeaseError::NotArmed);
            }
        });
        assert_eq!(stores, [LEASE]);
        assert_eq!(rig.page.read(LEASE), arm.number() << 4);
        Clock::sleep(5_000);
        let trip = rig.firmware.trip().unwrap().unwrap();
        assert_eq!((trip.arm, trip.reason), (2, Some(Reason::Disarm)));
    }
}

#[test]
fn arming_again_cancels_the_arm_held() {
    let rig = Rig::new();
    let (mut lease, first) = rig.armed();
    let second = lease.arm(3 * SECOND).unwrap();
    assert!(second.number() > first.number());
    assert_eq!(*rig.released.borrow(), [2, 3]);
}

#[test]
fn one_client_holds_the_lease_and_a_successor_needs_a_new_arm() {
    let rig = Rig::new();
    let (lease, _) = rig.armed();
    let (result, none) = stores(|| rig.firmware.lease());
    assert!(matches!(result, Err(Error::Busy)));
    assert_eq!(none, []);
    // Killed: the lock is gone, the arm is not cancelled and still runs.
    let killed = std::mem::ManuallyDrop::new(lease);
    drop(unsafe { std::ptr::read(&killed._lock) });
    assert_eq!(rig.state().state, State::Armed);
    let mut next = rig.lease();
    Clock::sleep(5_000);
    let trip = rig.firmware.trip().unwrap().unwrap();
    assert_eq!((trip.arm, trip.reason), (2, Some(Reason::Disarm)));
    assert_eq!(*rig.released.borrow(), [2]);
    assert_eq!(next.arm(3 * SECOND).unwrap().number(), 3);
}

/// RP1 releases and trips between two looks: the call ends, and nothing is released again.
#[test]
fn a_trip_during_arm_ends_the_call_with_one_release() {
    let rig = Rig::with(|rp1, _| {
        if rp1.watcher.state().state == State::Armed {
            rp1.latch += 1;
        }
    });
    // Look only every 20 ms: the monitor passes through Armed in between.
    let mut lease = rig.lease();
    lease.record.period_us = 160_000;
    assert_eq!(lease_error(lease.arm(10 * SECOND)), LeaseError::Refused);
    assert_eq!(*rig.released.borrow(), [2]);
    let trip = rig.firmware.trip().unwrap().unwrap();
    assert_eq!((trip.arm, trip.reason), (2, Some(Reason::Latch)));
    Clock::sleep(5_000_000);
    assert_eq!(*rig.released.borrow(), [2]);
}

#[test]
fn a_timeout_cancels_the_request() {
    // A monitor that offers arm 7 and never takes it.
    let rig = Rig::with_peer(|page, _| {
        let page = page.clone();
        Box::new(move |now| {
            page.write(
                SAFE_STATE,
                if now < 50_000 { 6 << 4 | 1 } else { 7 << 4 | 1 },
            )
        })
    });
    let mut lease = rig.lease();
    let begun = clock::now().unwrap();
    let (result, all) = stores(|| lease.arm(SECOND / 5));
    assert!(matches!(result, Err(Error::Timeout)));
    assert!(all.iter().all(|at| *at == LEASE));
    assert_eq!(rig.page.read(LEASE), 7 << 4);
    // One deadline, taken at the start; the last sleep is cut to it.
    assert_eq!(clock::now().unwrap(), begun + 200_000);
    let end = Instant::now();
    assert!(matches!(lease.arm_until(end), Err(Error::Timeout)));
}

/// After an error no arm is held, also when the timeout itself is refused.
#[test]
fn an_impossible_timeout_cancels_the_arm_held() {
    let rig = Rig::new();
    let (mut lease, arm) = rig.armed();
    let (result, stores) = stores(|| lease.arm(Duration::MAX));
    assert!(matches!(result, Err(Error::InvalidDeadline)));
    assert_eq!(stores, [LEASE]);
    assert_eq!(rig.page.read(LEASE), arm.number() << 4);
    assert_eq!(lease_error(lease.feed()), LeaseError::NotArmed);
    Clock::sleep(5_000);
    let trip = rig.firmware.trip().unwrap().unwrap();
    assert_eq!((trip.arm, trip.reason), (2, Some(Reason::Disarm)));
}

/// 2^60 s are a multiple of 2^64 µs: the deadline must not wrap to a time that has passed.
#[test]
fn a_far_deadline_is_not_shortened() {
    let rig = Rig::new();
    let mut lease = rig.lease();
    let end = Instant::now() + Duration::from_secs(1 << 60);
    assert_eq!(lease.arm_until(end).unwrap().number(), 2);
}

#[test]
fn an_exhausted_monitor_is_named() {
    let rig = Rig::with_peer(|page, _| {
        let page = page.clone();
        Box::new(move |_| page.write(SAFE_STATE, 9 << 4 | 4))
    });
    assert_eq!(lease_error(rig.lease().arm(SECOND)), LeaseError::Exhausted);
}

/// Every way a check fails, with the change on the page that causes it.
fn failures() -> Vec<(&'static str, usize, u32, bool)> {
    let core = |core: usize| status::BLOCKS[core] + status::STATE;
    let ended = status::CoreState::Fault.word();
    // The last column: `disarm` and drop fail too. They need no running core.
    vec![
        ("restarted", status::EPOCH, 4, true),
        ("link down", status::EPOCH, u32::MAX, true),
        (
            "window",
            rp1_proto::link::SHM_STATUS,
            rp1_proto::link::SHM_WINDOW_LOST,
            true,
        ),
        ("proc0", core(0), ended, false),
        ("proc1", core(1), ended, false),
        ("all ones", core(1), u32::MAX, false),
    ]
}
fn peer_down<T>(name: &str, result: Result<T>) {
    let error = result.err().unwrap_or_else(|| panic!("{name}: accepted"));
    let named = match (name, &error) {
        ("restarted", Error::PeerDown(PeerDown::Restarted)) => true,
        ("link down" | "window" | "all ones", Error::PeerDown(PeerDown::LinkDown)) => true,
        ("proc0", Error::PeerDown(PeerDown::Terminal { core, .. })) => *core == 0,
        ("proc1", Error::PeerDown(PeerDown::Terminal { core, .. })) => *core == 1,
        _ => false,
    };
    assert!(named, "{name}: {error:?}");
}

#[test]
fn a_failed_check_stores_nothing_in_any_call() {
    for (name, offset, value, ends_disarm) in failures() {
        // Taking the lease.
        let rig = Rig::new();
        rig.page.write(offset, value);
        let (result, none) = stores(|| rig.firmware.lease());
        peer_down(name, result);
        assert_eq!(none, [], "{name}: lease");

        // Feeding, and then dropping the lease.
        let rig = Rig::new();
        let (mut lease, _) = rig.armed();
        Clock::sleep(5_000);
        rig.page.write(offset, value);
        let (result, none) = stores(|| {
            let result = lease.feed();
            drop(lease);
            result
        });
        peer_down(name, result);
        assert_eq!(none, [], "{name}: feed");

        // Arming again: the arm held is not even cancelled.
        let rig = Rig::new();
        let (mut lease, _) = rig.armed();
        rig.page.write(offset, value);
        let (result, none) = stores(|| lease.arm(3 * SECOND));
        peer_down(name, result);
        assert_eq!(none, [], "{name}: arm");

        // Disarming.
        let rig = Rig::new();
        let (mut lease, _) = rig.armed();
        rig.page.write(offset, value);
        let (result, got) = stores(|| lease.disarm());
        if ends_disarm {
            peer_down(name, result);
            assert_eq!(got, [], "{name}: disarm");
        } else {
            result.unwrap();
            assert_eq!(got, [LEASE], "{name}: disarm");
        }
    }
}

/// The failure comes while `arm` sleeps after its request.
#[test]
fn a_check_that_fails_between_two_looks_stops_the_stores() {
    for (name, offset, value, _) in failures() {
        let requested = Rc::new(std::cell::Cell::new(false));
        let seen = requested.clone();
        let rig = Rig::with(move |rp1, _| {
            if rp1.page.read(LEASE) & 0xf != 0 {
                rp1.page.write(offset, value);
                seen.set(true);
            }
        });
        let mut lease = rig.lease();
        let page = rig.page.clone();
        let failed = requested.clone();
        let late = Rc::new(std::cell::Cell::new(0));
        let count = late.clone();
        trace::start(Some(Box::new(move |(at, op, _)| {
            if op == Op::Write && at == page.ptr() as usize && failed.get() {
                count.set(count.get() + 1);
            }
        })));
        let result = lease.arm(3 * SECOND);
        drop(lease);
        trace::stop();
        assert!(requested.get(), "{name}");
        peer_down(name, result);
        assert_eq!(late.get(), 0, "{name}");
    }
}

#[test]
fn an_unknown_state_neither_arms_nor_feeds_and_is_not_no_trip() {
    let unknown = 2 << 4 | 6;
    let named = |error: Option<Error>| {
        assert!(
            matches!(error, Some(Error::Protocol(Protocol::SafeState { word })) if word == unknown),
            "{error:?}"
        );
    };
    let rig = Rig::new();
    let (mut lease, _) = rig.armed();
    rig.page.write(SAFE_STATE, unknown);
    named(lease.feed().err());
    assert_eq!(lease_error(lease.feed()), LeaseError::NotArmed);
    named(rig.firmware.trip().err());
    // A record is there or not: the answer stays an error.
    rig.page.write(Word::TripArm.offset(), 0);
    named(rig.firmware.trip().err());
    drop(lease);
    let (result, none) = stores(|| rig.firmware.lease());
    named(result.err());
    assert_eq!(none, []);

    // During `arm`: the request is cancelled.
    let rig = Rig::with(|_, _| {});
    let mut lease = rig.lease();
    let page = rig.page.clone();
    trace::start(Some(Box::new(move |(_, op, at)| {
        if op == Op::Write && at == LEASE && page.read(LEASE) == 2 << 4 | 1 {
            page.write(SAFE_STATE, unknown);
        }
    })));
    let result = lease.arm(3 * SECOND);
    trace::stop();
    named(result.err());
    assert_eq!(rig.page.read(LEASE), 2 << 4);
    assert_eq!(*rig.released.borrow(), []);
}

#[test]
fn a_dead_link_is_link_down_in_every_look() {
    let down = |error: Option<Error>| {
        assert!(
            matches!(error, Some(Error::PeerDown(PeerDown::LinkDown))),
            "{error:?}"
        );
    };
    let rig = Rig::new();
    let (mut lease, _) = rig.armed();
    rig.page.write(SAFE_STATE, u32::MAX);
    down(lease.feed().err());
    down(rig.firmware.trip().err());
    drop(lease);
    let (result, none) = stores(|| rig.firmware.lease());
    down(result.err());
    assert_eq!(none, []);
}

#[test]
fn every_reason_is_a_trip() {
    let rig = Rig::new();
    let write = |word: Word, value| rig.page.write(word.offset(), value);
    write(Word::SafeState, 3 << 4 | 5);
    write(Word::TripArm, 3);
    // The low half reads all ones once per 71 minutes on a live link.
    write(Word::TripAtLow, u32::MAX);
    write(Word::TripAtHigh, 1);
    for raw in 0..=255u8 {
        write(Word::TripReason, 0xabcd_ef00 | u32::from(raw));
        let trip = rig.firmware.trip().unwrap().unwrap();
        assert_eq!(
            (trip.arm, trip.raw_reason, trip.at_us),
            (3, raw, 0x1_ffff_ffff)
        );
        assert_eq!(trip.reason.is_some(), (1..=7).contains(&raw), "{raw}");
        assert_eq!(trip.reason.map_or(raw, |r| r as u8), raw);
    }
}

#[test]
fn a_trip_record_is_read_within_one_boot() {
    let rig = Rig::new();
    let write = |word: Word, value| rig.page.write(word.offset(), value);
    // The record of another arm than the state names, for ever.
    write(Word::SafeState, 3 << 4 | 5);
    write(Word::TripArm, 2);
    assert!(matches!(rig.firmware.trip(), Err(Error::Busy)));
    // Replaced between the first and the second look.
    let page = rig.page.clone();
    trace::start(Some(Box::new(move |(_, _, at)| {
        if at == Word::TripArm.offset() {
            page.write(Word::TripArm.offset(), 3);
        }
    })));
    let trip = rig.firmware.trip();
    trace::stop();
    assert_eq!(trip.unwrap().unwrap().arm, 3);
    // RP1 starts again while the record, now cleared, is read.
    let page = rig.page.clone();
    trace::start(Some(Box::new(move |(_, _, at)| {
        if at == SAFE_STATE {
            for word in [Word::SafeState, Word::TripArm] {
                page.write(word.offset(), 0);
            }
            page.write(status::EPOCH, 4);
        }
    })));
    let trip = rig.firmware.trip();
    trace::stop();
    assert!(matches!(trip, Err(Error::NoStatus)), "{trip:?}");
}

#[test]
fn only_a_firmware_with_a_lease_and_a_session_gives_one() {
    let bytes = note([Some(27), None], &[("target", 1, false)]);
    let plain = firmware(bytes, None);
    assert!(matches!(plain.lease(), Err(Error::Unsupported)));
    assert!(matches!(plain.trip(), Err(Error::Unsupported)));
    let no_session = firmware(leased_note(), None);
    assert!(matches!(no_session.lease(), Err(Error::NoSession)));
}

/// A reader needs the note and the link page only: no firmware handle, session or lease.
#[test]
fn a_monitor_reads_the_trip_without_a_session() {
    let rig = Rig::new();
    let monitor = Monitor::new(rig.page.clone(), &leased_note()).unwrap();
    assert_eq!(monitor.trip().unwrap(), None);
    let (lease, _) = rig.armed();
    drop(lease);
    Clock::sleep(5_000);
    let (trip, none) = stores(|| monitor.trip());
    let trip = trip.unwrap().unwrap();
    assert_eq!((trip.arm, trip.reason), (2, Some(Reason::Disarm)));
    assert_eq!(none, []);
    // Without a lease in the note there is no record to read.
    let plain = note([Some(27), None], &[("target", 1, false)]);
    let monitor = Monitor::new(rig.page.clone(), &plain).unwrap();
    assert!(matches!(monitor.trip(), Err(Error::Unsupported)));
}
