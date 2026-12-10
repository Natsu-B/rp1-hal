#!/usr/bin/env python3
"""Host tests of servo-observe/verify.py on synthetic UART0 captures (no hardware run exists):
a clean boot of each image passes, and each check fails, stays undecided or reports a row that
did not run as documented."""
import importlib.util
from pathlib import Path
import unittest

SPEC = importlib.util.spec_from_file_location("sobs_verify", Path(__file__).parent / "verify.py")
v = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(v)

LOW, HIGH, TICKS = 625, 1875, 2500
CYCLES = {LOW: 2500, HIGH: 7500}  # SM cycles at 200 MHz
PERIOD = 10000


def word(high, period):
    return ~(((period - 8) // 3) << 16 | ((high - 8) // 3)) & 0xFFFFFFFF


def hexes(pairs):
    return ",".join(f"{word(h, p):08x}" for h, p in pairs)


def update_line(i, old, new, pairs, flags=0, stalled=0, seen=10):
    return (f"SOBS_P1_UPDATE i={i} from={old} to={new} phase_us={seen} seen_to_write_us={seen} "
            f"write_us=1 flags={flags} stalled={stalled} words={hexes(pairs)}")


def good_update(i, old, new):
    # Written in period 2; the new duty from period 3 on (wrap latching).
    pairs = [(CYCLES[old], PERIOD)] * 3 + [(CYCLES[new], PERIOD)] * 5
    return update_line(i, old, new, pairs)


def window(w, kind, a, b, a_old=None, b_old=None, change_at=None, phase=300, a_period=1000):
    """Edges of 15 periods from sample 100; with `change_at`, periods from it on carry the new
    duty."""
    a_old = a if a_old is None else a_old
    b_old = b if b_old is None else b_old
    lists = {k: [] for k in ("a_rise", "a_fall", "b_rise", "b_fall")}
    for n in range(15):
        new = change_at is not None and n >= change_at
        for ch, old_d, new_d, offset, period in (("a", a_old, a, 100, a_period), ("b", b_old, b, 100 + phase, 1000)):
            start = offset + n * period
            duty = new_d if new else old_d
            lists[f"{ch}_rise"].append(start)
            lists[f"{ch}_fall"].append(start + duty * 1000 // TICKS)
    edges = " ".join(f"{k}={','.join(map(str, v))}" for k, v in lists.items())
    write = 320 if kind == "update" else 4294967295
    return (f"SOBS_P2_WINDOW w={w} kind={kind} a={a} b={b} write_at_us={write} span_us=805 "
            f"{edges} overflow=0 first=32")


def wrap_capture(updates=None, windows=None, end="SOBS_WRAP_END p1=complete p2=complete gpio22=0 gpio23=0"):
    lines = [
        "SOBS_BOOT PLAT_INIT ok=1",
        f"SOBS_WRAP_START clk_sys=200000000 period_ticks={TICKS} low={LOW} high={HIGH} "
        "p1_sm_hz=200000000 p2_sm_hz=20000000",
        f"SOBS_P1_STEADY duty=low ticks={LOW} flags=0 stalled=0 words={hexes([(2500, PERIOD)] * 63 + [(2503, 10001)])}",
        f"SOBS_P1_STEADY duty=high ticks={HIGH} flags=0 stalled=0 words={hexes([(7500, PERIOD)] * 64)}",
    ]
    if updates is None:
        updates, cur = [], HIGH
        for i in range(1000):
            nxt = LOW if cur == HIGH else HIGH
            updates.append(good_update(i, cur, nxt))
            cur = nxt
    lines += updates
    lines.append("SOBS_P1_DONE result=complete")
    if windows is None:
        windows = [window(w, "steady", LOW, HIGH) for w in range(8)]
        a, b = LOW, HIGH
        for w in range(8, 24):
            windows.append(window(w, "update", b, a, a_old=a, b_old=b, change_at=7))
            a, b = b, a
    lines += windows
    if end:
        lines.append(end)
    return "\n".join(f"[2026-12-10T00:00:00+00:00] {line}" for line in lines) + "\n"


def results(rows):
    return {name: result for name, result, _ in rows}


def reason(rows, row):
    return next(detail for name, _, detail in rows if name == row)


class Wrap(unittest.TestCase):
    def rows(self, text):
        return v.verify("wrap", text)

    def test_clean_boot_passes(self):
        rows = self.rows(wrap_capture())
        self.assertEqual(set(results(rows).values()), {"PASS"}, rows)
        self.assertIn("latency_periods=1:1000", reason(rows, "p1_update"))
        self.assertIn("phase_samples=300", reason(rows, "p2"))

    def test_neither_and_split_are_separate_failures(self):
        neither = [(2500, PERIOD)] * 3 + [(5000, PERIOD)] + [(7500, PERIOD)] * 4
        rows = self.rows(wrap_capture(updates=[update_line(0, LOW, HIGH, neither)]))
        self.assertEqual(results(rows)["p1_update"], "FAIL")
        self.assertIn(f"neither at period 1: {v.decode(word(5000, PERIOD))}", reason(rows, "p1_update"))
        split = [(2500, PERIOD)] * 3 + [(2500, 5000)] + [(7500, PERIOD)] * 4
        rows = self.rows(wrap_capture(updates=[update_line(0, LOW, HIGH, split)]))
        self.assertIn(f"split at period 1: {v.decode(word(2500, 5000))}", reason(rows, "p1_update"))

    def test_revert_not_seen_and_early_fail(self):
        revert = [(2500, PERIOD)] * 3 + [(7500, PERIOD), (2500, PERIOD)] + [(7500, PERIOD)] * 3
        self.assertIn("revert", reason(self.rows(wrap_capture(updates=[update_line(0, LOW, HIGH, revert)])), "p1_update"))
        never = [(2500, PERIOD)] * 8
        self.assertIn("not_seen", reason(self.rows(wrap_capture(updates=[update_line(0, LOW, HIGH, never)])), "p1_update"))
        early = [(2500, PERIOD), (7500, PERIOD)] + [(7500, PERIOD)] * 6
        self.assertIn("new_before_write", reason(self.rows(wrap_capture(updates=[update_line(0, LOW, HIGH, early)])), "p1_update"))

    def test_stalled_capture_is_undecided_and_missing_updates_not_run(self):
        good = [good_update(i, HIGH if i % 2 == 0 else LOW, LOW if i % 2 == 0 else HIGH) for i in range(999)]
        stalled = update_line(999, LOW, HIGH, [(2500, PERIOD)] * 8, stalled=1)
        self.assertEqual(results(self.rows(wrap_capture(updates=good + [stalled])))["p1_update"], "UNDECIDED")
        rows = self.rows(wrap_capture(updates=good[:10]))
        self.assertEqual(results(rows)["p1_update"], "NOT_RUN")

    def test_noisy_steady_capture_is_undecided(self):
        text = wrap_capture().replace(
            f"words={hexes([(7500, PERIOD)] * 64)}",
            f"words={hexes([(7500, PERIOD)] * 63 + [(7530, PERIOD)])}")
        rows = self.rows(text)
        self.assertEqual(results(rows)["p1_steady"], "UNDECIDED")
        self.assertEqual(results(rows)["p1_update"], "NOT_RUN")

    def test_wrong_period_fails(self):
        text = wrap_capture().replace(f"period_ticks={TICKS}", "period_ticks=2400")
        self.assertEqual(results(self.rows(text))["p1_steady"], "FAIL")

    def test_p2_split_phase_and_values(self):
        windows = [window(w, "steady", LOW, HIGH) for w in range(24)]
        windows[3] = window(3, "steady", LOW, HIGH, a_period=990)
        self.assertIn("split on a", reason(self.rows(wrap_capture(windows=windows)), "p2"))
        windows = [window(w, "steady", LOW, HIGH) for w in range(24)]
        windows[5] = window(5, "steady", LOW, HIGH, phase=320)
        self.assertIn("phase 300", reason(self.rows(wrap_capture(windows=windows)), "p2"))
        windows = [window(w, "steady", LOW, HIGH) for w in range(24)]
        windows[8] = window(8, "update", HIGH, LOW, a_old=LOW, b_old=HIGH, change_at=None)
        self.assertIn("not_seen", reason(self.rows(wrap_capture(windows=windows)), "p2"))

    def test_p2_mixed_periods_are_reported_not_judged(self):
        windows = [window(w, "steady", LOW, HIGH) for w in range(8)]
        for w in range(8, 24):
            # b changes one period after a.
            line = window(w, "update", HIGH, LOW, a_old=LOW, b_old=HIGH, change_at=7)
            line_b = window(w, "update", HIGH, LOW, a_old=LOW, b_old=HIGH, change_at=8)
            f, g = v.fields(line), v.fields(line_b)
            line = line.replace(f"b_fall={f['b_fall']}", f"b_fall={g['b_fall']}")
            windows.append(line)
        rows = self.rows(wrap_capture(windows=windows))
        self.assertEqual(results(rows)["p2"], "PASS", rows)
        self.assertIn("mixed_periods=16", reason(rows, "p2"))

    def test_pads_left_high_fail_and_missing_end_not_run(self):
        text = wrap_capture(end="SOBS_WRAP_END p1=complete p2=complete gpio22=1 gpio23=0")
        self.assertEqual(results(self.rows(text))["end"], "FAIL")
        self.assertEqual(results(self.rows(wrap_capture(end=None)))["end"], "NOT_RUN")

    def test_panic_fails_the_image(self):
        self.assertEqual(results(self.rows(wrap_capture() + "panicked at x\n"))["image"], "FAIL")


RECORD = " blocked=1 trip_arm={arm} reason={reason} code_core={core} code={code} pin={pin} register={register}"
ARMED = "armed=1 arm={arm} armed_samples=1000 armed_en_high=1000 armed_pwm_high=500"


def trip(rep, **over):
    f = dict(arm=rep + 1, done=1, in_high=1, en_low=1, en_low_us=3, en_high_after=0, pwm_high_after=0,
             samples=900, max_gap_us=2, reason="Latch", core=1, code=0x5B, pin="none", register="none")
    f.update(over)
    return ("SOBS_TRIP rep={rep} " + ARMED + " done={done} in_high={in_high} en_low={en_low} en_low_us={en_low_us} "
            "en_high_after={en_high_after} pwm_high_after={pwm_high_after} samples={samples} "
            "max_gap_us={max_gap_us}" + RECORD).format(rep=rep, **f)


def audit(rep, **over):
    f = dict(arm=rep + 21, restored=0, en_low=1, en_low_us=4000, pwm_high_before=900, samples_before=950,
             en_high_after=0, pwm_high_after=0, ctrl_after="0x00000000", reason="PinAudit", core="none",
             code="none", pin=12, register="Ctrl")
    f.update(over)
    return ("SOBS_AUDIT rep={rep} " + ARMED + " original=0x00000000 written=0x0000f000 ctrl_after={ctrl_after} "
            "restored={restored} en_low={en_low} en_low_us={en_low_us} pwm_high_before={pwm_high_before} "
            "samples_before={samples_before} en_high_after={en_high_after} pwm_high_after={pwm_high_after} "
            "samples=900 max_gap_us=3" + RECORD).format(rep=rep, **f)


def end_drop(**over):
    f = dict(arm=41, en_low_us=3, reason="Latch", core=1, code=0xFFFF, pin="none", register="none")
    f.update(over)
    return ("SOBS_END kind=drop " + ARMED + " done=1 en_low=1 en_low_us={en_low_us} en_high_after=0 "
            "pwm_high_after=0 samples=900 max_gap_us=2" + RECORD).format(**f)


def end_stop(**over):
    f = dict(arm=41, en_low_us=12, state="Some(Stopped)", stop_reason=0x5B, reason="Conditions", core="none",
             code="none", pin="none", register="none")
    f.update(over)
    return ("SOBS_END kind=stop " + ARMED + " done=1 en_low=1 en_low_us={en_low_us} en_high_after=0 "
            "pwm_high_after=0 samples=900 max_gap_us=2 state={state} stop_reason={stop_reason}" + RECORD).format(**f)


def trips_capture(trips=None, audits=None, end=None, final="SOBS_TRIPS_END samples=5000 gpio22_high=0 gpio23_high=0 ctrl12=0x0"):
    lines = ["SOBS_BOOT PLAT_INIT ok=1",
             "SOBS_TRIPS_START period_ticks=2500 duty=1250 code=91 reps=20 end=drop"]
    lines += [trip(r) for r in range(20)] if trips is None else trips
    lines += [audit(r) for r in range(20)] if audits is None else audits
    lines.append(end_drop() if end is None else end)
    if final:
        lines.append(final)
    return "\n".join(lines) + "\n"


class Trips(unittest.TestCase):
    def rows(self, text):
        return results(v.verify("trips", text))

    def test_clean_boot_passes(self):
        rows = v.verify("trips", trips_capture())
        self.assertEqual(set(results(rows).values()), {"PASS"}, rows)
        self.assertEqual(self.rows(trips_capture(end=end_stop()))["end"], "PASS")

    def test_bounds(self):
        self.assertEqual(self.rows(trips_capture(trips=[trip(r) for r in range(19)] + [trip(19, en_low_us=56)]))["trip"], "FAIL")
        self.assertEqual(self.rows(trips_capture(trips=[trip(r, en_low_us=55) for r in range(20)]))["trip"], "PASS")
        self.assertEqual(self.rows(trips_capture(audits=[audit(r, en_low_us=6056) for r in range(20)]))["audit"], "FAIL")
        self.assertEqual(self.rows(trips_capture(end=end_stop(en_low_us=56)))["end"], "FAIL")
        self.assertEqual(self.rows(trips_capture(end=end_drop(en_low_us=56)))["end"], "FAIL")

    def test_outputs_after_the_fall_and_records(self):
        self.assertEqual(self.rows(trips_capture(trips=[trip(0, pwm_high_after=1)] + [trip(r) for r in range(1, 20)]))["trip"], "FAIL")
        self.assertEqual(self.rows(trips_capture(trips=[trip(r, code=1) for r in range(20)]))["trip"], "FAIL")
        self.assertEqual(self.rows(trips_capture(audits=[audit(r, reason="Latch") for r in range(20)]))["audit"], "FAIL")
        self.assertEqual(self.rows(trips_capture(audits=[audit(r, ctrl_after="0x0000f000") for r in range(20)]))["audit"], "FAIL")
        self.assertEqual(self.rows(trips_capture(end=end_drop(code=0x5B)))["end"], "FAIL")
        self.assertEqual(self.rows(trips_capture(end=end_stop(state="None")))["end"], "FAIL")

    def test_restored_audit_fails(self):
        self.assertEqual(self.rows(trips_capture(audits=[audit(0, restored=1, en_low=0)] + [audit(r) for r in range(1, 20)]))["audit"], "FAIL")

    def test_stimulus_not_happened_is_not_run(self):
        rows = self.rows(trips_capture(trips=["SOBS_TRIP rep=0 armed=0"] + [trip(r) for r in range(1, 20)]))
        self.assertEqual(rows["trip"], "NOT_RUN")
        self.assertEqual(self.rows(trips_capture(audits=[audit(r) for r in range(5)]))["audit"], "NOT_RUN")
        self.assertEqual(self.rows(trips_capture(end="SOBS_END kind=drop armed=0"))["end"], "NOT_RUN")
        self.assertEqual(self.rows("SOBS_BOOT\n"), {"trips": "NOT_RUN"})

    def test_undecided(self):
        self.assertEqual(self.rows(trips_capture(trips=[trip(r, in_high=0) for r in range(20)]))["trip"], "UNDECIDED")
        self.assertEqual(self.rows(trips_capture(audits=[audit(r, pwm_high_before=0) for r in range(20)]))["audit"], "UNDECIDED")

    def test_unarmed_output_and_final_pads_fail(self):
        bad = trip(0).replace("armed_en_high=1000", "armed_en_high=999")
        self.assertEqual(self.rows(trips_capture(trips=[bad] + [trip(r) for r in range(1, 20)]))["trip"], "FAIL")
        final = "SOBS_TRIPS_END samples=5000 gpio22_high=0 gpio23_high=3 ctrl12=0x0"
        self.assertEqual(self.rows(trips_capture(final=final))["final"], "FAIL")
        self.assertEqual(self.rows(trips_capture(final=None))["final"], "NOT_RUN")

    def test_worst_outcome_and_exit_status(self):
        self.assertEqual(v.worst(["PASS", "UNDECIDED", "NOT_RUN"]), "NOT_RUN")
        self.assertEqual(v.worst(["PASS", "NOT_RUN", "FAIL"]), "FAIL")


if __name__ == "__main__":
    unittest.main()
