#!/usr/bin/env python3
"""Host tests of the unobserved-hw verifier on made-up outputs: the image has not run on
hardware yet. The capture comes from `test_verify_first_runs.py`."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent))
import labverify  # noqa: E402

first = labverify.load(HERE.parent / "test_verify_first_runs.py", "first_runs")
VERIFY = HERE / "verify.py"
BUNDLE = "0123456789abcdef"
SLEPT = dict(published_rang=0, outcome="timeout", elapsed_us=1_000_200)


def status(phase, shm, proc1="Running"):
    return (f"UNOBSERVED_HW_STATUS phase={phase} shm={shm} pcie=Up scmi=Serving(requests=56) "
            f"proc0=Running proc1={proc1}\n")


def row(n, scenario, spent=1, published_rang=1, outcome="ok", elapsed_us=21_400, served=None, report="ok"):
    if served is None:
        served = 4 if scenario == 3 else 0
    fields = (f"report=ok scenario={scenario} outcome={outcome} served={served} elapsed_us={elapsed_us}"
              if report == "ok" else f"report={report}")
    return (f"UNOBSERVED_HW_ROUND round={n} stale=0 spent={spent} attempts=1 published_rang={published_rang} "
            f"{fields} report_wait_us=300\n")


def output(scenario, rounds=100, delay=20, deadline=1000, change=None, after=None, rows=None):
    """`change` maps a round number to `row` keyword overrides."""
    if rows is None:
        rows = [row(n, scenario, **(change or {}).get(n, {})) for n in range(1, rounds + 1)]
    return (f"timeout 300s '/guest/unobserved-hw' {scenario}; echo exit=$?\n" + status("before", "NotEnabled")
            + f"UNOBSERVED_HW_START scenario={scenario} generation=2 rounds={rounds} delay_ms={delay} "
            f"deadline_ms={deadline}\n" + "".join(rows) + f"UNOBSERVED_HW_END scenario={scenario} rounds={rounds}\n"
            + (after or status("after", "Ready")))


def slept(scenario, **kw):
    kw.setdefault("change", {n: SLEPT for n in range(1, 101)})
    return output(scenario, **kw)


def run(log, *extra):
    result = subprocess.run([sys.executable, str(VERIFY), str(log), "--bundle", BUNDLE, *extra],
                            capture_output=True, text=True, timeout=60)
    return result.returncode, result.stdout + result.stderr


class Verdict(unittest.TestCase):
    def verdict(self, outputs, *extra, uart0=first.PLAT):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)
            first.capture(log, first.PREVIOUS, uart0, bundle=BUNDLE)
            for scenario, text in outputs.items():
                (log / f"s{scenario}.txt").write_text(text)
            return run(log, *extra)

    @staticmethod
    def all_three(changed=None):
        return {s: (changed or {}).get(s, output(s)) for s in (1, 2, 3)}

    def test_every_round_rearmed_passes(self):
        code, out = self.verdict(self.all_three())
        self.assertEqual(code, 0, out)
        for s in (1, 2, 3):
            self.assertIn(f"UNOBSERVED_HW_SCENARIO scenario={s} result=PASS rearmed=100 slept=0 ", out)
        self.assertIn(f"UNOBSERVED_HW_VERDICT result=PASS bundle={BUNDLE} s1=PASS s2=PASS s3=PASS", out)

    def test_a_round_that_slept_fails(self):
        code, out = self.verdict(self.all_three({2: output(2, change={7: SLEPT})}))
        self.assertEqual(code, 1, out)
        self.assertIn("UNOBSERVED_HW_SCENARIO scenario=2 result=FAIL rearmed=99 slept=1 ", out)
        self.assertIn("first=round_7_slept", out)
        self.assertIn("UNOBSERVED_HW_VERDICT result=FAIL", out)

    def test_each_rearm_condition(self):
        for change, scenario in ((dict(published_rang=0), 1), (dict(outcome="notify_lost"), 1),
                                 (dict(elapsed_us=19_999), 2), (dict(elapsed_us=70_001), 2),
                                 (dict(served=3), 3)):
            code, out = self.verdict(self.all_three({scenario: output(scenario, change={5: change})}))
            self.assertEqual(code, 1, (change, out))
            self.assertIn(f"scenario={scenario} result=FAIL rearmed=99 slept=0 not_spent=0 other=1", out)

    def test_a_hook_that_never_spent_is_its_own_outcome(self):
        code, out = self.verdict(self.all_three({3: output(3, change={4: dict(spent=0, published_rang=0)})}))
        self.assertEqual(code, 2, out)
        self.assertIn("UNOBSERVED_HW_SCENARIO scenario=3 result=HOOK_NOT_SPENT rearmed=99 slept=0 not_spent=1", out)
        self.assertIn("UNOBSERVED_HW_VERDICT result=HOOK_NOT_SPENT", out)
        # A failing scenario still fails the run.
        code, out = self.verdict(self.all_three({1: output(1, change={2: SLEPT}),
                                                   3: output(3, change={4: dict(spent=0)})}))
        self.assertEqual(code, 1, out)
        self.assertIn("UNOBSERVED_HW_VERDICT result=FAIL", out)

    def test_the_capture(self):
        for text, reason in ((output(1, rounds=99), "plan scenario/rounds/delay/deadline (1, 99, 20, 1000)"),
                             (output(1, delay=5), "plan scenario/rounds/delay/deadline (1, 100, 5, 1000)"),
                             (output(2), "plan scenario/rounds/delay/deadline (2, 100, 20, 1000)"),
                             (output(1, change={9: dict(report="error:timeout")}), "round 9: report error:timeout"),
                             (output(1, after=status("after", "Lost")), "shared memory Lost"),
                             (output(1, after=status("after", "Ready", proc1="Panicked")), "cores Running Panicked")):
            code, out = self.verdict(self.all_three({1: text}))
            self.assertEqual(code, 1, (reason, out))
            self.assertIn(reason, out)
        rows = [row(n, 1) for n in range(1, 101)]
        code, out = self.verdict(self.all_three({1: output(1, rows=rows[:50] + rows[51:])}))
        self.assertIn("want 1..100 once each", out)
        code, out = self.verdict({1: output(1), 2: output(2)})
        self.assertIn("UNOBSERVED_HW_SCENARIO scenario=3 result=FAIL reason=", out)
        code, out = self.verdict(self.all_three(), uart0=first.PLAT + "panicked\n")
        self.assertEqual(code, 1, out)
        self.assertIn("UNOBSERVED_HW_VERDICT result=FAIL reason=", out)

    def test_control(self):
        code, out = self.verdict({3: slept(3)}, "--control", "3")
        self.assertEqual(code, 0, out)
        self.assertIn("UNOBSERVED_HW_CONTROL scenario=3 result=REPRODUCED rearmed=0 slept=100 ", out)
        self.assertNotIn("VERDICT", out)
        code, out = self.verdict({1: output(1)}, "--control", "1")
        self.assertEqual(code, 2, out)
        self.assertIn("UNOBSERVED_HW_CONTROL scenario=1 result=NOT_REPRODUCED rearmed=100 slept=0 ", out)
        code, out = self.verdict({2: slept(2, change={**{n: SLEPT for n in range(1, 101)},
                                                     6: dict(spent=0, published_rang=0)})}, "--control", "2")
        self.assertIn("UNOBSERVED_HW_CONTROL scenario=2 result=HOOK_NOT_SPENT ", out)
        code, out = self.verdict({2: slept(2, rounds=10)}, "--control", "2")
        self.assertIn("UNOBSERVED_HW_CONTROL scenario=2 result=INVALID reason=", out)


if __name__ == "__main__":
    unittest.main()
