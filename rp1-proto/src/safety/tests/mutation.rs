//! One rule of the real code switched off, for the tests that show the model catches its
//! absence. The code asks through `mutant!(Name)`, which is `false` outside the tests.
extern crate std;
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mutation {
    /// A1: no word is compared with the offered arm (Idle's request, and the feeds of
    /// Preparing and Armed). Without the comparison in Idle alone, Preparing still refuses the
    /// word at the next tick.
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
    /// A7: a cancel (feed 0) counts as a feed.
    CancelFeeds,
    /// A8: the successor neither cancels nor waits for a newer offer.
    TakeNoCancel,
    /// A8: the successor cancels only when the word it reads back is a live request.
    TakeOnlyIfLive,
    /// A9: the watcher stores `TRIP_ARM` after the rest of the record.
    TripArmLast,
    /// A9: the reader does not read `SAFE_STATE` again after the record.
    ReadTripOnce,
    /// A10: the successor writes 0 and waits for the offer to move (design §3.4, case e).
    TakeWritesZero,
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
