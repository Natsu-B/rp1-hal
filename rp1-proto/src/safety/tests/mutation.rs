//! One rule of the real code switched off, for the tests that show the model catches its
//! absence. The code asks through `mutant!(Name)`, which is `false` outside the tests.
extern crate std;
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mutation {
    /// A1: Idle takes a request without comparing its arm with the offer.
    AnyArmRequests,
    /// A2/A3: Idle offers the next arm at once when a latch moved (no Blocked).
    IdleReoffer,
    /// A2/A3: no 1 s between two offers.
    NoOfferGap,
    /// A2/A3: an offer does not wait for one period without a trip report.
    OfferUnsteady,
    /// A4: the feed is taken before the deadline is checked.
    FeedBeforeDeadline,
    /// A4: entering Armed restarts the lease from now.
    RecountOnArmed,
    /// A5: the feed margin leaves out S/8.
    FormulaNoStoreGap,
    /// A5: the feed margin leaves out the tick delay M.
    FormulaNoDelay,
    /// A5: the feed margin does not bound the number of stores between reads.
    FormulaNoWrapBound,
    /// A5: the wrap bound uses fractional S/8, but the stores use floor(S/8).
    FormulaFractionalGap,
    /// A7: a cancel (feed 0) counts as a feed.
    CancelFeeds,
    /// A8: the successor neither cancels nor waits for a newer offer.
    TakeNoCancel,
    /// A8: the successor cancels only when the word it reads back is a live request.
    TakeOnlyIfLive,
    /// A9: the watcher stores `TRIP_ARM` after the rest of the record.
    TripArmLast,
    /// A10: the successor writes 0 and waits for the offer to move (design §3.4, case e): no
    /// cancel naming the arm, neither in `take` nor again later.
    TakeWritesZero,
    /// A10 without the drain premise: the successor does not cancel again an old arm that is
    /// still offered or held.
    NoRecancel,
    /// A11: an arming call whose request was refused asks for the next offer.
    RearmInOneCall,
    /// B1: the backstop does not force a report the grant does not cover.
    NoBackstop,
    /// B2/B5: the release does not load the latches and states again after the RUN words (m4).
    NoRecheck,
    /// B2: the owner prepares without applying IDLE (p1).
    NoIdle,
    /// B2: `PERMIT = A` before the RUN words (m2) instead of last.
    PermitBeforeRelease,
    /// B3: the owner drives a snapshot of another arm (d2).
    NoSnapshotCheck,
    /// B3b: the owner does not read `PERMIT` again after computing the command (d4).
    NoPermitRecheck,
    /// B4: `PREPARED` does not wait for the settle time (p3).
    NoSettle,
    /// B4: the settle clock is sampled before IDLE is issued.
    ClockBeforeIdle,
    /// B5: the release takes the latches it sees in Preparing as the grant.
    AckedAtRelease,
    /// B6: the backstop forces on a stall without reporting a trip.
    NoStallReport,
    /// B7: FORCE stores EN last.
    ForceEnableLast,
    /// B7: RELEASE stores EN first.
    ReleaseEnableFirst,
    /// B7: FORCE writes CTRL through the SET alias.
    ForceAlias,
    /// B2: the watcher's FORCE stores `PERMIT = 0` only.
    TripWithoutForce,
    /// B9: the fault handler forces before it stores its state (the order before M2b's review).
    FaultForceFirst,
    /// B9, an alternative evaluated: FORCE, the state, DSB, FORCE again.
    FaultForceAround,
}

std::thread_local!(static ACTIVE: Cell<Option<Mutation>> = const { Cell::new(None) });

pub(crate) fn active(mutation: Mutation) -> bool {
    ACTIVE.get() == Some(mutation)
}

/// Run `f` with `mutation` switched on in this thread.
pub(crate) fn with<R>(mutation: Option<Mutation>, f: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE.set(None);
        }
    }
    let _reset = Reset;
    ACTIVE.set(mutation);
    f()
}
