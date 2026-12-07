#!/usr/bin/env python3
"""Host tests of the PWM reload verifier (lab/pwm-loopback/verify-reload.py) on an invented boot."""

import contextlib
import io
from pathlib import Path
import re
import unittest

import labverify

verify = labverify.load(Path(__file__).parent / "pwm-loopback" / "verify-reload.py")
PWM0_CORE = 1


def capture():
    rows = []
    for phase in (1, 2):
        rows.append(f"PWM_RELOAD_READY phase={phase}")
        for block in range(2):
            core = PWM0_CORE ^ block
            for channel in range(4):
                rows.append(f"PWM_RELOAD_PERIOD phase={phase} block={block} core={core} channel={channel} n=1000 "
                            "entries=1000 strays=0 min=999 max=1001 total=1000000 mask=0")
                rows.append(f"PWM_RELOAD_TIMEOUT phase={phase} block={block} core={core} channel={channel} n=100 "
                            "entries=100 strays=0 min=504 max=505 mask=0")
        rows.append(f"PWM_RELOAD_END phase={phase}")
    return "\n".join(rows) + "\n"


def replace(old, new):
    def mutate(text):
        assert old in text, old
        return text.replace(old, new, 1)
    return mutate


def drop(prefix):
    def mutate(text):
        lines = text.splitlines(keepends=True)
        index = next(i for i, line in enumerate(lines) if line.startswith(prefix))
        return "".join(lines[:index] + lines[index + 1:])
    return mutate


FIRST = "phase=1 block=0 core=1 channel=0 "
# Each mutation breaks one kind of check; REJECTED_BY names the message it must cause.
MUTATIONS = {
    "duplicate row": lambda t: t + "PWM_RELOAD_TIMEOUT " + FIRST + "n=100 entries=100 strays=0 min=504 max=505 mask=0\n",
    "missing READY": drop("PWM_RELOAD_READY phase=2"),
    "missing END": drop("PWM_RELOAD_END phase=1"),
    "missing row": drop("PWM_RELOAD_PERIOD phase=2 block=1 core=0 channel=3"),
    "wrong core": replace("block=1 core=0 channel=0", "block=1 core=1 channel=0"),
    "period count": replace(FIRST + "n=1000 entries=1000", FIRST + "n=1000 entries=999"),
    "timeout count": replace(FIRST + "n=100 entries=100", FIRST + "n=99 entries=99"),
    "stray interrupt": replace("strays=0", "strays=1"),
    "mask left set": replace("mask=0", "mask=1"),
    "short period": replace("min=999 max=1001", "min=949 max=1001"),
    "long total": replace("total=1000000", "total=1010001"),
    "late timeout": replace("min=504 max=505", "min=504 max=601"),
    "extra row": lambda t: t + "PWM_RELOAD_PERIOD phase=3 block=0 core=1 channel=0 n=1000 entries=1000 strays=0 "
                               "min=999 max=1001 total=1000000 mask=0\n",
}
REJECTED_BY = {
    "duplicate row": "duplicate row ('TIMEOUT', 1, 0, 0)",
    "missing READY": "PWM_RELOAD_READY phases ['1']",
    "missing END": "PWM_RELOAD_END phases ['2']",
    "missing row": "('PERIOD', 2, 1, 3)",
    "wrong core": "handler core",
    "period count": "PERIOD count",
    "timeout count": "TIMEOUT count",
    "stray interrupt": "stray interrupts",
    "mask left set": "stray interrupts or mask left set",
    "short period": "period:",
    "long total": "total of 1,000 periods",
    "late timeout": "timeout:",
    "extra row": "unexpected rows",
}


def run(text, core=PWM0_CORE):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        verify.verify(text, core)
    return out.getvalue()


class PwmReload(unittest.TestCase):
    def test_accepts_the_fixture(self):
        self.assertEqual(run(capture()), "PWM_RELOAD_VERIFY pwm0_core=1 reloads=16000 timeouts=1600\n")

    def test_rejects_the_other_core_assignment(self):
        with self.assertRaisesRegex(AssertionError, "handler core"):
            run(capture(), 1 - PWM0_CORE)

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
