#!/usr/bin/env python3
"""Host tests of the takeover-q verifier on made logs, and of the check of the last store."""
import contextlib
import io
from functools import lru_cache
from pathlib import Path
import struct
import sys
import tempfile
import unittest
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parent))
import cut_order  # noqa: E402
import verify as v  # noqa: E402

v.plan = lru_cache(maxsize=None)(v.plan)
SEED = 0x0123456789abcdef
SHAPE = (1, 3)
HASH = "ab" * 32
CONTROL_SLOTS = len(v.LINES) * SHAPE[1]


def at(part, index=0):
    return v.START[part] + index


class Trial:
    """What the client saves in one trial that goes as planned. A test edits it."""

    def __init__(self, before, slot, trial, invalid=False):
        self.slot, self.trial, self.kind = slot, trial, v.VALID
        self.invalid = invalid
        if slot == v.slots(SHAPE):
            self.p, self.kind, self.expected = None, v.END, v.expect_end(before, trial)
        else:
            self.p = v.plan(SEED, SHAPE, slot, trial)
            self.expected = v.expect_invalid(before, trial) if invalid else v.expect_trial(before, self.p)
        if invalid:
            self.kind = v.INVALID
        self.values, self.present = list(self.expected.values), self.expected.present
        self.contended = 1
        self.cpus, self.ended = [255] * 8, [v.M32] * 3
        self.times, self.late = [1000, 0, 3000], [1_000_100, 0]
        if self.kind == v.VALID:
            p, released = self.p, 9 if self.p.row == 0 else 0
            self.values[at("fence", 2)] = self.values[at("fence", 3)] = 7
            self.values[at("bad")] = 7
            self.values[at("arm", 9)] = 1
            self.cpus = [p.cpu_o, p.cpu_o, p.cpu_o if p.move is None else p.move, p.cpu_s, p.cpu_s, p.cpu_s,
                         p.cpu_m, p.cpu_m if p.chain else 255]
            self.ended = [released, released if p.chain else v.M32, 0 if p.control else v.M32]
            self.times[1] = 2000 if p.chain else 0
            self.late[1] = 20_000_000 if p.late20 else 0
            self.show_witness()

    def show_witness(self):
        """What S reads in K1a and K1b before H makes the missing store."""
        if self.p.control in ("K1a", "K1b"):
            memory, held = v.baseline(self.trial), self.p.stores[self.p.held]
            for store in self.p.stores[:self.p.held]:
                v.put(memory, store)
            for i in range(len(held.values)):
                self.values[at("s", 1) if held.place == 0 else at("pass1", held.place - 1 + i)] = memory[held.place + i]

    def encode(self):
        base = v.Expected.__new__(v.Expected)
        base.present, base.values = 0, list(self.expected.values)
        if self.values[at("bad", 1)]:
            base.save("evid", v.baseline(self.trial)[v.SEQ:])
        body = b"".join(v.DIFF.pack(i, got) for i, (got, want) in enumerate(zip(self.values, base.values))
                        if got != want)
        crc = zlib.crc32(struct.pack(f"<{v.VALUES}I", *self.values))
        return v.HEAD.pack(b"TQ5S", v.HEAD.size + len(body), self.kind, self.contended, self.trial, self.slot,
                           self.present, *self.cpus, *self.ended, *self.times, *self.late, 900, crc) + body


class Log:
    """A boot. `edit(t)` changes a trial before it is logged; the client stops where it must."""

    def __init__(self, edit=lambda t: None, invalid=()):
        boot, before, slot, trial, self.records, self.trials = v.Boot(SEED, SHAPE), [0] * v.PLACES, 0, 1, [], []
        while slot <= v.slots(SHAPE) and not boot.stopped:
            t = Trial(before, slot, trial, trial in invalid)
            edit(t)
            self.records.append(t.encode())
            self.trials.append(t)
            boot.feed(next(v.records(self.records[-1])))
            before, slot, trial = t.expected.end, slot + (not t.invalid), trial + 1
        self.boot = boot
        self.text = [
            f"TQ RUN run=bar2-keep boot=1 seed={SEED:016x} commit={'cd' * 20} client={HASH} image={HASH} note={HASH} "
            f"kernel=6.12.75 page=16384 units={SHAPE[0]} controls={SHAPE[1]}", *boot.lines]

    def judge(self):
        return v.judge("\n".join(self.text).replace("text=*", "text=Answer") + "\n", b"".join(self.records))


def pick(test, start=CONTROL_SLOTS):
    """The slot of the first trial that `test` accepts."""
    return next(s for s in range(start, v.slots(SHAPE)) if test(v.plan(SEED, SHAPE, s, s + 1)))


def change(slot, *edits):
    """An edit of one trial: values as (index, value), attributes as (name, value)."""
    def edit(t):
        if t.slot == slot:
            for key, value in edits:
                if isinstance(key, str):
                    setattr(t, key, value)
                else:
                    t.values[key] = value
    return edit


class Case(unittest.TestCase):
    def setUp(self):
        self.full, v.FULL = v.FULL, SHAPE
        self.addCleanup(setattr, v, "FULL", self.full)

    def expect(self, log, verdict, cls="none", reason=None):
        result, status, reasons = log.judge()
        self.assertIn(f" class={cls} verdict={verdict} ", result, reasons)
        self.assertEqual(status, {"PASS": 0, "FAIL": 1, "UNQUALIFIED": 2}[verdict])
        self.assertEqual(verdict == "PASS", not reasons)
        if reason:
            self.assertTrue(any(reason in r for r in reasons), reasons)
        return result


class Plan(Case):
    def test_plan_and_expected_values_equal_those_of_the_client(self):
        """`record.rs` has a test with the same number over the same trials."""
        crc, before, shape = 0, [0] * v.PLACES, (2, 3)
        for slot in range(v.slots(shape)):
            p = v.plan(SEED, shape, slot, slot + 1)
            e = v.expect_trial(before, p)
            head = (p.row, p.cut, p.cpu_o, p.cpu_s, p.cpu_m, 255 if p.move is None else p.move, e.present)
            crc, before = zlib.crc32(struct.pack(f"<7I{v.VALUES}I", *head, *e.values), crc), e.end
        self.assertEqual(crc, GOLDEN)

    def test_quotas(self):
        cuts = [[0] * 4 for _ in v.ROWS]
        for slot in range(CONTROL_SLOTS, CONTROL_SLOTS + v.UNIT_TRIALS):
            p = v.plan(SEED, SHAPE, slot, slot + 1)
            cuts[p.row][p.cut] += 1
        self.assertEqual(cuts, [[9, 5, 5, 1], [90, 50, 50, 10]])


class Pass(Case):
    def test_complete_boot(self):
        log = Log()
        result = self.expect(log, "PASS")
        self.assertIn("boots=1/1 cells=2/2 controls=ok", result)
        self.assertIn("not_implemented=Q3,overwrite,DDR,K2", result)
        self.assertEqual(sum(line.startswith("TQ CTL") for line in log.text), 12)
        self.assertEqual(log.text[-1], f"TQ BOOT boot=1 trials={v.slots(SHAPE)} boundary_last=ok verdict=PASS")

    def test_invalid_trial_is_repeated_under_a_new_number(self):
        self.expect(Log(invalid={1 + pick(lambda p: p.row == 1)}), "PASS")
        # One of the 20 of Q1 is more than one percent.
        log = Log(invalid={1 + pick(lambda p: p.row == 0)})
        self.expect(log, "UNQUALIFIED", reason="supervisor")
        self.assertIn("why=supervisor text=invalid_limit", log.text[-4])

    def test_other_subsets_fakes_and_sizes_never_pass(self):
        for old, new in (("run=bar2-keep ", "run=bar2-keep-fake "), ("run=bar2-keep ", "run=bar2-keep-pilot ")):
            log = Log()
            log.text[0] = log.text[0].replace(old, new)
            self.expect(log, "UNQUALIFIED", reason="never counts")
        v.FULL = (500, 200)
        self.expect(Log(), "UNQUALIFIED", reason="size 1/3")
        with contextlib.redirect_stdout(io.StringIO()) as out:
            for name in ("ddr-keep", "release", "first"):
                self.assertEqual(v.main([name, "."]), 2)
        self.assertEqual(out.getvalue().count("verdict=UNQUALIFIED text=not_implemented"), 3)

    def test_missing_log(self):
        with tempfile.TemporaryDirectory() as directory, contextlib.redirect_stdout(io.StringIO()) as out, \
                contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(v.main([v.SUBSET, directory]), 2)
        self.assertIn("verdict=UNQUALIFIED", out.getvalue())


class Controls(Case):
    def slots(self):
        """One slot of each control line and pass."""
        first = [line * SHAPE[1] for line in range(len(v.LINES))]
        return first + [s + CONTROL_SLOTS + v.UNIT_TRIALS for s in first]

    def stopped(self, slot, *edits):
        """The difference is missing: nothing is wrong on the link, but the control is lost."""
        log = Log(change(slot, *edits))
        self.expect(log, "UNQUALIFIED", reason="control")
        self.assertIn("why=control text=not_witnessed", log.text[-2])
        self.assertIn("witnessed=0 verdict=FAIL", "\n".join(log.text))

    def violated(self, slot, cls, *edits):
        log = Log(change(slot, *edits))
        self.expect(log, "FAIL", cls)
        self.assertIn("why=violation text=wrong_value", log.text[-2])
        self.assertIn(" row=K", next(line for line in log.text if line.startswith("TQ DIFF")))

    def test_an_expected_difference_is_missing(self):
        for slot in self.slots():
            p = v.plan(SEED, SHAPE, slot, slot + 1)
            store = p.stores[p.held]
            if p.control == "K1a":
                self.stopped(slot, (at("s", 1), v.CLEAN))
            elif p.control == "K1b":
                for i, value in enumerate(store.values):
                    self.stopped(slot, (at("pass1", store.place - 1 + i), value))

    def test_a_detector_that_drops_one_part_loses_the_control(self):
        whole = v.LOGGED_ONLY
        self.addCleanup(setattr, v, "LOGGED_ONLY", whole)
        for part, line in (("s", 2), ("pass1", 3)):
            v.LOGGED_ONLY = whole | {at(part, i) for i in range(dict(v.PARTS)[part])}
            log = Log()
            self.expect(log, "UNQUALIFIED", reason="control")
            self.assertEqual(len(log.trials), line * SHAPE[1] + 1)
        # Blind for one half only: the line of that half stops, or the one with both.
        for half, line in ((0, 3), (1, 4)):
            v.LOGGED_ONLY = whole | {at("pass1", i) for i in range(half, 30, 2)}
            self.assertEqual(len(Log().trials), line * SHAPE[1] + 1)

    def test_a_blind_class_loses_the_control(self):
        self.addCleanup(setattr, v, "history_class", v.history_class)
        v.history_class = lambda *_: "X"
        self.assertEqual(Log().judge()[1], 1)

    def test_an_extra_difference(self):
        for slot in self.slots():
            p = v.plan(SEED, SHAPE, slot, slot + 1)
            other = next(lane for lane in range(1, v.SEQ) if (lane - 1) // 2 != (p.stores[p.held].place - 1) // 2)
            self.violated(slot, "U", (at("late", other), 0x1234567))
            self.violated(slot, "X", (at("s", 1), 0))

    def test_a_lost_store_in_k0(self):
        for slot in (0, 1, 3, 4):
            p = v.plan(SEED, SHAPE, slot, slot + 1)
            memory, store = v.baseline(p.trial), p.stores[-1]
            for earlier in p.stores[:-1]:
                v.put(memory, earlier)
            first = at("s", 1) if store.place == 0 else at("pass1", store.place - 1)
            self.assertNotEqual(p.held, len(p.stores) - 1)
            self.violated(slot, "B", (first, memory[store.place]), (at("late", store.place), memory[store.place]))

    def test_the_difference_is_in_another_place(self):
        for slot in self.slots():
            p = v.plan(SEED, SHAPE, slot, slot + 1)
            if p.control != "K1b":
                continue
            store, e = p.stores[p.held], v.expect_trial([0] * v.PLACES, p)
            other = 1 + (store.place + 7) % 30
            self.violated(slot, "U",
                          *((at("pass1", store.place - 1 + i), value) for i, value in enumerate(store.values)),
                          (at("pass1", other - 1), e.values[at("pass1", other - 1)] ^ 1))

    def test_the_missing_store_was_never_made(self):
        for slot in self.slots():
            p = v.plan(SEED, SHAPE, slot, slot + 1)
            self.violated(slot, "U", (at("held"), p.stores[p.held].values[0] ^ 1))
            if p.control == "K1a":
                # H has read its store back, so losing it afterwards is worse than a late store.
                self.violated(slot, "X", (at("late"), v.DIRTY))

    def test_a_control_one_trial_short(self):
        log = Log()
        del log.records[1]
        self.expect(log, "UNQUALIFIED", reason="expected trial 2")


class Violations(Case):
    def missing_last_store(self, slot):
        """What S reads if O's last store never lands."""
        def edit(t):
            if t.slot == slot:
                memory, store = v.baseline(t.trial), t.p.stores[-1]
                for earlier in t.p.stores[:-1]:
                    v.put(memory, earlier)
                for place in range(store.place, store.place + len(store.values)):
                    if place == 0:
                        t.values[at("s")] = t.values[at("s", 1)] = memory[0]
                    else:
                        t.values[at("pass1", place - 1)] = memory[place]
                    t.values[at("late", place)] = memory[place]
                    if t.p.late20:
                        t.values[at("late20", place)] = memory[place]
        return edit

    def test_last_store_never_lands_is_class_b(self):
        for row in (0, 1):
            for cut in (v.BODY, v.LAST, v.CUT_CLEAN, v.CUT_DIRTY):
                slot = pick(lambda p: (p.row, p.cut, p.chain) == (row, cut, 0))
                log = Log(self.missing_last_store(slot))
                self.expect(log, "FAIL", "B")
                self.assertIn("class=B", "\n".join(log.text))
                self.assertIn("TQ STOP boot=1 trial=%d why=violation text=wrong_value" % (slot + 1), log.text)

    def test_only_dec_is_wrong(self):
        slot = pick(lambda p: p.cut == v.CUT_CLEAN)
        log = Log(change(slot, (at("s", 1), v.DIRTY)))
        self.expect(log, "FAIL", "B")
        row = v.ROWS[log.trials[-1].p.row]
        self.assertIn(f"TQ DIFF boot=1 trial={slot + 1} row={row} path=BAR2 arm=keep cut=CLEAN check=dec loc=OWNER "
                      "got=0x00000001 want=0x00000002 class=B", log.text)

    def test_confirmed_store_undone_is_class_x(self):
        slot = pick(lambda p: p.cut == v.LAST)
        self.expect(Log(change(slot, (at("s", 1), 0))), "FAIL", "X")
        slot = pick(lambda p: p.cut == v.CUT_CLEAN)
        store = v.plan(SEED, SHAPE, slot, slot + 1).stores[1]
        old = v.baseline(slot + 1)[store.place]
        self.expect(Log(change(slot, (at("pass1", store.place - 1), old))), "FAIL", "X")
        self.expect(Log(change(slot, (at("late", store.place), old))), "FAIL", "X")

    def test_owner_word_that_falls_back_after_dec_is_class_x(self):
        slot = pick(lambda p: p.cut == v.CUT_CLEAN)
        log = Log(change(slot, (at("late"), v.DIRTY)))
        self.expect(log, "FAIL", "X")
        self.assertIn("check=late loc=OWNER got=0x00000001 want=0x00000002 class=X", "\n".join(log.text))
        # DIRTY in both reads: CLEAN never landed.
        self.expect(Log(change(slot, (at("s", 1), v.DIRTY), (at("late"), v.DIRTY))), "FAIL", "B")

    def test_value_that_nobody_stored_is_class_u(self):
        slot = pick(lambda p: p.cut == v.LAST)
        self.expect(Log(change(slot, (at("late", 5), 0x55aa55aa))), "FAIL", "U")
        self.expect(Log(change(slot, (at("s", 1), v.CLEAN))), "FAIL", "U")

    def test_lock_was_free(self):
        slot = pick(lambda p: p.chain == 0)
        log = Log(change(slot, ("kind", v.LOCK), ("present", 0b111)))
        self.expect(log, "FAIL", "U")
        self.assertIn("check=lock loc=byte15 got=0x00000001 want=0x00000000 class=U", "\n".join(log.text))

    def test_every_graded_value_counts(self):
        slot = pick(lambda p: p.chain == 2 and p.row == 1)
        p = v.plan(SEED, SHAPE, slot, slot + 1)
        present = v.expect_trial([0] * v.PLACES, p).present
        for part, length in v.PARTS:
            for i in range(length):
                if present & v.BIT[part] and at(part, i) not in v.LOGGED_ONLY and part != "bad":
                    log = Log(change(slot, (at(part, i), 0x7f)))
                    self.assertEqual(log.judge()[1], 1, (part, i))

    def test_rp1_saw_a_wrong_block(self):
        slot = pick(lambda p: True)
        def edit(t):
            if t.slot == slot:
                t.present |= v.BIT["evid"]
                t.values[at("bad", 1)] = 1
                t.values[at("evid"):at("evid") + 9] = v.baseline(t.trial)[v.SEQ:]
                t.values[at("evid", 3)] ^= 1
        log = Log(edit)
        self.expect(log, "FAIL", "X")
        self.assertIn("check=bad loc=BAD", "\n".join(log.text))
        self.assertIn("check=evid loc=w2", "\n".join(log.text))
        # Without its evidence the count is a wrong value all the same.
        def bare(t):
            if t.slot == slot:
                t.values[at("bad", 1)] = 1
        self.expect(Log(bare), "FAIL", "X")

    def test_boundary_belongs_to_the_trial_before(self):
        slot = pick(lambda p: p.chain == 0) + 1
        log = Log()
        value = log.trials[slot].values[at("boundary", 2)]
        log = Log(change(slot, (at("boundary", 2), value ^ 1)))
        self.expect(log, "FAIL", "U")
        self.assertIn(f"TQ DIFF boot=1 trial={slot} ", "\n".join(log.text))
        # After a control and at the end of the boot it also counts.
        self.expect(Log(change(1, (at("boundary", 2), 9))), "FAIL", "U")
        self.expect(Log(change(v.slots(SHAPE), (at("boundary", 2), 9))), "FAIL", "U")

    def test_violation_only_in_the_text(self):
        for line in ("TQ DIFF boot=1 trial=30 row=Q1 path=BAR2 arm=keep cut=body check=late loc=L1.lo got=0x1 "
                     "want=0x2 class=B", "TQ DIFF boot=1 tri", "TQ STOP boot=1 trial=30 why=violation text=wrong_value"):
            for place in (1, 5, None):
                log = Log()
                log.text.insert(len(log.text) if place is None else place, line)
                self.assertEqual(log.judge()[1], 1, line)

    def test_violation_with_a_broken_log_stays_a_failure(self):
        slot = pick(lambda p: p.cut == v.LAST)
        make = lambda: Log(change(slot, (at("s", 1), 0)))
        def cut_text(log): log.text = log.text[:3]
        def cut_records(log): log.records = log.records[:5]
        def swap_records(log): log.records[3], log.records[4] = log.records[4], log.records[3]
        def repeat_record(log): log.records.insert(9, log.records[8])
        def no_head(log): del log.text[0]
        def extra_record(log): log.records.append(log.records[-1])
        def tail(log): log.records[-1] += b"TQ5S"
        for damage in (cut_text, cut_records, swap_records, repeat_record, no_head, extra_record, tail):
            log = make()
            damage(log)
            self.assertEqual(log.judge()[1], 1, damage.__name__)

    def test_control_does_not_hide_a_wrong_boundary(self):
        log = Log(change(2, (at("boundary", 4), 3)))
        self.expect(log, "FAIL", "U")


class Unexplained(Case):
    def test_stop(self):
        slot = pick(lambda p: True)
        log = Log(change(slot, ("kind", v.UNEXPLAINED)))
        self.expect(log, "UNQUALIFIED", "U", "unexplained")
        self.assertIn("why=unexplained", log.text[-4])

    def test_wrong_value_in_an_unexplained_trial_fails(self):
        slot = pick(lambda p: p.cut == v.LAST)
        self.expect(Log(change(slot, ("kind", v.UNEXPLAINED), (at("s", 1), 0))), "FAIL", "U")


class Harness(Case):
    """No wrong value, but the record does not show what the trial was meant to do."""

    def test_harness_values(self):
        slot = pick(lambda p: p.chain == 0 and p.row == 0)
        for edit, reason in (
            (("late", [999_999, 0]), "early"),
            (("cpus", [0] * 8), "CPUs"),
            (("ended", [0, v.M32, v.M32]), "wait status"),
            (("times", [3000, 0, 1000]), "order of owners"),
            (("contended", 0), "contend"),
            ((at("fence", 2), 0), "counted its reads"),
            ((at("bad"), 6), "counted its reads"),
        ):
            self.expect(Log(change(slot, edit)), "UNQUALIFIED", reason=reason)

    def test_missing_part(self):
        slot = pick(lambda p: True)
        for part in ("late", "s", "fence", "pass1", "boundary"):
            def edit(t):
                if t.slot == slot:
                    t.present &= ~v.BIT[part]
            self.expect(Log(edit), "UNQUALIFIED", reason="parts")


class Sequence(Case):
    def test_records_missing_repeated_swapped_cut_or_added(self):
        def drop(r): del r[100]
        def drop_last(r): del r[-1]
        def drop_first(r): del r[0]
        def repeat(r): r.insert(100, r[100])
        def swap(r): r[100], r[101] = r[101], r[100]
        def cut(r): r[-1] = r[-1][:-1]
        def add(r): r.append(r[-1])
        def garbage(r): r.append(b"x")
        def empty(r): r.clear()
        for damage in (drop, drop_last, drop_first, repeat, swap, cut, add, garbage, empty):
            log = Log()
            damage(log.records)
            self.assertEqual(log.judge()[1], 2, damage.__name__)

    def test_record_of_another_seed(self):
        log = Log()
        log.text[0] = log.text[0].replace(f"{SEED:016x}", f"{SEED + 1:016x}")
        self.expect(log, "UNQUALIFIED", reason="checksum")

    def test_every_bit_of_a_record_is_covered(self):
        """A damaged head, checksum or value never passes. Times and CPUs have their own checks."""
        whole = Log()
        for byte in (*range(20), *range(76, 80), *range(v.HEAD.size, len(whole.records[60]))):
            log = Log()
            changed = bytearray(log.records[60])
            changed[byte] ^= 1
            log.records[60] = bytes(changed)
            self.assertNotEqual(log.judge()[1], 0, byte)

    def test_text_damage(self):
        whole = Log().text
        for i in range(len(whole)):
            for damaged in (whole[:i] + whole[i + 1:], whole[:i + 1] + whole[i:],
                            whole[:i] + [whole[i][:-1]] + whole[i + 1:], whole[:i] + ["noise"] + whole[i:],
                            whole[:i] + whole[i:i + 2][::-1] + whole[i + 2:]):
                if damaged != whole:
                    log = Log.__new__(Log)
                    log.text, log.records = damaged, WHOLE.records
                    self.assertNotEqual(log.judge()[1], 0, damaged[i:i + 1])

    def test_supervisor_stop(self):
        log = Log()
        log.records = log.records[:50]
        log.text = log.text[:7] + ["TQ STOP boot=1 trial=51 why=supervisor text=no_heartbeat",
                                   "TQ BOOT boot=1 trials=50 boundary_last=none verdict=UNQUALIFIED"]
        self.expect(log, "UNQUALIFIED", reason="no end")


class CutOrder(unittest.TestCase):
    GOOD = """
0000000000001000 <takeover_cut_pair>:
    1000: d53be04c \tmrs\tx12, CNTVCT_EL0
    1004: f900012c \tstr\tx12, [x9]
    1008: f900016a \tstr\tx10, [x11]
    100c: d4000001 \tsvc\t#0x0
    1010: d65f03c0 \tret

0000000000001014 <takeover_cut_word>:
    1014: d53be04c \tmrs\tx12, CNTVCT_EL0
    1018: f900012c \tstr\tx12, [x9]
    101c: b900016a \tstr\tw10, [x11]
    1020: d4000001 \tsvc\t#0
    1024: d65f03c0 \tret

0000000000001028 <takeover_burst>:
    1028: 97ffd2d2 \tbl\t0x1040 <store>
    102c: d5033f9f \tdsb\tsy
    1030: 54fffec1 \tb.ne\t0x1028 <takeover_burst+0x0>
    1034: 36000268 \ttbz\tw8, #0x0, 0x103c <takeover_burst+0x14>
    1038: 14000013 \tb\t0x1000 <takeover_cut_pair>
    103c: 1400000b \tb\t0x1014 <takeover_cut_word>

0000000000001040 <store>:
    1040: b900016a \tstr\tw10, [x11]
    1044: 54000088 \tb.hi\t0x2000 <_RNvNtC4core9panicking5panic>
    1048: d65f03c0 \tret

0000000000002000 <_RNvNtC4core9panicking5panic>:
    2000: d4000001 \tsvc\t#0
"""

    def test_good(self):
        self.assertEqual(cut_order.problems(self.GOOD), [])

    def test_anything_between_store_and_call(self):
        for old, new in (("str\tw10, [x11]", "str\tx10, [x11]"),
                         ("str\tw10, [x11]\n", "str\tw10, [x11]\n    1020: d5033bbf \tdsb\tish\n"),
                         ("    1020: d4000001 \tsvc\t#0\n", ""),
                         ("<takeover_cut_word>:", "<other>:"),
                         ("dsb\tsy", "svc\t#0"),
                         ("str\tw10, [x11]\n    1044", "svc\t#0\n    1044"),
                         ("str\tw10, [x11]\n    1044", "blr\tx3\n    1044"),
                         ("<takeover_burst>:", "<other>:"),
                         ("0x1000 <takeover_cut_pair>", "0x1028 <takeover_burst+0x0>"),
                         ("str\tx12, [x9]\n    101c", "nop\n    101c")):
            self.assertIn(old, self.GOOD)
            self.assertNotEqual(cut_order.problems(self.GOOD.replace(old, new)), [], new)


WHOLE = Log()
GOLDEN = 418987803

if __name__ == "__main__":
    unittest.main()
