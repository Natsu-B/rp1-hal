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
# The pre-fix wait: the publication did not ring, and the final scan at the deadline found the
# work with no doorbell since the spend.
SLEPT = dict(published_rang=0, outcome="notify_lost", elapsed_us=1_000_200)


def status(phase, shm, proc1="Running"):
    return (f"UNOBSERVED_HW_STATUS phase={phase} shm={shm} pcie=Up scmi=Serving(requests=56) "
            f"proc0=Running proc1={proc1}\n")


def row(n, scenario, spent=1, published=None, published_rang=1, outcome="ok", elapsed_us=21_400,
        spend_us=1_300, publish_us=21_400, setup=None, served=None, extra=""):
    if published is None:
        published = spent
    if setup is None:
        setup = "timeout" if scenario == 1 else "ok"
    if served is None:
        served = 4 if scenario == 3 else 0
    return (f"UNOBSERVED_HW_ROUND round={n} stale=0 ready_us=200 spent={spent} attempts=1 spend_us={spend_us} "
            f"published={published} published_rang={published_rang} publish_us={publish_us} scenario={scenario} "
            f"setup={setup} served={served} outcome={outcome} elapsed_us={elapsed_us} report_wait_us=300{extra}\n")


def output(scenario, rounds=100, delay=20, deadline=1000, change=None, after=None, rows=None, start=None):
    """`change` maps a round number to `row` keyword overrides."""
    if rows is None:
        rows = [row(n, scenario, **(change or {}).get(n, {})) for n in range(1, rounds + 1)]
    start = start or (f"UNOBSERVED_HW_START scenario={scenario} generation=2 rounds={rounds} "
                      f"delay_ms={delay} deadline_ms={deadline}\n")
    return (f"timeout 300s '/guest/unobserved-hw' {scenario}; echo exit=$?\n" + status("before", "NotEnabled")
            + start + "".join(rows) + f"UNOBSERVED_HW_END scenario={scenario} rounds={rounds}\n"
            + (after if after is not None else status("after", "Ready")))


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

    def scenario_result(self, scenario, text, result, *needles):
        code, out = self.verdict(self.all_three({scenario: text}))
        self.assertIn(f"UNOBSERVED_HW_SCENARIO scenario={scenario} result={result} ", out)
        for needle in needles:
            self.assertIn(needle, out)
        return code, out

    def invalid(self, text, *needles, scenario=1):
        code, _ = self.scenario_result(scenario, text, "INVALID", *needles)
        self.assertEqual(code, 2)

    def test_every_round_rearmed_passes(self):
        code, out = self.verdict(self.all_three())
        self.assertEqual(code, 0, out)
        for s in (1, 2, 3):
            self.assertIn(f"UNOBSERVED_HW_SCENARIO scenario={s} result=PASS rearmed=100 slept=0 ", out)
        self.assertIn(f"UNOBSERVED_HW_VERDICT result=PASS bundle={BUNDLE} s1=PASS s2=PASS s3=PASS", out)
        # Woken by a publication made late in the spend window is still fast.
        code, out = self.verdict(self.all_three({2: output(2, change={3: dict(
            spend_us=240_000, publish_us=260_000, elapsed_us=261_000)})}))
        self.assertEqual(code, 0, out)

    def test_a_round_that_slept_fails(self):
        code, out = self.scenario_result(2, output(2, change={7: SLEPT}), "FAIL", "first=round_7_slept",
                                         "UNOBSERVED_HW_VERDICT result=FAIL")
        self.assertEqual(code, 1, out)

    def test_each_rearm_condition(self):
        for change, scenario, reason in (
                (dict(outcome="notify_lost"), 1, "rang,_outcome=notify_lost"),
                (dict(elapsed_us=19_999), 2, "rang,_outcome=ok_elapsed_us=19999"),
                (dict(elapsed_us=71_401), 2, "rang,_outcome=ok_elapsed_us=71401"),
                (dict(served=3), 3, "setup=ok_served=3"),
                (dict(served=4), 2, "setup=ok_served=4"),
                (dict(setup="ok"), 1, "setup=ok_served=0"),
                (dict(spend_us=255_001), 1, "late:_spend_us=255001"),
                (dict(publish_us=500_001, elapsed_us=500_100), 3, "late:"),
                (dict(published=0, published_rang=0), 1, "spent_but_not_published")):
            self.invalid(output(scenario, change={5: change}), f"first=round_5_invalid:_{reason}",
                         scenario=scenario)

    def test_a_hook_that_never_spent_is_its_own_outcome(self):
        quiet = dict(spent=0, published_rang=0, spend_us=0, publish_us=0, outcome="timeout")
        code, out = self.scenario_result(3, output(3, change={4: quiet}), "HOOK_NOT_SPENT", "not_spent=1",
                                         "UNOBSERVED_HW_VERDICT result=HOOK_NOT_SPENT")
        self.assertEqual(code, 2, out)
        # A publication without a spend is not a quiet round.
        self.invalid(output(1, change={4: dict(quiet, published=1)}), "published_without_a_spend")
        # A failing scenario still fails the run.
        code, out = self.verdict(self.all_three({1: output(1, change={2: SLEPT}), 3: output(3, change={4: quiet})}))
        self.assertEqual(code, 1, out)
        self.assertIn("UNOBSERVED_HW_VERDICT result=FAIL", out)

    def test_the_plan_and_status(self):
        self.invalid(output(1, rounds=99), "records")
        self.invalid(output(1, delay=5), "plan_scenario/rounds/delay/deadline_(1,_100,_5,_1000)")
        self.invalid(output(2), "plan_scenario/rounds/delay/deadline_(2,_100,_20,_1000)")
        self.invalid(output(1, after=status("after", "Lost")), "shared_memory_Lost")
        self.invalid(output(1, after=status("after", "Ready", proc1="Panicked")), "cores_Running_Panicked")
        code, out = self.verdict({1: output(1), 2: output(2)})
        self.assertIn("UNOBSERVED_HW_SCENARIO scenario=3 result=INVALID reason=", out)
        self.assertIn("UNOBSERVED_HW_VERDICT result=INVALID", out)
        code, out = self.verdict(self.all_three(), uart0=first.PLAT + "panicked\n")
        self.assertEqual(code, 2, out)
        self.assertIn("UNOBSERVED_HW_VERDICT result=INVALID reason=", out)

    def test_the_capture_is_read_strictly(self):
        good = output(1)
        lines = good.splitlines(keepends=True)
        # Order: END and after moved ahead of the rounds.
        self.invalid("".join(lines[:3] + lines[-2:] + lines[3:-2]), "expected_UNOBSERVED_HW_ROUND")
        # Rounds out of order, duplicated, or missing.
        rows = [row(n, 1) for n in range(1, 101)]
        self.invalid(output(1, rows=rows[1:2] + rows[:1] + rows[2:]), "round_2_where_round_1_belongs")
        self.invalid(output(1, rows=rows[:1] + rows[:99]), "round_1_where_round_2_belongs")
        self.invalid(output(1, rows=rows[:50] + rows[51:]), "records")
        # A field twice, a field missing, a field too many, a malformed field.
        self.invalid(output(1, change={6: dict(spent=0, extra=" spent=1")}), "field_spent_twice")
        self.invalid(output(1, rows=rows[:5] + [rows[5].replace(" report_wait_us=300", "")] + rows[6:]),
                     "UNOBSERVED_HW_ROUND:_fields")
        self.invalid(output(1, change={6: dict(extra=" bonus=1")}), "UNOBSERVED_HW_ROUND:_fields")
        self.invalid(output(1, change={6: dict(extra=" stray")}), "malformed_field")
        self.invalid(output(1, start="UNOBSERVED_HW_START scenario=1 rounds=100 delay_ms=20 deadline_ms=1000\n"),
                     "UNOBSERVED_HW_START:_fields")
        # Flags outside {0, 1}, text where a number belongs.
        self.invalid(output(1, change={6: dict(spent=2)}), "spent=2")
        self.invalid(output(1, change={6: dict(published_rang=7)}), "published_rang=7")
        self.invalid(output(1, change={6: dict(elapsed_us="soon")}), "elapsed_us=soon_is_not_a_number")
        # A truncated last record, and a driver error.
        self.invalid(good.rstrip("\n"), "the_last_record_is_cut_off")
        self.invalid(good[:-len(" proc1=Running\n")] + " proc1=Running", "the_last_record_is_cut_off")
        self.invalid(good + "UNOBSERVED_HW_ERROR round 4: no reply to take\n", "driver_error")

    def test_control(self):
        code, out = self.verdict({3: slept(3)}, "--control", "3")
        self.assertEqual(code, 0, out)
        self.assertIn("UNOBSERVED_HW_CONTROL scenario=3 result=REPRODUCED rearmed=0 slept=100 ", out)
        self.assertNotIn("VERDICT", out)
        code, out = self.verdict({1: output(1)}, "--control", "1")
        self.assertEqual(code, 1, out)
        self.assertIn("UNOBSERVED_HW_CONTROL scenario=1 result=NOT_REPRODUCED rearmed=100 slept=0 ", out)
        # The deadline result must be the pre-fix one, at the deadline.
        for change, reason in ((dict(SLEPT, outcome="timeout"), "not_rung,_outcome=timeout"),
                               (dict(SLEPT, outcome="ok"), "not_rung,_outcome=ok"),
                               (dict(SLEPT, elapsed_us=998_999), "elapsed_us=998999"),
                               (dict(SLEPT, elapsed_us=1_010_001), "elapsed_us=1010001"),
                               (dict(SLEPT, served=3), "served=3"),
                               (dict(SLEPT, spend_us=900_000, publish_us=920_000), "late:")):
            code, out = self.verdict({3: slept(3, change={**{n: SLEPT for n in range(1, 101)}, 9: change})},
                                     "--control", "3")
            self.assertEqual(code, 2, out)
            self.assertIn("UNOBSERVED_HW_CONTROL scenario=3 result=INVALID ", out)
            self.assertIn("first=round_9_invalid:_", out)
            self.assertIn(reason, out.split("first=")[1])
        quiet = dict(spent=0, published_rang=0, spend_us=0, publish_us=0, outcome="timeout")
        code, out = self.verdict({2: slept(2, change={**{n: SLEPT for n in range(1, 101)}, 6: quiet})},
                                 "--control", "2")
        self.assertIn("UNOBSERVED_HW_CONTROL scenario=2 result=HOOK_NOT_SPENT ", out)
        code, out = self.verdict({2: slept(2, rounds=10)}, "--control", "2")
        self.assertIn("UNOBSERVED_HW_CONTROL scenario=2 result=INVALID reason=", out)


if __name__ == "__main__":
    unittest.main()
