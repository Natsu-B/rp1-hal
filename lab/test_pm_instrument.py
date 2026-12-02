#!/usr/bin/env python3
"""P-M score and capture-format regression tests."""

from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent / "pm-instrument"))
import verify


def uart_lines():
    for core in (0, 1):
        yield f"PM_COUNTER core={core} hz=200000000 syst_calib=0x1387 dwt_ctrl=0x4f000000 ticks=1000 lo=199977 hi=200033 edge0=23 edge1=33 stamps=256 stamp_min=3 stamp_max=4"
        yield f"PM_ALARM_CHECK core={core} alarm={core} past=100 cancelled=100"
        for row in ("idle", "loaded"):
            yield f"PM_M0 core={core} alarm={core} row={row} n=100000 entries=100000 elapsed_us=100000004 missed=0 bad=0 invalid=0 old_max=0 old_span=1 span=100 edge=56 lo_min=3 lo_max=18 hi_min=21 hi_max=63"
        for case, priority in (("idle", 2), ("prio0", 0), ("prio1", 1), ("prio2", 2), ("primask", 2)):
            held = 0 if case == "idle" else 32
            delay = 31 if case == "idle" else 2289
            yield f"PM_TICK core={core} row={case} n=32 held={held} reload=3999999 shpr=0x40 ipr={priority << 5:#x} expected={priority << 5:#x} min={delay} max={delay+10} int_min=19999 int_max=20012 irq53=0 irq57=0 active57=0 pending57=0"
    for seq in range(32):
        yield f"PM_IRQ57 seq={seq} ipr=0xc0 off=37 on={56 + seq} pend_off=0 pend_on=1 taken_off=1 taken_on=1 tick_off=0 tick_on=1 live=0"
    yield "PM_READY core=1"
    yield "PM_END core=1 pulse_errors=0"


def rtt_lines():
    yield "PM_RTT_START generation=14 run=12340000"
    for index, load in enumerate(("idle", "loaded")):
        for seq in range(5000):
            value = 0x12340000 + index * 5000 + seq
            yield f"PM_RTT row={load} seq={seq} tx={value:08x} rx={value:08x} ns={2_000_000 + seq} woken=1"
        yield f"PM_RTT_ROW row={load} elapsed_ms=10100 load={10000 * index} missed=0"


def shell(command, output, rc=0):
    # The real capture helper sends a split tag so the echoed line cannot signal completion.
    return (f"\x1b[?2004hroot@cm5:~# {command}; echo END_''a8a4333a rc=$?\r\n"
            f"\x1b[?2004l\r{output.replace(chr(10), chr(13) + chr(10))}\r\n"
            f"END_a8a4333a rc={rc}\r\n\x1b[?2004hroot@cm5:~# ").encode()


def write_fixture(folder):
    continuous = folder / "continuous"
    continuous.mkdir(parents=True)
    (continuous / "events.jsonl").write_text(
        '{"utc": "2026-12-02T05:57:15.261218+00:00", "mono": 752074.24, "kind": "console_sendraw", "bytes": 33}\n'
        '{"utc": "2026-12-02T05:57:19.985536+00:00", "mono": 752078.96, "kind": "capture_stop", "errors": []}\n'
    )
    (continuous / "uart0.raw").write_bytes(("\x00" + "\r\n".join(uart_lines()) + "\r\n").encode())
    (folder / "rtt.txt").write_text("\n".join(rtt_lines()) + "\n")
    (folder / "start.raw").write_bytes(shell("pm-rtt start", "PM_START generation=14"))
    (folder / "measure.raw").write_bytes(shell(
        "pm-rtt measure rtt.txt",
        "PM_RTT_CONSOLE row=idle exact_wakes=1\nPM_RTT_CONSOLE row=loaded exact_wakes=1\nPM_RTT_END generation=14",
    ))


class Verify(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name)
        write_fixture(self.path)

    def run_verifier(self):
        output = StringIO()
        with redirect_stdout(output):
            verify.verify(self.path)
        return output.getvalue()

    def reject_edit(self, file, original, edited, message):
        path = self.path / file
        initial = path.read_bytes()
        self.assertIn(original, initial)
        path.write_bytes(initial.replace(original, edited, 1))
        self.addCleanup(path.write_bytes, initial)
        with self.assertRaisesRegex(verify.Invalid, message):
            self.run_verifier()

    def test_complete_capture(self):
        report = self.run_verifier()
        self.assertIn("m0_v7 n=500000", report)
        self.assertIn("observed_m_cyc=2299 observed_m_prime_cyc=2299", report)
        self.assertIn("extra_min_cyc=19 extra_p50_cyc=34 extra_p99_cyc=50", report)
        self.assertIn("p50_ns=2002499 p99_ns=2004949 max_ns=2004999", report)

    def test_missing_observer_stop(self):
        self.reject_edit("continuous/events.jsonl", b"capture_stop", b"capture_abort", "stop cleanly")

    def test_console_echo_is_not_completion(self):
        self.reject_edit("measure.raw", b"\nEND_a8a4333a rc=0", b"\n", "incomplete")

    def test_console_nonzero_rc(self):
        self.reject_edit("measure.raw", b"END_a8a4333a rc=0", b"END_a8a4333a rc=7", "failed")

    def test_fault_before_complete_records(self):
        self.reject_edit("continuous/uart0.raw", b"\x00", b"HardFault\n", "reports a fault")

    def test_dwt_not_verified(self):
        self.reject_edit("continuous/uart0.raw", b"dwt_ctrl=0x4f000000", b"dwt_ctrl=0x0", "counter inventory")

    def test_m0_cycle_upper_bound(self):
        self.reject_edit("continuous/uart0.raw", b"hi_max=63", b"hi_max=10001", "M0 limits")

    def test_m0_duplicate(self):
        self.reject_edit("continuous/uart0.raw", b"entries=100000", b"entries=100001", "M0 integrity")

    def test_tick_holdoff(self):
        self.reject_edit("continuous/uart0.raw", b"held=32", b"held=31", "SysTick integrity")

    def test_tick_hypothesis_not_a_gate(self):
        path = self.path / "continuous/uart0.raw"
        path.write_bytes(path.read_bytes().replace(b"max=2299", b"max=200001", 1))
        self.assertIn("observed_m_cyc=200001", self.run_verifier())

    def test_irq57_pending_control(self):
        self.reject_edit("continuous/uart0.raw", b"pend_on=1", b"pend_on=0", "IRQ57 pair 0")

    def test_irq57_real_collision(self):
        self.reject_edit("continuous/uart0.raw", b"live=0", b"live=1", "IRQ57 pair 0")

    def test_no_rtt_wake(self):
        self.reject_edit("rtt.txt", b"woken=1", b"woken=0", "idle sample 0")

    def test_multiple_rtt_wakes(self):
        self.reject_edit("rtt.txt", b"woken=1", b"woken=2", "idle sample 0")

    def test_duplicate_rtt_reply(self):
        self.reject_edit("rtt.txt", b"seq=1 tx=12340001 rx=12340001",
                         b"seq=1 tx=12340001 rx=12340000", "idle sample 1")

    def test_load_missing(self):
        self.reject_edit("rtt.txt", b"load=10000", b"load=0", "loaded load")

    def test_generation_changed(self):
        self.reject_edit("measure.raw", b"generation=14", b"generation=15", "generation changed")


if __name__ == "__main__":
    unittest.main()
