//! `lease`: words, the rules the model does not reach (the last generation, no lease, the feed
//! counter), and the blocking API against a running watcher.
extern crate std;
use crate::safety::lease::*;
use core::cell::RefCell;
use core::task::Poll;
use std::vec::Vec;

/// Plain memory for both sides. Stores land at once.
#[derive(Default)]
struct Bench {
    lease: u32,
    local_arm: u32,
    safe_state: u32,
    trip: [u32; 4],
    latch: [u32; 2],
    conditions: bool,
    prep: u32,
    prepared: u32,
    /// The owner prepares as soon as it is asked.
    owner: bool,
    lease_stores: Vec<u32>,
    forced: u32,
}
impl Bench {
    fn new() -> Self {
        Self {
            conditions: true,
            owner: true,
            ..Self::default()
        }
    }
}
impl Watch for Bench {
    fn lease(&mut self) -> u32 {
        self.lease
    }
    fn local_arm(&mut self) -> u32 {
        self.local_arm
    }
    fn latch(&mut self, core: usize) -> u32 {
        self.latch[core]
    }
    fn conditions(&mut self) -> bool {
        self.conditions
    }
    fn prepared(&mut self) -> u32 {
        self.prepared
    }
    fn set_acked(&mut self, _: usize, _: u32) {}
    fn set_prep(&mut self, arm: u32) {
        self.prep = arm;
        if self.owner {
            self.prepared = arm;
        }
    }
    fn publish(&mut self, word: Word, value: u32) {
        match word {
            Word::SafeState => self.safe_state = value,
            Word::TripArm => self.trip[0] = value,
            Word::TripReason => self.trip[1] = value,
            Word::TripAtLow => self.trip[2] = value,
            Word::TripAtHigh => self.trip[3] = value,
            Word::Lease => panic!("the watcher never stores LEASE"),
        }
    }
    fn barrier(&mut self) {}
    fn force(&mut self) {
        self.forced += 1;
    }
    fn release(&mut self, _: u32, acked: [u32; 2]) -> bool {
        self.latch == acked
    }
}
impl Link for Bench {
    fn load(&mut self, word: Word) -> u32 {
        match word {
            Word::Lease => self.lease,
            Word::SafeState => self.safe_state,
            Word::TripArm => self.trip[0],
            Word::TripReason => self.trip[1],
            Word::TripAtLow => self.trip[2],
            Word::TripAtHigh => self.trip[3],
        }
    }
    fn store(&mut self, word: Word, value: u32) {
        assert_eq!(word, Word::Lease);
        self.lease = value;
        self.lease_stores.push(value);
    }
}

/// S = 20 ms, L = 100 ms, prepare = 100 ms (µs).
const TIMING: Timing = Timing {
    period: 20_000,
    lease: 100_000,
    prepare: 100_000,
    offer_gap: Timing::OFFER_GAP,
};

fn state(bench: &Bench) -> SafeState {
    SafeState::from_word(bench.safe_state).unwrap()
}
fn ticks(watcher: &mut Watcher, bench: &mut Bench, now: &mut u64, n: usize) {
    for _ in 0..n {
        watcher.tick(&TIMING, bench, *now);
        *now += TIMING.period;
    }
}

#[test]
fn words_round_trip() {
    for state in [
        State::Off,
        State::Idle,
        State::Preparing,
        State::Armed,
        State::Exhausted,
        State::Blocked,
    ] {
        let word = SafeState {
            arm: ARM_MAX,
            state,
        };
        assert_eq!(SafeState::from_word(word.word()), Some(word));
        assert_eq!(SafeState::decode(word.word()), Ok(word));
    }
    // A dead link reads all ones.
    assert_eq!(SafeState::from_word(u32::MAX), None);
    assert_eq!(SafeState::decode(u32::MAX), Err(Unavailable::Down));
    for state in 6..=15 {
        for arm in [0, 1, ARM_MAX - 1] {
            let word = arm << 4 | state;
            assert_eq!(
                SafeState::decode(word),
                Err(Unavailable::UnknownState(word))
            );
        }
    }
    let lease = LeaseWord {
        arm: ARM_MAX,
        feed: 15,
    };
    assert_eq!(LeaseWord::from_word(lease.word()), lease);
    assert_eq!(LeaseWord::cancel(7).word(), 7 << 4);
}

#[test]
fn the_design_example_fits() {
    // 34 + 2.5 + 20 + 1 ≤ 100 (ms).
    assert!(TIMING.feed_fits(34_000, 1_000));
    assert!(TIMING.feed_fits(76_500, 1_000));
    assert!(!TIMING.feed_fits(76_501, 1_000));
    assert_eq!(TIMING.feed_store_gap(), 2_500);
    // lease_ms = 4 gives S = 1 ms: an entry delay of 1 ms lets the feed cycle wrap.
    let short = Timing {
        period: 1_000,
        lease: 4_000,
        prepare: 4_000,
        offer_gap: Timing::OFFER_GAP,
    };
    assert!(!short.feed_fits(1, 1_000));
    assert!(short.feed_fits(1, 624) && !short.feed_fits(1, 625));
}

#[test]
fn the_first_offer_comes_after_one_steady_period() {
    let (mut watcher, mut bench, mut now) = (Watcher::new(), Bench::new(), 0);
    ticks(&mut watcher, &mut bench, &mut now, 1);
    assert_eq!(
        state(&bench),
        SafeState {
            arm: 0,
            state: State::Blocked
        }
    );
    ticks(&mut watcher, &mut bench, &mut now, 1);
    assert_eq!(
        state(&bench),
        SafeState {
            arm: 1,
            state: State::Idle
        }
    );
    // Not armed: the outputs are forced on every tick.
    assert_eq!(bench.forced, 2);
}

/// A trip on every tick keeps the watcher blocked and uses no generation.
#[test]
fn continuous_trips_use_no_generation() {
    let (mut watcher, mut bench, mut now) = (Watcher::new(), Bench::new(), 0);
    ticks(&mut watcher, &mut bench, &mut now, 2);
    for _ in 0..1_000 {
        bench.latch[1] += 1;
        ticks(&mut watcher, &mut bench, &mut now, 1);
        assert_eq!(state(&bench).arm, 1);
    }
    assert_eq!(
        state(&bench),
        SafeState {
            arm: 1,
            state: State::Blocked
        }
    );
    // One period without a report, and the last offer was more than 1 s ago.
    ticks(&mut watcher, &mut bench, &mut now, 1);
    assert_eq!(
        state(&bench),
        SafeState {
            arm: 2,
            state: State::Idle
        }
    );
}

#[test]
fn the_last_generation_exhausts() {
    let (mut watcher, mut bench, mut now) = (Watcher::new(), Bench::new(), 0);
    watcher.arm = ARM_MAX - 1;
    watcher.state = State::Blocked;
    ticks(&mut watcher, &mut bench, &mut now, 1);
    assert_eq!(
        state(&bench),
        SafeState {
            arm: ARM_MAX,
            state: State::Idle
        }
    );
    bench.latch[0] += 1;
    now += Timing::OFFER_GAP;
    ticks(&mut watcher, &mut bench, &mut now, 3);
    assert_eq!(
        state(&bench),
        SafeState {
            arm: ARM_MAX,
            state: State::Exhausted
        }
    );
    let mut lease = Lease::take(&mut bench, TIMING.feed_store_gap(), 0).taken();
    lease.begin_arm(&mut bench, now, Some(1));
    assert_eq!(
        lease.poll_arm(&mut bench, now),
        Poll::Ready(Err(ArmError::Exhausted))
    );
    ticks(&mut watcher, &mut bench, &mut now, 100);
    assert_eq!(state(&bench).state, State::Exhausted);
}

#[test]
fn without_a_lease_the_owner_arms_and_nothing_expires() {
    let timing = Timing { lease: 0, ..TIMING };
    let (mut watcher, mut bench) = (Watcher::new(), Bench::new());
    let mut now = 0;
    for _ in 0..2 {
        watcher.tick(&timing, &mut bench, now);
        now += timing.period;
    }
    assert_eq!(
        state(&bench),
        SafeState {
            arm: 1,
            state: State::Idle
        }
    );
    bench.local_arm = 1;
    for _ in 0..2 {
        watcher.tick(&timing, &mut bench, now);
        now += timing.period;
    }
    assert_eq!(
        state(&bench),
        SafeState {
            arm: 1,
            state: State::Armed
        }
    );
    for _ in 0..1_000 {
        watcher.tick(&timing, &mut bench, now);
        now += timing.period;
    }
    assert_eq!(state(&bench).state, State::Armed);
    bench.latch[0] += 1;
    watcher.tick(&timing, &mut bench, now);
    assert_eq!(
        state(&bench),
        SafeState {
            arm: 1,
            state: State::Blocked
        }
    );
    assert_eq!(bench.trip[..2], [1, Reason::Latch as u32]);
}

#[test]
fn feeds_skip_zero_and_close_stores() {
    let mut bench = Bench::new();
    bench.safe_state = SafeState {
        arm: 3,
        state: State::Idle,
    }
    .word();
    let mut lease = Lease::take(&mut bench, 10, 0).taken();
    assert_eq!(bench.lease_stores, [LeaseWord::cancel(3).word()]);
    bench.safe_state = SafeState {
        arm: 4,
        state: State::Idle,
    }
    .word();
    lease.begin_arm(&mut bench, 0, None);
    assert_eq!(lease.poll_arm(&mut bench, 0), Poll::Pending);
    bench.safe_state = SafeState {
        arm: 4,
        state: State::Armed,
    }
    .word();
    assert_eq!(lease.poll_arm(&mut bench, 5), Poll::Ready(Ok(4)));
    let mut now = 5;
    for _ in 0..40 {
        now += 5;
        lease.feed(&mut bench, now).unwrap();
    }
    let feeds: Vec<u32> = bench.lease_stores[1..].iter().map(|&w| w & 0xf).collect();
    // The request and the feeds run through 1..=15 in turn, never 0; a call 5 after a store
    // does not store.
    let expected: Vec<u32> = (0..feeds.len() as u32).map(|i| i % 15 + 1).collect();
    assert_eq!(feeds, expected);
    assert_eq!(feeds.len(), 21);
    assert!(bench.lease_stores[1..].iter().all(|&w| w >> 4 == 4));
}

/// A predecessor's late store may land over the cancel of `take`: while the old arm is still
/// offered or held, the successor cancels it again, at most once per `store_gap`.
#[test]
fn an_old_arm_still_offered_is_cancelled_again() {
    let mut bench = Bench::new();
    bench.safe_state = SafeState {
        arm: 3,
        state: State::Idle,
    }
    .word();
    let mut lease = Lease::take(&mut bench, 10, 0).taken();
    lease.begin_arm(&mut bench, 0, None);
    // The predecessor's word lands over the cancel.
    bench.lease = LeaseWord { arm: 3, feed: 5 }.word();
    assert_eq!(lease.poll_arm(&mut bench, 5), Poll::Pending);
    assert_eq!(bench.lease_stores, [LeaseWord::cancel(3).word()]);
    assert_eq!(lease.poll_arm(&mut bench, 10), Poll::Pending);
    assert_eq!(bench.lease, LeaseWord::cancel(3).word());
    for (state, at) in [(State::Preparing, 15), (State::Armed, 25)] {
        bench.safe_state = SafeState { arm: 3, state }.word();
        assert_eq!(lease.poll_arm(&mut bench, at), Poll::Pending);
        assert_eq!(lease.poll_arm(&mut bench, at + 5), Poll::Pending);
    }
    assert_eq!(bench.lease_stores, [LeaseWord::cancel(3).word(); 4]);
    // Blocked: nothing to cancel. A newer offer is requested.
    bench.safe_state = SafeState {
        arm: 3,
        state: State::Blocked,
    }
    .word();
    assert_eq!(lease.poll_arm(&mut bench, 40), Poll::Pending);
    assert_eq!(bench.lease_stores.len(), 4);
    bench.safe_state = SafeState {
        arm: 4,
        state: State::Idle,
    }
    .word();
    assert_eq!(lease.poll_arm(&mut bench, 41), Poll::Pending);
    assert_eq!(LeaseWord::from_word(bench.lease).arm, 4);
}

#[test]
fn a_timeout_cancels_the_request() {
    let mut bench = Bench::new();
    let mut lease = Lease::take(&mut bench, 10, 0).taken();
    lease.begin_arm(&mut bench, 0, Some(100));
    bench.safe_state = SafeState {
        arm: 1,
        state: State::Idle,
    }
    .word();
    assert_eq!(lease.poll_arm(&mut bench, 50), Poll::Pending);
    assert_eq!(
        lease.poll_arm(&mut bench, 100),
        Poll::Ready(Err(ArmError::Timeout))
    );
    assert_eq!(bench.lease, LeaseWord::cancel(1).word());
    // The next arm waits for a newer offer.
    lease.begin_arm(&mut bench, 100, Some(100));
    assert_eq!(lease.poll_arm(&mut bench, 110), Poll::Pending);
    assert_eq!(bench.lease, LeaseWord::cancel(1).word());
}

/// Linux's blocking calls against a watcher that ticks while Linux sleeps.
struct System {
    bench: Bench,
    watcher: Watcher,
    now: u64,
    next_tick: u64,
}
impl System {
    fn run_until(&mut self, until: u64) {
        while self.next_tick <= until {
            self.watcher.tick(&TIMING, &mut self.bench, self.next_tick);
            self.next_tick += TIMING.period;
        }
        self.now = until;
    }
}
/// The link and the clock of one system.
struct Handle<'a>(&'a RefCell<System>);
impl Link for Handle<'_> {
    fn load(&mut self, word: Word) -> u32 {
        self.0.borrow_mut().bench.load(word)
    }
    fn store(&mut self, word: Word, value: u32) {
        self.0.borrow_mut().bench.store(word, value)
    }
}
impl Clock for Handle<'_> {
    fn now(&mut self) -> u64 {
        self.0.borrow().now
    }
    fn sleep(&mut self, duration: u64) {
        let mut system = self.0.borrow_mut();
        let until = system.now + duration;
        system.run_until(until);
    }
}

#[test]
fn arm_feed_and_trip_against_a_running_watcher() {
    let system = RefCell::new(System {
        bench: Bench::new(),
        watcher: Watcher::new(),
        now: 0,
        next_tick: 0,
    });
    system.borrow_mut().run_until(50_000);
    let mut lease = Lease::take(&mut Handle(&system), TIMING.feed_store_gap(), 0).taken();
    let armed = lease.arm(&mut Handle(&system), &mut Handle(&system), 2_000_000);
    // The take cancelled the first offer; the next comes 1 s after it.
    assert_eq!(armed, Ok(2));
    assert!(system.borrow().now >= Timing::OFFER_GAP);
    assert_eq!(lease.armed(), Some(2));
    let mut clock = Handle(&system);
    for _ in 0..100 {
        clock.sleep(30_000);
        let now = clock.now();
        lease.feed(&mut Handle(&system), now).unwrap();
    }
    // The feed stops: the lease expires within L + 2S after the last feed arrived.
    let last = clock.now();
    clock.sleep(TIMING.lease + 2 * TIMING.period);
    let until = clock.now();
    let lost = lease.feed(&mut Handle(&system), until);
    assert_eq!(
        lost,
        Err(Lost(Some(
            SafeState {
                arm: 2,
                state: State::Blocked
            }
            .word()
        )))
    );
    let trip = read_trip(&mut Handle(&system)).unwrap().unwrap();
    assert_eq!((trip.arm, trip.reason), (2, Some(Reason::Expired)));
    assert_eq!(trip.raw_reason, 1);
    assert!(trip.at > last + TIMING.lease && trip.at <= until);
}

/// The lease of a successful take, whether `take` can fail or not.
trait Taken {
    fn taken(self) -> Lease;
}
impl Taken for Lease {
    fn taken(self) -> Lease {
        self
    }
}
impl<E: core::fmt::Debug> Taken for Result<Lease, E> {
    fn taken(self) -> Lease {
        self.unwrap()
    }
}

/// Arms 1 on `bench` with the owner preparing at once; returns the time after.
fn armed(watcher: &mut Watcher, bench: &mut Bench) -> u64 {
    let mut now = 0;
    ticks(watcher, bench, &mut now, 2);
    bench.lease = LeaseWord { arm: 1, feed: 1 }.word();
    ticks(watcher, bench, &mut now, 2);
    assert_eq!(
        state(bench),
        SafeState {
            arm: 1,
            state: State::Armed
        }
    );
    now
}

/// Armed checks the deadline, then the latches and conditions, then `LEASE` (the table of
/// design §3.4): a trip report and a cancel in the same tick are recorded as the trip.
#[test]
fn armed_checks_the_latches_before_the_lease() {
    let (mut watcher, mut bench) = (Watcher::new(), Bench::new());
    let mut now = armed(&mut watcher, &mut bench);
    bench.latch[0] += 1;
    bench.lease = LeaseWord::cancel(1).word();
    ticks(&mut watcher, &mut bench, &mut now, 1);
    assert_eq!(
        state(&bench),
        SafeState {
            arm: 1,
            state: State::Blocked
        }
    );
    assert_eq!(Reason::from_word(bench.trip[1]), Some(Reason::Latch));
}

/// Leaving Armed for a new arm gives the held one up at once instead of letting it expire.
#[test]
fn arming_again_cancels_the_arm_held() {
    let mut bench = Bench::new();
    let mut lease = Lease::take(&mut bench, 10, 0).taken();
    bench.safe_state = SafeState {
        arm: 5,
        state: State::Idle,
    }
    .word();
    let mut clock = Steps(0);
    assert_eq!(lease.arm(&mut Armer(&mut bench), &mut clock, 1_000), Ok(5));
    bench.lease_stores.clear();
    // The watcher still holds Armed(5).
    assert_eq!(
        lease.arm(&mut bench, &mut clock, 50),
        Err(ArmError::Timeout)
    );
    assert_eq!(
        bench.lease_stores.first(),
        Some(&LeaseWord::cancel(5).word())
    );
}
/// A clock that moves only when Linux sleeps.
struct Steps(u64);
impl Clock for Steps {
    fn now(&mut self) -> u64 {
        self.0
    }
    fn sleep(&mut self, duration: u64) {
        self.0 += duration;
    }
}
/// A link whose watcher arms whatever is asked for.
struct Armer<'a>(&'a mut Bench);
impl Link for Armer<'_> {
    fn load(&mut self, word: Word) -> u32 {
        self.0.load(word)
    }
    fn store(&mut self, word: Word, value: u32) {
        self.0.store(word, value);
        let lease = LeaseWord::from_word(value);
        if lease.feed != 0 {
            self.0.safe_state = SafeState {
                arm: lease.arm,
                state: State::Armed,
            }
            .word();
        }
    }
}

/// A link that reads all ones is down: taking over writes nothing.
#[test]
fn a_dead_link_is_not_taken_over() {
    let mut bench = Bench::new();
    bench.safe_state = u32::MAX;
    bench.lease = u32::MAX;
    assert_eq!(Lease::take(&mut bench, 10, 0), Err(Unavailable::Down));
    assert!(bench.lease_stores.is_empty(), "{:x?}", bench.lease_stores);
}

/// A trip from Armed withdraws `PREP` too: the owner must not keep preparing for the arm.
#[test]
fn a_trip_from_armed_clears_prep() {
    let (mut watcher, mut bench) = (Watcher::new(), Bench::new());
    let mut now = armed(&mut watcher, &mut bench);
    assert_eq!(bench.prep, 1);
    bench.latch[1] += 1;
    ticks(&mut watcher, &mut bench, &mut now, 1);
    assert_eq!(state(&bench).state, State::Blocked);
    assert_eq!(bench.prep, 0);
}

/// Offers `arm` to a client that took the lease before and asks for it once.
fn asking(arm: u32) -> (Bench, Lease) {
    let mut bench = Bench::new();
    let mut lease = Lease::take(&mut bench, 10, 0).taken();
    set(&mut bench, arm, State::Idle);
    lease.begin_arm(&mut bench, 100, None);
    assert_eq!(lease.poll_arm(&mut bench, 100), Poll::Pending);
    assert_eq!(
        LeaseWord::from_word(bench.lease),
        LeaseWord { arm, feed: 1 }
    );
    bench.lease_stores.clear();
    (bench, lease)
}
fn set(bench: &mut Bench, arm: u32, state: State) {
    bench.safe_state = SafeState { arm, state }.word();
}

/// Between two looks of one arming call the watcher released arm 1, tripped and offered arm 2:
/// the call ends without asking for arm 2, whatever it sees of the end of arm 1.
#[test]
fn an_arming_call_never_asks_for_a_second_arm() {
    for (arm, state) in [
        (1, State::Blocked),
        (1, State::Exhausted),
        (2, State::Idle),
        (2, State::Blocked),
        (3, State::Armed),
    ] {
        let (mut bench, mut lease) = asking(1);
        set(&mut bench, arm, state);
        // Before the store gap: not even a feed of the arm that ended.
        assert_eq!(
            lease.poll_arm(&mut bench, 105),
            Poll::Ready(Err(ArmError::Refused)),
            "{state:?}({arm})"
        );
        assert!(bench.lease_stores.is_empty(), "{:x?}", bench.lease_stores);
        assert_eq!(
            lease.poll_arm(&mut bench, 106),
            Poll::Ready(Err(ArmError::NotArming))
        );
        // Deciding again is a new call. It may use the offer already there, never arm 1.
        set(&mut bench, 2, State::Idle);
        lease.begin_arm(&mut bench, 200, None);
        assert_eq!(lease.poll_arm(&mut bench, 200), Poll::Pending);
        assert_eq!(LeaseWord::from_word(bench.lease).arm, 2);
    }
}

/// The blocking call against a running watcher whose owner reports a trip right after the
/// release: one release per call.
#[test]
fn a_trip_during_arm_ends_the_call_after_one_release() {
    /// Trips as soon as the watcher is Armed; counts the releases.
    struct Tripping {
        bench: Bench,
        watcher: Watcher,
        now: u64,
        next: u64,
        releases: u32,
    }
    struct Shared<'a>(&'a RefCell<Tripping>);
    impl Link for Shared<'_> {
        fn load(&mut self, word: Word) -> u32 {
            self.0.borrow_mut().bench.load(word)
        }
        fn store(&mut self, word: Word, value: u32) {
            self.0.borrow_mut().bench.store(word, value)
        }
    }
    impl Clock for Shared<'_> {
        fn now(&mut self) -> u64 {
            self.0.borrow().now
        }
        fn sleep(&mut self, duration: u64) {
            let system = &mut *self.0.borrow_mut();
            system.now += duration;
            while system.next <= system.now {
                let before = system.watcher.state().state;
                system.watcher.tick(&TIMING, &mut system.bench, system.next);
                if before != State::Armed && system.watcher.state().state == State::Armed {
                    system.releases += 1;
                    system.bench.latch[1] += 1;
                    // The next tick runs before Linux looks again.
                    system.next += TIMING.period;
                    system.watcher.tick(&TIMING, &mut system.bench, system.next);
                }
                system.next += TIMING.period;
            }
        }
    }
    let system = RefCell::new(Tripping {
        bench: Bench::new(),
        watcher: Watcher::new(),
        now: 0,
        next: 0,
        releases: 0,
    });
    let (mut link, mut clock) = (Shared(&system), Shared(&system));
    let mut lease = Lease::take(&mut link, TIMING.feed_store_gap(), 0).taken();
    for releases in 1..=2 {
        assert_eq!(
            lease.arm(&mut link, &mut clock, 10_000_000),
            Err(ArmError::Refused)
        );
        assert_eq!(system.borrow().releases, releases);
    }
}

/// An unknown state gives no authority: `take` stores nothing, an arming call cancels its
/// request, a feed reports the raw word.
#[test]
fn an_unknown_state_is_an_error_in_every_call() {
    for nibble in 6..=15 {
        let word = 1 << 4 | nibble;
        let unknown = Unavailable::UnknownState(word);
        let mut bench = Bench::new();
        bench.safe_state = word;
        assert_eq!(Lease::take(&mut bench, 10, 0), Err(unknown));
        assert!(bench.lease_stores.is_empty());

        let (mut bench, mut lease) = asking(1);
        bench.safe_state = word;
        assert_eq!(
            lease.poll_arm(&mut bench, 105),
            Poll::Ready(Err(ArmError::Unavailable(unknown)))
        );
        assert_eq!(bench.lease_stores, [LeaseWord::cancel(1).word()]);
        assert_eq!(lease.armed(), None);

        let (mut bench, mut lease) = asking(1);
        set(&mut bench, 1, State::Armed);
        assert_eq!(lease.poll_arm(&mut bench, 105), Poll::Ready(Ok(1)));
        bench.safe_state = word;
        assert_eq!(lease.feed(&mut bench, 106), Err(Lost(Some(word))));
        assert_eq!(lease.feed(&mut bench, 200), Err(Lost(None)));
    }
}

/// All ones during a call: nothing is stored over the dead link, and the request is forgotten.
#[test]
fn a_dead_link_ends_an_arming_call_without_a_store() {
    let (mut bench, mut lease) = asking(1);
    bench.safe_state = u32::MAX;
    assert_eq!(
        lease.poll_arm(&mut bench, 105),
        Poll::Ready(Err(ArmError::Unavailable(Unavailable::Down)))
    );
    lease.disarm(&mut bench);
    assert!(bench.lease_stores.is_empty(), "{:x?}", bench.lease_stores);
    // The old request never becomes this lease's arm again.
    set(&mut bench, 1, State::Armed);
    lease.begin_arm(&mut bench, 200, None);
    assert_eq!(lease.poll_arm(&mut bench, 200), Poll::Pending);
    assert_eq!(lease.armed(), None);
}

/// The table of what the trip words can say. The state is decoded before `TRIP_ARM` is looked
/// at, so a state this version does not know is never "no trip".
#[test]
fn a_trip_record_is_complete_absent_or_an_error() {
    let mut bench = Bench::new();
    let mut read = |state: u32, arm: u32| {
        bench.safe_state = state;
        bench.trip = [arm, 0xabcd_ef00 | 3, u32::MAX, 7];
        read_trip(&mut bench)
    };
    let word = |arm, state| SafeState { arm, state }.word();
    // An image without a lease, or before the first tick, and the first Blocked.
    for state in [word(0, State::Off), word(0, State::Blocked)] {
        assert_eq!(read(state, 0), Ok(None));
    }
    for state in [State::Idle, State::Preparing, State::Armed] {
        assert_eq!(read(word(1, state), 0), Ok(None));
        assert_eq!(read(word(1, state), 1), Err(TripError::Incomplete));
    }
    // Bits 8..=31 of the reason are ignored, and the low time may read all ones.
    let trip = Trip {
        arm: 1,
        reason: Some(Reason::Latch),
        raw_reason: 3,
        at: 7 << 32 | 0xffff_ffff,
    };
    for state in [
        word(1, State::Blocked),
        word(1, State::Exhausted),
        word(2, State::Idle),
        word(9, State::Armed),
    ] {
        assert_eq!(read(state, 1), Ok(Some(trip)));
    }
    for (state, arm) in [
        (word(1, State::Blocked), 0),
        (word(2, State::Blocked), 1),
        (word(0, State::Off), 1),
    ] {
        assert_eq!(read(state, arm), Err(TripError::Incomplete));
    }
    for arm in [0, 1] {
        for nibble in 6..=15 {
            let state = 1 << 4 | nibble;
            assert_eq!(
                read(state, arm),
                Err(TripError::Unavailable(Unavailable::UnknownState(state)))
            );
        }
        assert_eq!(
            read(u32::MAX, arm),
            Err(TripError::Unavailable(Unavailable::Down))
        );
    }
}

#[test]
fn every_reason_byte_reads_back_known_or_raw() {
    let mut bench = Bench::new();
    set(&mut bench, 1, State::Blocked);
    for raw in 0..=255u8 {
        bench.trip = [1, u32::from(raw) | 0x5a00, 0, 0];
        let trip = read_trip(&mut bench).unwrap().unwrap();
        assert_eq!(trip.raw_reason, raw);
        assert_eq!(trip.reason.is_some(), (1..=7).contains(&raw), "{raw}");
        assert!(trip.reason.is_none_or(|reason| reason as u32 == raw.into()));
    }
}
