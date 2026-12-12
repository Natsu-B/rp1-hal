"""A deterministic model of the row deadline handoff (src/owner.rs `deadline`, src/monitor.rs
deadline loop and OP_CLEANUP), enumerating interleavings on both sides of expiry.

Time is in TIMER ticks. proc1 (owner) and proc0 (monitor) each read the TIMER and the shared
words at chosen instants; a store is visible to a load at a later instant (the owner's DSB
completes its store before its TIMER read). The properties checked:

1. Move: the 0.5 s deadline `old` replaced by a later one. If the replacement became visible
   at or after `old`, the row is abandoned (owner `Err("deadline")` or proc0 `fired`).
2. Cleanup: if proc0 serves the cleanup (its trip ends the stimulus) at or after the armed
   deadline, `fired` is published before the result, so the owner abandons the row.

The pre-a282 code is modelled alongside and shown to lose an expiry in both cases.
"""

import itertools
import unittest

OLD, NEW = 100, 1000


def move(store_at, monitor_checks, fixed=True):
    """The owner replaces OLD by NEW, its store visible from `store_at`. Returns whether the
    row is abandoned. Owner: fixed = store, DSB, TIMER read (store_at); pre-a282 = TIMER read
    (store_at - 1), then store. proc0 compares the deadline it loads at each check instant."""
    owner_now = store_at if fixed else store_at - 1
    owner_abandons = owner_now >= OLD
    if not fixed and owner_abandons:
        return True  # pre-a282: returned before the store
    fired = any(t >= (OLD if t < store_at else NEW) for t in monitor_checks)
    return owner_abandons or fired


def cleanup(last_check, pickup, disarm, deadline=OLD, fixed=True):
    """proc0's last loop check at `last_check`, the OP_CLEANUP pickup (its trip) at `pickup`,
    the disarm at `disarm`. Returns (stimulus ended late, row abandoned)."""
    fired = last_check >= deadline
    if fixed and disarm >= deadline:
        fired = True
    return pickup >= deadline, fired


class Move(unittest.TestCase):
    def test_every_interleaving_around_expiry(self):
        for store_at in range(OLD - 5, OLD + 6):
            for checks in itertools.combinations(range(OLD - 6, OLD + 7, 2), 2):
                abandoned = move(store_at, checks)
                if store_at >= OLD:
                    self.assertTrue(abandoned, (store_at, checks))
                # Before expiry with no late check: the move is legitimate.
                if store_at < OLD and all(t < store_at for t in checks):
                    self.assertFalse(abandoned, (store_at, checks))

    def test_pre_fix_loses_the_expiry(self):
        # TIMER read one tick before OLD, store at OLD, proc0's checks before OLD and after
        # the store: neither side sees the expiry.
        self.assertFalse(move(OLD, (OLD - 2, OLD + 2), fixed=False))
        self.assertTrue(move(OLD, (OLD - 2, OLD + 2), fixed=True))


class Cleanup(unittest.TestCase):
    def test_every_interleaving_around_expiry(self):
        for last, pickup, disarm in itertools.product(range(OLD - 3, OLD + 3), repeat=3):
            if not last <= pickup <= disarm:
                continue
            late, abandoned = cleanup(last, pickup, disarm)
            if late:
                self.assertTrue(abandoned, (last, pickup, disarm))

    def test_pre_fix_records_a_late_row_as_completed(self):
        self.assertEqual(cleanup(OLD - 1, OLD, OLD + 3, fixed=False), (True, False))
        self.assertEqual(cleanup(OLD - 1, OLD, OLD + 3, fixed=True), (True, True))

    def test_an_expiry_inside_the_cleanup_is_conservative(self):
        # Pickup before the deadline, disarm after: abandoned although the stimulus ended in
        # time (UNDECIDED, never a wrong completed row).
        self.assertEqual(cleanup(OLD - 3, OLD - 2, OLD + 1), (False, True))


if __name__ == "__main__":
    unittest.main()
