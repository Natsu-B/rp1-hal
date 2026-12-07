#!/usr/bin/env python3
"""Host tests of the Gate C verifier (lab/pio-irq-parity/verify.py) on an invented capture."""

import contextlib
import io
from pathlib import Path
import re
import unittest

import labverify

verify = labverify.load(Path(__file__).parent / "pio-irq-parity" / "verify.py", "pio_irq_verify")


def capture():
    rows = ["PIO_C_BOOT warm=0", "PIO_C_READY core=1 clk_hz=200000000 divider=200:0 quantization_us=1"]
    for run, base in ((1, 21_000_000), (2, (1 << 32) - 2_000_000)):
        def w(us):
            return us % (1 << 32)

        for line, bit in enumerate(verify.LINES):
            start = base + 14_000 * line
            rows.append(f"PIO_C_FORCE run={run} line={line} start={w(start)} isr={w(start + 5)} clear={w(start + 7)} "
                        f"pre0=0x0 pre1=0x0 p0={bit:#x} p1={bit:#x} quiet0=0x0 quiet1=0x0 status=0x100 entries=1 cross=0")
            for sm in range(4):
                for direction in ("rx", "tx"):
                    s = base + 100_000 + 10_000 * (8 * line + 2 * sm + (direction == "tx"))
                    rows.append(
                        f"PIO_C_FIFO run={run} sm={sm} line={line} dir={direction} n=1000 entries=1000 min=0 max=2 "
                        f"lo={w(s + 1119)} hi={w(s + 1120)} isr={w(s + 1120)} timeouts=100 tmin=1009 tmax=1011 "
                        f"start={w(s)} deadline={w(s + 1000)} finish={w(s + 1010)} result=Ok(()) fault=[0, 0, 0, 0, 0, 0]")
        rows.append(f"PIO_C_END run={run} pass=1 start={w(base)} end={w(base + 4_000_000)} masks=0x0 parked=1 "
                    "error=None stack_free=2384")
        rows.append(f"PIO_C_STACK run={run} core=0 free=2008")
    return "\n".join(rows) + "\n"


def drop(prefix):
    def mutate(text):
        lines = text.splitlines(keepends=True)
        index = next(i for i, line in enumerate(lines) if line.startswith(prefix))
        return "".join(lines[:index] + lines[index + 1:])
    return mutate


def replace(old, new):
    def mutate(text):
        assert old in text, old
        return text.replace(old, new, 1)
    return mutate


FIRST_FIFO = "PIO_C_FIFO run=1 sm=0 line=0 dir=rx n=1000 entries=1000 min=0 max=2 "
# Each mutation breaks one kind of check; REJECTED_BY names the message it must cause.
MUTATIONS = {
    "END pass": replace("pass=1 start=21000000", "pass=0 start=21000000"),
    "END masks": replace("masks=0x0", "masks=0x1"),
    "END duration": replace("end=25000000", "end=51000001"),
    "no stack headroom": replace("run=1 core=0 free=2008", "run=1 core=0 free=0"),
    "missing peer STACK": drop("PIO_C_STACK run=2"),
    "missing FORCE": drop("PIO_C_FORCE run=1 line=1"),
    "FORCE pending before": replace("pre0=0x0", "pre0=0x40000"),
    "FORCE wrong line": replace("p0=0x40000 p1=0x40000", "p0=0x80000 p1=0x80000"),
    "FORCE still pending": replace("quiet1=0x0", "quiet1=0x40000"),
    "FORCE two entries": replace("entries=1 cross=0", "entries=2 cross=0"),
    "FORCE cross-core entry": replace("entries=1 cross=0", "entries=1 cross=1"),
    "FORCE status": replace("status=0x100", "status=0x0"),
    "FORCE latency": replace("isr=21000005", "isr=21001001"),
    "missing FIFO": drop("PIO_C_FIFO run=2 sm=3 line=1 dir=tx"),
    "FIFO result": replace("result=Ok(())", "result=Err(Timeout)"),
    "FIFO trials": replace(FIRST_FIFO, FIRST_FIFO.replace("entries=1000", "entries=999")),
    "FIFO wake latency": replace(FIRST_FIFO, FIRST_FIFO.replace("max=2", "max=51")),
    "FIFO max endpoints": replace(FIRST_FIFO, FIRST_FIFO.replace("max=2", "max=3")),
    "FIFO timeouts": replace("timeouts=100", "timeouts=99"),
    "FIFO timeout length": replace("tmin=1009", "tmin=999"),
    "FIFO deadline": replace("deadline=21101000", "deadline=21101001"),
    "FIFO tmax endpoints": replace("finish=21101010", "finish=21101011"),
    "duplicate row": lambda text: text + "PIO_C_STACK run=1 core=0 free=2008\n",
    "extra row": lambda text: text + "PIO_C_STACK run=3 core=0 free=2008\n",
}
REJECTED_BY = {
    "END pass": "END pass or parked",
    "END masks": "END masks",
    "END duration": "END duration",
    "no stack headroom": "stack headroom",
    "missing peer STACK": "(2, 'STACK', 0)",
    "missing FORCE": "(1, 'FORCE', 1)",
    "FORCE pending before": "FORCE line pending before",
    "FORCE wrong line": "FORCE pending bit",
    "FORCE still pending": "FORCE line pending after",
    "FORCE two entries": "FORCE handler entries",
    "FORCE cross-core entry": "FORCE handler entries",
    "FORCE status": "FORCE status",
    "FORCE latency": "FORCE latency",
    "missing FIFO": "(2, 'FIFO', 3, 1, 'tx')",
    "FIFO result": "FIFO result",
    "FIFO trials": "FIFO trial count",
    "FIFO wake latency": "FIFO wake latency",
    "FIFO max endpoints": "FIFO max differs",
    "FIFO timeouts": "FIFO timeout count",
    "FIFO timeout length": "FIFO timeout length",
    "FIFO deadline": "FIFO deadline",
    "FIFO tmax endpoints": "FIFO tmax differs",
    "duplicate row": "duplicate row",
    "extra row": "unexpected rows",
}


def run(text):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        verify.verify(text)
    return out.getvalue()


class GateC(unittest.TestCase):
    def test_accepts_the_fixture(self):
        self.assertEqual(run(capture()), "PIO_C_VERIFY runs=2 force=4 transfers=32000 timeouts=3200\n")

    def test_rejects_each_kind_of_bad_capture(self):
        self.assertEqual(set(MUTATIONS), set(REJECTED_BY))
        good = capture()
        for name, mutate in MUTATIONS.items():
            with self.subTest(name):
                bad = mutate(good)
                self.assertNotEqual(bad, good)
                with self.assertRaisesRegex((AssertionError, KeyError), re.escape(REJECTED_BY[name])):
                    run(bad)


if __name__ == "__main__":
    unittest.main()
