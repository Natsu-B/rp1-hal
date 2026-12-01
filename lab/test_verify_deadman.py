import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "verify_deadman", Path(__file__).parent / "pio-deadman" / "verify.py"
)
verify = importlib.util.module_from_spec(spec)
spec.loader.exec_module(verify)

N = verify.TOKEN


def log(**changes):
    lines = {
        "SETUP": f"pass=1 clk_hz=200000000 token={N} bound1={3 * N + 13} bound8={3 * N + 48}"
        " allowance=250 execctrl=0x0001f001 shiftctrl=0x000c0000 status=0x1"
        " sampler_execctrl=0x17006000 ctrl13=0x7 pad13=0x50 ctrl23=0x8007 pad23=0xca latched=1",
        "TRIP": f"pass=1 trials=100 pulses=100 lat_min={3 * N + 60} lat_max={3 * N + 120}"
        f" lo={3 * N + 7} hi={3 * N + 263} status=0x1",
        "CONTROL_N0": "pass=1 trials=10 held=10 watch_us=2000 restore_min=80 restore_max=140"
        " restore_hi=262 width_min=400100 width_lo=400000",
        "PRIMASK": f"pass=1 trials=100 covered=100 lat_min={3 * N + 60} lat_max={3 * N + 120}"
        f" lo={3 * N + 7} hi={3 * N + 263}",
        "OVERRUN": f"pass=1 trials=100 refused=100 stale_held=100 lat_min={3 * N + 60}"
        f" lat_max={3 * N + 120} lo={3 * N + 7} hi={3 * N + 263} late=6000",
        "FORCE": "pass=1 low=1",
        "REARM": "pass=1 rearms=10000 high_samples=0 pulses=0 audits=10 forced=1 error=None",
        "HIZ": "pass=1 rise_cycles=300 fall_cycles=20 pulses=1 width=20000",
    }
    lines.update(changes)
    out = [f"DEADMAN_{name} {fields}" for name, fields in lines.items() if fields is not None]
    for level in range(9):
        count = 1112 if level == 0 else 1111
        cycles = 3 * N + 5 * max(level, 1) + 6
        out.append(f"DEADMAN_REARM_LEVEL level={level} count={count} latch_min={cycles + 50}"
                   f" latch_max={cycles + 150} lo={cycles - 4} hi={cycles + 250}")
    for level in (1, 8):
        width = 3 * N + 5 * level
        out.append(f"DEADMAN_DWELL pass=1 level={level} trials=100 levels=100"
                   f" width_min={width - 2} width_max={width + 2} expected={width}")
    out.append("DEADMAN_RELEASE pass=1")
    out.append("DEADMAN_END pass=1 rows=9 passed=9 forced=0")
    return "\n".join(out)


def dump(edges):
    return {"state": {"nonce": 1, "active": 0, "count": edges, "expired": 0, "dropped": 0,
                      "saturated": 0}, "pcnt": [edges], "edges": []}


def run(text, trip=200, rearm=0, hiz=2):
    results, ended, errors = verify.judge(text, dump(trip), dump(rearm), dump(hiz))
    return {name: verdict for name, (verdict, _) in results.items()}, ended, errors


class Verify(unittest.TestCase):
    def test_a_complete_boot_passes(self):
        results, ended, errors = run(log())
        self.assertEqual(set(results.values()), {"PASS"})
        self.assertTrue(ended)
        self.assertEqual(errors, [])

    def test_bounds_come_from_the_formula(self):
        self.assertEqual(N, 1317)
        self.assertEqual(verify.bound(8), 3 * N + 48)
        self.assertEqual(verify.PUSH, (3 * N + 7, 3 * N + 263))

    def test_each_violation_fails_its_row(self):
        cases = {
            "SETUP": dict(SETUP=log().splitlines()[0].split(" ", 1)[1].replace(
                "execctrl=0x0001f001", "execctrl=0x0001f021")),
            "TRIP": dict(TRIP=f"pass=1 trials=100 pulses=100 lat_min={3 * N + 6}"
                         f" lat_max=4000 lo=0 hi=0 status=0x1"),
            "CONTROL_N0": dict(CONTROL_N0="pass=1 trials=10 held=9 watch_us=2000 restore_min=80"
                               " restore_max=140 restore_hi=262 width_min=400100 width_lo=400000"),
            "PRIMASK": dict(PRIMASK=f"pass=1 trials=100 covered=99 lat_min={3 * N + 60}"
                            f" lat_max={3 * N + 120} lo=0 hi=0"),
            "OVERRUN": dict(OVERRUN=f"pass=1 trials=100 refused=100 stale_held=99"
                            f" lat_min={3 * N + 60} lat_max={3 * N + 120} lo=0 hi=0 late=6000"),
            "REARM": dict(REARM="pass=1 rearms=10000 high_samples=1 pulses=0 audits=10 forced=1"
                          " error=None"),
            "HIZ": dict(HIZ="pass=1 rise_cycles=300 fall_cycles=20 pulses=0 width=0"),
        }
        for row, change in cases.items():
            with self.subTest(row=row):
                results, _, _ = run(log(**change))
                self.assertEqual(results[row], "FAIL")
                self.assertEqual(
                    {name for name, verdict in results.items() if verdict != "PASS"}, {row})

    def test_observer_counts_gate_their_rows(self):
        self.assertEqual(run(log(), trip=199)[0]["TRIP"], "FAIL")
        self.assertEqual(run(log(), rearm=1)[0]["REARM"], "FAIL")
        self.assertEqual(run(log(), hiz=0)[0]["HIZ"], "FAIL")

    def test_missing_data_is_unproven(self):
        results, _, _ = verify.judge(log(REARM=None), dump(200), None, dump(2))
        self.assertEqual(results["REARM"][0], "UNPROVEN")
        results, _, _ = verify.judge(log(), None, dump(0), dump(2))
        self.assertEqual(results["TRIP"][0], "UNPROVEN")

    def test_row_errors_with_spaces_are_reported(self):
        _, _, errors = run(log() + "\nDEADMAN_ROW_ERROR row=6 error=no latch")
        self.assertEqual(len(errors), 1)

    def test_a_dwell_off_by_five_cycles_fails(self):
        text = log().replace(f"width_max={3 * N + 40 + 2}", f"width_max={3 * N + 40 + 5}")
        self.assertEqual(run(text)[0]["DWELL"], "FAIL")

    def test_a_malformed_line_fails_its_row(self):
        results, _, _ = run(log(FORCE="pass=1"))
        self.assertEqual(results["FORCE"], "FAIL")

    def test_an_observer_window_of_5_s_fails(self):
        late = dump(0)
        late["window_s"] = 5.2
        results, _, _ = verify.judge(log(), dump(200), late, dump(2))
        self.assertEqual(results["REARM"][0], "FAIL")


if __name__ == "__main__":
    unittest.main()
