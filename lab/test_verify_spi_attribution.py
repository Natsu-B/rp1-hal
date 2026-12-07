#!/usr/bin/env python3
"""Host tests of lab/verify-spi-attribution.py on an invented SPI instance 3 boot."""

import contextlib
import io
from pathlib import Path
import re
import unittest

import labverify

verify = labverify.load(Path(__file__).parent / "verify-spi-attribution.py")
INSTANCE, SPI_IRQ = 3, 22
# One trial of each rate is stamped: busy 2 us, idle 4 us and returned 10 us after start; one
# IRQ57 ISR from 3 to 9 us credits 6 us of the 9 us upper bound, so the sample passes.
SAMPLE_TRIAL = 5


def phase_rows(phase):
    rows = [f"ATTR_BEGIN instance={INSTANCE} phase={phase}"]
    priorities = {53: 0, 57: 1, 26: 4, 27: 4, SPI_IRQ: 4}
    rows += [f"ATTR_IRQ irq={irq} priority={p} enabled={0 if irq == 27 else 1}" for irq, p in priorities.items()]
    for hz in verify.RATES:
        start = 1_000 + hz // 1000
        rows += [
            f"ATTR_SAMPLE hz={hz} trial={SAMPLE_TRIAL} start={start} busy={start + 2} idle={start + 4} "
            f"returned={start + 10} upper=9 credit=6 overflow=0 pass=1",
            f"ATTR_ISR hz={hz} trial={SAMPLE_TRIAL} irq=57 entered={start + 3} exited={start + 9}",
        ]
        upper = bytearray([2] * verify.TRIALS)
        upper[SAMPLE_TRIAL] = 9
        rows += [f"ATTR_DATA hz={hz} offset={at} upper={upper[at:at + 500].hex()}" for at in (0, 500)]
        rows.append(f"ATTR_RATE hz={hz} trials=1000 preempted=1 max_plain=2 max_preempted=9 failed=0")
        rows.append(f"SPI_TX_TRIALS hz={hz} tx_trials=1000 depth=64 tx_irq=1000 tail_trials=1000 "
                    "flush_max_us=526 flush_late_max_us=19 stray=0 errors=0")
    rows += [f"ATTR_IRQ irq={irq} priority={p} enabled=1" for irq, p in priorities.items()]
    rows += ["ATTR_PLATFORM irq=53 entries=0 worst_us=0", "ATTR_PLATFORM irq=57 entries=55 worst_us=39",
             f"ATTR_END instance={INSTANCE} phase={phase}"]
    return rows


def capture():
    rows = ["boot noise", f"SPI_INSTANCE instance={INSTANCE}", *phase_rows("early"), "ATTR_AWAIT_LINUX",
            *phase_rows("linux"), "SPI_PARITY_FIRMWARE_END result=PASS"]
    return "\n".join(rows) + "\n"


def replace(old, new, count=1):
    def mutate(text):
        assert old in text, old
        return text.replace(old, new, count)
    return mutate


def drop(prefix):
    def mutate(text):
        lines = text.splitlines(keepends=True)
        index = next(i for i, line in enumerate(lines) if line.startswith(prefix))
        return "".join(lines[:index] + lines[index + 1:])
    return mutate


SAMPLE = "ATTR_SAMPLE hz=1000000 trial=5 start=2000 busy=2002 idle=2004 returned=2010 upper=9 credit=6 overflow=0 pass=1"
# Each mutation breaks one kind of check; REJECTED_BY names the message it must cause.
MUTATIONS = {
    "firmware panic": lambda t: t + "panicked at src/main.rs\n",
    "other instance": replace(f"SPI_INSTANCE instance={INSTANCE}", "SPI_INSTANCE instance=0"),
    "firmware did not finish": drop("SPI_PARITY_FIRMWARE_END"),
    "missing begin": drop("ATTR_BEGIN instance=3 phase=early"),
    "missing end": drop("ATTR_END instance=3 phase=linux"),
    "missing Linux barrier": drop("ATTR_AWAIT_LINUX"),
    "extra record": replace("SPI_PARITY_FIRMWARE_END", "ATTR_AWAIT_LINUX\nSPI_PARITY_FIRMWARE_END"),
    "unexpected record": replace("phase=early\n", "phase=early\nATTR_BOGUS x=1\n"),
    "data offset": replace("offset=500", "offset=499"),
    "missing data": drop("ATTR_DATA hz=100000 offset=500"),
    "sample outside the cohort": replace("trial=5 start=2000", "trial=1000 start=2000"),
    "duplicate sample": replace(SAMPLE, SAMPLE + "\n" + SAMPLE),
    "duplicate rate": replace("ATTR_RATE hz=100000", "ATTR_RATE hz=1000000"),
    "duplicate platform IRQ": replace("ATTR_PLATFORM irq=53", "ATTR_PLATFORM irq=57"),
    "failed flush": replace("tx_irq=1000", "tx_irq=999"),
    "missing timer tail": replace("hz=100000 tx_trials=1000 depth=64 tx_irq=1000 tail_trials=1000",
                                  "hz=100000 tx_trials=1000 depth=64 tx_irq=1000 tail_trials=999"),
    "unknown NVIC line": replace("ATTR_IRQ irq=26 priority=4 enabled=1", "ATTR_IRQ irq=25 priority=4 enabled=1"),
    "changed priority": replace("ATTR_IRQ irq=57 priority=1", "ATTR_IRQ irq=57 priority=2"),
    "line disabled": replace("ATTR_IRQ irq=26 priority=4 enabled=1", "ATTR_IRQ irq=26 priority=4 enabled=0"),
    "missing platform counter": drop("ATTR_PLATFORM irq=53"),
    "missing rate": drop("ATTR_RATE hz=100000"),
    "ISR without sample": lambda t: t.replace("ATTR_RATE hz=1000000 trials", "ATTR_ISR hz=1000000 trial=6 irq=57 "
                                              "entered=2003 exited=2009\nATTR_RATE hz=1000000 trials", 1),
    "plain trial without stamps": replace("upper=02020202", "upper=00020202"),
    "upper mismatch": replace("returned=2010 upper=9", "returned=2010 upper=8"),
    "ISR too long": replace("ATTR_PLATFORM irq=57 entries=55 worst_us=39", "ATTR_PLATFORM irq=57 entries=55 worst_us=5"),
    "credit mismatch": replace("upper=9 credit=6", "upper=9 credit=5"),
    "verdict mismatch": replace("credit=6 overflow=0 pass=1", "credit=6 overflow=1 pass=1"),
    "summary mismatch": replace("max_preempted=9 failed=0", "max_preempted=8 failed=0"),
    "duration without entry": replace("ATTR_PLATFORM irq=53 entries=0 worst_us=0",
                                      "ATTR_PLATFORM irq=53 entries=0 worst_us=1"),
    "platform counter regressed": lambda t: t[::-1].replace("ATTR_PLATFORM irq=57 entries=55"[::-1],
                                                            "ATTR_PLATFORM irq=57 entries=54"[::-1], 1)[::-1],
}
REJECTED_BY = {
    "firmware panic": "firmware failed",
    "other instance": "unexpected SPI image",
    "firmware did not finish": "firmware did not complete",
    "missing begin": "missing ATTR_BEGIN instance=3 phase=early",
    "missing end": "missing ATTR_END instance=3 phase=linux",
    "missing Linux barrier": "missing Linux start barrier",
    "extra record": "extra attribution records",
    "unexpected record": "unexpected record ATTR_BOGUS x=1",
    "data offset": "early 1000000 wrong sample offset 499",
    "missing data": "early 100000 missing flush samples",
    "sample outside the cohort": "sample outside cohort",
    "duplicate sample": "duplicate sample",
    "duplicate rate": "duplicate or unexpected rate",
    "duplicate platform IRQ": "unexpected or duplicate platform IRQ",
    "failed flush": "missing device IRQ or failed flush trial",
    "missing timer tail": "missing timer tail",
    "unknown NVIC line": "unknown or missing NVIC line",
    "changed priority": "changed IRQ priority",
    "line disabled": "required NVIC line disabled",
    "missing platform counter": "missing platform counters",
    "missing rate": "missing rate cohort",
    "ISR without sample": "ISR stamps without sample",
    "plain trial without stamps": "early 1000000 trial 0 missing excess-latency stamps",
    "upper mismatch": "idle upper mismatch",
    "ISR too long": "invalid ISR stamp or platform duration",
    "credit mismatch": "incorrect preemption credit",
    "verdict mismatch": "incorrect per-sample gate verdict",
    "summary mismatch": "summary disagrees with raw trials",
    "duration without entry": "duration without ISR entry",
    "platform counter regressed": "platform counters regressed",
}


def run(text):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        failures = verify.verify(text, INSTANCE)
    return failures, out.getvalue()


class SpiAttribution(unittest.TestCase):
    def test_accepts_the_fixture(self):
        failures, out = run(capture())
        self.assertEqual(failures, 0)
        self.assertIn("SPI_LATENCY phase=linux hz=100000 trials=1000 preempted=1 max_plain_us=2 "
                      "max_preempted_us=9 failed=0 result=PASS", out)

    def test_counts_a_failed_sample_consistently_reported(self):
        text = capture().replace("credit=6 overflow=0 pass=1", "credit=6 overflow=1 pass=0", 1)
        text = text.replace("max_preempted=9 failed=0", "max_preempted=9 failed=1", 1)
        failures, out = run(text)
        self.assertEqual(failures, 1)
        self.assertIn("phase=early hz=1000000 trials=1000 preempted=1 max_plain_us=2 max_preempted_us=9 failed=1 "
                      "result=FAIL", out)

    def test_rejects_each_kind_of_bad_capture(self):
        self.assertEqual(set(MUTATIONS), set(REJECTED_BY))
        good = capture()
        for name, mutate in MUTATIONS.items():
            with self.subTest(name):
                bad = mutate(good)
                self.assertNotEqual(bad, good)
                with self.assertRaisesRegex(ValueError, re.escape(REJECTED_BY[name])):
                    run(bad)


if __name__ == "__main__":
    unittest.main()
