#!/usr/bin/env python3
"""Host tests of the ring-lap verifier and the re-read order check, on made-up outputs: the
image has not run on hardware yet. The capture comes from `test_verify_first_runs.py`."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent))
import labverify  # noqa: E402

first = labverify.load(HERE.parent / "test_verify_first_runs.py", "first_runs")
order = labverify.load(HERE / "reread_order.py", "reread_order")
VERIFY = HERE / "verify.py"
BUNDLE = "0123456789abcdef"
BEFORE = "RING_LAP_STATUS phase=before shm=NotEnabled pcie=Up scmi=Serving(requests=56) proc0=Running proc1=Running\n"
AFTER = "RING_LAP_STATUS phase=after shm=Ready pcie=Up scmi=Serving(requests=56) proc0=Running proc1=Running\n"


def output(reader="ring-lap", seconds=60, max_pause_us=32, messages=400_000, lost_events=90_000, lost1=60_000,
           lost=700_000, corrupt=0, backwards=0, unaccounted=0, errors=0, span=None, accounted=None, result=None, after=AFTER):
    span = messages + lost if span is None else span
    accounted = messages + lost if accounted is None else accounted
    if result is None:
        ok = corrupt == backwards == unaccounted == errors == 0 and accounted == span
        result = "PASS" if ok else "FAIL"
    pops = messages + lost_events + corrupt + 5
    return (f"timeout 90s '/guest/{reader}' {seconds}; echo {reader} exit=$?\n" + BEFORE
            + "RING_LAP_READY generation=2\n"
            f"RING_LAP reader={reader} seconds={seconds} max_pause_us={max_pause_us} pops={pops} messages={messages} empty=5 "
            f"lost_events={lost_events} lost1={lost1} lost={lost} corrupt={corrupt} backwards={backwards} "
            f"unaccounted={unaccounted} errors={errors} first_seq=12 last_seq={12 + span - 1} writer_span={span} "
            f"accounted={accounted} result={result}\n" + after)


def run(log, bundle=BUNDLE):
    result = subprocess.run([sys.executable, str(VERIFY), str(log), "--bundle", bundle],
                            capture_output=True, text=True, timeout=60)
    return result.returncode, result.stdout + result.stderr


class Verdict(unittest.TestCase):
    def verdict(self, lap, control=None, uart0=first.PLAT, booted=BUNDLE):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)
            first.capture(log, first.PREVIOUS, uart0, bundle=booted)
            (log / "lap.txt").write_text(lap)
            if control is not None:
                (log / "control.txt").write_text(control)
            return run(log)

    def passes(self, lap, **kw):
        code, out = self.verdict(lap, **kw)
        self.assertEqual(code, 0, out)
        self.assertIn(f"RING_LAP_VERDICT result=PASS bundle={BUNDLE} ", out)
        return out

    def fails(self, lap, reason, **kw):
        code, out = self.verdict(lap, **kw)
        self.assertEqual(code, 1, out)
        self.assertIn("RING_LAP_VERDICT result=FAIL", out)
        self.assertIn(reason, out)
        return out

    def test_a_lapped_reader_with_whole_messages_passes(self):
        out = self.passes(output())
        self.assertNotIn("RING_LAP_CONTROL", out)
        out = self.passes(output(max_pause_us=48), control=output("ring-lap-control", max_pause_us=24))
        self.assertIn(" seconds=60 max_pause_us=48\n", out)
        self.assertIn("RING_LAP_CONTROL result=NOT_REPRODUCED ", out)
        self.assertIn(" seconds=60 max_pause_us=24", out)

    def test_any_corrupt_message_fails(self):
        self.fails(output(corrupt=1), "corrupt=1")
        self.fails(output(backwards=1), "backwards=1")
        self.fails(output(unaccounted=2), "unaccounted=2")
        self.fails(output(errors=1), "errors=1")
        self.fails(output(accounted=1_099_999), "1099999 messages and losses for a writer span of 1100000")

    def test_the_race_must_be_exercised(self):
        self.fails(output(seconds=59), "ran 59 s")
        self.fails(output(messages=59_999), "59999 whole messages")
        self.fails(output(lost1=99), "99 Lost(1) results")
        self.fails(output(lost_events=59_999), "59999 Lost results, want at least 60000")
        self.fails(output(messages=400_000, lost=100_000), "0.200 of the writer span lost, want at least 0.25")
        self.passes(output(messages=300_000, lost=100_000))
        # Losses outside the span (before the first or after the last whole message) do not count.
        self.fails(output(lost=700_000, span=500_000, accounted=500_000), "0.200 of the writer span lost")

    def test_the_reader_and_the_image(self):
        self.fails(output(reader="ring-lap-control"), "reader ring-lap-control, expected ring-lap")
        self.fails(output(after=AFTER.replace("proc1=Running", "proc1=Stopped")), "cores Running Stopped")
        self.fails(output(), "fault marker", uart0=first.PLAT + "panicked\n")
        self.fails(output(), "only the PLAT_INIT", uart0=first.PLAT + "proc0 tick 1\n")
        self.fails(output(), "expected 0123456789abcdef", booted="fedcba9876543210")
        self.fails(output().replace("RING_LAP_READY", "NOT_READY"), "expected one RING_LAP_READY line, found 0")

    def test_control_is_reported_and_never_passes_the_run(self):
        out = self.passes(output(), control=output("ring-lap-control", corrupt=3))
        self.assertIn("RING_LAP_CONTROL result=REPRODUCED ", out)
        self.assertIn(" corrupt=3 ", out)
        out = self.passes(output(), control=output("ring-lap-control"))
        self.assertIn("RING_LAP_CONTROL result=NOT_REPRODUCED ", out)
        out = self.passes(output(), control=output("ring-lap-control", lost1=5))
        self.assertIn("RING_LAP_CONTROL result=NOT_EXERCISED reason=control.txt: 5 Lost(1) results", out)
        out = self.passes(output(), control=output("ring-lap-control", seconds=30))
        self.assertIn("RING_LAP_CONTROL result=NOT_EXERCISED reason=control.txt: ran 30 s", out)

    def test_an_unsound_control_capture_is_invalid(self):
        def control(text, reason):
            out = self.passes(output(), control=text)
            self.assertIn(f"RING_LAP_CONTROL result=INVALID reason={reason}", out)

        control(output("ring-lap"), "control.txt: reader ring-lap, expected ring-lap-control")
        control(output("ring-lap-control", unaccounted=1), "control.txt: unaccounted=1")
        control(output("ring-lap-control", backwards=2), "control.txt: backwards=2")
        control(output("ring-lap-control", errors=1), "control.txt: errors=1")
        control(output("ring-lap-control", accounted=7, result="PASS"),
                "control.txt: 7 messages and losses for a writer span of 1100000")
        control(output("ring-lap-control").replace("messages=400000", "messages=4e5"), "invalid literal")
        control(output("ring-lap-control").replace("lost1=", "lostone="), "'lost1'")
        control(output("ring-lap-control").replace(BEFORE, ""), "control.txt: expected one RING_LAP_STATUS phase=before line")
        # A short run with these failures is invalid, not merely "not exercised".
        control(output("ring-lap-control", unaccounted=1, seconds=30), "control.txt: unaccounted=1")

    def test_a_failing_fixed_reader_fails_whatever_the_control_shows(self):
        out = self.fails(output(corrupt=1), "corrupt=1", control=output("ring-lap-control", corrupt=1))
        self.assertIn("RING_LAP_CONTROL result=REPRODUCED", out)


def objdump(*lines):
    return "".join(f"  {0x1000 + 4 * i:x}:      \t{line}\n" for i, line in enumerate(lines))


COPY_END = ("cmp\tx12, #0xf8", "b.lo\t0x1000 <main+0x10>")
FIXED = ("dsb\tsy", "ldr\tw3, [x9, #0x84]", "dsb\tsy", "ldr\tw2, [x9, #0x80]", "cmp\tw2, w8", "b.ne\t0x3000",
         "cmp\tw3, #0x100", "b.ne\t0x3000")
BEFORE_FIX = ("dsb\tsy", "ldr\tw2, [x9, #0x80]", "ldr\tw3, [x9, #0x84]", "cmp\tw2, w8", "b.ne\t0x3000",
              "cmp\tw3, #0x100", "b.ne\t0x3000")


class RereadOrder(unittest.TestCase):
    def count(self, *lines):
        return order.count(order.instructions(objdump(*lines)), 256)

    def test_fixed_order(self):
        self.assertEqual(self.count(*COPY_END, *FIXED), (1, 0))

    def test_order_before_the_fix(self):
        self.assertEqual(self.count(*COPY_END, *BEFORE_FIX), (0, 1))
        # Offset 0 has no immediate.
        self.assertEqual(self.count(*COPY_END, "dsb\tsy", "ldr\tw2, [x9]", "ldr\tw3, [x9, #0x4]",
                                    "cmp\tw3, #0x100", "nop", "nop"), (0, 1))

    def test_the_length_compare_must_use_the_loaded_register(self):
        self.assertEqual(self.count(*COPY_END, *(x.replace("cmp\tw3, #0x100", "cmp\tw5, #0x100") for x in FIXED)),
                         (0, 0))
        self.assertEqual(self.count(*COPY_END, *(x.replace("cmp\tw3, #0x100", "cmp\tw2, #0x100")
                                                 for x in BEFORE_FIX)), (0, 0))

    def test_only_at_the_exit_of_a_copy_loop(self):
        # No branch before the barrier, or a forward one.
        self.assertEqual(self.count("nop", *FIXED), (0, 0))
        self.assertEqual(self.count("b.lo\t0x9000", *BEFORE_FIX), (0, 0))

    def test_other_loads_do_not_count(self):
        # Another length, another base register, or no barrier before the loads.
        self.assertEqual(self.count(*COPY_END, *(x.replace("#0x100", "#0x40") for x in FIXED)), (0, 0))
        self.assertEqual(self.count(*COPY_END, *(x.replace("[x9, #0x80]", "[x8, #0x80]") for x in FIXED)), (0, 0))
        self.assertEqual(self.count(*COPY_END, *BEFORE_FIX[1:]), (0, 0))

    def test_objdump_lines(self):
        text = ("/path/ring-lap:\tfile format elf64-littleaarch64\n\n"
                "  225850:      \tb.lo\t0x225840 <main+0x2234>\n  225854:      \tdsb\tsy\n")
        self.assertEqual(order.instructions(text), [(0x225850, "b.lo 0x225840 <main+0x2234>"), (0x225854, "dsb sy")])


if __name__ == "__main__":
    unittest.main()
