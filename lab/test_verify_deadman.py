import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "verify_deadman", Path(__file__).parent / "pio-deadman" / "verify.py"
)
verify = importlib.util.module_from_spec(spec)
spec.loader.exec_module(verify)

spec = importlib.util.spec_from_file_location(
    "deadman_command", Path(__file__).parent / "pio-deadman" / "command.py"
)
command = importlib.util.module_from_spec(spec)
spec.loader.exec_module(command)

N = verify.TOKEN


def log(readback=None, jmp=None, **changes):
    lines = {
        "SETUP": f"pass=1 readback=1 clk_hz=200000000 token={N} bound1={3 * N + 13} bound8={3 * N + 48}"
        " gate_push=1008 execctrl=0x0001f001 shiftctrl=0x000c0000 status=0x1"
        " sampler_execctrl=0x17006000 ctrl13=0x7 pad13=0x50 ctrl23=0x8007 pad23=0xca latched=1",
        "TRIP": f"pass=1 trials=100 pulses=100 lat_min={3 * N + 60} lat_max={3 * N + 120}"
        f" lo={3 * N + 7} hi={3 * N + 263} status=0x1",
        "CONTROL_N0": "pass=1 trials=10 held=10 watch_us=2000 restore_min=80 restore_max=140"
        " restore_hi=262 width_min=400100 width_lo=400000",
        "PRIMASK": f"pass=1 trials=100 covered=100 ack_timeouts=0 proc0_expired=0 lat_min={3 * N + 60} lat_max={3 * N + 120}"
        f" lo={3 * N + 7} hi={3 * N + 263}",
        "OVERRUN": f"pass=1 trials=100 refused=100 stale_held=100 lat_min={3 * N + 60}"
        f" lat_max={3 * N + 120} lo={3 * N + 7} hi={3 * N + 263} late=6000",
        "FORCE": "pass=1 low=1",
        "REARM": "pass=1 rearms=10000 high_samples=0 pulses=0 audits=10 forced=1 error=None",
        "HIZ": "pass=1 rise_cycles=300 fall_cycles=20 pulses=1 width=20000",
    }
    lines.update(changes)
    out = [f"DEADMAN_{name} {fields}" for name, fields in lines.items() if fields is not None]
    out += readback or [
        "DEADMAN_SETUP_READBACK case=sideset pass=1 build=ok expected_exec=0x60001128"
        " read_exec=0x60001128 expected_shift=0x000c0000 read_shift=0x000c0000",
        "DEADMAN_SETUP_READBACK case=jointx pass=1 build=ok expected_exec=0x0001f790"
        " read_exec=0x0001f790 expected_shift=0x50c20000 read_shift=0x50c20000",
    ]
    for level in range(9):
        count = 1112 if level == 0 else 1111
        cycles = 3 * N + 5 * max(level, 1) + 6
        out.append(f"DEADMAN_REARM_LEVEL level={level} count={count} latch_min={cycles + 50}"
                   f" latch_max={cycles + 150} lo={cycles - 4} hi={cycles + 250}")
    for level in (1, 8):
        width = 3 * N + 5 * level
        out.append(f"DEADMAN_DWELL pass=1 pin=13 level={level} trials=100 levels=100"
                   f" width_min={width - 1} width_max={width + 1} expected={width}")
    out.append("DEADMAN_DWELL_SLOPE pass=1 min=33 max=37 lo=33 hi=37")
    out.append(jmp or "DEADMAN_DWELL_JMP pass=1 measure=13 after=23")
    for level in range(1, 9):
        width = 3 * N + 5 * level
        reading = width - (width % 2)
        out.append(f"DEADMAN_DWELL_LEVEL pin=13 level={level} trials=20 width_min={reading}"
                   f" width_max={reading} expected={width}")
    for pin in (13, 23):
        for drive, offset in (("4mA-slow", 4), ("12mA-fast", 6)):
            for level in (1, 8):
                width = 3 * N + 5 * level
                reading = width - width % 2 + (offset + 2 * (level == 8) if pin == 23 else 0)
                out.append(f"DEADMAN_DWELL_PATH pin={pin} drive={drive} level={level} trials=20"
                           f" width_min={reading} width_max={reading} expected={width}")
    out.append("DEADMAN_RELEASE pass=1")
    out.append("DEADMAN_END pass=1 rows=9 passed=9 forced=0")
    return "\n".join(out)


def dump(edges, window=1.2):
    # As the observer reports it: three PCNT units, the profile's pin in the first.
    data = {"state": {"nonce": 1, "active": 0, "count": edges, "expired": 0, "dropped": 0,
                      "saturated": 0}, "pcnt": [edges, 0, 0], "edges": [[i, 34, (i + 1) % 2] for i in range(edges)]}
    if window is not None:
        data["window_s"] = window
    return data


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
        self.assertEqual(verify.PUSH, (3 * N + 7, 3 * N + 13 + 1008))
        self.assertEqual((verify.GATE_PUSH, verify.GATE_LATCH, verify.GATE_RESTORE), (1008, 1864, 1008))

    def test_each_violation_fails_its_row(self):
        cases = {
            "SETUP": dict(SETUP=log().splitlines()[0].split(" ", 1)[1].replace(
                "execctrl=0x0001f001", "execctrl=0x0001f021")),
            "TRIP": dict(TRIP=f"pass=1 trials=100 pulses=100 lat_min={3 * N + 6}"
                         f" lat_max=4000 lo=0 hi=0 status=0x1"),
            "CONTROL_N0": dict(CONTROL_N0="pass=1 trials=10 held=9 watch_us=2000 restore_min=80"
                               " restore_max=140 restore_hi=262 width_min=400100 width_lo=400000"),
            "PRIMASK": dict(PRIMASK=f"pass=1 trials=100 covered=100 ack_timeouts=1 proc0_expired=0 lat_min={3 * N + 60}"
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
        text = log().replace(f"width_max={3 * N + 40 + 1} expected", f"width_max={3 * N + 40 + 5} expected")
        self.assertEqual(run(text)[0]["DWELL"], "FAIL")

    def test_the_dwell_gate_reads_gpio13_and_its_slope(self):
        self.assertEqual(run(log())[0]["DWELL"], "PASS")
        on23 = log().replace("DEADMAN_DWELL pass=1 pin=13 level=1", "DEADMAN_DWELL pass=1 pin=23 level=1")
        self.assertEqual(run(on23)[0]["DWELL"], "FAIL")
        # Both widths inside ±4 but 8 cycles apart in the wrong direction: the slope fails.
        skew = log().replace(f"width_min={3 * N + 5 - 1} width_max={3 * N + 5 + 1}",
                             f"width_min={3 * N + 5 + 3} width_max={3 * N + 5 + 4}").replace(
            f"width_min={3 * N + 40 - 1} width_max={3 * N + 40 + 1}",
            f"width_min={3 * N + 40 - 4} width_max={3 * N + 40 - 3}")
        self.assertEqual(run(skew)[0]["DWELL"], "FAIL")
        self.assertEqual(run(log(jmp="DEADMAN_DWELL_JMP pass=0 measure=13 after=13"))[0]["DWELL"], "FAIL")

    def test_the_level_report_matches_even_readings(self):
        lines = [x for x in verify.excesses(log()) if "DWELL_LEVEL" in x]
        self.assertEqual(len(lines), 8)
        self.assertTrue(all(x.endswith("match=1") for x in lines))
        self.assertIn("DEADMAN_REPORT row=DWELL_LEVEL level=8 min=-1 max=-1 match=1", lines)

    def test_incomplete_or_contradicted_dwell_reports_hold_the_boot(self):
        baseline = log()
        cases = {
            "missing level": ("DEADMAN_DWELL_LEVEL pin=13 level=3", None),
            "duplicate level": ("DEADMAN_DWELL_LEVEL pin=13 level=3", "level=4"),
            "too few trials": ("DEADMAN_DWELL_LEVEL pin=13 level=3", "trials=19"),
            "even width mismatch": ("DEADMAN_DWELL_LEVEL pin=13 level=3",
                                    "width_min=3968 width_max=3968"),
            "missing path": ("DEADMAN_DWELL_PATH pin=23 drive=4mA-slow level=1", None),
            "duplicate path": ("DEADMAN_DWELL_PATH pin=23 drive=4mA-slow level=1", "drive=12mA-fast"),
            "path skew disappears": ("DEADMAN_DWELL_PATH pin=23 drive=4mA-slow level=1",
                                     "width_min=3956 width_max=3956"),
            "path skew grows": ("DEADMAN_DWELL_PATH pin=23 drive=12mA-fast level=1",
                                "width_min=3976 width_max=3976"),
            "GPIO13 varies by drive": ("DEADMAN_DWELL_PATH pin=13 drive=12mA-fast level=8",
                                       "width_min=3992 width_max=3992"),
        }
        for case, (prefix, replacement) in cases.items():
            with self.subTest(case=case):
                line = next(line for line in baseline.splitlines() if line.startswith(prefix))
                fields = dict(field.split("=", 1) for field in line.split()[1:])
                if replacement is not None:
                    fields.update(field.split("=", 1) for field in replacement.split())
                changed = " ".join([line.split()[0], *(f"{k}={v}" for k, v in fields.items())])
                results, ended, errors = run(baseline.replace(line, changed if replacement else ""))
                self.assertEqual(results["DWELL"], "PASS")
                self.assertTrue(ended)
                self.assertEqual(errors, [])
                self.assertNotEqual(set(results.values()), {"PASS"})

    def test_dwell_spread_across_boots_requires_review(self):
        first = log().replace("width_min=3955 width_max=3957", "width_min=3954 width_max=3954").replace(
            "width_min=3990 width_max=3992", "width_min=3988 width_max=3988")
        second = log().replace("width_min=3955 width_max=3957", "width_min=3958 width_max=3958").replace(
            "width_min=3990 width_max=3992", "width_min=3992 width_max=3992")
        for text in (first, second):
            self.assertEqual(run(text)[0]["DWELL"], "PASS")
            self.assertEqual(run(text)[0]["DWELL_REVIEW"], "PASS")
        results, _, _ = verify.judge(second, dump(200), dump(0), dump(2), verify.parse(first)["DWELL"])
        self.assertEqual(results["DWELL"][0], "PASS")
        self.assertEqual(results["DWELL_REVIEW"][0], "FAIL")

    def test_end_counts_and_release_must_agree(self):
        for old, new in [
            ("DEADMAN_RELEASE pass=1", ""),
            ("DEADMAN_RELEASE pass=1", "DEADMAN_RELEASE pass=0"),
            ("DEADMAN_RELEASE pass=1", "DEADMAN_RELEASE pass=1\nDEADMAN_RELEASE pass=1"),
            ("rows=9 passed=9", "rows=8 passed=8"),
            ("rows=9 passed=9", "rows=9 passed=8"),
        ]:
            with self.subTest(old=old, new=new):
                _, ended, _ = run(log().replace(old, new))
                self.assertFalse(ended)

    def test_inverted_range_fails_its_row(self):
        results, _, _ = run(log(TRIP="pass=1 trials=100 pulses=100 lat_min=6000 lat_max=0 status=0x1"))
        self.assertEqual(results["TRIP"], "FAIL")

    def test_duplicate_readback_case_fails_setup(self):
        self.assertEqual(run(log().replace("case=jointx", "case=sideset"))[0]["SETUP"], "FAIL")

    def test_restore_excess_covers_all_instruction_phases(self):
        text = log().replace("restore_min=80 restore_max=140", "restore_min=91 restore_max=91")
        self.assertIn("DEADMAN_EXCESS row=CONTROL_N0 min=82 max=86 unit=cycles",
                      verify.excesses(text))

    def test_a_readback_mismatch_fails_setup(self):
        bad = ["DEADMAN_SETUP_READBACK case=sideset pass=0 build=readback expected_exec=0x60001128"
               " read_exec=0x40001128 expected_shift=0x000c0000 read_shift=0x000c0000",
               "DEADMAN_SETUP_READBACK case=jointx pass=1 build=ok expected_exec=0x0001f790"
               " read_exec=0x0001f790 expected_shift=0x50c20000 read_shift=0x50c20000"]
        self.assertEqual(run(log(readback=bad))[0]["SETUP"], "FAIL")
        self.assertEqual(run(log(readback=bad[1:]))[0]["SETUP"], "FAIL")

    def test_a_capture_without_its_window_fails(self):
        results, _, _ = verify.judge(log(), dump(200), dump(0, window=None), dump(2))
        self.assertEqual(results["REARM"][0], "FAIL")

    def test_excess_is_reported_per_row(self):
        lines = verify.excesses(log())
        # Overhead of every trial: [shortest − interpreter max, longest − interpreter min].
        self.assertIn("DEADMAN_EXCESS row=TRIP min=47 max=109 unit=cycles", lines)
        self.assertIn("DEADMAN_EXCESS row=REARM_L0 min=50 max=150 unit=cycles", lines)
        self.assertIn("DEADMAN_EXCESS row=DWELL_L8 min=-1 max=1 unit=cycles", lines)

    def test_the_gate_not_the_excess_decides(self):
        text = log(TRIP=f"pass=1 trials=100 pulses=100 lat_min={3 * N + 60} lat_max={3 * N + 13 + 1009}"
                   " lo=0 hi=0 status=0x1")
        self.assertEqual(run(text)[0]["TRIP"], "FAIL")
        text = log(TRIP=f"pass=1 trials=100 pulses=100 lat_min={3 * N + 60} lat_max={3 * N + 13 + 1008}"
                   " lo=0 hi=0 status=0x1")
        self.assertEqual(run(text)[0]["TRIP"], "PASS")

    def test_the_excess_minimum_never_exceeds_the_maximum(self):
        text = log(TRIP=f"pass=1 trials=100 pulses=100 lat_min={3 * N + 213} lat_max={3 * N + 214}"
                   " lo=0 hi=0 status=0x1")
        line = [x for x in verify.excesses(text) if "row=TRIP" in x][0]
        self.assertEqual(line, "DEADMAN_EXCESS row=TRIP min=200 max=203 unit=cycles")

    def test_the_real_observer_reports_three_units(self):
        self.assertEqual(run(log())[0]["TRIP"], "PASS")
        bad = dump(200)
        bad["pcnt"] = [200, 1, 0]
        self.assertEqual(verify.judge(log(), bad, dump(0), dump(2))[0]["TRIP"][0], "FAIL")
        other = dump(2)
        other["edges"][0][1] = 4
        self.assertEqual(verify.judge(log(), dump(200), dump(0), other)[0]["HIZ"][0], "FAIL")

    def test_a_malformed_line_fails_its_row(self):
        results, _, _ = run(log(FORCE="pass=1"))
        self.assertEqual(results["FORCE"], "FAIL")

    def test_an_observer_window_of_5_s_fails(self):
        late = dump(0)
        late["window_s"] = 5.2
        results, _, _ = verify.judge(log(), dump(200), late, dump(2))
        self.assertEqual(results["REARM"][0], "FAIL")


class Command(unittest.TestCase):
    def page(self, abi=0x0104_4C52):
        words = [0] * (command.PAGE // 4)
        words[16] = 2
        words[0x44 // 4] = abi
        return words

    def test_only_the_board_link_page_with_the_abi_tag_is_written(self):
        self.assertIsNone(command.check(0x1F_0040_C000, 6, self.page()))
        self.assertIn("is not", command.check(0x1F_0040_D000, 6, self.page()))
        self.assertIn("ABI", command.check(0x1F_0040_C000, 6, self.page(abi=0)))
        self.assertIn("range", command.check(0x1F_0040_C000, 256, self.page()))

    def test_a_row_writes_the_command_and_reads_the_reply(self):
        words = self.page()

        class Page(list):
            def __getitem__(self, index):
                if index == command.REPLY // 4 and list.__getitem__(self, command.COMMAND // 4):
                    return command.DONE | 1 << 16 | 6
                return list.__getitem__(self, index)

        page = Page(words)
        self.assertEqual(command.run(page, 6, 1.0, 2), 1)
        self.assertEqual(list.__getitem__(page, command.COMMAND // 4), 0x444D_0006)


if __name__ == "__main__":
    unittest.main()
