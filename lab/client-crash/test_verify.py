#!/usr/bin/env python3
"""Host tests of verify.py on synthetic text."""
import contextlib
import io
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from labverify import load  # noqa: E402

VERIFY = load(Path(__file__).with_name("verify.py"), "client_crash_verify")
UART0 = "PLAT_INIT ok=1 warm=0\nCRASH1 ready\n"
RUN = """CRASH_BEGIN kills=2000 seed=77 batch=4 max_life_us=3000 epoch=2
CRASH_KILLS kills=2000 loaded=1950 open=40 send=500 recv=400 block=160 call=900 handover_p50_us=90 handover_max_us=2100
CRASH_LINUX sent=400000 got=400052 missed=24 max_missed=4 blocks=100000 calls=24000
CRASH_RP1 received=400052 next=400000 repeats=52 max_repeat=4 clients=1990 calls=24700 open_blocks=3 faults=0 kind=0 expected=0 got=0
CRASH_REPLAY head=400056 old=400052
CRASH_CONTROL_CLIENT status=0
CRASH_CONTROL received=400096 next=400044 repeats=52 max_repeat=4 clients=1991 calls=24702 open_blocks=3 faults=1 kind=2 expected=400000 got=400004
CRASH_END
"""


def judge(console=RUN, uart0=UART0):
    with tempfile.TemporaryDirectory() as out:
        paths = [Path(out) / name for name in ("uart0", "console")]
        for path, body in zip(paths, (uart0, console)):
            path.write_text(body)
        with contextlib.redirect_stdout(io.StringIO()) as printed:
            code = VERIFY.main([str(path) for path in paths])
    return code, printed.getvalue()


class ClientCrash(unittest.TestCase):
    def changed(self, code, old, new, reason=""):
        self.assertIn(old, RUN)
        result, printed = judge(RUN.replace(old, new, 1))
        self.assertEqual(result, code, printed)
        self.assertIn(reason, printed)

    def test_pass(self):
        code, printed = judge()
        self.assertEqual(code, 0, printed)
        self.assertIn("result=PASS kills=2000", printed)
        # The control's successor may fail.
        error = "CRASH_REPLAY head=400056 old=400052\nCRASH_ERROR client x 2003: reply\n"
        self.changed(0, "CRASH_REPLAY head=400056 old=400052\n", error)
        self.assertEqual(judge(RUN.replace("\n", "\r\n"))[0], 0)

    def test_a_fault_or_a_wrong_count_fails(self):
        for old, new in [
            ("faults=0 kind=0", "faults=1 kind=3"),
            ("max_repeat=4 clients=1990", "max_repeat=5 clients=1990"),
            ("next=400000", "next=399996"),
            ("received=400052 next=400000", "received=400056 next=400000"),
            ("got=400052", "got=400048"),
            ("clients=1990", "clients=2002"),
            ("calls=24700", "calls=23999"),
            ("calls=24700", "calls=26001"),
            ("open_blocks=3 faults=0", "open_blocks=701 faults=0"),
            ("loaded=1950", "loaded=2001"),
            ("handover_p50_us=90", "handover_p50_us=2101"),
            ("kills=2000 loaded", "kills=1999 loaded"),
            ("BEGIN kills=2000", "BEGIN kills=2001"),
            ("open=40", "open=41"),
            ("epoch=2", "epoch=4"),
            ("batch=4", "batch=8"),
        ]:
            with self.subTest(new=new):
                self.changed(1, old, new)

    def test_the_control_must_be_caught(self):
        self.changed(1, "faults=1 kind=2 expected=400000 got=400004", "faults=0 kind=0 expected=0 got=0", "did not catch")
        self.changed(1, "old=400052", "old=400056")
        self.changed(1, "expected=400000", "expected=399996")
        self.changed(2, "kind=2", "kind=6")

    def test_a_run_without_the_case_is_undecided(self):
        for old, new in [("loaded=1950", "loaded=1799"), ("open=40 send=500", "open=521 send=19"),
                         ("handover_p50_us=90", "handover_p50_us=1001"), ("clients=1990", "clients=1949")]:
            with self.subTest(new=new):
                self.changed(2, old, new)
        short = RUN.replace("kills=2000", "kills=1999").replace("open=40", "open=39")
        self.assertEqual(judge(short)[0], 2)

    def test_counts_are_bounded_by_the_kills_that_can_cause_them(self):
        # 100 % of the replies missed, or one more than the 400 kills in a receive allow.
        self.changed(1, "missed=24", "missed=400052", "missed=400052")
        self.changed(1, "missed=24", "missed=1601", "missed=1601")
        self.changed(1, "max_missed=4", "max_missed=1601", "max_missed=1601")
        self.changed(0, "missed=24 max_missed=4", "missed=1600 max_missed=1600")
        # One more than the 500 kills in a send allow, with every sum intact.
        for repeats, code in [(2000, 0), (2001, 1)]:
            run = RUN.replace("got=400052", f"got={400000 + repeats}").replace(
                "received=400052 next=400000 repeats=52", f"received={400000 + repeats} next=400000 repeats={repeats}")
            result, printed = judge(run)
            self.assertEqual(result, code, printed)
        # A call without a block, a block without its call, and more calls left than kills in a call.
        self.changed(1, "blocks=100000", "blocks=98796", "for 98796 blocks")
        self.changed(1, "blocks=100000", "blocks=100244", "for 100244 blocks")
        for calls, code in [(24840, 0), (24841, 1)]:
            result, printed = judge(RUN.replace("calls=24000", "calls=23940").replace("calls=24700", f"calls={calls}"))
            self.assertEqual(result, code, printed)
        # A reply for a message that nobody sent.
        self.assertEqual(judge(RUN.replace("got=400052", "got=400056").replace("received=400052", "received=400056"))[0], 1)

    def test_a_negative_number_fails(self):
        self.changed(1, "open=40 send=500", "open=-100 send=640", "negative")
        for old in ["loaded=1950", "handover_p50_us=90", "missed=24", "max_missed=4", "repeats=52", "open_blocks=3"]:
            with self.subTest(old=old):
                self.changed(1, old, old.replace("=", "=-"), "negative")

    def test_a_run_that_exercised_nothing_does_not_pass(self):
        # No block and no call.
        idle = RUN.replace("blocks=100000 calls=24000", "blocks=0 calls=0").replace("calls=24700 open_blocks=3", "calls=0 open_blocks=0")
        self.assertEqual(judge(idle)[0], 1)
        # Blocks, but hardly a call: 487 are due for 1,950 loaded kills.
        for calls, code in [(487, 0), (486, 2)]:
            result, printed = judge(RUN.replace("blocks=100000 calls=24000", f"blocks=1950 calls={calls}").replace(
                "calls=24700 open_blocks=3", "calls=487 open_blocks=0"))
            self.assertEqual(result, code, printed)
        # No message, with and without clients on RP1.
        silent = RUN.replace("sent=400000 got=400052 missed=24", "sent=0 got=0 missed=0").replace(
            "received=400052 next=400000 repeats=52", "received=0 next=0 repeats=0").replace(
            "expected=400000 got=400004", "expected=0 got=4")
        self.assertEqual(judge(silent)[0], 1)
        self.assertEqual(judge(silent.replace("clients=1990", "clients=0"))[0], 2)
        # Messages, but too few of the replies were checked.
        for missed, code in [(200, 0), (201, 2)]:
            few = RUN.replace("sent=400000 got=400052 missed=24", f"sent=8000 got=8000 missed={missed}").replace(
                "received=400052 next=400000 repeats=52", "received=8000 next=8000 repeats=0").replace(
                "expected=400000 got=400004", "expected=8000 got=8004")
            result, printed = judge(few)
            self.assertEqual(result, code, printed)

    def test_lines_and_boots(self):
        for line in RUN.splitlines(keepends=True):
            with self.subTest(line=line):
                self.assertEqual(judge(RUN.replace(line, ""))[0], 1)
                self.assertEqual(judge(RUN.replace(line, line * 2))[0], 1)
        self.changed(1, "CRASH_KILLS", "CRASH_ERROR run 2000: client 7 ended by itself\nCRASH_KILLS", "CRASH_ERROR")
        self.changed(1, " max_repeat=4 clients=1990", " clients=1990", "lacks")
        for uart0 in ["", UART0 * 2, UART0.replace("ok=1", "ok=0")]:
            self.assertEqual(judge(uart0=uart0)[0], 1)


if __name__ == "__main__":
    unittest.main()
