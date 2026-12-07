#!/usr/bin/env python3
"""Host tests of the Gate A verifier (lab/pio-parity/verify.py) on an invented UART0 capture."""

import contextlib
import io
from pathlib import Path
import tempfile
import unittest

import labverify

verify = labverify.load(Path(__file__).parent / "pio-parity" / "verify.py", "pio_gate_a_verify")
READY = "PIO_READY core=1 pads_ie_od_oeoff=[true, true, true, true] clk_hz=200000000 clkdiv=1.0"


def capture(tx_status=0x0055):
    rows = ["boot noise", READY]
    for run in (1, 2):
        uppers = []
        for i in range(100):
            release = 1_000_000 * run + 100 * i
            upper = 3 + i % 5
            uppers.append(upper)
            # Odd trials see the quiet TX status bits, even trials none.
            dreq = tx_status if i % 2 else 0
            rows.append(f"PIO_TRIAL run={run} i={i} seen=1 pc=3 rx=21 push=1 pop=1 empty=1 irq=0 "
                        f"dreq={dreq:#x} reset_dreq={tx_status:#x} release={release} done={release + upper - 1} "
                        f"upper={upper}")
        rows.append(f"PIO_END run={run} pass=1 trials=100 restored=1 start={1_000_000 * run} "
                    f"end={1_000_000 * run + 20_000} stack_free=512 reset_upper_min={min(uppers)} "
                    f"reset_upper_max={max(uppers)}")
        rows.append(f"PIO_STACK core=0 run={run} free=1024")
    return "\r\n".join(rows) + "\r\n"


def run(text, legacy=False):
    with tempfile.TemporaryDirectory() as d:
        path = Path(d, "uart0.log")
        path.write_bytes(b"\0" + text.encode())
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            verify.verify(path, legacy)
        return out.getvalue()


def replace(old, new):
    def mutate(text):
        assert old in text, old
        return text.replace(old, new, 1)
    return mutate


def drop(prefix):
    def mutate(text):
        lines = text.splitlines(keepends=True)
        index = next(n for n, line in enumerate(lines) if line.startswith(prefix))
        return "".join(lines[:index] + lines[index + 1:])
    return mutate


TRIAL = "PIO_TRIAL run=1 i=1 seen=1 pc=3 rx=21 push=1 pop=1 empty=1 irq=0 "
# Each mutation breaks one kind of check; REJECTED_BY names the message it must cause.
MUTATIONS = {
    "pad readback": replace("[true, true, true, true]", "[true, false, true, true]"),
    "missing trial": drop("PIO_TRIAL run=2 i=99 "),
    "missing stack row": drop("PIO_STACK core=0 run=2"),
    "marker order": lambda t: replace("PIO_STACK core=0 run=1 free=1024\r\n", "")(t).replace(
        "PIO_END run=1", "PIO_STACK core=0 run=1 free=1024\r\nPIO_END run=1", 1),
    "trial not seen": replace(TRIAL, TRIAL.replace("seen=1", "seen=0")),
    "trial out of sequence": replace(TRIAL, TRIAL.replace("i=1", "i=2")),
    "wrong RX word": replace(TRIAL, TRIAL.replace("rx=21", "rx=20")),
    "an IRQ flag": replace(TRIAL, TRIAL.replace("irq=0", "irq=1")),
    "missing DREQ field": replace(TRIAL + "dreq=0x55 ", TRIAL),
    "DREQ enabled": replace(TRIAL + "dreq=0x55", TRIAL + "dreq=0x8055"),
    "RX DREQ status": replace(TRIAL + "dreq=0x55", TRIAL + "dreq=0x155"),
    "reset DREQ out of range": replace(TRIAL + "dreq=0x55 reset_dreq=0x55", TRIAL + "dreq=0x55 reset_dreq=0x10000"),
    "reset slower than 1 ms": replace("release=1000100 done=1000103 upper=4", "release=1000100 done=1001100 upper=1001"),
    "upper differs from its endpoints": replace("release=1000100 done=1000103 upper=4",
                                                "release=1000100 done=1000103 upper=5"),
    "END pass": replace("PIO_END run=1 pass=1", "PIO_END run=1 pass=0"),
    "END not restored": replace("restored=1", "restored=0"),
    "END duration": replace("end=1020000", "end=31000001"),
    "END summary": replace("reset_upper_max=7", "reset_upper_max=8"),
    "stack headroom": replace("PIO_STACK core=0 run=1 free=1024", "PIO_STACK core=0 run=1 free=0"),
}
REJECTED_BY = {
    "pad readback": "proc1 readiness or pad readback failed",
    "missing trial": "expected two 100-trial cohorts",
    "missing stack row": "expected two 100-trial cohorts",
    "marker order": "run 1: marker order",
    "trial not seen": "trial rejected at line 4",
    "trial out of sequence": "trial rejected at line 4",
    "wrong RX word": "trial rejected at line 4",
    "an IRQ flag": "trial rejected at line 4",
    "missing DREQ field": "invalid dreq at line 4",
    "DREQ enabled": "DREQ enabled in dreq at line 4",
    "RX DREQ status": "RX status set in dreq at line 4",
    "reset DREQ out of range": "invalid reset_dreq at line 4",
    "reset slower than 1 ms": "reset bound failed at line 4",
    "upper differs from its endpoints": "reset bound failed at line 4",
    "END pass": "run rejected at line 103",
    "END not restored": "run rejected at line 103",
    "END duration": "run rejected at line 103",
    "END summary": "run rejected at line 103",
    "stack headroom": "run rejected at line 103",
}


class GateA(unittest.TestCase):
    def test_accepts_the_fixture(self):
        out = run(capture())
        self.assertIn("PIO_A_PASS run=1 rows=100 elapsed_us=20000 reset_upper_min_us=3 reset_upper_max_us=7 "
                      "tx_status=0x0,0x55 reset_tx_status=0x55", out)
        self.assertIn("PIO_A_PASS run=2 ", out)

    def test_legacy_verdict(self):
        # The archived probe passed a cohort only when every quiet TX status was clear.
        with self.assertRaisesRegex(SystemExit, "run rejected"):
            run(capture(), legacy=True)
        out = run(capture(tx_status=0), legacy=True)
        self.assertIn("PIO_A_PASS run=2 ", out)
        with self.assertRaisesRegex(SystemExit, "legacy capture has 200 trials"):
            run(capture().replace(" reset_dreq=0x55", ""), legacy=True)

    def test_rejects_each_kind_of_bad_capture(self):
        self.assertEqual(set(MUTATIONS), set(REJECTED_BY))
        good = capture()
        for name, mutate in MUTATIONS.items():
            with self.subTest(name):
                bad = mutate(good)
                self.assertNotEqual(bad, good)
                with self.assertRaisesRegex(SystemExit, REJECTED_BY[name].replace("[", r"\[")):
                    run(bad)


if __name__ == "__main__":
    unittest.main()
