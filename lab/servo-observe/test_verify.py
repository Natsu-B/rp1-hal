#!/usr/bin/env python3
"""Host tests of the servo-observe verifier on synthetic captures (no image has run on
hardware). Each rule of `verify.py` has a case here."""
from pathlib import Path
import runpy
import unittest

V = runpy.run_path(str(Path(__file__).with_name("verify.py")))
verify, worst = V["verify"], V["worst"]

# ---- wrap captures ---------------------------------------------------------------------------


def word(high, period):
    """The capture word whose decode is (high, period), rounded to the 3-cycle quantum."""
    def count(cycles):
        return ~((cycles - 8) // 3) & 0xFFFF
    return count(period) << 16 | count(high)


LOW_W, HIGH_W, PERIOD = word(2500, 10000), word(7500, 10000), 10000


def hexes(words):
    return ",".join(f"{w:08x}" for w in words)


def update(i, change=None):
    """Update `i` of the plan: from HIGH at i = 0, alternating; old, old, old, new × 5."""
    frm, to = (1875, 625) if i % 2 == 0 else (625, 1875)
    old, new = (HIGH_W, LOW_W) if frm == 1875 else (LOW_W, HIGH_W)
    f = dict(i=i, frm=frm, to=to, phase=(i // 2 * 37) % 50, issued=1, result="ok", seen=(i // 2 * 37) % 50,
             write=3, flags=0, stalled=0, words=[old, old, old] + [new] * 5)
    f.update(change or {})
    return (f"SOBS_P1_UPDATE i={f['i']} from={f['frm']} to={f['to']} phase_us={f['phase']} issued={f['issued']} "
            f"result={f['result']} seen_to_write_us={f['seen']} write_us={f['write']} flags={f['flags']} "
            f"stalled={f['stalled']} n={len(f['words'])} words={hexes(f['words'])}\n")


def edges(duty_before, duty_after, switch, offset):
    rises = [r for r in range(offset, 16000, 1000) if r >= 33]
    falls = []
    for r in range(offset - 1000, 16000, 1000):
        f = r + (duty_before if r < switch else duty_after)
        if 33 <= f < 16000:
            falls.append(f)
    return rises, falls


def window(w, change=None):
    update = w >= 8
    # Duties in samples: 625 ticks -> 250, 1875 -> 750. The swap writes at 300 µs + ...
    swaps = w - 8 + 1 if update else 0
    a, b = (625, 1875) if swaps % 2 == 0 else (1875, 625)
    old_a, old_b = (b, a) if update else (a, b)
    f = dict(w=w, kind="update" if update else "steady", a=a, b=b, issued=int(update), result="ok",
             write=(300, 302, 304) if update else (0, 0, 0), span=812, gap=1, stall_in=0, stall_done=0,
             stall_after=1, overflow=0, samples=16000, offset_a=100, offset_b=350, switch=None)
    f.update(change or {})
    switch = f["switch"] if f["switch"] is not None else (6400 if update else 10**9)
    duty = {625: 250, 1875: 750}
    ar, af = edges(duty[old_a], duty[a], switch, f["offset_a"])
    br, bf = edges(duty[old_b], duty[b], switch, f["offset_b"])
    lists = {"a_rise": ar, "a_fall": af, "b_rise": br, "b_fall": bf}
    lists.update(f.get("lists", {}))

    def show(values):
        return ",".join(map(str, values)) if values else "none"
    return (f"SOBS_P2_WINDOW w={f['w']} kind={f['kind']} a={f['a']} b={f['b']} issued={f['issued']} "
            f"result={f['result']} write_from_us={f['write'][0]} write0_us={f['write'][1]} write1_us={f['write'][2]} "
            f"span_us={f['span']} poll_gap_us={f['gap']} stall_in_window={f['stall_in']} "
            f"stall_at_done={f['stall_done']} stall_after={f['stall_after']} "
            + " ".join(f"{k}={show(v)}" for k, v in lists.items())
            + f" overflow={f['overflow']} first=32 samples={f['samples']}\n")


END_WRAP = ("SOBS_WRAP_END p1=ok p2=ok ctrl12=0x00000005 ctrl13=0x00000005 pad12=0x000000d6 pad13=0x000000d6 "
            "rio_oe=0x00000000 pad22=0x000000d6 pad23=0x000000d6 samples=900 gpio22_high=0 gpio23_high=0\n")
START_WRAP = ("SOBS_WRAP_START clk_sys=200000000 period_ticks=2500 low=625 high=1875 updates=1000 bins=50 "
              "steady_windows=8 update_windows=16 p2_sm_hz=20000000\n")


def wrap(updates=None, windows=None, steady=None, end=END_WRAP, start=START_WRAP, p1_done="ok", p2_done="ok"):
    if steady is None:
        steady = [f"SOBS_P1_STEADY duty={d} ticks={t} result=ok flags=0 stalled=0 n=64 words={hexes([w] * 64)}\n"
                  for d, t, w in (("low", 625, LOW_W), ("high", 1875, HIGH_W))]
    if updates is None:
        updates = [update(i) for i in range(1000)]
    if windows is None:
        windows = [window(w) for w in range(24)]
    return ("[12:00:00.000] SOBS_BOOT PLAT_INIT ok=1 clk_sys=200000000\n" + start + "".join(steady)
            + "".join(updates) + f"SOBS_P1_DONE result={p1_done}\n" + "".join(windows)
            + f"SOBS_P2_DONE result={p2_done}\n" + end)


def rows(image, text):
    return {name: (result, detail) for name, result, detail in verify(image, text)}


class Wrap(unittest.TestCase):
    def row(self, text, name):
        return rows("wrap", text)[name]

    def test_clean_boot_passes(self):
        out = rows("wrap", wrap())
        for name in ("p1_steady", "p1_update", "p2", "end"):
            self.assertEqual(out[name][0], "PASS", out[name])
        self.assertIn("bins_down=50 bins_up=50", out["p1_update"][1])
        self.assertIn("latency_periods=0:", out["p1_update"][1])
        self.assertIn("mixed_periods=0", out["p2"][1])

    def invalid(self, text, needle):
        out = rows("wrap", text)
        self.assertEqual(list(out), ["capture"], out)
        self.assertEqual(out["capture"][0], "INVALID")
        self.assertIn(needle, out["capture"][1])

    def test_the_capture_is_read_strictly(self):
        good = wrap()
        self.invalid(good.rstrip("\n"), "cut off")
        self.invalid(good + "RP1 panicked\n", "panic")
        lines = good.splitlines(keepends=True)
        self.invalid("".join(lines[:4] + lines[-1:] + lines[4:-1]), "expected")
        self.invalid(good.replace("updates=1000", "updates=999"), "the plan says")
        self.invalid(good.replace("SOBS_P1_UPDATE i=5 ", "SOBS_P1_UPDATE i=4 "), "update 4 where 5 belongs")
        self.invalid(good.replace(" stalled=0 n=8", " stalled=0 stalled=1 n=8", 1), "field stalled twice")
        self.invalid(good.replace(" write_us=3", "", 1), "match no record")
        self.invalid(good.replace(" write_us=3", " write_us=3 bonus=1", 1), "match no record")
        self.invalid(good.replace("issued=1", "issued=2", 1), "is not 0 or 1")
        self.invalid(good.replace("n=64 words=", "n=1 words=", 1), "64 words, n=1")
        self.invalid(good.replace("w=8 kind=update", "w=8 kind=steady", 1), "window 8 is steady")
        self.invalid(wrap(p1_done="capture_timeout"), "SOBS_P1_DONE")
        self.invalid(wrap(updates=[update(i) for i in range(999)]), "SOBS_P1_DONE")
        self.invalid(good.replace("a_rise=", "a_rise=40,", 1), "do not alternate")

    def test_p1_labels(self):
        for change, label in ((dict(words=[HIGH_W, HIGH_W, HIGH_W, word(2500, 10300)] + [LOW_W] * 4), "split"),
                              (dict(words=[HIGH_W, HIGH_W, HIGH_W, word(10000, 10000)] + [LOW_W] * 4), "split"),
                              (dict(words=[HIGH_W, HIGH_W, HIGH_W, word(5000, 10000)] + [LOW_W] * 4), "neither"),
                              (dict(words=[HIGH_W, LOW_W, HIGH_W] + [LOW_W] * 5), "new_before_write"),
                              (dict(words=[HIGH_W, HIGH_W, HIGH_W, LOW_W, HIGH_W] + [LOW_W] * 3), "revert"),
                              (dict(words=[HIGH_W] * 8), "not_seen")):
            ups = [update(i) for i in range(1000)]
            ups[10] = update(10, change)
            result, detail = self.row(wrap(updates=ups), "p1_update")
            self.assertEqual(result, "FAIL", detail)
            self.assertIn(f"update 10 1875->625: {label}", detail)

    def test_p1_issuance_and_capture(self):
        ups = [update(i) for i in range(5)] + [update(5, dict(issued=0, result="capture_timeout", words=[HIGH_W]))]
        result, detail = self.row(wrap(updates=ups, p1_done="capture_timeout"), "p1_update")
        self.assertEqual(result, "NOT_RUN", detail)
        ups[5] = update(5, dict(issued=1, result="capture_timeout", words=[HIGH_W] * 4))
        result, detail = self.row(wrap(updates=ups, p1_done="capture_timeout"), "p1_update")
        self.assertEqual(result, "NOT_RUN", detail)  # the 994 updates after it never ran
        self.assertIn("undecided=1", detail)
        ups = [update(i) for i in range(1000)]
        ups[3] = update(3, dict(flags=1))
        self.assertEqual(self.row(wrap(updates=ups), "p1_update")[0], "UNDECIDED")
        # A write whose bracket reaches the next period: latency not reported.
        ups[3] = update(3, dict(seen=47, phase=47))
        self.assertIn("latency_unresolved=1", self.row(wrap(updates=ups), "p1_update")[1])

    def test_p1_steady(self):
        bad = [f"SOBS_P1_STEADY duty=low ticks=625 result=ok flags=0 stalled=0 n=64 words={hexes([word(2600, 10000)] * 64)}\n",
               f"SOBS_P1_STEADY duty=high ticks=1875 result=ok flags=0 stalled=0 n=64 words={hexes([HIGH_W] * 64)}\n"]
        result, detail = self.row(wrap(steady=bad), "p1_steady")
        self.assertEqual(result, "FAIL", detail)

    def test_p2_update_windows(self):
        def with_window(n, change):
            ws = [window(w) for w in range(24)]
            ws[n] = window(n, change)
            return wrap(windows=ws)
        # The new duty shows before the write.
        result, detail = self.row(with_window(10, dict(switch=3400)), "p2")
        self.assertEqual(result, "FAIL", detail)
        self.assertIn("new_before_write", detail)
        # A write too early for two complete old periods before it.
        result, detail = self.row(with_window(10, dict(switch=1400, write=(60, 62, 64))), "p2")
        self.assertEqual(result, "UNDECIDED", detail)
        # Stalls inside the window, and at its end.
        self.assertEqual(self.row(with_window(10, dict(stall_in=1)), "p2")[0], "UNDECIDED")
        self.assertEqual(self.row(with_window(3, dict(stall_done=1)), "p2")[0], "UNDECIDED")
        # Not issued, and lost after the write.
        ws = [window(w) for w in range(10)] + [window(10, dict(issued=0, result="p2_update", lists={
            "a_rise": [], "a_fall": [], "b_rise": [], "b_fall": []}))]
        self.assertEqual(self.row(wrap(windows=ws, p2_done="p2_update"), "p2")[0], "NOT_RUN")
        # An early UNDECIDED window does not hide a later FAIL.
        ws = [window(w) for w in range(24)]
        ws[2] = window(2, dict(stall_in=1))
        ws[12] = window(12, dict(switch=3400))
        self.assertEqual(self.row(wrap(windows=ws), "p2")[0], "FAIL")

    def test_p2_phase_is_circular(self):
        # GPIO23 rises 1 sample before GPIO22 in some windows and 1 after in others: phases
        # 999 and 1, which are 2 apart modulo the period.
        ws = [window(w, dict(offset_b=99 if w % 2 else 101)) for w in range(24)]
        result, detail = self.row(wrap(windows=ws), "p2")
        self.assertEqual(result, "PASS", detail)
        ws = [window(w) for w in range(24)]
        ws[5] = window(5, dict(offset_b=360))
        self.assertEqual(self.row(wrap(windows=ws), "p2")[0], "FAIL")

    def test_end(self):
        self.assertEqual(self.row(wrap(end=END_WRAP.replace("pad12=0x000000d6", "pad12=0x00000056")), "end")[0], "FAIL")
        self.assertEqual(self.row(wrap(end=END_WRAP.replace("ctrl13=0x00000005", "ctrl13=0x0000c005")), "end")[0], "FAIL")
        self.assertEqual(self.row(wrap(end=END_WRAP.replace("pad22=0x000000d6", "pad22=0x00000096")), "end")[0], "UNDECIDED")
        self.assertEqual(self.row(wrap(end=END_WRAP.replace("gpio23_high=0", "gpio23_high=3")), "end")[0], "FAIL")


# ---- trips captures --------------------------------------------------------------------------

ARMED = "armed=1 arm={arm} armed_samples=1000 armed_en_high=1000 armed_pwm_high=500 armed_rises=20 armed_gap_us=2 run_words=1"
WATCH = ("watch_from_us=-40 watch_to_us={to} samples=1500 gap_before_us=2 unwitnessed=0 en_fell=1 en_last_high_us={high} en_low_us={low} "
         "en_high_after=0 pwm_high_after=0 gap_after_us=2 covered_us=1000 pwm_low=1 pwm_low_us={pwm} monitor_tick=0")
SAFE12, SAFE13 = 0x0000E000, 0x0000E005


def record(arm, reason="Latch", core="1", code="91", pin="none", register="none", blocked=1):
    return f"blocked={blocked} trip_arm={arm} reason={reason} code_core={core} code={code} pin={pin} register={register}"


def cleanup(row, rep, confirmed=1):
    return (f"SOBS_CLEANUP row={row} rep={rep} early=0 ctrl12=0x{SAFE12:08x} ctrl13=0x{SAFE13:08x} pad12=0x00000016 "
            f"pad13=0x00000016 words_safe={confirmed} low_samples=200 high_samples=0 blocked=1 confirmed={confirmed}\n")


def trip(rep, arm, **kw):
    f = dict(issued=1, acked=1, rise_seen=1, rise=2, owner_tick=0, high=1, low=3, pwm=4)
    f.update(kw)
    text = (f"SOBS_TRIP rep={rep} " + ARMED.format(arm=arm)
            + f" ready=1 issued={f['issued']} acked={f['acked']} owner_armed=1 rise_seen={f['rise_seen']} "
            f"rise_to_call_us={f['rise']} owner_tick={f['owner_tick']} "
            + WATCH.format(high=f["high"], low=f["low"], pwm=f["pwm"], to=f.get("to", f["low"] + 1000)) + " " + record(arm, **f.get("rec", {})))
    for old, new in f.get("replace", ()):
        text = text.replace(old, new)
    return text + "\n" + cleanup("trip", rep)


def audit(rep, arm, **kw):
    f = dict(readback="0x0000f000", high=2400, low=2402, pwm=2403, low_after=0)
    f.update(kw)
    text = (f"SOBS_AUDIT rep={rep} " + ARMED.format(arm=arm)
            + f" ready=1 issued=1 written=0x0000f000 readback={f['readback']} ctrl_after={f.get('ctrl_after', '0x0000e000')} "
            f"pwm_low_after_write={f['low_after']} " + WATCH.format(high=f["high"], low=f["low"], pwm=f["pwm"], to=f.get("to", f["low"] + 1000))
            + " " + record(arm, reason="PinAudit", core="none", code="none", pin="12", register="Ctrl"))
    for old, new in f.get("replace", ()):
        text = text.replace(old, new)
    return text + "\n" + cleanup("audit", rep)


def end(kind, arm):
    stop = " stop_state=Some(Stopped) stop_reason=91" if kind == "stop" else ""
    rec = record(arm, code="65535") if kind == "drop" else record(arm, reason="Conditions", core="none", code="none")
    return (f"SOBS_END kind={kind} " + ARMED.format(arm=arm) + " ready=1 issued=1 acked=1 owner_armed=1 rise_seen=0 "
            f"rise_to_call_us=0 owner_tick=0 " + WATCH.format(high=1, low=3, pwm=4, to=1003) + stop + " " + rec + "\n"
            + cleanup("end", 0))


END_TRIPS = ("SOBS_TRIPS_END samples=9000 max_gap_us=3 gpio22_high=0 gpio23_high=0 run_known=1 run12=0x00000000 "
             "run13=0x00000005 ctrl12=0x0000e000 ctrl13=0x0000e005 pad_run12=0x00000016 pad_run13=0x00000016 "
             "pad12=0x00000016 pad13=0x00000016 state=Blocked\n")


def trips(kind="drop", trips_=None, audits=None, tail=None, end_line=END_TRIPS):
    trips_ = trips_ if trips_ is not None else [trip(r, r + 1) for r in range(20)]
    audits = audits if audits is not None else [audit(r, r + 21) for r in range(20)]
    tail = tail if tail is not None else end(kind, 41)
    return ("SOBS_BOOT PLAT_INIT ok=1\n"
            f"SOBS_TRIPS_START period_ticks=2500 duty=1250 code=91 cleanup_code=193 reps=20 end={kind}\n"
            + "".join(trips_) + "".join(audits) + tail + end_line)


class Trips(unittest.TestCase):
    def out(self, text, image="trips"):
        return rows(image, text)

    def result(self, text, row, image="trips"):
        return self.out(text, image)[row]

    def test_clean_boots_pass(self):
        for image, kind in (("trips", "drop"), ("trips-stop", "stop")):
            out = self.out(trips(kind), image)
            for name in ("trip", "audit", "end", "final"):
                self.assertEqual(out[name][0], "PASS", (image, out[name]))
        self.assertIn("attribution_owner=20", self.out(trips())["trip"][1])

    def invalid(self, text, needle, image="trips"):
        out = self.out(text, image)
        self.assertEqual(out["capture"][0], "INVALID", out)
        self.assertIn(needle, out["capture"][1])

    def test_the_capture_is_read_strictly(self):
        good = trips()
        self.invalid(good, "end=drop, the image is stop", image="trips-stop")
        self.invalid(trips(trips_=[trip(0, 1)] * 20), "rep=0 where 1 belongs")
        self.invalid(good.replace("SOBS_CLEANUP row=trip rep=3", "SOBS_CLEANUP row=trip rep=4", 1), "SOBS_CLEANUP of trip 4")
        self.invalid(good.replace("owner_tick=0 ", "owner_tick=0 owner_tick=1 ", 1), "twice")
        self.invalid(good.replace(" covered_us=1000", "", 1), "match no record")
        self.invalid(good.replace("en_fell=1", "en_fell=2", 1), "not 0 or 1")
        self.invalid(good.rstrip("\n"), "cut off")
        self.invalid(good.replace("SOBS_TRIPS_END", "SOBS_ABORT row=end rep=0 reason=owner\nSOBS_TRIPS_END"), "SOBS_ABORT reason")
        self.invalid(trips(audits=[audit(r, r + 21) for r in range(19)]), "39 of 41 rows without SOBS_ABORT")

    def test_trip_rules(self):
        cases = (
            (dict(issued=0), "NOT_RUN", "not issued"),
            (dict(rise=21), "UNDECIDED", "rising edge"),
            (dict(rise_seen=0), "UNDECIDED", "rising edge"),
            (dict(high=56, low=60), "FAIL", "past the bound"),
            (dict(high=50, low=60), "UNDECIDED", "across the bound"),
            (dict(low=0), "UNDECIDED", "not after the stimulus"),
            (dict(replace=[("unwitnessed=0", "unwitnessed=3")]), "UNDECIDED", "before any high"),
            (dict(replace=[("covered_us=1000", "covered_us=900")]), "UNDECIDED", "covered"),
            (dict(replace=[("gap_after_us=2", "gap_after_us=40")]), "UNDECIDED", "covered"),
            (dict(replace=[("pwm_high_after=0", "pwm_high_after=1")]), "FAIL", "after EN fell"),
            (dict(replace=[("en_fell=1", "en_fell=0")]), "FAIL", "did not fall"),
            (dict(to=30, replace=[("en_fell=1", "en_fell=0")]), "UNDECIDED", "EN not seen low"),
            (dict(rec=dict(code="90")), "FAIL", "want Latch 1 91"),
            (dict(replace=[("armed_rises=20", "armed_rises=12")]), "FAIL", "rises"),
            (dict(replace=[("run_words=1", "run_words=0")]), "FAIL", "RUN words"),
        )
        for change, result, needle in cases:
            ts = [trip(r, r + 1) for r in range(20)]
            ts[7] = trip(7, 8, **change)
            got = self.result(trips(trips_=ts), "trip")
            self.assertEqual(got[0], result, (change, got))
            self.assertIn(needle, got[1])
        ts = [trip(r, r + 1) for r in range(20)]
        ts[2] = trip(2, 3, owner_tick=1)
        self.assertIn("attribution_ambiguous=1 attribution_owner=19", self.result(trips(trips_=ts), "trip")[1])
        # Every trial counts before the worst: an UNDECIDED one does not hide a later FAIL.
        ts[3] = trip(3, 4, rise=30)
        ts[9] = trip(9, 10, high=70, low=80)
        self.assertEqual(self.result(trips(trips_=ts), "trip")[0], "FAIL")

    def test_rows_not_armed_or_not_ready(self):
        ts = [trip(r, r + 1) for r in range(20)]
        ts[4] = "SOBS_TRIP rep=4 armed=0\n" + cleanup("trip", 4)
        ts[5] = (f"SOBS_TRIP rep=5 {ARMED.format(arm=6)} ready=0 {record(6, reason='none', core='none', code='none', blocked=0)}\n"
                 + cleanup("trip", 5))
        got = self.result(trips(trips_=ts), "trip")
        self.assertEqual(got[0], "NOT_RUN", got)
        self.assertIn("not_run=2", got[1])

    def test_an_unanswered_or_unconfirmed_row_ends_the_campaign(self):
        ts = [trip(r, r + 1) for r in range(6)] + [trip(6, 7, acked=0) + "SOBS_ABORT row=trip rep=6 reason=owner\n"]
        out = self.out(trips(trips_=ts, audits=[], tail=""))
        self.assertEqual(out["trip"][0], "NOT_RUN", out)
        self.assertIn("undecided=1", out["trip"][1])
        self.assertEqual(out["audit"][0], "NOT_RUN")
        self.assertEqual(out["end"][0], "NOT_RUN")
        ts = [trip(r, r + 1) for r in range(6)] + [trip(6, 7).replace("words_safe=1", "words_safe=0").replace(
            "confirmed=1", "confirmed=0") + "SOBS_ABORT row=trip rep=6 reason=cleanup\n"]
        out = self.out(trips(trips_=ts, audits=[], tail=""))
        self.assertEqual(out["trip"][0], "FAIL", out)
        self.assertIn("cleanup not confirmed", out["trip"][1])
        # A missing SOBS_ABORT after an unconfirmed cleanup is malformed.
        bad = trips().replace("confirmed=1\n", "confirmed=0\n", 1)
        self.invalid(bad, "no SOBS_ABORT")

    def test_audit_rules(self):
        cases = (
            (dict(readback="0x0000e000"), "UNDECIDED", "read back"),
            (dict(low_after=1), "UNDECIDED", "GPIO22 low after the write"),
            (dict(high=20, low=22, pwm=23), "UNDECIDED", "not longer than a PWM high time"),
            (dict(ctrl_after="0x0000f000"), "FAIL", "after EN fell"),
            (dict(high=6100, low=6200, pwm=6201), "FAIL", "past the bound"),
            (dict(to=6200, replace=[("en_fell=1", "en_fell=0")]), "FAIL", "did not fall by 6200"),
            # HW 2026-12-10: the capture ended on its first sample, before the write.
            (dict(to=-2, replace=[("en_fell=1", "en_fell=0")]), "UNDECIDED", "EN not seen low"),
            (dict(to=6200, replace=[("en_fell=1", "en_fell=0"), ("gap_before_us=2", "gap_before_us=90")]),
             "UNDECIDED", "EN not seen low"),
            (dict(replace=[("reason=PinAudit", "reason=Latch")]), "FAIL", "want PinAudit"),
        )
        for change, result, needle in cases:
            au = [audit(r, r + 21) for r in range(20)]
            au[11] = audit(11, 32, **change)
            got = self.result(trips(audits=au), "audit")
            self.assertEqual(got[0], result, (change, got))
            self.assertIn(needle, got[1])

    def test_end_rows(self):
        bad = trips().replace("code=65535", "code=91")
        self.assertEqual(self.result(bad, "end")[0], "FAIL")
        bad = trips("stop").replace("stop_reason=91", "stop_reason=0")
        self.assertEqual(self.result(bad, "end", "trips-stop")[0], "FAIL")
        # The stop row's record: Conditions with no pin; the earlier PinAudit on EN fails.
        self.assertEqual(self.result(trips("stop"), "end", "trips-stop")[0], "PASS")
        for old, new in (("reason=Conditions", "reason=PinAudit"),
                         ("pin=none register=none\nSOBS_CLEANUP row=end", "pin=13 register=Ctrl\nSOBS_CLEANUP row=end")):
            got = self.result(trips("stop").replace(old, new), "end", "trips-stop")
            self.assertEqual(got[0], "FAIL", (new, got))
            self.assertIn("want Conditions", got[1])

    def test_final_state(self):
        self.assertEqual(self.result(trips(end_line=END_TRIPS.replace("ctrl12=0x0000e000", "ctrl12=0x00000000")), "final")[0], "FAIL")
        self.assertEqual(self.result(trips(end_line=END_TRIPS.replace("pad13=0x00000016 state", "pad13=0x00000096 state")), "final")[0], "FAIL")
        self.assertEqual(self.result(trips(end_line=END_TRIPS.replace("gpio22_high=0", "gpio22_high=2")), "final")[0], "FAIL")
        self.assertEqual(self.result(trips(end_line=END_TRIPS.replace("max_gap_us=3", "max_gap_us=30")), "final")[0], "UNDECIDED")
        self.assertEqual(self.result(trips(end_line=END_TRIPS.replace("state=Blocked", "state=Armed")), "final")[0], "FAIL")

    def test_outcome_order(self):
        self.assertEqual(worst(["PASS", "UNDECIDED", "NOT_RUN"]), "NOT_RUN")
        self.assertEqual(worst(["NOT_RUN", "INVALID"]), "INVALID")
        self.assertEqual(worst(["INVALID", "FAIL"]), "FAIL")


if __name__ == "__main__":
    unittest.main()
