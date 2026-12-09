#!/usr/bin/env python3
"""Host tests of the ticket-rearm verifier on made-up outputs: the image has not run on hardware
yet. The capture comes from `test_verify_first_runs.py`."""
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


def status(phase, shm, proc1="Running"):
    return (f"TICKET_REARM_STATUS phase={phase} shm={shm} pcie=Up scmi=Serving(requests=56) "
            f"proc0=Running proc1={proc1}\n")


def row(n, elapsed_us=20_400, empty=1, data=1, woken=2, late=0, deadline_checks=0, stale=0, data_text="ok",
        report="ok"):
    report_fields = (f"report=ok attempts=3 empty_pulsed={empty} data_pulsed={data}" if report == "ok"
                     else f"report={report}")
    return (f"TICKET_REARM_ROUND round={n} stale={stale} data={data_text} elapsed_us={elapsed_us} {report_fields} "
            f"sleeps={woken} woken={woken} rechecks=0 late={late} deadline_checks={deadline_checks}\n")


def output(reader="ticket-rearm", rounds=100, delay=20, deadline=1000, rows=None, change=None, after=None):
    """`change` maps a round number to `row` keyword overrides."""
    if rows is None:
        rows = [row(n, **(change or {}).get(n, {})) for n in range(1, rounds + 1)]
    return (f"timeout 300s '/guest/{reader}'; echo {reader} exit=$?\n" + status("before", "NotEnabled")
            + f"TICKET_REARM_START reader={reader} generation=2 rounds={rounds} delay_ms={delay} "
            f"deadline_ms={deadline}\n" + "".join(rows) + f"TICKET_REARM_END reader={reader} rounds={rounds}\n"
            + (after or status("after", "Ready")))


def slept(**kw):
    """The pre-fix reader: every data wake missed, data found at the deadline."""
    kw.setdefault("change", {n: dict(elapsed_us=1_000_300, data=0, woken=1, late=1, deadline_checks=1)
                             for n in range(1, 101)})
    return output("ticket-rearm-control", **kw)


def run(log, bundle=BUNDLE):
    result = subprocess.run([sys.executable, str(VERIFY), str(log), "--bundle", bundle],
                            capture_output=True, text=True, timeout=60)
    return result.returncode, result.stdout + result.stderr


class Verdict(unittest.TestCase):
    def verdict(self, rearm, control=None, uart0=first.PLAT, booted=BUNDLE):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)
            first.capture(log, first.PREVIOUS, uart0, bundle=booted)
            (log / "rearm.txt").write_text(rearm)
            if control is not None:
                (log / "control.txt").write_text(control)
            return run(log)

    def passes(self, rearm, **kw):
        code, out = self.verdict(rearm, **kw)
        self.assertEqual(code, 0, out)
        self.assertIn(f"TICKET_REARM_VERDICT result=PASS bundle={BUNDLE} rounds=100 ", out)
        return out

    def fails(self, rearm, reason, **kw):
        code, out = self.verdict(rearm, **kw)
        self.assertEqual(code, 1, out)
        self.assertIn("TICKET_REARM_VERDICT result=FAIL", out)
        self.assertIn(reason, out)

    def test_a_rearmed_wait_in_every_round_passes(self):
        out = self.passes(output())
        self.assertNotIn("TICKET_REARM_CONTROL", out)
        self.passes(output(change={1: dict(elapsed_us=20_000), 2: dict(elapsed_us=70_000, woken=5)}))

    def test_a_wait_that_slept_to_the_deadline_fails(self):
        self.fails(output(change={7: dict(data=0)}), "round 7: the data's wake did not pulse")
        self.fails(output(change={7: dict(elapsed_us=1_000_300)}), "round 7: elapsed 1000300 us")
        self.fails(output(change={7: dict(elapsed_us=70_001)}), "round 7: elapsed 70001 us")
        self.fails(output(change={7: dict(elapsed_us=19_999)}), "round 7: elapsed 19999 us")
        self.fails(output(change={7: dict(deadline_checks=1)}), "round 7: deadline_checks=1 late=0")
        self.fails(output(change={7: dict(late=1)}), "round 7: deadline_checks=0 late=1")
        self.fails(output(change={7: dict(woken=1)}), "round 7: woken=1")
        self.fails(slept(), "reader ticket-rearm-control, expected ticket-rearm")
        # The control's rounds under the fixed reader's name: the rule itself rejects them.
        self.fails(output(change={n: dict(elapsed_us=1_000_300, data=0, woken=1, late=1, deadline_checks=1)
                                  for n in range(1, 101)}),
                   "round 1: the data's wake did not pulse")
        # A reader woken by the data without a deadline scan, but only once (no empty-wake wakeup).
        self.fails(output(change={n: dict(woken=1) for n in range(1, 101)}), "round 1: woken=1")

    def test_no_spent_ticket_is_inconclusive(self):
        code, out = self.verdict(output(change={3: dict(empty=0)}))
        self.assertEqual(code, 2, out)
        self.assertIn("TICKET_REARM_VERDICT result=INCONCLUSIVE reason=rearm.txt: the empty wake did not pulse "
                      "in rounds [3]", out)

    def test_the_plan_is_fixed(self):
        self.fails(output(rounds=99), "plan rounds/delay/deadline (99, 20, 1000)")
        self.fails(output(delay=5), "plan rounds/delay/deadline (100, 5, 1000)")
        self.fails(output(deadline=100), "plan rounds/delay/deadline (100, 20, 100)")

    def test_every_round_once_with_its_data(self):
        rows = [row(n) for n in range(1, 101)]
        self.fails(output(rows=rows[:50] + rows[51:]), "want 1..100 once each")
        self.fails(output(rows=rows[:1] + rows), "want 1..100 once each")
        self.fails(output(change={9: dict(data_text="error:timeout")}), "round 9: data error:timeout")
        self.fails(output(change={9: dict(report="error:timeout")}), "round 9: data ok, report error:timeout")
        self.fails(output(change={9: dict(stale=1)}), "round 9: 1 stale messages")
        self.fails(output().replace("TICKET_REARM_END", "NO_END"), "expected one TICKET_REARM_END line, found 0")

    def test_the_image(self):
        self.fails(output(after=status("after", "Ready", proc1="Panicked")), "cores Running Panicked")
        self.fails(output(after=status("after", "Lost")), "shared memory Lost")
        self.fails(output(), "fault marker", uart0=first.PLAT + "panicked\n")
        self.fails(output(), "only the PLAT_INIT", uart0=first.PLAT + "proc0 tick 1\n")
        self.fails(output(), "expected 0123456789abcdef", booted="fedcba9876543210")

    def test_control_is_reported_and_never_passes_the_run(self):
        out = self.passes(output(), control=slept())
        self.assertIn("TICKET_REARM_CONTROL result=REPRODUCED slept_to_deadline=100 rounds=100 ", out)
        out = self.passes(output(), control=output("ticket-rearm-control"))
        self.assertIn("TICKET_REARM_CONTROL result=NOT_REPRODUCED slept_to_deadline=0 ", out)
        partly = {n: dict(elapsed_us=1_000_300, data=0, woken=1, late=1, deadline_checks=1) for n in range(1, 100)}
        out = self.passes(output(), control=slept(change=partly))
        self.assertIn("TICKET_REARM_CONTROL result=NOT_REPRODUCED slept_to_deadline=99 ", out)
        out = self.passes(output(), control=slept(change={4: dict(empty=0)}))
        self.assertIn("TICKET_REARM_CONTROL result=INVALID reason=control.txt: the empty wake did not pulse", out)
        out = self.passes(output(), control=slept(rounds=10))
        self.assertIn("TICKET_REARM_CONTROL result=INVALID reason=control.txt: plan", out)
        # A failing run stays failed whatever the control shows.
        code, out = self.verdict(output(change={1: dict(data=0)}), control=slept())
        self.assertEqual(code, 1, out)


if __name__ == "__main__":
    unittest.main()
