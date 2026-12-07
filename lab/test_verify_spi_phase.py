#!/usr/bin/env python3
"""Host tests of lab/spi-tail/harness/verify-phase.py on invented boot directories."""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).parent / "spi-tail" / "harness" / "verify-phase.py"
PHASES, BINS, TRIALS = range(0, 200, 20), 33, 900


def sweep(instance, offset):
    cycles = [0] * BINS
    cycles[10], cycles[11] = 400, 500
    phase = [90] * len(PHASES)
    # Each launch offset row puts its 900 launches into its own bin, so all ten bins are covered.
    launch = [TRIALS if i * 20 == offset else 0 for i in range(len(PHASES))]
    return (f"PHASE_SWEEP instance={instance} offset={offset} n={TRIALS} min=169 sum={TRIALS * 280} max=321 "
            f"uncertainty=89 compare_min=-190 compare_max=52 compared={TRIALS} late=17 "
            f"cycles={','.join(map(str, cycles))} phase={','.join(map(str, phase))} "
            f"launch={','.join(map(str, launch))}")


def payload():
    return "\n".join(["SPI25_AWAIT_DEFERRED"] + [sweep(i, o) for i in (2, 5) for o in PHASES]) + "\n"


def run(*payloads):
    with tempfile.TemporaryDirectory() as d:
        boots = []
        for n, text in enumerate(payloads, 1):
            boot = Path(d, f"boot{n}")
            boot.mkdir()
            (boot / "deferred.payload").write_text(text)
            boots.append(str(boot))
        return subprocess.run([sys.executable, str(SCRIPT), *boots], capture_output=True, text=True)


def edit(instance, offset, old, new):
    line = sweep(instance, offset)
    assert old in line, old

    def mutate(text):
        return text.replace(line, line.replace(old, new, 1))
    return mutate


def no_late(text):
    for offset in PHASES:
        text = edit(5, offset, "late=17", "late=0")(text)
    return text


def zero_phase_bin(text):
    for offset in PHASES:
        text = edit(2, offset, "phase=90,90,", "phase=180,0,")(text)
    return text


# Malformed evidence fails with an assertion naming the check.
REJECTED = {
    "missing offset": (lambda t: t.replace(sweep(2, 180) + "\n", ""), "SPI2: launch offsets"),
    "trial count": (edit(2, 40, f"n={TRIALS}", "n=899"), "SPI2: trials"),
    "cycle bins": (edit(5, 0, "cycles=0,", "cycles="), "SPI5: cycle bins"),
    "cycle total": (edit(5, 0, ",400,500,", ",400,499,"), "SPI5: cycle bins"),
    "phase bins": (edit(2, 20, "phase=90,", "phase=89,"), "SPI2: BUSY phase bins"),
    "late above compared": (edit(2, 20, "late=17", "late=901"), "SPI2: late or compared count"),
    "launch total": (edit(2, 20, f"launch=0,{TRIALS}", "launch=0,899"), "SPI2: launch phase bins"),
}
# Well-formed evidence that does not cover the phase space is a FAIL verdict.
FAILED = {
    "a launch bin never hit": edit(2, 20, f"launch=0,{TRIALS},", f"launch={TRIALS},0,"),
    "a BUSY phase bin never hit": zero_phase_bin,
    "no late sample": no_late,
}


class VerifyPhase(unittest.TestCase):
    def test_accepts_two_boots(self):
        result = run(payload(), payload())
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("boot1 SPI2 phase=PASS n=9000 cycles_min_mean_max=169/280.0/321", result.stdout)
        self.assertIn("boot2 SPI5 phase=PASS", result.stdout)

    def test_rejects_malformed_evidence(self):
        good = payload()
        for name, (mutate, message) in REJECTED.items():
            with self.subTest(name):
                bad = mutate(good)
                self.assertNotEqual(bad, good)
                result = run(bad)
                self.assertEqual(result.returncode, 1)
                self.assertIn(f"AssertionError: boot1 {message}", result.stderr)

    def test_fails_incomplete_coverage(self):
        good = payload()
        for name, mutate in FAILED.items():
            with self.subTest(name):
                bad = mutate(good)
                self.assertNotEqual(bad, good)
                result = run(good, bad)
                self.assertEqual(result.returncode, 1)
                self.assertEqual(result.stderr, "")
                self.assertIn("phase=FAIL", result.stdout)
                self.assertNotIn("boot1 SPI2 phase=FAIL", result.stdout)


if __name__ == "__main__":
    unittest.main()
