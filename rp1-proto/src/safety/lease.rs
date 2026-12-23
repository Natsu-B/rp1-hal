//! The lease that keeps the safety outputs enabled (docs/protocol.md §10).
//!
//! Linux feeds one word, `LEASE = arm << 4 | feed`. The watcher, a periodic interrupt on RP1,
//! offers each arm generation once, arms only on a word that names the offer, and trips when the
//! feed stops. Each word has one writer: `LEASE` is Linux's (the holder of the lease lock), the
//! others are the watcher's. [`Word::offset`] is each word's place in the link page. The host model
//! in `safety::tests` checks the rules of this file.
//!
//! [`Watcher::tick`] runs once per period S on RP1, inlined (`#[inline(always)]`, with its helpers)
//! into rp1-hal's resident monitor handler. [`Lease`] is the Linux side, in steps that
//! each do a few word accesses and never wait; [`Lease::arm`] is the blocking form.
pub use crate::wire::MONITOR_DELAY_US;
use core::task::Poll;

/// Bits of an arm generation. The watcher offers them in order and never offers one twice.
pub const ARM_BITS: u32 = 28;
/// The last arm generation. After it the watcher stays [`State::Exhausted`].
pub const ARM_MAX: u32 = (1 << ARM_BITS) - 1;
/// Feeds cycle through 1..=15; 0 cancels.
const FEED_MAX: u32 = 15;
/// The feed after `feed`: 1..=15 in turn, never 0.
pub(crate) const fn next_feed(feed: u32) -> u32 {
    if feed >= FEED_MAX { 1 } else { feed + 1 }
}

/// The words of the lease, aligned little-endian `u32`s of the link page.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Word {
    /// Linux: [`LeaseWord`].
    Lease,
    /// Watcher: [`SafeState`]. Stored last when a trip is recorded.
    SafeState,
    /// Watcher: the arm of the last trip. Stored first when a trip is recorded.
    TripArm,
    /// Watcher: the [`Reason`] of the last trip in bits 0..=7. The other bits are written 0 and
    /// ignored by readers.
    TripReason,
    /// Watcher: the watcher's clock at the last trip, low and high half. The low half can read
    /// all ones on a live link.
    TripAtLow,
    TripAtHigh,
}
impl Word {
    /// The word's byte offset in the link page.
    pub const fn offset(self) -> usize {
        match self {
            Self::Lease => 0x100,
            Self::SafeState => 0x110,
            Self::TripArm => 0x114,
            Self::TripReason => 0x118,
            Self::TripAtLow => 0x11c,
            Self::TripAtHigh => 0x120,
        }
    }
}

/// The watcher's state.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[repr(u32)]
#[non_exhaustive]
pub enum State {
    /// Before the first tick.
    Off = 0,
    /// `arm` is offered.
    Idle = 1,
    /// Linux asked for `arm`; the owner prepares the outputs.
    Preparing = 2,
    /// The outputs run under `arm`.
    Armed = 3,
    /// Every arm generation was offered. Safe until RP1 is reloaded.
    Exhausted = 4,
    /// `arm` was used or withdrawn; no offer.
    Blocked = 5,
}

/// `SAFE_STATE = arm << 4 | state`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SafeState {
    pub arm: u32,
    pub state: State,
}
impl SafeState {
    pub const fn word(self) -> u32 {
        self.arm << 4 | self.state as u32
    }
    /// `None` for a state this version does not know, such as the all ones of a dead link.
    pub const fn from_word(word: u32) -> Option<Self> {
        let state = match word & 0xf {
            0 => State::Off,
            1 => State::Idle,
            2 => State::Preparing,
            3 => State::Armed,
            4 => State::Exhausted,
            5 => State::Blocked,
            _ => return None,
        };
        Some(Self {
            arm: word >> 4,
            state,
        })
    }
    /// [`Self::from_word`], telling a dead link from a state this version does not know.
    pub const fn decode(word: u32) -> Result<Self, Unavailable> {
        match Self::from_word(word) {
            Some(state) => Ok(state),
            None if word == u32::MAX => Err(Unavailable::Down),
            None => Err(Unavailable::UnknownState(word)),
        }
    }
}

/// Why `SAFE_STATE` says nothing about the outputs. Neither value allows arming or feeding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    /// It read all ones: the link to the watcher is down.
    Down,
    /// The raw word, of a state this version does not know (a newer firmware's).
    UnknownState(u32),
}

/// `LEASE = arm << 4 | feed`. Feed 0 cancels `arm`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct LeaseWord {
    pub arm: u32,
    pub feed: u32,
}
impl LeaseWord {
    pub const fn cancel(arm: u32) -> Self {
        Self { arm, feed: 0 }
    }
    pub const fn word(self) -> u32 {
        self.arm << 4 | self.feed
    }
    pub const fn from_word(word: u32) -> Self {
        Self {
            arm: word >> 4,
            feed: word & 0xf,
        }
    }
}

/// Why the watcher left an arm.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[repr(u32)]
#[non_exhaustive]
pub enum Reason {
    /// No new feed for longer than L.
    Expired = 1,
    /// Linux cancelled the arm, or `LEASE` names another one.
    Disarm = 2,
    /// A core reported a trip.
    Latch = 3,
    /// The link, a core's state or a progress deadline failed.
    Conditions = 4,
    /// The owner did not prepare in time.
    PrepareTimeout = 5,
    /// A pin's CTRL or PAD did not read back as the gate wrote it (rp1-hal refines
    /// `Conditions` into this when its pin audit failed).
    PinAudit = 6,
    /// clk_sys was not the clock the watcher's period was computed for (rp1-hal refines
    /// `Conditions` into this).
    Clock = 7,
}
impl Reason {
    /// The reason of this number (bits 0..=7 of `TRIP_REASON`); `None` for one this version does
    /// not know.
    pub const fn from_word(word: u32) -> Option<Self> {
        Some(match word {
            1 => Self::Expired,
            2 => Self::Disarm,
            3 => Self::Latch,
            4 => Self::Conditions,
            5 => Self::PrepareTimeout,
            6 => Self::PinAudit,
            7 => Self::Clock,
            _ => return None,
        })
    }
}

/// The times of one product, in the unit of the watcher's clock (µs on RP1).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Timing {
    /// S, the watcher's period.
    pub period: u64,
    /// L, the longest time without a feed. 0: no lease; the owner asks through `LOCAL_ARM`.
    pub lease: u64,
    /// The longest time in [`State::Preparing`].
    pub prepare: u64,
    /// The shortest distance of two offers.
    pub offer_gap: u64,
}
impl Timing {
    /// One offer per second at most: 2^28 offers last 8.5 years.
    pub const OFFER_GAP: u64 = 1_000_000;

    /// `g = floor(S/8)`: minimum clock gap between calls that store regular feeds.
    pub const fn feed_store_gap(&self) -> u64 {
        self.period / 8
    }
    /// Whether `g > 0`, `feed + g + S + delay <= L` and `S + delay < 13g`.
    ///
    /// `feed` includes preemption of the feeding thread. `S + delay` bounds the gap
    /// between successive `LEASE` reads, including the delay from tick entry to the read
    /// and clock error. Express both bounds in consistent clock units.
    ///
    /// After a feed is seen, a call that came too soon may add up to `g` before the next
    /// store, then the next sample may take up to `S + delay`. The deadline is checked
    /// before the feed.
    ///
    /// A store may be delayed inside its call until the next call starts. Thus 15 stores
    /// may fit into 13 gaps. The 15th repeats the value sampled at the previous read.
    pub fn feed_fits(&self, feed: u64, delay: u64) -> bool {
        let (period, delay, gap) = (
            u128::from(self.period),
            u128::from(delay),
            u128::from(self.feed_store_gap()),
        );
        let wraps = if mutant!(FormulaFractionalGap) {
            8 * delay >= 5 * period
        } else {
            period + delay >= 13 * gap
        };
        let wraps = wraps && !mutant!(FormulaNoWrapBound);
        let margin_gap = if mutant!(FormulaNoStoreGap) { 0 } else { gap };
        let margin_delay = if mutant!(FormulaNoDelay) { 0 } else { delay };
        gap != 0
            && !wraps
            && u128::from(feed) + margin_gap + period + margin_delay <= u128::from(self.lease)
    }
}

/// What the watcher reads and writes besides its own state. Each call is one access.
pub trait Watch {
    /// `LEASE` in the link page.
    fn lease(&mut self) -> u32;
    /// `LOCAL_ARM`, the owner's request when there is no lease.
    fn local_arm(&mut self) -> u32;
    /// `LATCH[core]`, the number of trips the core reported.
    fn latch(&mut self, core: usize) -> u32;
    /// The link is up (with a lease), both cores run, every progress deadline holds and the
    /// pins read back as they should.
    fn conditions(&mut self) -> bool;
    /// `PREPARED`, the arm the owner finished preparing for.
    fn prepared(&mut self) -> u32;
    /// `ACKED[core]`: trips up to this count are known to the offer.
    fn set_acked(&mut self, core: usize, count: u32);
    /// `PREP`: the arm to prepare for, 0 = none.
    fn set_prep(&mut self, arm: u32);
    /// Store a word Linux reads.
    fn publish(&mut self, word: Word, value: u32);
    fn barrier(&mut self);
    /// `PERMIT = 0`, the outputs to safe, and the readback (design §5.4).
    fn force(&mut self);
    /// Release the outputs for `arm` (design §5.4 m2–m5, up to `PERMIT = arm`). False if a latch
    /// is no longer `acked`: the outputs were forced again.
    fn release(&mut self, arm: u32, acked: [u32; 2]) -> bool;
}

/// The watcher's state machine. One per product, on the watcher core.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Watcher {
    // The host model reads and normalizes these fields.
    pub(crate) state: State,
    pub(crate) arm: u32,
    /// The latches of the last tick.
    pub(crate) seen: [u32; 2],
    /// The latches the current offer knows.
    pub(crate) acked: [u32; 2],
    pub(crate) offered_at: Option<u64>,
    /// When Preparing began.
    pub(crate) started_at: u64,
    /// The last `LEASE` taken as a feed.
    pub(crate) last: u32,
    pub(crate) last_feed: u64,
}
impl Default for Watcher {
    fn default() -> Self {
        Self::new()
    }
}
impl Watcher {
    pub const fn new() -> Self {
        Self {
            state: State::Off,
            arm: 0,
            seen: [0; 2],
            acked: [0; 2],
            offered_at: None,
            started_at: 0,
            last: 0,
            last_feed: 0,
        }
    }
    pub const fn state(&self) -> SafeState {
        SafeState {
            arm: self.arm,
            state: self.state,
        }
    }

    /// One period. `now` is the watcher's clock at the entry of the tick.
    #[inline(always)]
    pub fn tick(&mut self, timing: &Timing, io: &mut impl Watch, now: u64) {
        if self.state != State::Armed {
            io.force();
        }
        let latches = [io.latch(0), io.latch(1)];
        let conditions = io.conditions();
        if mutant!(AckedAtRelease) && self.state == State::Preparing {
            // The grant taken from the latches at the release instead of at the offer.
            self.acked = latches;
        }
        let seen = core::mem::replace(&mut self.seen, latches);
        let broken = if latches != self.acked {
            Some(Reason::Latch)
        } else if !conditions {
            Some(Reason::Conditions)
        } else {
            None
        };
        let block_reason = match self.state {
            State::Off => {
                self.publish_state(io, State::Blocked);
                None
            }
            State::Blocked => {
                // An offer knows every trip so far, and none came during the last period.
                let steady = latches == seen || mutant!(OfferUnsteady);
                let spaced = self
                    .offered_at
                    .is_none_or(|at| now.wrapping_sub(at) >= timing.offer_gap)
                    || mutant!(NoOfferGap);
                if conditions && steady && spaced {
                    self.offer(io, latches, now);
                }
                None
            }
            State::Idle => 'arm: {
                if let Some(reason) = broken {
                    if mutant!(IdleReoffer) && reason == Reason::Latch {
                        self.offer(io, latches, now);
                        break 'arm None;
                    }
                    break 'arm Some(reason);
                }
                let request = if timing.lease == 0 {
                    LeaseWord {
                        arm: io.local_arm(),
                        feed: 1,
                    }
                } else {
                    LeaseWord::from_word(io.lease())
                };
                if request == LeaseWord::cancel(self.arm) {
                    break 'arm Some(Reason::Disarm);
                }
                // Only a word written after the offer names it.
                if request.feed != 0 && (request.arm == self.arm || mutant!(AnyArmRequests)) {
                    io.set_prep(self.arm);
                    self.started_at = now;
                    self.last = request.word();
                    self.last_feed = now;
                    self.publish_state(io, State::Preparing);
                }
                None
            }
            State::Preparing => 'arm: {
                if let Some(reason) = broken {
                    break 'arm Some(reason);
                }
                if let Err(reason) = self.check_lease(timing, io, now) {
                    break 'arm Some(reason);
                }
                if now.wrapping_sub(self.started_at) > timing.prepare {
                    break 'arm Some(Reason::PrepareTimeout);
                }
                if io.prepared() == self.arm {
                    if !io.release(self.arm, self.acked) {
                        break 'arm Some(Reason::Latch);
                    }
                    // `last_feed` stays: a Linux that died while the owner prepared gets no
                    // more than L from its last feed.
                    if mutant!(RecountOnArmed) {
                        self.last_feed = now;
                    }
                    self.publish_state(io, State::Armed);
                }
                None
            }
            State::Armed => 'arm: {
                // The deadline, the latches and conditions, then `LEASE`.
                if mutant!(FeedBeforeDeadline)
                    && let Err(reason) = self.leased_feed(timing, io, now)
                {
                    break 'arm Some(reason);
                }
                if let Err(reason) = self.check_deadline(timing, now) {
                    break 'arm Some(reason);
                }
                if let Some(reason) = broken {
                    break 'arm Some(reason);
                }
                if !mutant!(FeedBeforeDeadline)
                    && let Err(reason) = self.leased_feed(timing, io, now)
                {
                    break 'arm Some(reason);
                }
                None
            }
            State::Exhausted => None,
        };
        if let Some(reason) = block_reason {
            self.block(io, reason, now);
        }
    }

    /// The deadline, then the feed. A feed that arrives after the tick that saw the deadline
    /// pass is never taken.
    #[inline(always)]
    fn check_lease(
        &mut self,
        timing: &Timing,
        io: &mut impl Watch,
        now: u64,
    ) -> Result<(), Reason> {
        if timing.lease == 0 {
            return Ok(());
        }
        if mutant!(FeedBeforeDeadline) {
            self.take_feed(io, now)?;
        }
        self.check_deadline(timing, now)?;
        if !mutant!(FeedBeforeDeadline) {
            self.take_feed(io, now)?;
        }
        Ok(())
    }
    /// The feed, if there is a lease.
    #[inline(always)]
    fn leased_feed(
        &mut self,
        timing: &Timing,
        io: &mut impl Watch,
        now: u64,
    ) -> Result<(), Reason> {
        if timing.lease == 0 {
            return Ok(());
        }
        self.take_feed(io, now)
    }
    #[inline(always)]
    fn check_deadline(&self, timing: &Timing, now: u64) -> Result<(), Reason> {
        if timing.lease != 0 && now.wrapping_sub(self.last_feed) > timing.lease {
            return Err(Reason::Expired);
        }
        Ok(())
    }
    #[inline(always)]
    fn take_feed(&mut self, io: &mut impl Watch, now: u64) -> Result<(), Reason> {
        let word = io.lease();
        let lease = LeaseWord::from_word(word);
        if lease.arm != self.arm || (lease.feed == 0 && !mutant!(CancelFeeds)) {
            return Err(Reason::Disarm);
        }
        if word != self.last {
            self.last = word;
            self.last_feed = now;
        }
        Ok(())
    }

    #[inline(always)]
    fn offer(&mut self, io: &mut impl Watch, latches: [u32; 2], now: u64) {
        if self.arm >= ARM_MAX {
            return self.publish_state(io, State::Exhausted);
        }
        for (core, &count) in latches.iter().enumerate() {
            io.set_acked(core, count);
        }
        self.acked = latches;
        self.offered_at = Some(now);
        self.arm += 1;
        self.publish_state(io, State::Idle);
    }

    /// Leave the arm for [`State::Blocked`] and record why. `TRIP_ARM` goes first and
    /// `SAFE_STATE` last, so that [`read_trip`] never takes a mix of two records.
    #[inline(always)]
    fn block(&mut self, io: &mut impl Watch, reason: Reason, now: u64) {
        // The owner prepares while `PREP` names the arm; leaving it, the arm is withdrawn.
        if matches!(self.state, State::Preparing | State::Armed) {
            io.set_prep(0);
        }
        io.force();
        if !mutant!(TripArmLast) {
            io.publish(Word::TripArm, self.arm);
            io.barrier();
        }
        io.publish(Word::TripReason, reason as u32);
        io.publish(Word::TripAtLow, now as u32);
        io.publish(Word::TripAtHigh, (now >> 32) as u32);
        io.barrier();
        if mutant!(TripArmLast) {
            io.publish(Word::TripArm, self.arm);
            io.barrier();
        }
        self.publish_state(io, State::Blocked);
    }
    #[inline(always)]
    fn publish_state(&mut self, io: &mut impl Watch, state: State) {
        self.state = state;
        io.publish(Word::SafeState, self.state().word());
    }
}

/// Linux's access to the words. A load is non-posted: the stores issued before it, by this
/// process or by one that died, land first.
pub trait Link {
    fn load(&mut self, word: Word) -> u32;
    /// Posted.
    fn store(&mut self, word: Word, value: u32);
}

/// A monotonic clock of Linux, in the unit of the [`Lease`] times (µs).
pub trait Clock {
    fn now(&mut self) -> u64;
    fn sleep(&mut self, duration: u64);
}

/// Why [`Lease::arm`] failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ArmError {
    /// No arm before the deadline. A request in flight was cancelled.
    Timeout,
    /// The watcher offers no more arms until RP1 is reloaded.
    Exhausted,
    /// [`Lease::poll_arm`] without [`Lease::begin_arm`].
    NotArming,
    /// The watcher left the arm this call asked for. The outputs may have been released for a
    /// moment. A new arm takes a new [`Lease::begin_arm`].
    Refused,
    /// The watcher's state cannot be read. An unknown state cancelled the request; a dead link
    /// got no store.
    Unavailable(Unavailable),
}

/// The arm is gone: the raw `SAFE_STATE` that said so ([`SafeState::decode`]), or `None` if this
/// lease did not hold one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Lost(pub Option<u32>);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum Hold {
    None,
    /// Waiting for an offer or for Armed, until `deadline`.
    Arming {
        deadline: Option<u64>,
    },
    Armed,
}

/// Linux's side of the lease. Only the holder of the lease lock has one.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct Lease {
    // The host model reads and normalizes these fields.
    pub(crate) store_gap: u64,
    /// Offers up to this arm are not ours to use.
    pub(crate) floor: u32,
    /// The arm requested or held, 0 = none.
    pub(crate) arm: u32,
    pub(crate) feed: u32,
    pub(crate) stored_at: Option<u64>,
    pub(crate) hold: Hold,
}
impl Lease {
    /// Take over the lease after acquiring the lease lock: cancel whatever arm the predecessor
    /// may have asked for, and use only offers made after it.
    ///
    /// A predecessor that died after writing `arm = A` may not have been seen yet; cancelling
    /// `A` makes the watcher withdraw it, so that its `latest` values never match a new arm.
    /// `store_gap` comes from [`Timing::feed_store_gap`]. `now` is the clock sample for this call.
    /// `Err` without a store if `SAFE_STATE` reads all ones or an unknown state.
    pub fn take(link: &mut impl Link, store_gap: u64, now: u64) -> Result<Self, Unavailable> {
        // Non-posted: the predecessor's stores land before this, if posted writes of different
        // processes arrive in the order they were issued (unverified on hardware). Only the
        // time to arm rests on it; the host model holds A1 and A8 without it.
        let left = LeaseWord::from_word(link.load(Word::Lease));
        // All ones: no memory answered. Nothing is written over a dead link, nor under a state
        // whose rules are unknown.
        let offered = SafeState::decode(link.load(Word::SafeState))?.arm;
        let mut floor = offered;
        let mut stored_at = Some(now);
        if mutant!(TakeNoCancel) || (mutant!(TakeOnlyIfLive) && left.feed == 0) {
            floor = 0;
            stored_at = None;
        } else if mutant!(TakeWritesZero) {
            link.store(Word::Lease, 0);
        } else {
            link.store(Word::Lease, LeaseWord::cancel(offered).word());
        }
        Ok(Self {
            store_gap,
            floor,
            arm: 0,
            feed: 0,
            stored_at,
            hold: Hold::None,
        })
    }
    /// The arm held, after [`Self::poll_arm`] returned it and until a feed fails.
    pub fn armed(&self) -> Option<u32> {
        (self.hold == Hold::Armed).then_some(self.arm)
    }

    /// Arm within `timeout`: wait for a new offer, ask for it, and feed until it is armed. One
    /// call asks for one arm at most: losing it ends the call with [`ArmError::Refused`].
    pub fn arm(
        &mut self,
        link: &mut impl Link,
        clock: &mut impl Clock,
        timeout: u64,
    ) -> Result<u32, ArmError> {
        self.begin_arm(link, clock.now(), Some(timeout));
        loop {
            match self.poll_arm(link, clock.now()) {
                Poll::Ready(result) => return result,
                Poll::Pending => clock.sleep(self.store_gap),
            }
        }
    }
    /// Start arming; [`Self::poll_arm`] does the work. An arm held is cancelled first: the
    /// watcher trips it now instead of when the lease expires.
    pub fn begin_arm(&mut self, link: &mut impl Link, now: u64, timeout: Option<u64>) {
        if self.hold == Hold::Armed {
            self.cancel(link);
        }
        self.hold = Hold::Arming {
            deadline: timeout.map(|t| now.saturating_add(t)),
        };
    }
    /// One look at the watcher: ask for a new offer, feed the request, or see it armed.
    pub fn poll_arm(&mut self, link: &mut impl Link, now: u64) -> Poll<Result<u32, ArmError>> {
        let Hold::Arming { deadline } = self.hold else {
            return Poll::Ready(Err(ArmError::NotArming));
        };
        if deadline.is_some_and(|d| now >= d) {
            self.cancel(link);
            return Poll::Ready(Err(ArmError::Timeout));
        }
        if self.arm != 0 {
            self.store_feed(link, now, false);
        }
        let SafeState {
            arm: offered,
            state,
        } = match SafeState::decode(link.load(Word::SafeState)) {
            Ok(seen) => seen,
            Err(unavailable) => {
                if unavailable == Unavailable::Down {
                    self.abandon();
                } else {
                    self.cancel(link);
                }
                return Poll::Ready(Err(ArmError::Unavailable(unavailable)));
            }
        };
        if self.arm != 0 {
            if offered == self.arm {
                match state {
                    State::Armed => {
                        self.hold = Hold::Armed;
                        return Poll::Ready(Ok(self.arm));
                    }
                    State::Idle | State::Preparing => return Poll::Pending,
                    _ => {}
                }
            }
            // Refused: the watcher left this arm, possibly after a release. Asking for the next
            // one here would release the outputs again without a new decision.
            if mutant!(RearmInOneCall) {
                self.floor = self.floor.max(self.arm);
                self.arm = 0;
            } else {
                self.abandon();
                return Poll::Ready(Err(ArmError::Refused));
            }
        }
        match state {
            State::Idle if offered > self.floor => {
                self.arm = offered;
                self.store_feed(link, now, true);
            }
            State::Exhausted => {
                self.hold = Hold::None;
                return Poll::Ready(Err(ArmError::Exhausted));
            }
            // An arm that is not ours to use is still offered or held: a store of a client that
            // died before us may have landed over our cancel. Cancel it again.
            State::Idle | State::Preparing | State::Armed
                if offered != 0
                    && offered <= self.floor
                    && !mutant!(NoRecancel)
                    && !mutant!(TakeWritesZero) =>
            {
                self.store_cancel(link, offered, now);
            }
            _ => {}
        }
        Poll::Pending
    }
    /// Keep the arm. A call skips the store if its sample is less than the store gap past
    /// the last writing call's sample. Read `now` after the previous call returned.
    pub fn feed(&mut self, link: &mut impl Link, now: u64) -> Result<(), Lost> {
        if self.hold != Hold::Armed {
            return Err(Lost(None));
        }
        self.store_feed(link, now, false);
        let seen = link.load(Word::SafeState);
        let held = SafeState {
            arm: self.arm,
            state: State::Armed,
        };
        if seen == held.word() {
            return Ok(());
        }
        self.abandon();
        Err(Lost(Some(seen)))
    }
    /// Give the arm up (or the request in flight). The watcher trips with `Disarm`.
    pub fn disarm(&mut self, link: &mut impl Link) {
        self.cancel(link);
    }
    /// Forget the arm held or asked for without a store: the link may no longer be the
    /// watcher's. The arm ends when its lease expires, and is never used again.
    pub fn abandon(&mut self) {
        self.floor = self.floor.max(self.arm);
        self.arm = 0;
        self.hold = Hold::None;
    }
    fn cancel(&mut self, link: &mut impl Link) {
        if self.arm != 0 {
            link.store(Word::Lease, LeaseWord::cancel(self.arm).word());
            link.load(Word::SafeState);
        }
        self.abandon();
    }
    /// Retry the cancellation, using the same clock gap as a regular feed.
    fn store_cancel(&mut self, link: &mut impl Link, arm: u32, now: u64) {
        if self
            .stored_at
            .is_some_and(|at| now.wrapping_sub(at) < self.store_gap)
        {
            return;
        }
        link.store(Word::Lease, LeaseWord::cancel(arm).word());
        self.stored_at = Some(now);
    }
    /// Store the next feed. A request (`first`) always stores; any feed on a new arm asks for it.
    fn store_feed(&mut self, link: &mut impl Link, now: u64, first: bool) {
        let soon = self
            .stored_at
            .is_some_and(|at| now.wrapping_sub(at) < self.store_gap);
        if soon && !first {
            return;
        }
        self.feed = next_feed(self.feed);
        let word = LeaseWord {
            arm: self.arm,
            feed: self.feed,
        };
        link.store(Word::Lease, word.word());
        self.stored_at = Some(now);
    }
}

/// The last trip record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Trip {
    pub arm: u32,
    /// `None`: a reason this version does not know. It is a trip all the same.
    pub reason: Option<Reason>,
    /// Bits 0..=7 of `TRIP_REASON`.
    pub raw_reason: u8,
    /// The watcher's clock at the trip.
    pub at: u64,
}

/// Why [`read_trip`] cannot tell whether there was a trip.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TripError {
    /// The state that says which record is current cannot be read.
    Unavailable(Unavailable),
    /// The record was being replaced, or the words contradict each other. Read again.
    Incomplete,
}

/// The words of a trip record and the state read before them, as loaded.
///
/// The watcher writes one record per arm, `TRIP_ARM` first, and arms only grow. Read last,
/// `TRIP_ARM` names the newest record any earlier word could come from; the state read first
/// says which arm the current record must have (that arm when Blocked or Exhausted, an older
/// one otherwise). A word of a newer record therefore comes with a `TRIP_ARM` that fails the
/// comparison, and one read of the state is enough.
struct Record {
    state: u32,
    arm: u32,
    reason: u32,
    at: u64,
}
impl Record {
    #[inline(always)]
    fn load(link: &mut impl Link) -> Self {
        let state = link.load(Word::SafeState);
        let reason = link.load(Word::TripReason);
        let low = link.load(Word::TripAtLow);
        let high = link.load(Word::TripAtHigh);
        Self {
            state,
            arm: link.load(Word::TripArm),
            reason,
            at: u64::from(high) << 32 | u64::from(low),
        }
    }
    #[inline(always)]
    fn is_current(&self, state: SafeState) -> bool {
        match state.state {
            State::Blocked | State::Exhausted => self.arm == state.arm,
            _ => self.arm < state.arm,
        }
    }
    #[inline(always)]
    fn trip(&self, reason: u32) -> Trip {
        Trip {
            arm: self.arm,
            reason: Reason::from_word(reason),
            raw_reason: reason as u8,
            at: self.at,
        }
    }
}

/// The last trip record as Linux reads it; `None` only if nothing tripped since RP1 started.
/// Needs no lock.
pub fn read_trip(link: &mut impl Link) -> Result<Option<Trip>, TripError> {
    let record = Record::load(link);
    let state = SafeState::decode(record.state).map_err(TripError::Unavailable)?;
    let before_first_tick = state.state == State::Off && record.arm == state.arm;
    if !(record.is_current(state) || before_first_tick) {
        return Err(TripError::Incomplete);
    }
    Ok((record.arm != 0).then(|| record.trip(record.reason & 0xff)))
}

/// The last trip record as the watcher's own firmware reads it, whose states and reasons are all
/// known: `None` if nothing tripped or the record was being replaced.
pub fn read_own_trip(link: &mut impl Link) -> Option<Trip> {
    // `Record::load` and `is_current` written out: images without a lease keep their code this way.
    let before = link.load(Word::SafeState);
    let reason = link.load(Word::TripReason);
    let low = link.load(Word::TripAtLow);
    let high = link.load(Word::TripAtHigh);
    let arm = link.load(Word::TripArm);
    let state = SafeState::from_word(before)?;
    let current = match state.state {
        State::Blocked | State::Exhausted => arm == state.arm,
        _ => arm < state.arm,
    };
    (current && arm != 0).then(|| Trip {
        arm,
        reason: Reason::from_word(reason),
        raw_reason: reason as u8,
        at: u64::from(high) << 32 | u64::from(low),
    })
}
