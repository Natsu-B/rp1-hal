//! The lease model of design §11.4 (M2a): rows A1–A11 over the real code of `safety::lease`.
//!
//! Actors: the watcher's tick, the predecessor P, the successor Q, a reader of trip records and
//! the environment (trips, conditions, the owner's `PREPARED`, store landing, time).
//!
//! - **Steps.** The tick and every Linux call run the real code against [`Run`], one visible
//!   access per step (`replay`). Accesses no other actor sees (`force`, `barrier`, `ACKED`, and
//!   the trip record when no reader exists) join the next visible one.
//! - **Stores.** `LEASE` stores enter the client's FIFO and land in order, at any moment, or when
//!   a Linux load comes (non-posted). With `drain_all` a load lands the stores of every client:
//!   the predecessor is dead when the successor starts, so its stores were issued earlier, and
//!   posted writes of different processes are taken to arrive in the order they were issued (an
//!   unverified hardware premise). Without it only the loading client's own. The watcher's stores are seen in
//!   program order.
//! - **Time** is an integer: one unit = S/2 in the rows of the takeover, offers, feeds, calm and
//!   trips (S/8 does not fit the limits), S/16 in the feed margin lattice. Tick k is due at k·S
//!   and enters 0..=M late (0, M − 1 or M in the lattice); a tick runs within one instant. A
//!   Linux call does too unless `stalls`: then the call reads its clock at its start and time
//!   may pass between its accesses. The reader may stop anywhere. P may stop between calls and
//!   die at any step; Q starts after P died and never dies.
//! - **Normal form.** `now` is always `BASE`, and every stored time is `BASE` minus its age; an
//!   age past the largest threshold it is compared with is cut there. Arms: the code compares an
//!   arm with the current one W (or W + 1, an offer being published), orders them and adds 1 to
//!   the largest, so older arms collapse to one value unless the reader may still compare them.
//!   Feeds are turned so that the running client's counter is 1; latch counts are renumbered
//!   per core. So the state space is finite without a horizon.
//! - **A10.** The environment may declare "calm" in any state after P died: from then on no
//!   trip, the conditions hold, the owner prepares within `prepare − S − M`, and Q acts in every
//!   unit. Q must be armed within `1 s + prepare + 4S` (1 s = `offer_gap`). Once Q is armed the
//!   calm run stops: everything after it is a run the other checks already cover.
//! - **A11.** One `begin_arm` asks for at most one arm. A client calls `begin_arm` again after
//!   every end of an arming call, so losing a request costs a new call, not a second release
//!   inside the old one. Every row checks it.
//!
//! Values in a counterexample are those of the normal form.
extern crate std;
use super::explore::{Limits, Model, Outcome, explore};
use super::mutation::{self, Mutation};
use super::pack::{BASE, Pack, Unpack};
use super::replay::Cursor;
use crate::safety::lease::*;
use core::fmt;
use core::task::Poll;
use std::format;
use std::string::String;
use std::vec::Vec;

#[derive(Clone, Copy, Debug)]
struct Config {
    timing: Timing,
    /// M: a tick enters at most this late.
    delay: u64,
    /// P's arm timeout. `None`: P gives up arming, or disarms, at any call of its choice
    /// instead (the same cancel without a timer in the state).
    p_timeout: Option<u64>,
    /// The client's `store_gap` (S/8 unless the grid is coarser than S/8).
    store_gap: u64,
    /// P exists.
    predecessor: bool,
    successor: bool,
    /// P may die (and Q take over). Without Q a death is a stop that never ends, which a stop
    /// between calls already covers.
    p_dies: bool,
    reader: bool,
    /// Rows A2, A3, A3b (offer spacing and steadiness).
    offers: bool,
    /// Rows A4, A7 (feed arrival and freshness).
    feeds: bool,
    /// Row A10.
    calm: bool,
    /// Row A5: a lease that expires is a fault.
    a5: bool,
    /// A5: P never dies or disarms and calls at most this far apart; no trip, the conditions hold.
    feed_every: Option<u64>,
    /// A Linux load lands the stores of every client, not only its own.
    drain_all: bool,
    /// A tick enters only 0, M − 1 or M late (the feed margin runs).
    delay_extremes: bool,
    /// Time passes inside a Linux call too: the call reads its clock when it starts, and its
    /// stores may land later while the client lives. Otherwise a call takes no time.
    stalls: bool,
    /// P may give up arming or disarm at any call (unless it has a timeout).
    p_chooses: bool,
    /// Q too may give up arming or disarm at any call (it never dies: no third client).
    q_chooses: bool,
    /// The environment may report trips and break the conditions (outside the calm).
    trips: bool,
    /// The calm begins only after every store of the dead P landed.
    calm_landed: bool,
    /// With `trips`: the environment reports trips, and breaks the conditions.
    reports: bool,
    breaks: bool,
}
impl Config {
    /// The takeover: P (gives up, disarms and dies at any call) and Q. One unit = S/2 (S = 2):
    /// on S/8 the state space exceeds the limits (design §14). L = 4S, prepare = max(L, 4S),
    /// 1 s → 2S, M = S, at most one store per unit.
    const FULL: Config = Config {
        timing: Timing {
            period: 2,
            lease: 8,
            prepare: 8,
            offer_gap: 4,
        },
        delay: 2,
        p_timeout: None,
        store_gap: 1,
        predecessor: true,
        successor: true,
        p_dies: true,
        reader: false,
        offers: false,
        feeds: false,
        calm: false,
        a5: false,
        feed_every: None,
        drain_all: true,
        delay_extremes: false,
        stalls: false,
        p_chooses: true,
        q_chooses: false,
        trips: true,
        calm_landed: false,
        reports: true,
        breaks: true,
    };
    /// A1, A2, A8. Q too may give up or disarm.
    const TAKEOVER: Config = Config {
        q_chooses: true,
        ..Config::FULL
    };
    /// A1, A2, A8 with time passing inside the Linux calls: a live client's store may land
    /// late, and the take may stop between reading the offer and cancelling it.
    ///
    /// As one row it takes 4.67M states (above 80 % of the limit), so it runs in two halves:
    /// trip reports with the conditions holding, and broken conditions without reports. A run
    /// with both is a run of the first half with every broken-conditions tick replaced by a
    /// report on core 0 in that tick: both make `broken` hold (Idle, Preparing and Armed block,
    /// the reason is not read here) and both withhold an offer in Blocked for exactly that
    /// tick (a report makes the latches unsteady for one period; the next tick sees them steady,
    /// as it sees the conditions hold again). Only `seen`, `acked` and the latch counts differ,
    /// and nothing in these rows reads them but the watcher's own comparisons above.
    const TAKEOVER_STALLS_REPORTS: Config = Config {
        stalls: true,
        breaks: false,
        ..Config::FULL
    };
    const TAKEOVER_STALLS_BREAKS: Config = Config {
        stalls: true,
        reports: false,
        ..Config::FULL
    };
    /// A2, A3, A3b.
    const OFFERS: Config = Config {
        offers: true,
        q_chooses: true,
        ..Config::FULL
    };
    /// A4, A7: P alone, which may die after a store (that store lands late) or stop between
    /// calls (with Q the space exceeds the limit).
    const FEEDS: Config = Config {
        feeds: true,
        successor: false,
        ..Config::FULL
    };
    /// A4, A7 with time passing inside P's calls (a live store lands late). P neither gives
    /// up nor disarms and does not die: with them the space exceeds the limit.
    const FEEDS_STALLS: Config = Config {
        feeds: true,
        successor: false,
        p_dies: false,
        p_chooses: false,
        stalls: true,
        ..Config::FULL
    };
    /// A1, A8 without the drain premise: a load lands only the loading client's own stores,
    /// so a dead P's store may land at any time. No trip reports or broken conditions, and
    /// M = S/2: with them the space exceeds the limit.
    const WEAK: Config = Config {
        drain_all: false,
        trips: false,
        delay: 1,
        ..Config::FULL
    };
    /// A10 without the drain premise, where a counterexample is expected. Any run found here
    /// is a run of the full model; the domain only makes the search short.
    const CALM_WEAK: Config = Config {
        calm: true,
        drain_all: false,
        trips: false,
        p_chooses: false,
        delay: 0,
        ..Config::FULL
    };
    /// A10 without the drain premise, counted from the landing of P's last store: the
    /// successor cancels an old arm again while it is still offered or held. No trip reports or
    /// broken conditions, and M = S/2, as in `WEAK`; P does not give up or disarm (it still dies
    /// at any step): with it the space comes within 2 % of the state limit.
    const CALM_WEAK_LANDED: Config = Config {
        calm: true,
        calm_landed: true,
        drain_all: false,
        trips: false,
        p_chooses: false,
        delay: 1,
        ..Config::FULL
    };
    /// A10.
    const CALM: Config = Config {
        calm: true,
        ..Config::FULL
    };
    /// A9: the watcher, the environment and the reader, without a Linux client (with P the
    /// space exceeds the limit): records of trips from Idle (latch, conditions) and Blocked.
    const TRIPS: Config = Config {
        predecessor: false,
        successor: false,
        reader: true,
        ..Config::FULL
    };
    fn s(&self) -> u64 {
        self.timing.period
    }
    /// Row A4: Armed at most this long after the last feed arrived.
    fn a4_bound(&self) -> u64 {
        self.timing.lease + 2 * self.s() + 2 * self.delay
    }
    /// Row A10.
    fn a10_bound(&self) -> u64 {
        self.timing.offer_gap + self.timing.prepare + 4 * self.s()
    }
    fn owner_bound(&self) -> u64 {
        self.timing.prepare - self.s() - self.delay
    }
}

/// What a recorded load holds, for the renumbering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Kind {
    #[default]
    Plain,
    Arm,
    /// `SAFE_STATE`: `arm << 4 | state`.
    StateWord,
    /// `LEASE`: `arm << 4 | feed`.
    LeaseWord,
    Latch(u8),
    Store,
}

/// A call in progress. Marks of the tick: [latches quiet since the last tick, a feed landed
/// since the last LEASE load]; of the reader: the trips that stored `TRIP_REASON`,
/// `TRIP_AT_LOW`, `TRIP_AT_HIGH`.
type Replay = super::replay::Replay<Kind>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Fifo {
    len: u8,
    words: [u32; 3],
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Observers {
    /// The last arm each client stored with a feed (A1, A8).
    requested: [u32; 2],
    /// The arm each client asked for since its last `begin_arm`, 0 = none (A11).
    posted: [u32; 2],
    /// Since the last offer (A3).
    offer_age: Option<u8>,
    /// Since a feed for the watcher's arm landed (A4).
    feed_age: u8,
    /// A feed landed since the watcher's last LEASE load (A7).
    fresh: bool,
    /// No trip on the core since the watcher last read its latch (A3b).
    latch_quiet: [bool; 2],
    fault: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Shared {
    lease: u32,
    safe_state: u32,
    /// `TRIP_ARM`, `TRIP_REASON`, `TRIP_AT_LOW`, `TRIP_AT_HIGH`, and the trip that stored each.
    trip: [u32; 4],
    trip_tag: [u32; 4],
    latch: [u32; 2],
    prep: u32,
    prepared: u32,
    fifo: [Fifo; 2],
    obs: Observers,
}
impl Shared {
    /// The oldest store of `client` lands. A feed counts for A4 when it names the arm the
    /// watcher offers or holds (`SAFE_STATE`, which already shows an offer being published).
    fn land(&mut self, client: usize, feeds: bool) {
        let fifo = &mut self.fifo[client];
        let word = fifo.words[0];
        fifo.words.copy_within(1.., 0);
        fifo.len -= 1;
        self.lease = word;
        let lease = LeaseWord::from_word(word);
        if feeds && lease.feed != 0 {
            self.obs.fresh = true;
            if lease.arm == self.safe_state >> 4 {
                self.obs.feed_age = 0;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Life {
    Absent,
    Waiting,
    Running,
    Dead,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Call {
    Take,
    PollArm,
    Feed,
    Disarm,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Client {
    life: Life,
    lease: Option<Lease>,
    call: Option<(Call, Replay)>,
    /// Units since the last call started (A5).
    since_call: u8,
    /// The client's clock when the call in progress started (`BASE` between calls).
    started: u64,
    /// Ended a call in this unit (calm).
    acted: bool,
}
impl Client {
    fn new(life: Life) -> Self {
        Self {
            life,
            lease: None,
            call: None,
            since_call: 0,
            started: BASE,
            acted: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Calm {
    Off,
    On(u8),
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct World {
    shared: Shared,
    watcher: Watcher,
    tick: Option<Replay>,
    /// now − the time the next tick is due.
    due: i8,
    clients: [Client; 2],
    reader: Option<Replay>,
    calm: Calm,
}

/// One step, for counterexamples. Values are those of the normal form: arms and feeds are
/// renumbered in every state.
#[derive(Clone, Copy)]
struct Step {
    actor: &'static str,
    call: &'static str,
    access: &'static str,
    value: u32,
    /// At a tick's start: the trips per core, the conditions, whether the owner prepared.
    start: Option<(u8, bool, bool)>,
}
impl fmt::Debug for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:7} {:9} {} {:#x}",
            self.actor, self.call, self.access, self.value
        )?;
        if let Some((trips, conditions, prepared)) = self.start {
            write!(f, " (start: trips {trips:#04b}, conditions {conditions}")?;
            write!(f, ", owner prepared {prepared})")?;
        }
        Ok(())
    }
}
fn env(call: &'static str, value: u32) -> Step {
    Step {
        actor: "env",
        call,
        access: "",
        value,
        start: None,
    }
}

/// The real code's view of the words during one step.
struct Run<'a> {
    shared: &'a mut Shared,
    replay: &'a mut Replay,
    config: &'a Config,
    /// The client running, `None` for the watcher and the reader.
    client: Option<usize>,
    watcher_arm: u32,
    cursor: Cursor,
    /// A trip on core `trip_at_release - 1` lands just before the release reads the latches.
    trip_at_release: u8,
    /// What the conditions read in this tick.
    conditions: bool,
}
impl<'a> Run<'a> {
    fn new(
        shared: &'a mut Shared,
        replay: &'a mut Replay,
        config: &'a Config,
        client: Option<usize>,
        watcher_arm: u32,
    ) -> Self {
        Self {
            shared,
            replay,
            config,
            client,
            watcher_arm,
            cursor: Cursor::default(),
            trip_at_release: 0,
            conditions: true,
        }
    }
    fn access(
        &mut self,
        name: &'static str,
        visible: bool,
        kind: Kind,
        apply: impl FnOnce(&mut Shared, &mut Replay) -> u32,
    ) -> u32 {
        let load = (kind != Kind::Store).then_some(kind);
        let (cursor, replay, shared) = (&mut self.cursor, &mut *self.replay, &mut *self.shared);
        cursor.access(replay, shared, name, visible, load, apply)
    }
}
fn trip_index(word: Word) -> Option<usize> {
    match word {
        Word::TripArm => Some(0),
        Word::TripReason => Some(1),
        Word::TripAtLow => Some(2),
        Word::TripAtHigh => Some(3),
        _ => None,
    }
}
impl Watch for Run<'_> {
    fn lease(&mut self) -> u32 {
        let feeds = self.config.feeds;
        self.access("load LEASE", true, Kind::LeaseWord, |s, r| {
            if feeds {
                r.marks[1] = u32::from(s.obs.fresh);
                s.obs.fresh = false;
            }
            s.lease
        })
    }
    fn local_arm(&mut self) -> u32 {
        unreachable!("the model runs with a lease")
    }
    fn latch(&mut self, core: usize) -> u32 {
        let name = ["load LATCH0", "load LATCH1"][core];
        let offers = self.config.offers;
        self.access(name, false, Kind::Latch(core as u8), |s, r| {
            if !offers {
                return s.latch[core];
            }
            // Quiet on every core since the last tick read it.
            let quiet = u32::from(s.obs.latch_quiet[core]);
            r.marks[0] = if core == 0 { quiet } else { r.marks[0] & quiet };
            s.obs.latch_quiet[core] = true;
            s.latch[core]
        })
    }
    fn conditions(&mut self) -> bool {
        let conditions = self.conditions;
        self.access("load conditions", false, Kind::Plain, |_, _| {
            u32::from(conditions)
        }) != 0
    }
    fn prepared(&mut self) -> u32 {
        self.access("load PREPARED", false, Kind::Arm, |s, _| s.prepared)
    }
    fn set_acked(&mut self, _: usize, _: u32) {}
    fn set_prep(&mut self, arm: u32) {
        self.access("store PREP", false, Kind::Store, |s, _| {
            s.prep = arm;
            arm
        });
    }
    fn publish(&mut self, word: Word, value: u32) {
        let visible = word == Word::SafeState || self.config.reader;
        let tag = self.watcher_arm;
        let name = match word {
            Word::SafeState => "store SAFE_STATE",
            Word::TripArm => "store TRIP_ARM",
            Word::TripReason => "store TRIP_REASON",
            Word::TripAtLow => "store TRIP_AT_LOW",
            _ => "store TRIP_AT_HIGH",
        };
        self.access(name, visible, Kind::Store, |s, _| {
            match trip_index(word) {
                Some(i) => (s.trip[i], s.trip_tag[i]) = (value, tag),
                None => s.safe_state = value,
            }
            value
        });
    }
    fn barrier(&mut self) {}
    fn force(&mut self) {}
    fn release(&mut self, _: u32, acked: [u32; 2]) -> bool {
        let (trip, offers) = (self.trip_at_release, self.config.offers);
        self.access("release: latches", true, Kind::Plain, |s, _| {
            if trip > 0 {
                s.latch[trip as usize - 1] += 1;
                s.obs.latch_quiet[trip as usize - 1] = !offers;
            }
            u32::from(s.latch == acked)
        }) != 0
    }
}
impl Link for Run<'_> {
    fn load(&mut self, word: Word) -> u32 {
        let (drain_all, client) = (self.config.drain_all, self.client);
        let feeds = self.config.feeds;
        let kind = match word {
            Word::Lease => Kind::LeaseWord,
            Word::SafeState => Kind::StateWord,
            Word::TripArm => Kind::Arm,
            _ => Kind::Plain,
        };
        let name = match word {
            Word::Lease => "load LEASE",
            Word::SafeState => "load SAFE_STATE",
            Word::TripArm => "load TRIP_ARM",
            Word::TripReason => "load TRIP_REASON",
            Word::TripAtLow => "load TRIP_AT_LOW",
            Word::TripAtHigh => "load TRIP_AT_HIGH",
        };
        self.access(name, true, kind, |s, r| {
            for c in 0..2 {
                if drain_all || client == Some(c) {
                    while s.fifo[c].len > 0 {
                        s.land(c, feeds);
                    }
                }
            }
            match (word, trip_index(word)) {
                (Word::Lease, _) => s.lease,
                (_, Some(i)) => {
                    if i > 0 {
                        r.marks[i - 1] = s.trip_tag[i];
                    }
                    s.trip[i]
                }
                _ => s.safe_state,
            }
        })
    }
    fn store(&mut self, word: Word, value: u32) {
        assert_eq!(word, Word::Lease, "Linux stores only LEASE");
        let client = self.client.expect("a client stores");
        self.access("store LEASE", true, Kind::Store, |s, _| {
            let fifo = &mut s.fifo[client];
            fifo.words[fifo.len as usize] = value;
            fifo.len += 1;
            let lease = LeaseWord::from_word(value);
            if lease.feed != 0 {
                s.obs.requested[client] = lease.arm;
                let posted = std::mem::replace(&mut s.obs.posted[client], lease.arm);
                if posted != 0 && posted != lease.arm {
                    let fault = format!("A11: one call asked for {posted} and {}", lease.arm);
                    s.obs.fault.get_or_insert(fault);
                }
            }
            value
        });
    }
}

/// The link of a step that has no access left.
struct NoLink;
impl Link for NoLink {
    fn load(&mut self, _: Word) -> u32 {
        unreachable!("no access outside a step")
    }
    fn store(&mut self, _: Word, _: u32) {
        unreachable!("no access outside a step")
    }
}

struct LeaseModel {
    config: Config,
}
impl LeaseModel {
    /// The client may give up arming or disarm at any call.
    fn chooses(&self, client: usize) -> bool {
        let config = &self.config;
        match client {
            0 => config.feed_every.is_none() && config.p_timeout.is_none() && config.p_chooses,
            _ => config.q_chooses,
        }
    }
    fn fault(world: &mut World, message: String) {
        world.shared.obs.fault.get_or_insert(message);
    }

    /// The next access of the tick.
    ///
    /// Only the watcher reads the latches, the conditions and `PREPARED`, at the start of a
    /// tick. So the environment changes them right there and nowhere else, without losing a
    /// run: a start chooses the trips of each core, the conditions and whether the owner has
    /// prepared. A trip may also land just before the release reads the latches again (m4).
    fn tick_step(&self, w: &World, next: &mut Vec<(Step, World)>) {
        let config = &self.config;
        let calm = matches!(w.calm, Calm::On(_));
        let quiet = calm || config.feed_every.is_some() || !config.trips;
        let starts = w.tick.is_none();
        let mut variants = Vec::new();
        if starts {
            let watcher = &w.watcher;
            let can_prepare = w.shared.prep != 0 && w.shared.prepared != w.shared.prep;
            // In the feed margin runs the owner prepares at once: its speed is not what they
            // check, and the lease may still expire in Preparing between two feeds.
            let must_prepare = can_prepare
                && (config.feed_every.is_some()
                    || calm
                        && watcher.state == State::Preparing
                        && BASE - watcher.started_at >= config.owner_bound());
            for trips in 0..if quiet || !config.reports { 1 } else { 4 } {
                for conditions in [true, false] {
                    for prepare in [false, true] {
                        let fine = (conditions || (!quiet && config.breaks))
                            && (!prepare || can_prepare)
                            && (prepare || !must_prepare);
                        if fine {
                            variants.push((trips, conditions, prepare, 0));
                        }
                    }
                }
            }
        } else {
            let trips = if quiet || !config.reports { 1 } else { 3 };
            variants.extend((0..trips).map(|trip| (0, true, false, trip)));
        }
        for (trips, conditions, prepare, trip) in variants {
            let mut n = w.clone();
            for core in 0..2 {
                if trips >> core & 1 == 1 {
                    n.shared.latch[core] += 1;
                    n.shared.obs.latch_quiet[core] = !config.offers;
                }
            }
            if prepare {
                n.shared.prepared = n.shared.prep;
            }
            let mut replay = n.tick.unwrap_or_default();
            let before = n.watcher.clone();
            let mut watcher = before.clone();
            let mut run = Run::new(&mut n.shared, &mut replay, config, None, before.arm);
            run.trip_at_release = trip;
            run.conditions = conditions;
            watcher.tick(&config.timing, &mut run, BASE);
            let Cursor {
                stopped,
                visible,
                access: (access, value),
                ..
            } = run.cursor;
            if trip > 0 && access != "release: latches" {
                break;
            }
            if stopped {
                replay.done = visible;
                n.tick = Some(replay);
            } else {
                n.tick = None;
                n.watcher = watcher;
                n.due -= config.s() as i8;
                self.after_tick(&before, &mut n, &replay);
            }
            let step = Step {
                actor: "watcher",
                call: if trip > 0 {
                    "tick (a trip lands first)"
                } else {
                    "tick"
                },
                access,
                value,
                start: starts.then_some((trips, conditions, prepare)),
            };
            next.push((step, self.normal(n)));
        }
    }

    /// The checks of one whole tick.
    fn after_tick(&self, before: &Watcher, n: &mut World, replay: &Replay) {
        let after = n.watcher.clone();
        let timing = &self.config.timing;
        if self.config.offers && after.arm != before.arm {
            if after.arm <= before.arm {
                Self::fault(n, format!("A2: offer {} after {}", after.arm, before.arm));
            }
            if let Some(age) = n.shared.obs.offer_age
                && u64::from(age) < timing.offer_gap
            {
                Self::fault(n, format!("A3: two offers {age} apart"));
            }
            if replay.marks[0] == 0 {
                Self::fault(
                    n,
                    String::from("A3b: offer within a period of a trip report"),
                );
            }
            n.shared.obs.offer_age = Some(0);
        }
        let leased = |w: &Watcher| matches!(w.state, State::Preparing | State::Armed);
        if self.config.feeds && leased(before) && leased(&after) && after.last != before.last {
            let age = BASE - before.last_feed;
            if age > timing.lease {
                Self::fault(n, format!("A4: feed taken {age} after the last one"));
            }
            if replay.marks[1] == 0 {
                Self::fault(n, String::from("A7: feed taken without a new feed"));
            }
        }
        if self.config.a5
            && after.state == State::Blocked
            && before.state != State::Blocked
            && n.shared.trip[1] == Reason::Expired as u32
        {
            Self::fault(n, format!("A5: lease expired in {:?}", before.state));
        }
    }

    fn client_steps(&self, w: &World, c: usize, next: &mut Vec<(Step, World)>) {
        let client = &w.clients[c];
        let actor = ["P", "Q"][c];
        if client.life != Life::Running {
            return;
        }
        let calls = match (client.call, client.lease.as_ref().map(|l| l.hold)) {
            (Some((call, _)), _) => std::vec![call],
            (None, None) => std::vec![Call::Take],
            (None, Some(Hold::Arming { .. })) if self.chooses(c) => {
                std::vec![Call::PollArm, Call::Disarm]
            }
            (None, Some(Hold::Arming { .. })) => std::vec![Call::PollArm],
            (None, Some(Hold::Armed)) if self.chooses(c) => {
                std::vec![Call::Feed, Call::Disarm]
            }
            (None, Some(Hold::Armed)) => std::vec![Call::Feed],
            (None, Some(Hold::None)) => unreachable!("a client always arms again"),
        };
        for call in calls {
            let mut n = w.clone();
            if n.clients[c].call.is_none() {
                n.clients[c].started = BASE;
                n.clients[c].since_call = 0;
            }
            let now = n.clients[c].started;
            let mut replay = n.clients[c].call.map_or_else(Replay::default, |(_, r)| r);
            let mut lease = n.clients[c].lease.clone();
            let gap = self.config.store_gap;
            let mut run = Run::new(
                &mut n.shared,
                &mut replay,
                &self.config,
                Some(c),
                w.watcher.arm,
            );
            let rearm;
            let name = match call {
                Call::Take => {
                    // The model's link is never down; a run stopped early reads 0 (Off).
                    lease = Lease::take(&mut run, gap, now).ok();
                    rearm = true;
                    "take"
                }
                Call::PollArm => {
                    let poll = lease.as_mut().unwrap().poll_arm(&mut run, now);
                    rearm = matches!(poll, Poll::Ready(Err(_)));
                    "poll_arm"
                }
                Call::Feed => {
                    rearm = lease.as_mut().unwrap().feed(&mut run, now).is_err();
                    "feed"
                }
                Call::Disarm => {
                    lease.as_mut().unwrap().disarm(&mut run);
                    rearm = true;
                    "disarm"
                }
            };
            let Cursor {
                stopped,
                visible,
                access: (access, value),
                ..
            } = run.cursor;
            let client = &mut n.clients[c];
            if stopped {
                replay.done = visible;
                client.call = Some((call, replay));
            } else {
                client.call = None;
                client.started = BASE;
                client.acted = true;
                if rearm {
                    n.shared.obs.posted[c] = 0;
                    let timeout = if c == 0 { self.config.p_timeout } else { None };
                    // Never from Armed here, so `begin_arm` cancels nothing.
                    lease
                        .as_mut()
                        .unwrap()
                        .begin_arm(&mut NoLink, BASE, timeout);
                }
                client.lease = lease;
            }
            let step = Step {
                actor,
                call: name,
                access,
                value,
                start: None,
            };
            next.push((step, self.normal(n)));
        }
    }

    fn reader_step(&self, w: &World, next: &mut Vec<(Step, World)>) {
        let mut n = w.clone();
        let mut replay = n.reader.unwrap_or_default();
        let mut run = Run::new(
            &mut n.shared,
            &mut replay,
            &self.config,
            None,
            w.watcher.arm,
        );
        let trip = read_trip(&mut run);
        let Cursor {
            stopped,
            visible,
            access: (access, value),
            ..
        } = run.cursor;
        if stopped {
            replay.done = visible;
            n.reader = Some(replay);
        } else {
            n.reader = None;
            if let Ok(Some(trip)) = trip
                && replay.marks != [trip.arm; 3]
            {
                let message = format!(
                    "A9: record of {} with words of {:?}",
                    trip.arm, replay.marks
                );
                Self::fault(&mut n, message);
            }
        }
        let step = Step {
            actor: "reader",
            call: "read_trip",
            access,
            value,
            start: None,
        };
        next.push((step, self.normal(n)));
    }

    fn env_steps(&self, w: &World, next: &mut Vec<(Step, World)>) {
        let config = &self.config;
        for c in 0..2 {
            if w.shared.fifo[c].len > 0 {
                let mut n = w.clone();
                n.shared.land(c, config.feeds);
                next.push((env(["land P", "land Q"][c], n.shared.lease), self.normal(n)));
            }
        }
        if w.clients[0].life == Life::Running && config.p_dies && config.feed_every.is_none() {
            let mut n = w.clone();
            n.clients[0] = Client::new(Life::Dead);
            next.push((env("P dies", 0), self.normal(n)));
        }
        if w.clients[0].life == Life::Dead && w.clients[1].life == Life::Waiting {
            let mut n = w.clone();
            n.clients[1].life = Life::Running;
            next.push((env("Q starts", 0), self.normal(n)));
        }
        if config.calm
            && w.calm == Calm::Off
            && w.clients[0].life == Life::Dead
            && (!config.calm_landed || w.shared.fifo[0].len == 0)
        {
            let mut n = w.clone();
            n.calm = Calm::On(0);
            next.push((env("calm", 0), self.normal(n)));
        }
        if self.time_may_pass(w) {
            next.push((env("time", 0), self.normal(self.advance(w))));
        }
    }

    fn time_may_pass(&self, w: &World) -> bool {
        let config = &self.config;
        if w.tick.is_some() || i64::from(w.due) >= config.delay as i64 {
            return false;
        }
        if !config.stalls && w.clients.iter().any(|c| c.call.is_some()) {
            return false;
        }
        if let Some(every) = config.feed_every
            && u64::from(w.clients[0].since_call) >= every
        {
            return false;
        }
        // In the calm Q acts in every unit.
        !matches!(w.calm, Calm::On(_)) || w.clients[1].acted
    }

    /// One unit later: every stored time one unit older.
    fn advance(&self, w: &World) -> World {
        let config = &self.config;
        let timing = &config.timing;
        let mut n = w.clone();
        n.due += 1;
        // The watcher starts with 0 for "never"; that is older than any cap.
        let older = |t: &mut u64, cap: u64| *t = t.saturating_sub(1).max(BASE - cap);
        let watcher = &mut n.watcher;
        if let Some(at) = watcher.offered_at.as_mut() {
            older(at, timing.offer_gap);
        }
        older(&mut watcher.started_at, timing.prepare + 1);
        older(&mut watcher.last_feed, timing.lease + 1);
        for client in &mut n.clients {
            if let Some(lease) = client.lease.as_mut() {
                if client.call.is_some() {
                    // A call in progress compares its start with `stored_at`: keep their
                    // distance up to `store_gap`, and cut both once the start is that old.
                    let start = client.started - 1;
                    let shift = (BASE - start).saturating_sub(lease.store_gap);
                    client.started = start + shift;
                    if let Some(at) = lease.stored_at.as_mut() {
                        *at = (*at - 1 + shift).max(client.started - lease.store_gap);
                    }
                } else if let Some(at) = lease.stored_at.as_mut() {
                    older(at, lease.store_gap);
                }
                if let Hold::Arming {
                    deadline: Some(deadline),
                } = &mut lease.hold
                {
                    *deadline = (*deadline - 1).max(BASE);
                }
            }
            let cap = config.feed_every.unwrap_or(0) as u8;
            client.since_call = (client.since_call + 1).min(cap);
            client.acted = false;
        }
        let up = |age: &mut u8, cap: u64| *age = (*age + 1).min(cap as u8);
        let obs = &mut n.shared.obs;
        if let Some(age) = obs.offer_age.as_mut() {
            up(age, timing.offer_gap);
        }
        if config.feeds {
            up(&mut obs.feed_age, config.a4_bound() + 1);
        }
        if let Calm::On(age) = &mut n.calm {
            up(age, config.a10_bound() + 1);
        }
        n
    }

    /// Renumber arms and latch counts, clear what is never read again, and end the calm run
    /// once Q is armed.
    fn normal(&self, mut w: World) -> World {
        // The watcher writes these when it enters Preparing and reads them only in Preparing
        // (`started_at`) or in Preparing and Armed (`last`, `last_feed`). A tick in progress
        // runs from the state it started in.
        let watcher = &mut w.watcher;
        if watcher.state != State::Preparing {
            watcher.started_at = 0;
        }
        if !matches!(watcher.state, State::Preparing | State::Armed) {
            (watcher.last, watcher.last_feed) = (0, 0);
        }
        // Arms. The code compares an arm with the watcher's current arm W (or W + 1, an offer
        // being published), orders them, and adds 1 to the largest. Only the reader also
        // compares older arms with each other (`TRIP_ARM` with the state it read, the words of
        // a record), because its read spans ticks. So does a client's call: it runs again from
        // its loads at every step, and compares the offer it loaded with its floor and its arm
        // after W has moved on. So the arms these two can still compare keep their order, W and
        // W + 1 included, and every other arm older than W becomes one value below them all.
        let current = w.watcher.arm;
        // Nobody reads the trip record unless there is a reader, or the margin runs check
        // its reason.
        if !self.config.reader && self.config.feed_every.is_none() {
            let s = &mut w.shared;
            (s.trip, s.trip_tag) = ([0; 4], [0; 4]);
        }
        if w.shared.prep != current {
            w.shared.prep = 0;
        }
        if w.shared.prepared != current {
            w.shared.prepared = 0;
        }
        if current != 0 {
            let mut kept = std::vec![current, current + 1];
            visit_reader_arms(&mut w, &mut |arm| kept.push(*arm));
            visit_call_arms(&mut w, &mut |arm| kept.push(*arm));
            kept.retain(|&arm| arm != 0);
            kept.sort_unstable();
            kept.dedup();
            visit_arms(&mut w, &mut |arm| {
                *arm = match kept.binary_search(arm) {
                    _ if *arm == 0 => 0,
                    Ok(rank) => 2 + rank as u32,
                    Err(_) if *arm < current => 1,
                    Err(_) => unreachable!("arm {arm} above W + 1"),
                };
            });
        }
        for core in 0..2 {
            let mut counts = Vec::new();
            visit_latches(&mut w, core, &mut |count| counts.push(*count));
            counts.sort_unstable();
            counts.dedup();
            visit_latches(&mut w, core, &mut |count| {
                *count = counts.binary_search(count).unwrap() as u32;
            });
        }
        // The running client stores next_feed() of its counter; everything else only compares
        // feeds. Turn the cycle 1..=15 so that its counter is 1.
        let counter = w
            .clients
            .iter()
            .filter(|c| c.life == Life::Running)
            .find_map(|c| c.lease.as_ref().map(|l| l.feed).filter(|&f| f != 0));
        if let Some(counter) = counter {
            let turn = |feed: u32| {
                if feed == 0 {
                    0
                } else {
                    (feed + 15 - counter) % 15 + 1
                }
            };
            visit_lease_words(&mut w, &mut |word| *word = *word & !0xf | turn(*word & 0xf));
            for client in &mut w.clients {
                if let Some(lease) = client.lease.as_mut() {
                    lease.feed = turn(lease.feed);
                }
            }
        }
        let watcher = &w.watcher;
        if let Calm::On(_) = w.calm
            && watcher.state == State::Armed
            && w.shared.obs.requested[1] == watcher.arm
            && w.clients[1].life == Life::Running
        {
            w.calm = Calm::Done;
        }
        w
    }
}

fn visit_replay(replay: &mut Replay, f: &mut impl FnMut(&mut u32, Kind)) {
    for i in 0..replay.nloads as usize {
        f(&mut replay.loads[i], replay.kinds[i]);
    }
}
fn arm_word(word: &mut u32, f: &mut impl FnMut(&mut u32)) {
    let mut arm = *word >> 4;
    f(&mut arm);
    *word = arm << 4 | *word & 0xf;
}
/// Every arm generation in the state.
fn visit_arms(w: &mut World, f: &mut impl FnMut(&mut u32)) {
    let in_replay = |replay: &mut Replay, f: &mut dyn FnMut(&mut u32)| {
        visit_replay(replay, &mut |value, kind| match kind {
            Kind::Arm => f(value),
            Kind::StateWord | Kind::LeaseWord => arm_word(value, &mut |a| f(a)),
            _ => {}
        })
    };
    let s = &mut w.shared;
    arm_word(&mut s.lease, f);
    arm_word(&mut s.safe_state, f);
    f(&mut s.trip[0]);
    s.trip_tag.iter_mut().for_each(&mut *f);
    f(&mut s.prep);
    f(&mut s.prepared);
    for fifo in &mut s.fifo {
        for word in &mut fifo.words[..fifo.len as usize] {
            arm_word(word, f);
        }
    }
    s.obs.requested.iter_mut().for_each(&mut *f);
    s.obs.posted.iter_mut().for_each(&mut *f);
    f(&mut w.watcher.arm);
    arm_word(&mut w.watcher.last, f);
    if let Some(replay) = w.tick.as_mut() {
        in_replay(replay, f);
    }
    for client in &mut w.clients {
        if let Some(lease) = client.lease.as_mut() {
            f(&mut lease.floor);
            f(&mut lease.arm);
        }
        if let Some((_, replay)) = client.call.as_mut() {
            in_replay(replay, f);
        }
    }
    if let Some(replay) = w.reader.as_mut() {
        in_replay(replay, f);
        replay.marks.iter_mut().for_each(&mut *f);
    }
}
/// Every `LEASE` word in the state.
fn visit_lease_words(w: &mut World, f: &mut impl FnMut(&mut u32)) {
    let mut in_replay = |replay: &mut Replay| {
        visit_replay(replay, &mut |value, kind| {
            if kind == Kind::LeaseWord {
                f(value);
            }
        })
    };
    if let Some(replay) = w.tick.as_mut() {
        in_replay(replay);
    }
    for client in &mut w.clients {
        if let Some((_, replay)) = client.call.as_mut() {
            in_replay(replay);
        }
    }
    let s = &mut w.shared;
    f(&mut s.lease);
    for fifo in &mut s.fifo {
        fifo.words[..fifo.len as usize].iter_mut().for_each(&mut *f);
    }
    f(&mut w.watcher.last);
}
/// The arms the reader may compare with each other: the trip record, `SAFE_STATE`, and its
/// own loads and marks.
fn visit_reader_arms(w: &mut World, f: &mut impl FnMut(&mut u32)) {
    let Some(replay) = w.reader.as_mut() else {
        return;
    };
    visit_replay(replay, &mut |value, kind| match kind {
        Kind::Arm => f(value),
        Kind::StateWord => arm_word(value, &mut |a| f(a)),
        _ => {}
    });
    replay.marks.iter_mut().for_each(&mut *f);
    let s = &mut w.shared;
    f(&mut s.trip[0]);
    s.trip_tag.iter_mut().for_each(&mut *f);
    arm_word(&mut s.safe_state, f);
}
/// The arms a client's call in progress may compare with each other: its loads, its lease, and
/// the arm it asked for.
fn visit_call_arms(w: &mut World, f: &mut impl FnMut(&mut u32)) {
    for (client, posted) in w.clients.iter_mut().zip(&mut w.shared.obs.posted) {
        let Some((_, replay)) = client.call.as_mut() else {
            continue;
        };
        visit_replay(replay, &mut |value, kind| {
            if matches!(kind, Kind::StateWord | Kind::LeaseWord) {
                arm_word(value, &mut |a| f(a));
            }
        });
        if let Some(lease) = client.lease.as_mut() {
            f(&mut lease.floor);
            f(&mut lease.arm);
        }
        f(posted);
    }
}
/// Every count of `LATCH[core]` in the state.
fn visit_latches(w: &mut World, core: usize, f: &mut impl FnMut(&mut u32)) {
    f(&mut w.shared.latch[core]);
    f(&mut w.watcher.seen[core]);
    f(&mut w.watcher.acked[core]);
    if let Some(replay) = w.tick.as_mut() {
        visit_replay(replay, &mut |value, kind| {
            if kind == Kind::Latch(core as u8) {
                f(value);
            }
        });
    }
}

fn kind_code(kind: Kind) -> u64 {
    match kind {
        Kind::Plain => 0,
        Kind::Arm => 1,
        Kind::StateWord => 2,
        Kind::LeaseWord => 3,
        Kind::Latch(c) => 4 + u64::from(c),
        Kind::Store => 6,
    }
}
fn kind_of(code: u64) -> Kind {
    match code {
        0 => Kind::Plain,
        1 => Kind::Arm,
        2 => Kind::StateWord,
        3 => Kind::LeaseWord,
        k @ 4..=5 => Kind::Latch(k as u8 - 4),
        _ => Kind::Store,
    }
}
const STATES: [State; 6] = [
    State::Off,
    State::Idle,
    State::Preparing,
    State::Armed,
    State::Exhausted,
    State::Blocked,
];
const LIVES: [Life; 4] = [Life::Absent, Life::Waiting, Life::Running, Life::Dead];
const CALLS: [Call; 4] = [Call::Take, Call::PollArm, Call::Feed, Call::Disarm];

fn pack(w: &World) -> Vec<u8> {
    let mut p = Pack::default();
    let s = &w.shared;
    p.u(s.lease.into()).u(s.safe_state.into());
    for i in 0..4 {
        p.u(s.trip[i].into()).u(s.trip_tag[i].into());
    }
    p.u(s.latch[0].into())
        .u(s.latch[1].into())
        .u(s.prep.into())
        .u(s.prepared.into());
    for fifo in &s.fifo {
        p.u(fifo.len.into());
        fifo.words[..fifo.len as usize]
            .iter()
            .for_each(|&x| _ = p.u(x.into()));
    }
    let o = &s.obs;
    p.u(o.requested[0].into()).u(o.requested[1].into());
    p.u(o.posted[0].into()).u(o.posted[1].into());
    p.u(o.offer_age.map_or(0, |a| u64::from(a) + 1))
        .u(o.feed_age.into());
    p.u(o.fresh.into())
        .u(o.latch_quiet[0].into())
        .u(o.latch_quiet[1].into());
    match &o.fault {
        None => _ = p.u(0),
        Some(fault) => {
            p.u(fault.len() as u64 + 1);
            p.0.extend_from_slice(fault.as_bytes());
        }
    }
    let r = &w.watcher;
    p.u(r.state as u64)
        .u(r.arm.into())
        .u(r.seen[0].into())
        .u(r.seen[1].into());
    p.u(r.acked[0].into()).u(r.acked[1].into());
    match r.offered_at {
        None => _ = p.u(0),
        Some(at) => _ = p.u(1).time(at),
    }
    p.time(r.started_at).u(r.last.into()).time(r.last_feed);
    match &w.tick {
        None => _ = p.u(0),
        Some(t) => _ = p.u(1).replay(t, kind_code),
    }
    p.time(BASE.wrapping_add(w.due as i64 as u64));
    for c in &w.clients {
        p.u(LIVES.iter().position(|&l| l == c.life).unwrap() as u64);
        match &c.lease {
            None => _ = p.u(0),
            Some(l) => {
                p.u(1)
                    .u(l.store_gap)
                    .u(l.floor.into())
                    .u(l.arm.into())
                    .u(l.feed.into());
                match l.stored_at {
                    None => _ = p.u(0),
                    Some(at) => _ = p.u(1).time(at),
                }
                match l.hold {
                    Hold::None => _ = p.u(0),
                    Hold::Arming { deadline: None } => _ = p.u(1),
                    Hold::Arming { deadline: Some(d) } => _ = p.u(2).time(d),
                    Hold::Armed => _ = p.u(3),
                }
            }
        }
        match &c.call {
            None => _ = p.u(0),
            Some((call, r)) => {
                p.u(1 + CALLS.iter().position(|x| x == call).unwrap() as u64)
                    .replay(r, kind_code);
            }
        }
        p.u(c.since_call.into()).time(c.started).u(c.acted.into());
    }
    match &w.reader {
        None => _ = p.u(0),
        Some(r) => _ = p.u(1).replay(r, kind_code),
    }
    match w.calm {
        Calm::Off => _ = p.u(0),
        Calm::On(age) => _ = p.u(1).u(age.into()),
        Calm::Done => _ = p.u(2),
    }
    p.0
}

fn unpack(bytes: &[u8]) -> World {
    let mut u = Unpack(bytes);
    let u = &mut u;
    let (lease, safe_state) = (u.u32(), u.u32());
    let (mut trip, mut trip_tag) = ([0; 4], [0; 4]);
    for i in 0..4 {
        (trip[i], trip_tag[i]) = (u.u32(), u.u32());
    }
    let latch = [u.u32(), u.u32()];
    let (prep, prepared) = (u.u32(), u.u32());
    let mut fifo = [Fifo::default(); 2];
    for f in &mut fifo {
        f.len = u.u8();
        for i in 0..f.len as usize {
            f.words[i] = u.u32();
        }
    }
    let requested = [u.u32(), u.u32()];
    let posted = [u.u32(), u.u32()];
    let offer_age = u.u8().checked_sub(1);
    let feed_age = u.u8();
    let (fresh, latch_quiet) = (u.bool(), [u.bool(), u.bool()]);
    let fault = match u.u() as usize {
        0 => None,
        n => {
            let text = String::from_utf8(u.0[..n - 1].to_vec()).unwrap();
            u.0 = &u.0[n - 1..];
            Some(text)
        }
    };
    let state = STATES[u.u() as usize];
    let (arm, seen, acked) = (u.u32(), [u.u32(), u.u32()], [u.u32(), u.u32()]);
    let offered_at = u.bool().then(|| u.time());
    let watcher = Watcher {
        state,
        arm,
        seen,
        acked,
        offered_at,
        started_at: u.time(),
        last: u.u32(),
        last_feed: u.time(),
    };
    let tick = u.bool().then(|| u.replay(kind_of));
    let due = u.time().wrapping_sub(BASE) as i64 as i8;
    let mut client = || {
        let life = LIVES[u.u() as usize];
        let lease = u.bool().then(|| Lease {
            store_gap: u.u(),
            floor: u.u32(),
            arm: u.u32(),
            feed: u.u32(),
            stored_at: u.bool().then(|| u.time()),
            hold: match u.u() {
                0 => Hold::None,
                1 => Hold::Arming { deadline: None },
                2 => Hold::Arming {
                    deadline: Some(u.time()),
                },
                _ => Hold::Armed,
            },
        });
        let call = match u.u() as usize {
            0 => None,
            n => Some((CALLS[n - 1], u.replay(kind_of))),
        };
        Client {
            life,
            lease,
            call,
            since_call: u.u8(),
            started: u.time(),
            acted: u.bool(),
        }
    };
    let clients = [client(), client()];
    let reader = u.bool().then(|| u.replay(kind_of));
    let calm = match u.u() {
        0 => Calm::Off,
        1 => Calm::On(u.u8()),
        _ => Calm::Done,
    };
    World {
        shared: Shared {
            lease,
            safe_state,
            trip,
            trip_tag,
            latch,
            prep,
            prepared,
            fifo,
            obs: Observers {
                requested,
                posted,
                offer_age,
                feed_age,
                fresh,
                latch_quiet,
                fault,
            },
        },
        watcher,
        tick,
        due,
        clients,
        reader,
        calm,
    }
}

impl Model for LeaseModel {
    type State = World;
    type Step = Step;
    fn pack(&self, world: &World) -> Vec<u8> {
        pack(world)
    }
    fn unpack(&self, bytes: &[u8]) -> World {
        unpack(bytes)
    }
    fn initial(&self) -> Vec<World> {
        let config = &self.config;
        let world = World {
            shared: Shared {
                lease: 0,
                safe_state: 0,
                trip: [0; 4],
                trip_tag: [0; 4],
                latch: [0; 2],
                prep: 0,
                prepared: 0,
                fifo: [Fifo::default(); 2],
                obs: Observers {
                    requested: [0; 2],
                    posted: [0; 2],
                    offer_age: None,
                    feed_age: 0,
                    fresh: false,
                    latch_quiet: [true; 2],
                    fault: None,
                },
            },
            watcher: Watcher::new(),
            tick: None,
            due: 0,
            clients: [
                Client::new(if config.predecessor {
                    Life::Running
                } else {
                    Life::Absent
                }),
                Client::new(if config.successor {
                    Life::Waiting
                } else {
                    Life::Absent
                }),
            ],
            reader: None,
            calm: Calm::Off,
        };
        std::vec![self.normal(world)]
    }
    fn successors(&self, w: &World, next: &mut Vec<(Step, World)>) {
        if w.shared.obs.fault.is_some() || w.calm == Calm::Done {
            return;
        }
        let enters = if self.config.delay_extremes {
            // 0, M − 1 or M: the tick that takes a feed may enter M − 1 late, the one that
            // misses the next store on time and the one that finds the deadline passed M late.
            let (due, m) = (i64::from(w.due), self.config.delay as i64);
            due == 0 || (m > 0 && due == m - 1) || due == m
        } else {
            w.due >= 0
        };
        if w.tick.is_some() || enters {
            self.tick_step(w, next);
        }
        for c in 0..2 {
            self.client_steps(w, c, next);
        }
        if self.config.reader {
            self.reader_step(w, next);
        }
        self.env_steps(w, next);
    }
    fn may_end(&self, w: &World) -> bool {
        w.shared.obs.fault.is_some() || w.calm == Calm::Done
    }
    fn violation(&self, w: &World) -> Option<String> {
        let config = &self.config;
        let obs = &w.shared.obs;
        if let Some(fault) = &obs.fault {
            return Some(fault.clone());
        }
        let watcher = &w.watcher;
        // A1: Preparing (`PREP` goes to the owner) and Armed only for an arm a lock holder
        // asked for after its offer.
        if matches!(watcher.state, State::Preparing | State::Armed)
            && !obs.requested.contains(&watcher.arm)
        {
            let (state, arm) = (watcher.state, watcher.arm);
            return Some(format!(
                "A1: {state:?}({arm}) that no lock holder asked for"
            ));
        }
        if watcher.state == State::Armed {
            let arm = watcher.arm;
            if config.feeds && u64::from(obs.feed_age) > config.a4_bound() {
                return Some(format!("A4: Armed {} after the last feed", obs.feed_age));
            }
            if w.clients[1].life == Life::Running
                && obs.requested[1] == arm
                && arm <= obs.requested[0]
            {
                return Some(format!(
                    "A8: Q armed with {arm}, P asked for {}",
                    obs.requested[0]
                ));
            }
        }
        if let Calm::On(age) = w.calm
            && u64::from(age) > config.a10_bound()
        {
            return Some(format!("A10: Q not armed {age} after calm"));
        }
        None
    }
}

fn check(config: Config, mutation: Option<Mutation>) -> Outcome<Step> {
    mutation::with(mutation, || {
        explore(&LeaseModel { config }, &Limits::DESIGN)
    })
}
/// Every property holds over the whole state space.
fn passes(name: &str, config: Config) {
    let outcome = check(config, None);
    std::println!("{name}: {}", outcome.describe());
    assert!(
        matches!(outcome, Outcome::Pass(_)),
        "{name}: {}",
        outcome.describe()
    );
}
/// With `mutation`, the model finds a counterexample to `row`.
fn caught(mutation: Mutation, config: Config, row: &str) {
    caught_with(Some(mutation), config, row);
}
fn caught_with(mutation: Option<Mutation>, config: Config, row: &str) {
    let outcome = check(config, mutation);
    std::println!("{mutation:?}: {}", outcome.describe());
    match &outcome {
        Outcome::Violation { property, .. } => assert!(
            property.starts_with(&format!("{row}:")),
            "{mutation:?} broke {property}, expected {row}"
        ),
        _ => panic!("{mutation:?} is not caught: {}", outcome.describe()),
    }
}

#[test]
fn a1_a2_a8_hold_through_a_takeover() {
    passes("takeover", Config::TAKEOVER);
}
#[test]
fn a1_a2_a8_hold_when_calls_stop_inside_with_trip_reports() {
    passes(
        "takeover with stalls, reports",
        Config::TAKEOVER_STALLS_REPORTS,
    );
}
#[test]
fn a1_a2_a8_hold_when_calls_stop_inside_with_broken_conditions() {
    passes(
        "takeover with stalls, broken conditions",
        Config::TAKEOVER_STALLS_BREAKS,
    );
}
#[test]
fn a1_a8_hold_without_the_drain_premise() {
    passes("weak drain", Config::WEAK);
}
/// Without the premise that posted writes of different processes arrive in the order they were
/// issued, a dead P's store may land at any later time, so A10's bound cannot be counted from
/// the calm: P's stale word lands after Q's cancel and overwrites it, the watcher stays Idle(A),
/// and Q arms only after it cancelled A again. Liveness only: A1 and A8 hold without the premise
/// (`a1_a8_hold_without_the_drain_premise`).
#[test]
fn a10_counts_from_the_last_stale_store_without_the_drain_premise() {
    caught_with(None, Config::CALM_WEAK, "A10");
}
/// Counted from the landing of P's last store, A10 holds without the drain premise: Q cancels
/// an old arm again while it is still offered or held.
#[test]
fn a10_holds_without_the_drain_premise_after_the_stale_stores() {
    passes("calm weak landed", Config::CALM_WEAK_LANDED);
}
/// Without the second cancel, P's stale word over Q's cancel leaves Q waiting without bound.
#[test]
fn a10_needs_the_second_cancel() {
    caught(Mutation::NoRecancel, Config::CALM_WEAK_LANDED, "A10");
}
#[test]
fn a4_a7_hold_with_late_feeds_of_a_live_client() {
    passes("feeds with stalls", Config::FEEDS_STALLS);
}
#[test]
fn a3_offers_are_spaced_and_steady() {
    passes("offers", Config::OFFERS);
}
#[test]
fn a4_a7_feeds_arrive_in_time_and_count_once() {
    passes("feeds", Config::FEEDS);
}
#[test]
fn a10_the_successor_arms_in_time_after_trip_reports() {
    let config = Config {
        breaks: false,
        ..Config::CALM
    };
    passes("calm, reports", config);
}
/// With the test above: every run of "calm" (4.28M states as one row), split like
/// `TAKEOVER_STALLS_REPORTS` (the calm itself has neither).
#[test]
fn a10_the_successor_arms_in_time_after_broken_conditions() {
    let config = Config {
        reports: false,
        ..Config::CALM
    };
    passes("calm, broken conditions", config);
}

#[test]
fn a9_a_reader_takes_only_one_trip_record() {
    passes("trips", Config::TRIPS);
}

/// A5/A6 with unit time steps: only P, which never dies and calls at most `feed` apart.
/// Conditions hold, the owner prepares at once, and ticks enter 0, M − 1 or M late.
/// A4 and A7 are checked too.
fn margin(period: u64, lease: u64, delay: u64, feed: u64) -> Config {
    Config {
        timing: Timing {
            period,
            lease,
            prepare: lease.max(4 * period),
            offer_gap: 2 * period,
        },
        delay,
        store_gap: period / 8,
        successor: false,
        p_dies: false,
        feeds: true,
        a5: true,
        feed_every: Some(feed),
        delay_extremes: true,
        ..Config::FULL
    }
}
/// The longest feed interval the formula allows at (L, M).
fn margin_feed(lease: u64, delay: u64) -> u64 {
    let timing = margin(16, lease, delay, 1).timing;
    (0..lease)
        .take_while(|&f| timing.feed_fits(f, delay))
        .last()
        .unwrap()
}
/// The lattice: M ∈ {0, S/8, S/2}, all below 5/8 S (from there the feed cycle can wrap, see
/// below), and for each M the design's L = 4S and L = 4S + M − 1. The formula is tight wherever
/// a tick can be late (M > 0), L = 4S included: S/8 more trips. With M = 0 the ticks sit on the
/// k·S grid, and the bound is reached only where L − M + 1 is a multiple of S.
fn lattice() -> Vec<(u64, u64, u64)> {
    let mut points = Vec::new();
    for delay in [0, 2, 8] {
        for lease in [64, 63 + delay] {
            points.push((lease, delay, margin_feed(lease, delay)));
        }
    }
    points
}

#[test]
fn a5_the_feed_margin_never_trips_the_lease() {
    for (lease, delay, feed) in lattice() {
        // F + S/8 = L − S − M.
        assert_eq!(feed + 2, lease - 16 - delay);
        passes(
            &format!("A5 L={lease} M={delay} F={feed}"),
            margin(16, lease, delay, feed),
        );
    }
}
#[test]
fn a6_s_8_beyond_the_margin_trips_the_lease_where_the_grid_allows() {
    for (lease, delay, feed) in lattice() {
        let outcome = check(margin(16, lease, delay, feed + 2), None);
        std::println!(
            "A6 L={lease} M={delay} F={}: {}",
            feed + 2,
            outcome.describe()
        );
        let tripped =
            matches!(&outcome, Outcome::Violation { property, .. } if property.starts_with("A5:"));
        assert!(
            tripped || matches!(outcome, Outcome::Pass(_)),
            "{}",
            outcome.describe()
        );
        // Not too loose: one unit of S/8 more trips wherever the ticks can be late (M > 0).
        // With M = 0 the ticks sit on the k·S grid, and only an L − M + 1 that is a multiple
        // of S lets the bound be reached.
        assert_eq!(
            tripped,
            delay > 0 || (lease - delay + 1) % 16 == 0,
            "A6 L={lease} M={delay}"
        );
    }
}
/// The formula is safe by less than S/8: one unit of S/16 beyond it never trips, because a
/// call less than S/8 after a store stores nothing, which on this grid is at most S/16.
#[test]
fn a6_the_margin_is_exact_to_the_grid() {
    for (lease, delay, feed) in lattice() {
        passes(
            &format!("A6 L={lease} M={delay} F={}", feed + 1),
            margin(16, lease, delay, feed + 1),
        );
    }
}
/// A5 run with time passing inside P's calls: a store may wait in its call until the next.
fn stalls(delay: u64) -> Config {
    Config {
        stalls: true,
        ..margin(16, 64, delay, 8)
    }
}
/// The model finds a lease that expires (row A5).
fn expires(name: &str, config: Config) {
    let outcome = check(config, None);
    std::println!("{name}: {}", outcome.describe());
    assert!(
        matches!(&outcome, Outcome::Violation { property, .. } if property.starts_with("A5:")),
        "{name}: {}",
        outcome.describe()
    );
}

#[test]
fn a5_rejects_a_feed_cycle_at_the_integer_store_gap() {
    let config = margin(15, 60, 0, 1);
    expires("A5 S=15 L=60 M=0 F=1", config);
    assert!(!config.timing.feed_fits(1, 0));
    mutation::with(Some(Mutation::FormulaFractionalGap), || {
        assert!(config.timing.feed_fits(1, 0));
    });

    let fits = margin(23, 92, 2, 2);
    assert!(fits.timing.feed_fits(2, 2));
    assert!(!fits.timing.feed_fits(2, 3));
    passes("A5 S=23 L=92 M=2 F=2", fits);
}

#[test]
fn feed_rule_handles_zero_gap_and_large_intervals() {
    assert!(!margin(7, 28, 0, 1).timing.feed_fits(1, 0));
    let timing = margin(16, u64::MAX, 0, 1).timing;
    assert!(!timing.feed_fits(u64::MAX, 0));
    assert!(!timing.feed_fits(1, u64::MAX));
    let timing = margin(u64::MAX / 4, u64::MAX, 0, 1).timing;
    assert!(timing.feed_fits(1, u64::MAX / 8));
}

/// A7 where the feed cycle wraps (the tick 5/8 S late or more): the lease expires early,
/// never late, and no feed is taken that did not arrive.
#[test]
fn a7_a_wrapped_feed_cycle_only_trips_early() {
    for delay in [10, 16] {
        let config = Config {
            a5: false,
            ..stalls(delay)
        };
        passes(&format!("A7 stalls L=64 M={delay} F=8"), config);
    }
}
/// The feed cycle wraps once 15 stores fit between two loads of `LEASE`. Their calls read the
/// clock at least S/8 apart, but a store may wait inside its call until the next call starts,
/// so 13 gaps of S/8 suffice: from M = 5/8 S the lease trips with F far inside the margin.
/// With calls that take no time the threshold would be 3/4 S. `feed_fits` refuses M ≥ 5/8 S.
#[test]
fn a5_needs_the_tick_less_than_five_eighths_of_s_late() {
    let timing = margin(16, 64, 9, 8).timing;
    assert!(timing.feed_fits(8, 9) && !timing.feed_fits(8, 10));
    passes("A5 stalls L=64 M=9 F=8", stalls(9));
    expires("A5 stalls L=64 M=10 F=8", stalls(10));
    expires("A5 stalls L=64 M=16 F=8", stalls(16));
    passes("A5 L=64 M=11 F=8", margin(16, 64, 11, 8));
    expires("A5 L=64 M=12 F=8", margin(16, 64, 12, 8));
}
#[test]
fn a5_needs_the_wrap_bound() {
    mutation::with(Some(Mutation::FormulaNoWrapBound), || {
        assert!(margin(16, 64, 10, 8).timing.feed_fits(8, 10));
        expires("FormulaNoWrapBound stalls L=64 M=10 F=8", stalls(10));
    });
}
fn formula_caught(mutation: Mutation) {
    let caught = mutation::with(Some(mutation), || {
        lattice().into_iter().any(|(lease, delay, feed)| {
            let outcome = explore(
                &LeaseModel {
                    config: margin(16, lease, delay, feed),
                },
                &Limits::DESIGN,
            );
            std::println!(
                "{mutation:?} L={lease} M={delay} F={feed}: {}",
                outcome.describe()
            );
            matches!(&outcome, Outcome::Violation { property, .. } if property.starts_with("A5:"))
        })
    });
    assert!(caught, "{mutation:?} is not caught");
}
#[test]
fn a5_needs_s_8_in_the_margin() {
    formula_caught(Mutation::FormulaNoStoreGap);
}
#[test]
fn a5_needs_the_delay_in_the_margin() {
    formula_caught(Mutation::FormulaNoDelay);
}

#[test]
fn a1_needs_the_offer_check() {
    caught(Mutation::AnyArmRequests, Config::TAKEOVER, "A1");
}
#[test]
fn a3_needs_blocked_between_offers() {
    caught(Mutation::IdleReoffer, Config::OFFERS, "A3");
}
#[test]
fn a3_needs_the_offer_gap() {
    caught(Mutation::NoOfferGap, Config::OFFERS, "A3");
}
#[test]
fn a3b_needs_a_steady_period_before_an_offer() {
    caught(Mutation::OfferUnsteady, Config::OFFERS, "A3b");
}
#[test]
fn a4_needs_the_deadline_before_the_feed() {
    caught(Mutation::FeedBeforeDeadline, Config::FEEDS, "A4");
}
#[test]
fn a4_needs_the_lease_kept_through_preparing() {
    caught(Mutation::RecountOnArmed, Config::FEEDS, "A4");
}
#[test]
fn a7_needs_cancel_not_to_feed() {
    caught(Mutation::CancelFeeds, Config::FEEDS, "A7");
}
#[test]
fn a8_needs_the_cancel_on_takeover() {
    caught(Mutation::TakeNoCancel, Config::TAKEOVER, "A8");
}
#[test]
fn a8_needs_the_cancel_even_after_a_cancel() {
    caught(Mutation::TakeOnlyIfLive, Config::TAKEOVER, "A8");
}
#[test]
fn a9_needs_trip_arm_first() {
    caught(Mutation::TripArmLast, Config::TRIPS, "A9");
}
#[test]
fn a10_needs_the_arm_in_the_cancel() {
    caught(Mutation::TakeWritesZero, Config::CALM, "A10");
}
/// Losing a request ends the arming call: with the old rule, one call releases the outputs under
/// one arm and, after its trip, asks for the next.
#[test]
fn a11_needs_the_call_to_end_with_its_first_refused_arm() {
    caught(Mutation::RearmInOneCall, Config::TAKEOVER, "A11");
}
