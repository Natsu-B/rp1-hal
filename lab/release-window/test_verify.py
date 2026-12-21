#!/usr/bin/env python3
"""Host tests of the release-window verifier on synthetic captures (no image has run on
hardware). Clean images of both kinds pass; every rule has a failing, undecided or invalid
case, including the adversarial cases README.md lists."""
from bisect import bisect_right
import copy
from fractions import Fraction
from pathlib import Path
import runpy
import unittest

V = runpy.run_path(str(Path(__file__).with_name("verify.py")))
verify, IMAGES, N0 = V["verify"], V["IMAGES"], V["N0"]


SENTINEL, POISON, E_WORDS, HB = V["SENTINEL"], V["POISON"], V["E_WORDS"], V["HB"]

RISE_D, FALL_D = 5, 7  # pad -> input delays of the fixture (inside B1's bounds)
C = 50_000  # CPU chain time of T0
RHO = 199.8
COMMIT = "0123abcd4567" * 3 + "0123"
MS = 200_000  # cycles per ms at the nominal clock


def encode(changes, t_end, n0=N0):
    """The words program L pushes for input `changes` [(cycle, level)] up to sample `t_end`."""
    times = [t for t, _ in changes]

    def pin(t):
        i = bisect_right(times, t)
        return changes[i - 1][1] if i else 0

    words, high, seg, base = [], 0, V["FIRST_SAMPLE"], 0
    while True:
        k = 0 if pin(seg) != high else None
        if k is None:
            for e in times[bisect_right(times, seg):]:
                kk = -(-(e - seg) // 2)
                if kk > base:
                    break
                if pin(seg + 2 * kk) != high:
                    k = kk
                    break
        if k is None:
            s = seg + 2 * base
            if s > t_end:
                return words
            words.append((~n0 & 0xFFFF_FFFF) if not high else 0xFFFF_FFFF)
            seg, base = s + 6, n0
        else:
            s = seg + 2 * k
            if s > t_end:
                return words
            words.append(base - k)
            high ^= 1
            seg, base = s + (4 if high else 5), n0


class Plan:
    """One row's waveform (pad highs), stamps (PIO time) and records."""

    def __init__(self, image, row, kind, phase_bin=None):
        self.phase_bin = phase_bin
        cfg = IMAGES[image]
        self.image, self.row, self.kind, self.cfg = image, row, kind, cfg
        self.highs0, self.highs1, self.stamps = [], [], {}
        self.rho, self.checkpoint, self.guard = RHO, 10 * MS, {}  # CP_US
        self.cp_cap = 208  # STAMPS - NAMED; None only for verifier-only cases
        self.refused, self.deadline, self.words, self.extra = None, None, {}, []
        self.end = dict(pc0=4, pc1=4, fdebug="00000000", done0=1, done1=1, fill0_us=40, fill1_us=40,
                        gate=3, reclaim0="ok", reclaim1="ok")
        if kind == "preflight":
            self.bracket("start", -100, 200)
            self.stop = 40 * MS
            self.bracket("stop", self.stop)
            self.pre = dict(force=1, input22=1, input23=1, low=1, cfg_changes=0, ok=1)
            return
        if kind == "final":
            self.bracket("fstart", -2000)
            self.bracket("start", -100, 200)
            self.bracket("fend", 11 * MS)
            self.stop = 40 * MS
            self.bracket("stop", self.stop)
            self.final = dict(start_state="blocked", end_state="idle", start_safe=1, end_safe=1,
                              inflight=0, ack=1, forced=1, cfg_changes=0)
            return
        self.arms = dict(ref=2 * row, rel=2 * row + 1)
        self.actions = dict(stale="ok", check="ok" if kind == "release" else "none",
                            steps="none" if kind == "release" else "ok,ok,ok,ok,ok,ok")
        self.readback = dict(duty=cfg["stale"], en=1, mode=1, range=cfg["R"] - 1, upd_clear=1)
        self.owner = dict(pwm_writes=0, svc_request=40, prep_arm=2 * row + 1, svc_idle=41,
                          idle_phase="preparing", duty0=1, svc_prep=42, svc_armed=42, prep_phase="preparing",
                          armed_arm=2 * row + 1, poll_ok=1, cfg_changes=0)
        self.cleanup = dict(words_safe=1, low=1, blocked=1, confirmed=1, fallback=0)
        self.build()

    def bracket(self, name, at, width=300):
        self.stamps[name + "_lo"], self.stamps[name + "_hi"] = at, at + width

    def build(self):
        cfg, R4 = self.cfg, 4 * self.cfg["R"]
        st, ck = 4 * cfg["stale"], 4 * cfg["check"]
        self.bracket("start", -100, 200)
        self.highs1.append([1_000_000, None])  # A_ref released
        self.bracket("stale", 2_000_000)
        w0 = 2_001_500
        self.w0 = w0
        trip_after = 2_000_300 + (cfg["K"] + 1) * R4
        n_t = next(n for n in range(100) if w0 + n * R4 > trip_after)
        for n in range(n_t + 1):
            self.highs0.append([w0 + n * R4, w0 + n * R4 + st])
        trip = w0 + n_t * R4 + 300
        self.bracket("ref", trip)
        self.trip_index = len(self.highs0) - 1
        self.highs0[-1][1] = trip + 150
        self.highs1[-1][1] = trip + 150
        self.ref_trip = trip
        b = self.row % 10 if self.phase_bin is None else self.phase_bin
        m = (200_000_000 - w0) // R4
        idle = w0 + m * R4 + int((b + 0.5) * R4 / 10) - 150
        self.bracket("idle", idle)
        prep = idle + 300 + (cfg["settle_us"] + 2) * 200
        self.bracket("prep", prep, 400)
        rise = idle + (cfg["settle_us"] + 15) * 200
        self.en_rise = rise
        self.highs1.append([rise, None])
        self.bracket("armed", rise + 1000, 200)
        start = rise + 1200 + cfg["H"] * R4 + 500
        wraps = lambda a, z: [w0 + n * R4 for n in range((a - w0) // R4 + 1, (z - w0) // R4 + 1)]
        if self.kind == "release":
            self.bracket("check", start)
            cleanup = start + 300 + (cfg["K2"] + 3) * R4
            for w in wraps(start + 300, cleanup):
                self.highs0.append([w, w + ck])
        else:
            steps = [(1, st, 8), (2, 400, 16), (3, 40, 16), (4, 8, 16), (5, st, 4), (6, 0, 4)]
            at = start
            for n, width, periods in steps:
                self.bracket(f"s{n}", at)
                end = at + 300 + periods * R4
                for w in wraps(at + 300, end):
                    if width:
                        self.highs0.append([w, w + width])
                at = end
            cleanup = at + 1000
        self.bracket("cleanup", cleanup, 2000)
        force = cleanup + 500
        for h in self.highs0:
            if h[0] < force < h[1]:
                h[1] = force
        self.highs0 = [h for h in self.highs0 if h[0] < force]
        self.highs1[-1][1] = force
        self.stop = cleanup + 2000 + 26 * 201 * 1000
        self.bracket("stop", self.stop)

    @staticmethod
    def changes(highs):
        out = []
        for r, f in sorted(highs):
            out.append((r + RISE_D, 1))
            if f is not None:
                out.append((f + FALL_D, 0))
        return out

    def stream(self, sm):
        if sm in self.words:
            return self.words[sm]
        words = encode(self.changes(self.highs0 if sm == 0 else self.highs1), self.stop)
        e = E_WORDS[sm]
        return (words + [SENTINEL] * e)[:e]

    def stamp_lines(self):
        named = sorted((at, name) for name, at in self.stamps.items())
        first = named[0][0]
        cps = [(c, "cp") for c in range(first + self.checkpoint, self.stop, self.checkpoint)]
        out, kept = [], []
        for at, name in sorted(named + cps):
            # The producer's stamp store: checkpoints stop at STAMPS - NAMED = 208 entries,
            # named stamps at 256.
            if self.cp_cap is None or len(kept) < (self.cp_cap if name == "cp" else 256):
                kept.append((at, name))
        for i, (at, name) in enumerate(kept):
            cpu = at + C
            timer = lambda x: 1_000_000 + int(x / self.rho)
            ta, tb = timer(cpu - 40), timer(cpu + 40)
            tb += self.guard.get(name, 0)
            out.append(f"RWIN_S row={self.row} i={i} name={name} ta={ta} "
                       f"cvr={(10**6 * 7 - cpu) % 10**6} tb={tb}")
        return out

    def render(self):
        r = self.row
        rec = lambda kind, d: f"RWIN_{kind} row={r} " + " ".join(f"{k}={v}" for k, v in d.items())
        lines = [f"RWIN_ROW row={r} kind={self.kind}"]
        if self.deadline:
            return lines + [f"RWIN_DEADLINE row={r} phase={self.deadline}",
                            rec("CLEANUP", self.cleanup), f"RWIN_ROW_END row={r}"]
        if self.refused:
            return lines + [f"RWIN_REFUSED row={r} reason={self.refused}", f"RWIN_ROW_END row={r}"]
        lines += self.stamp_lines()
        if self.kind == "preflight":
            lines.append(rec("PREFLIGHT", self.pre))
        elif self.kind == "final":
            lines.append(rec("FINAL", self.final))
        else:
            lines += [rec("ARMS", self.arms), rec("ACTIONS", self.actions),
                      rec("READBACK", self.readback), rec("OWNER", self.owner),
                      rec("CLEANUP", self.cleanup)]
        lines.append(rec("END_CAPTURE", self.end))
        for sm in (0, 1):
            if self.end[f"reclaim{sm}"] != "ok":
                continue  # the producer prints no words without the claims back
            words = self.stream(sm)
            for at in range(0, len(words), 32):
                lines.append(f"RWIN_CAP row={r} sm={sm} at={at} "
                             f"words={','.join(f'{w:08x}' for w in words[at:at + 32])}")
        return lines + self.extra + [f"RWIN_ROW_END row={r}"]


def config(image, **change):
    cfg = IMAGES[image]
    f = dict(R=cfg["R"], stale=cfg["stale"], check=cfg["check"], settle_us=cfg["settle_us"],
             k=cfg["K"], h=cfg["H"], k2=cfg["K2"], n0=f"{N0:08x}", e0=E_WORDS[0], e1=E_WORDS[1],
             offset=0, program=",".join(f"{w:04x}" for w in V["PROGRAM"]),
             rows=len(V["schedule"](image)), tick_cycles=50,
             tick_ctrl=3, rvr=999_999, csr=7)
    f.update(change)
    return "RWIN_CONFIG " + " ".join(f"{k}={v}" for k, v in f.items())


CACHE = {}


def plans(image):
    if image not in CACHE:
        CACHE[image] = [Plan(image, i, k) for i, k in enumerate(V["schedule"](image))]
    return copy.deepcopy(CACHE[image])


def stall(p, reclaim):
    """The row as emitted after an unconfirmed cleanup: no fill, and the transfers either
    cancelled (no words) or complete on their own with their unwritten poison tail."""
    p.cleanup = dict(words_safe=0, low=0, blocked=0, confirmed=0, fallback=1)
    p.end.update(done0=0, done1=0, fill0_us=0, fill1_us=0, reclaim0=reclaim, reclaim1=reclaim)
    for sm in (0, 1):
        words = encode(p.changes(p.highs0 if sm == 0 else p.highs1), p.stop)
        p.words[sm] = (words + [POISON] * E_WORDS[sm])[:E_WORDS[sm]]


def log(image, ps=None, cfg=None, terminal=None, boot=None):
    ps = plans(image) if ps is None else ps
    lines = ["noise before the boot", boot or f"RWIN_BOOT image={image} commit={COMMIT}",
             cfg or config(image)]
    for p in ps:
        lines += p.render()
    lines.append(terminal or f"RWIN_END rows={len(ps)} log_errors=0")
    return "\n".join(lines) + "\n"


def run(image, ps=None, commit=COMMIT, **kw):
    out, result = verify(log(image, ps, **kw), image, commit)
    return result, out


def verdict(out, row):
    return next(l for l in out if l.startswith(f"RWIN_VERDICT row={row} "))


def field(line, key):
    return dict(p.split("=", 1) for p in line.split() if "=" in p)[key]


class Clean(unittest.TestCase):
    def test_fast_passes(self):
        result, out = run("fast")
        self.assertEqual(result, "PASS", "\n".join(l for l in out if "result=PASS" not in l))

    def test_slow_passes(self):
        result, out = run("slow")
        self.assertEqual(result, "PASS", "\n".join(l for l in out if "result=PASS" not in l))

    def test_phase_coverage_required_for_slow_only(self):
        # Every release row's φ_I in bin 0: the bins are missed. fast reports them only.
        for image, want in (("fast", "PASS"), ("slow", "UNDECIDED")):
            ps = [Plan(image, i, k, phase_bin=0) for i, k in enumerate(V["schedule"](image))]
            result, out = run(image, ps)
            self.assertEqual(result, want, image)
            cov = next(l for l in out if l.startswith("RWIN_COVERAGE"))
            self.assertIn("met=0", cov)
            self.assertIn(f"required={int(image == 'slow')}", cov)

    def test_reported_measurements(self):
        _, out = run("fast")
        line = verdict(out, 1)
        for key in ("age_us", "bin", "phi_i", "phi_r", "start_width"):
            self.assertIn(f" {key}=", line)
        line = verdict(out, 7)
        self.assertIn("step3_pulses=", line)


class Mutate(unittest.TestCase):
    image, release, control = "fast", 1, 7

    def judge(self, row, fn, image=None):
        image = image or self.image
        ps = plans(image)
        fn(ps[row])
        result, out = run(image, ps)
        return result, verdict(out, row), out

    def expect(self, row, fn, row_result, image_result=None, check=None):
        result, line, out = self.judge(row, fn)
        self.assertEqual(field(line, "result"), row_result, line)
        if image_result:
            self.assertEqual(result, image_result, line)
        if check:
            self.assertIn(f"{check[0]}={check[1]}", line)
        return line

    # ---- R1 --------------------------------------------------------------------------------
    def test_stale_high_after_release_fails_and_is_classified(self):
        line = self.expect(self.release, lambda p: p.highs0.append(
            [p.en_rise + 2000, p.en_rise + 2000 + 4 * p.cfg["stale"]]), "FAIL", "FAIL", ("R1", "FAIL"))
        self.assertIn("r1_highs=stale", line)

    def test_runt_fails_and_is_classified(self):
        line = self.expect(self.release, lambda p: p.highs0.append([p.en_rise + 2000, p.en_rise + 2040]),
                           "FAIL", "FAIL", ("R1", "FAIL"))
        self.assertIn("r1_highs=runt", line)

    def test_high_while_forced_fails(self):
        self.expect(self.release, lambda p: p.highs0.append([p.ref_trip + 50_000, p.ref_trip + 50_100]),
                    "FAIL", "FAIL", ("R1", "FAIL"))

    def test_pulse_below_aperture_can_vanish(self):
        seen = set()
        for x in range(4):
            _, line, _ = self.judge(self.release, lambda p: p.highs0.append(
                [p.en_rise + 2000 + x, p.en_rise + 1999 + x]))
            seen.add(field(line, "result"))
        self.assertIn("PASS", seen)
        self.assertLessEqual(seen, {"PASS", "FAIL"})

    def test_valid_fail_beside_missing_evidence(self):
        def both(p):
            p.highs0.append([p.en_rise + 2000, p.en_rise + 2040])
            p.end["fdebug"] = "00000002"  # SM1 stalled: EN untrusted
        self.expect(self.release, both, "FAIL", "FAIL", ("R3", "UNDECIDED"))

    def test_no_fail_from_an_untrusted_stream(self):
        def both(p):
            p.highs0.append([p.en_rise + 2000, p.en_rise + 2040])
            p.end["fdebug"] = "00000001"
        self.expect(self.release, both, "UNDECIDED", None, ("R1", "UNDECIDED"))

    def test_fail_in_prefix_survives_overlength(self):
        def long(p):
            p.highs0.append([p.en_rise + 2000, p.en_rise + 2040])
            w = encode(p.changes(p.highs0), p.stop + 900 * HB)[:E_WORDS[0]]
            _, t_last, _ = V["decode"](w)
            p.stop = t_last + 1000
            p.bracket("stop", p.stop)
            p.words[0] = w
            p.cp_cap = None  # verifier-only: longer than the producer's checkpoints reach
        line = self.expect(self.release, long, "FAIL", "FAIL", ("R1", "FAIL"))
        self.assertIn("overlength", line)

    # ---- capture --------------------------------------------------------------------------
    def test_identical_first_zero_words(self):
        for sm in (0, 1):
            self.expect(self.release, lambda p: p.words.update({sm: [0] + p.stream(sm)[1:]}), "INVALID")

    def test_first_high_tag(self):
        self.expect(self.release, lambda p: p.words.update({1: [0xFFFF_FFFF] + p.stream(1)[1:]}),
                    "INVALID")

    def test_poison(self):
        def poison(p):
            w = p.stream(0)
            w[5] = POISON
            p.words[0] = w
        self.expect(self.release, poison, "INVALID")

    def test_word_after_sentinel(self):
        def tail(p):
            w = p.stream(0)
            w[-1] = 0xFFF0_0000
            p.words[0] = w
        self.expect(self.release, tail, "INVALID")

    def test_value_above_n0(self):
        def bad(p):
            w = p.stream(1)
            w[3] = N0 + 1
            p.words[1] = w
        self.expect(self.release, bad, "INVALID")

    def test_dropped_heartbeat(self):
        def drop(p):
            w = p.stream(1)
            i = w.index(SENTINEL) - 1
            p.words[1] = w[:i] + w[i + 1:] + [SENTINEL]
        line = self.expect(self.release, drop, "UNDECIDED")
        self.assertIn("dropped", line)

    def test_last_push_after_the_stop(self):
        def late(p):
            p.words[1] = (encode(p.changes(p.highs1), p.stop + 3 * HB) + [SENTINEL] * E_WORDS[1])[:E_WORDS[1]]
        self.expect(self.release, late, "INVALID")

    def test_last_sample_before_t_need(self):
        def early(p):
            p.words[1] = (encode(p.changes(p.highs1), p.stamps["cleanup_hi"] - HB // 2)
                          + [SENTINEL] * E_WORDS[1])[:E_WORDS[1]]
        self.expect(self.release, early, "UNDECIDED")

    def test_no_sentinel(self):
        def full(p):
            w = p.stream(0)
            p.words[0] = [x if x != SENTINEL else 0xFFF0_0000 for x in w]
        # Tags appended after the stop: the decoder places them after the stop.
        self.expect(self.release, full, "INVALID")

    def test_stall_at_the_stop(self):
        self.expect(self.release, lambda p: p.end.update(fdebug="00000001"), "UNDECIDED")

    def test_record_pc_at_the_stop(self):
        self.expect(self.release, lambda p: p.end.update(pc1=15), "UNDECIDED")

    def test_relocated_record_pc(self):
        def moved(p):
            p.end.update(pc0=23)  # local 19 at offset 4
        ps = plans(self.image)
        moved(ps[self.release])
        for p in ps:
            p.end["pc0"] = p.end["pc0"] + 4 if p is not ps[self.release] else 23
            p.end["pc1"] += 4
        result, out = run(self.image, ps, cfg=config(self.image, offset=4, program=",".join(
            f"{w:04x}" for w in V["relocated"](4))))
        self.assertIn("result=UNDECIDED", verdict(out, self.release))

    def test_start_gate_not_proved(self):
        for gate in (0, 1, 2):
            self.expect(self.release, lambda p: p.end.update(gate=gate), "UNDECIDED")

    def test_pc_outside_program(self):
        self.expect(self.release, lambda p: p.end.update(pc0=25), "INVALID")

    def test_fill_not_completed(self):
        self.expect(self.release, lambda p: p.end.update(done0=0, fill0_us=0), "UNDECIDED")

    def test_fill_deadline_boundary(self):
        # The producer accepts only after < 1000: 999 is the last value, 1000 cannot be printed.
        self.expect(self.release, lambda p: p.end.update(fill0_us=999), "PASS")
        _, line, _ = self.judge(self.release, lambda p: p.end.update(fill1_us=1000))
        self.assertEqual(field(line, "integrity"), "INVALID")

    def test_fill_time_without_completion(self):
        _, line, _ = self.judge(self.release, lambda p: p.end.update(done0=0))
        self.assertEqual(field(line, "integrity"), "INVALID")

    def test_unconfirmed_reclaim(self):
        # A transfer that did not return its claims: the producer prints no words for it, the
        # row is UNDECIDED and the campaign must abort with `reclaim` right after it.
        for rc in ("cancelled", "lost", "error"):
            ps = plans("fast")[:2]
            ps[1].end.update(reclaim1=rc)
            result, out = run("fast", ps, terminal="RWIN_ABORT row=1 reason=reclaim")
            self.assertEqual(result, "UNDECIDED", rc)
            line = verdict(out, 1)
            self.assertIn("capture1=UNDECIDED", line)
            self.assertIn("integrity=valid", line)
            # Not followed by its abort, or words printed for it anyway: INVALID.
            self.assertEqual(run("fast", ps)[0], "INVALID", rc)

    def test_words_for_a_lost_stream_are_invalid(self):
        ps = plans("fast")[:2]
        ps[1].end.update(reclaim0="lost")
        text = log("fast", ps, terminal="RWIN_ABORT row=1 reason=reclaim")
        words = ",".join(["fffffffe"] * 8)
        i = text.index("RWIN_ROW_END row=1")
        bad = text[:i] + f"RWIN_CAP row=1 sm=0 at=0 words={words}\n" + text[i:]
        out, result = verify(bad, "fast", COMMIT)
        self.assertIn("integrity=INVALID", verdict(out, 1))

    def test_short_tail(self):
        def short(p):
            p.stop = p.stamps["cleanup_hi"] + 20 * MS
            p.bracket("stop", p.stop)
        self.expect(self.release, short, "UNDECIDED", None, ("tail", "UNDECIDED"))

    def test_row_over_the_capture_budget(self):
        def long(p):
            p.stop = 2_100_000 * 201
            p.bracket("stop", p.stop)
            # Verifier-only: the producer's checkpoints run out before 2 s (see
            # test_longest_slow_control_row_fits), so the budget check is defense in depth.
            p.cp_cap = None
            w0 = encode(p.changes(p.highs0), p.stop)
            p.words[0] = (w0 + [SENTINEL] * E_WORDS[0])[:E_WORDS[0]]
        line = self.expect(self.release, long, "UNDECIDED")
        self.assertIn("capture_budget", line)

    # ---- clock ----------------------------------------------------------------------------
    def test_stamp_split_by_an_interrupt(self):
        self.expect(self.release, lambda p: p.guard.update(idle_hi=5001), "UNDECIDED",
                    None, ("timing", "UNDECIDED"))

    def test_link_beyond_the_cap(self):
        self.expect(self.release, lambda p: setattr(p, "checkpoint", 21 * MS), "UNDECIDED")

    def test_links_needing_k_3_to_5(self):
        self.expect(self.release, lambda p: setattr(p, "checkpoint", 19 * MS), "PASS")

    def test_wrong_clock_ratio(self):
        self.expect(self.release, lambda p: setattr(p, "rho", 197.0), "INVALID")

    def test_configuration_change(self):
        self.expect(self.release, lambda p: p.owner.update(cfg_changes=1), "INVALID")

    def test_reversed_bracket(self):
        def rev(p):
            p.stamps["idle_lo"], p.stamps["idle_hi"] = p.stamps["idle_hi"], p.stamps["idle_lo"]
        self.expect(self.release, rev, "INVALID")

    def test_age_threshold_uses_the_row_ratio(self):
        # Age exactly at settle - 1 µs plus a few cycles: decided with the measured ratio.
        def edge(p):
            p.highs1[-1][0] = p.stamps["idle_hi"] + 100 * 200 - 100
            p.bracket("prep", p.highs1[-1][0] - 2000, 400)
        self.expect(self.release, edge, "UNDECIDED", None, ("R2", "UNDECIDED"))

    # ---- stale proof, EN ------------------------------------------------------------------
    def test_missing_reference_pulse(self):
        self.expect(self.release, lambda p: p.highs0.pop(3), "UNDECIDED", None, ("P2", "UNDECIDED"))

    def test_wrong_reference_period(self):
        def period(p):
            for i, h in enumerate(p.highs0[1:8], 1):
                h[0] += 60 * i
                h[1] += 60 * i
        self.expect(self.release, period, "UNDECIDED", None, ("P2", "UNDECIDED"))

    def test_reference_trip_in_a_low(self):
        self.expect(self.release, lambda p: p.highs0[p.trip_index].__setitem__(1, p.ref_trip - 280),
                    "UNDECIDED", None, ("P3", "UNDECIDED"))

    def test_short_baseline(self):
        def short(p):
            p.bracket("idle", p.stamps["ref_hi"] + 4 * p.cfg["R"])
        self.expect(self.release, short, "UNDECIDED", None, ("P3", "UNDECIDED"))

    def test_poll_failed(self):
        self.expect(self.release, lambda p: p.owner.update(poll_ok=0), "UNDECIDED", None,
                    ("P3", "UNDECIDED"))

    def test_wrong_duty_readback(self):
        self.expect(self.release, lambda p: p.readback.update(duty=0), "UNDECIDED", None,
                    ("P4", "UNDECIDED"))

    def test_service_between_idle_and_prepared(self):
        self.expect(self.release, lambda p: p.owner.update(svc_prep=43), "UNDECIDED", None,
                    ("P6", "UNDECIDED"))

    def test_armed_for_another_arm(self):
        self.expect(self.release, lambda p: p.owner.update(armed_arm=999), "UNDECIDED", None,
                    ("P6", "UNDECIDED"))

    def test_armed_without_rise(self):
        self.expect(self.release, lambda p: setattr(p, "highs1", p.highs1[:1]), "FAIL", "FAIL",
                    ("R3", "FAIL"))

    def test_armed_without_rise_for_another_arm(self):
        def wrong(p):
            p.highs1 = p.highs1[:1]
            p.owner.update(armed_arm=p.arms["ref"])
        self.expect(self.release, wrong, "UNDECIDED", None, ("R3", "UNDECIDED"))

    def test_reference_fall_before_the_trip(self):
        self.expect(self.release, lambda p: p.highs1[0].__setitem__(1, p.ref_trip - 5000),
                    "UNDECIDED", None, ("R3", "UNDECIDED"))

    def test_en_fall_after_the_cleanup_bracket(self):
        def late(p):
            p.highs1[-1][1] = p.stamps["cleanup_hi"] + 5000
        self.expect(self.release, late, "UNDECIDED", None, ("R3", "UNDECIDED"))

    def test_witnessed_high_under_an_unconfirmed_cleanup_is_not_judged(self):
        def both(p):
            p.cleanup.update(blocked=0, confirmed=0, fallback=1)
            p.highs0.append([p.en_rise + 2000, p.en_rise + 2000 + 4 * p.cfg["stale"]])
        result, line, _ = self.judge(self.release, both)
        self.assertNotIn("FAIL", line)

    def test_missing_k1_pulse_without_en_evidence(self):
        def miss(p):
            lo = p.stamps["s1_hi"] + 4 * p.cfg["R"]
            p.highs0 = [h for h in p.highs0 if not lo < h[0] < p.stamps["s2_lo"]]
            p.end.update(pc1=7)  # EN stream stopped at a record PC: not trusted
        self.expect(self.control, miss, "UNDECIDED", None, ("K1", "UNDECIDED"))

    def test_two_pulses_in_one_slot_are_ambiguous(self):
        def double(p):
            lo = p.stamps["s2_hi"] + 3 * 4 * p.cfg["R"]
            h = next(h for h in p.highs0 if h[0] > lo)
            p.highs0.append([h[1] + 10, h[1] + 20])
        # A pulse off the wraps is period evidence (K4), not a K2 width FAIL.
        line = self.expect(self.control, double, "UNDECIDED", None, ("K4", "UNDECIDED"))
        self.assertNotIn("K2=FAIL", line)

    def test_step5_without_pulses_is_no_period_evidence(self):
        def empty(p):
            p.highs0 = [h for h in p.highs0
                        if not p.stamps["s5_hi"] < h[0] < p.stamps["s6_lo"]]
        self.expect(self.control, empty, "UNDECIDED", None, ("K4", "UNDECIDED"))

    def test_two_en_rises(self):
        def two(p):
            r = p.en_rise
            p.highs1[-1][0] = r + 4000
            p.highs1.insert(-1, [r, r + 2000])
        self.expect(self.release, two, "FAIL", "FAIL", ("R3", "FAIL"))

    def test_en_carried_high(self):
        def carried(p):
            p.highs1 = [[p.highs1[0][0], p.highs1[1][1]]]
        self.expect(self.release, carried, "UNDECIDED", None, ("R3", "UNDECIDED"))

    def test_en_rise_straddling_prepared(self):
        def straddle(p):
            p.highs1[-1][0] = p.stamps["prep_lo"] - 5
        self.expect(self.release, straddle, "UNDECIDED", None, ("R3", "UNDECIDED"))

    def test_en_rise_before_prepared(self):
        def early(p):
            p.highs1[-1][0] = p.stamps["prep_lo"] - 3000
        self.expect(self.release, early, "FAIL", "FAIL", ("R3", "FAIL"))

    def test_en_falls_before_cleanup(self):
        self.expect(self.release, lambda p: p.highs1[-1].__setitem__(1, p.stamps["cleanup_lo"] - 5000),
                    "FAIL", "FAIL", ("R3", "FAIL"))

    def test_age_below_settle(self):
        def early(p):
            p.highs1[-1][0] = p.stamps["prep_hi"] + 100
            p.bracket("idle", p.highs1[-1][0] - 90 * 200 - 300)
        self.expect(self.release, early, "FAIL", None, ("R2", "FAIL"))

    def test_short_hold(self):
        self.expect(self.release, lambda p: p.bracket("armed", p.stamps["check_lo"] - 1000, 200),
                    "UNDECIDED", None, ("hold", "UNDECIDED"))

    def test_refused_check(self):
        line = self.expect(self.release, lambda p: p.actions.update(check="err"), "UNDECIDED")
        self.assertIn("counts=0", line)

    def test_check_slot_missing(self):
        def miss(p):
            lo = p.stamps["check_hi"] + 3 * 4 * p.cfg["R"]
            p.highs0 = [h for h in p.highs0 if not lo < h[0] < lo + 4 * p.cfg["R"]]
        line = self.expect(self.release, miss, "PASS")
        self.assertIn("counts=0", line)

    # ---- control --------------------------------------------------------------------------
    def test_control_that_does_not_excite(self):
        def dead(p):
            lo, hi = p.stamps["s2_hi"], p.stamps["s3_lo"]
            p.highs0 = [h for h in p.highs0 if not lo < h[0] < hi]
        result, line, out = self.judge(self.control, dead)
        self.assertIn("K2=FAIL", line)
        self.assertEqual(result, "FAIL")
        self.assertIn("detector=0", next(l for l in out if l.startswith("RWIN_COVERAGE")))

    def test_one_missing_control_slot(self):
        def miss(p):
            lo = p.stamps["s1_hi"] + 3 * 4 * p.cfg["R"]
            p.highs0 = [h for h in p.highs0 if not lo < h[0] < lo + 4 * p.cfg["R"]]
        self.expect(self.control, miss, "FAIL", "FAIL", ("K1", "FAIL"))

    def test_extra_control_pulse(self):
        def extra(p):
            lo = p.stamps["s2_hi"] + 3 * 4 * p.cfg["R"] + 2 * p.cfg["R"]
            p.highs0.append([lo, lo + 400])
        self.expect(self.control, extra, "UNDECIDED", None, ("K4", "UNDECIDED"))

    def test_vacuous_control_step(self):
        def squeeze(p):
            p.bracket("s2", p.stamps["s1_hi"] + 4 * p.cfg["R"])
        self.expect(self.control, squeeze, "FAIL", None, ("K1", "UNDECIDED"))

    def test_refused_control_step(self):
        # A refused step 2 leaves K2 and K4 open; K1 and K3 are still judged on their own calls.
        line = self.expect(self.control, lambda p: p.actions.update(steps="ok,err,ok,ok,ok,ok"),
                           "UNDECIDED", None, ("K2", "UNDECIDED"))
        self.assertIn("K1=PASS", line)
        self.assertIn("K3=PASS", line)
        self.assertIn("K4=UNDECIDED", line)

    def test_k3_fail_kept_across_an_earlier_refusal(self):
        def both(p):
            p.actions.update(steps="ok,err,ok,ok,ok,ok")
            p.highs0.append([p.stamps["cleanup_lo"] - 3000, p.stamps["cleanup_lo"] + 500])
        self.expect(self.control, both, "FAIL", "FAIL", ("K3", "FAIL"))

    def test_reference_fall_between_the_two_positions_of_ref_lo(self):
        # Inside the outer PIO interval of the trip start, outside its inner bound.
        self.expect(self.release, lambda p: p.highs1[0].__setitem__(1, p.ref_trip + 40),
                    "UNDECIDED", None, ("R3", "UNDECIDED"))

    def test_release_fall_between_the_two_positions_of_cleanup_hi(self):
        def late(p):
            p.highs1[-1][1] = p.stamps["cleanup_hi"] + 60
            p.highs0 = [h for h in p.highs0 if h[0] < p.stamps["cleanup_lo"]]
        self.expect(self.release, late, "UNDECIDED", None, ("R3", "UNDECIDED"))

    def test_prepared_call_before_the_settle_time(self):
        def early(p):
            idle_hi = p.stamps["idle_hi"]
            p.bracket("prep", idle_hi + p.cfg["settle_us"] * 200 - 2000, 400)
        self.expect(self.release, early, "UNDECIDED", None, ("P6", "UNDECIDED"))

    def test_width_discrepancy_is_not_period_evidence(self):
        def wide(p):
            lo = p.stamps["s1_hi"] + 2 * 4 * p.cfg["R"]
            h = next(h for h in p.highs0 if h[0] > lo)
            h[1] = h[0] + 4 * p.cfg["stale"] + 400
        line = self.expect(self.control, wide, "FAIL", "FAIL", ("K1", "FAIL"))
        self.assertIn("K4=PASS", line)

    def test_prepared_publisher(self):
        line = self.expect(self.release, lambda p: p.owner.update(svc_armed=44), "PASS")
        self.assertIn("prep_by=ambiguous", line)
        self.assertIn("prep_by=labelled", self.expect(self.release, lambda p: None, "PASS"))
        self.expect(self.release, lambda p: p.owner.update(svc_armed=41), "UNDECIDED", None,
                    ("P6", "UNDECIDED"))

    def test_verdict_reports_issuance_and_reasons(self):
        line = self.expect(self.control, lambda p: p.actions.update(steps="ok,ok,ok,ok,ok,err"),
                           "UNDECIDED")
        self.assertIn("issued=issued", line)
        self.assertIn("reasons=K3:stimulus:_zero_call_refused", line)

    def test_zero_call_refused(self):
        self.expect(self.control, lambda p: p.actions.update(steps="ok,ok,ok,ok,ok,err"),
                    "UNDECIDED", None, ("K3", "UNDECIDED"))

    def test_extra_high_in_k3_ended_by_cleanup(self):
        self.expect(self.control, lambda p: p.highs0.append([p.stamps["cleanup_lo"] - 3000,
                                                             p.stamps["cleanup_lo"] + 500]),
                    "FAIL", "FAIL", ("K3", "FAIL"))

    def test_k3_without_en_coverage(self):
        self.expect(self.control, lambda p: p.highs1[-1].__setitem__(1, p.stamps["s6_hi"] + 8 * p.cfg["R"] + 10_000),
                    "FAIL", None, ("K3", "UNDECIDED"))

    def test_wrong_period_in_control_is_not_invalid(self):
        def shift(p):
            lo, hi = p.stamps["s2_hi"], p.stamps["s3_lo"]
            for h in p.highs0:
                if lo + 20_000 < h[0] < hi:
                    h[0] += 100
                    h[1] += 100
        line = self.expect(self.control, shift, "FAIL")
        self.assertIn("integrity=valid", line)

    # ---- final, rows, structure -----------------------------------------------------------
    def test_final_high(self):
        n = len(V["schedule"]("fast")) - 1
        result, line, _ = self.judge(n, lambda p: p.highs0.append([1 * MS, 1 * MS + 400]))
        self.assertIn("F1=FAIL", line)
        self.assertEqual(result, "FAIL")

    def test_final_in_flight(self):
        n = len(V["schedule"]("fast")) - 1
        _, line, _ = self.judge(n, lambda p: p.final.update(inflight=1))
        self.assertIn("F2=FAIL", line)

    def test_final_checkpoint_inside_the_window(self):
        n = len(V["schedule"]("fast")) - 1
        _, line, _ = self.judge(n, lambda p: p.bracket("fend", 5 * MS))
        self.assertIn("F2=UNDECIDED", line)

    def test_abandoned_row(self):
        _, line, _ = self.judge(self.release, lambda p: setattr(p, "deadline", "armed"))
        self.assertEqual(field(line, "result"), "UNDECIDED")
        self.assertIn("deadline=UNDECIDED", line)

    def test_abandoned_row_with_evidence_is_invalid(self):
        def both(p):
            p.deadline = "armed"
            p.render = (lambda r=p.render: lambda: r()[:2] + ["RWIN_ARMS row=1 ref=2 rel=3"] + r()[2:])()
        _, line, _ = self.judge(self.release, both)
        self.assertEqual(field(line, "result"), "INVALID")

    def test_refused_row_is_not_run(self):
        _, line, _ = self.judge(self.release, lambda p: setattr(p, "refused", "no_offer"))
        self.assertEqual(field(line, "result"), "NOT_RUN")

    def test_refused_row_with_evidence_is_invalid(self):
        def both(p):
            p.refused = "no_offer"
            p.render = (lambda r=p.render: lambda: r()[:1] + ["RWIN_S row=1 i=0 name=cp ta=1 cvr=1 tb=1",
                                                              "RWIN_REFUSED row=1 reason=no_offer",
                                                              "RWIN_ROW_END row=1"])()
        _, line, _ = self.judge(self.release, both)
        self.assertEqual(field(line, "result"), "INVALID")

    def test_abort_accounts_for_later_rows(self):
        ps = plans("fast")[:21]
        result, out = run("fast", ps, terminal="RWIN_ABORT row=20 reason=cleanup")
        self.assertEqual(result, "UNDECIDED")
        self.assertIn("result=NOT_RUN", verdict(out, 30))

    def test_missing_rows_without_abort(self):
        ps = plans("fast")[:21]
        result, out = run("fast", ps, terminal="RWIN_END rows=21 log_errors=0")
        self.assertEqual(result, "UNDECIDED")
        self.assertIn("result=UNDECIDED", verdict(out, 30))

    def test_fail_kept_under_a_broken_envelope(self):
        ps = plans("fast")
        ps[1].highs0.append([ps[1].en_rise + 2000, ps[1].en_rise + 2040])
        ps[4].arms = dict(ps[3].arms)
        result, out = run("fast", ps)
        self.assertEqual(result, "INVALID")
        self.assertIn("FAIL(envelope_invalid)", verdict(out, 1))

    def test_unconfirmed_cleanup_needs_its_abort(self):
        ps = plans("fast")[:21]
        ps[20].cleanup.update(blocked=0, confirmed=0, fallback=1)
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=20 reason=cleanup")[0], "UNDECIDED")
        self.assertEqual(run("fast", ps, terminal="RWIN_END rows=21 log_errors=0")[0], "INVALID")

    def test_abort_naming_another_row(self):
        ps = plans("fast")[:21]
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=7 reason=cleanup")[0], "INVALID")

    def test_missing_cleanup_record_is_invalid(self):
        def drop(p):
            p.render = (lambda r=p.render: lambda: [l for l in r() if not l.startswith("RWIN_CLEANUP")])()
        self.expect(self.release, drop, "INVALID")

    def test_missing_arms_record(self):
        def drop(p):
            p.render = (lambda r=p.render: lambda: [l for l in r() if not l.startswith("RWIN_ARMS")])()
        self.expect(self.release, drop, "INVALID")


class Structure(unittest.TestCase):
    def test_wrong_commit(self):
        self.assertEqual(run("fast", commit="fedcba98")[0], "INVALID")

    def test_two_boots(self):
        text = log("fast").replace("RWIN_CONFIG", f"RWIN_BOOT image=fast commit={COMMIT}\nRWIN_CONFIG", 1)
        self.assertEqual(verify(text, "fast", COMMIT)[1], "INVALID")

    def test_no_terminal(self):
        text = log("fast").rsplit("RWIN_END", 1)[0]
        self.assertEqual(verify(text, "fast", COMMIT)[1], "INVALID")

    def test_wrong_config(self):
        self.assertEqual(run("fast", cfg=config("fast", R=2500))[0], "INVALID")
        self.assertEqual(run("fast", cfg=config("fast", offset=4))[0], "INVALID")
        self.assertEqual(run("fast", cfg=config("fast", csr=5))[0], "INVALID")
        self.assertEqual(run("fast", cfg=config("fast", tick_cycles=49))[0], "INVALID")

    def test_preflight_refused(self):
        ps = plans("fast")[:1]
        ps[0].pre.update(low=0, ok=0)
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=0 reason=preflight")[0], "NOT_RUN")

    def test_preflight_ok_with_an_untrusted_stream_is_undecided(self):
        # The firmware's ok=1 holds (every pushed word a low heartbeat) but the host removes
        # trust: a record PC at the stop, an unproved start gate, a heartbeat due at the stop.
        for change in (dict(pc0=6), dict(pc1=20), dict(gate=1)):
            ps = plans("fast")
            ps[0].end.update(change)
            result, out = run("fast", ps)
            self.assertEqual(result, "UNDECIDED", change)
            line = verdict(out, 0)
            self.assertIn("integrity=valid", line)
            self.assertIn("preflight=UNDECIDED", line)
        ps = plans("slow")
        p = ps[0]
        p.words[0] = p.stream(0)
        _, t_last, _ = V["decode"](V["split_stream"](p.words[0])[0])
        p.stop = t_last + HB + 50  # the next heartbeat due inside the stop bracket
        p.bracket("stop", p.stop - 150, 300)
        result, out = run("slow", ps)
        self.assertEqual(result, "UNDECIDED")
        self.assertIn("integrity=valid", verdict(out, 0))

    def test_preflight_input_stuck_high_is_not_run(self):
        # GPIO22 high from start through fill: high heartbeats only, low=0, ok=0.
        ps = plans("fast")[:1]
        ps[0].pre.update(low=0, ok=0)
        ps[0].words[0] = [0xFFFF_FFFF] * E_WORDS[0]
        result, out = run("fast", ps, terminal="RWIN_ABORT row=0 reason=preflight")
        self.assertEqual((result, out[-1]), ("NOT_RUN", "RWIN_RESULT image=fast result=NOT_RUN "
                                             "cause=image_preflight"))
        # Each of the firmware's other conditions shown failed is an honest refusal too.
        for change in (dict(fdebug="00000002"), dict(done1=0, fill1_us=0),
                       dict(reclaim0="cancelled")):
            ps = plans("fast")[:1]
            ps[0].pre.update(ok=0)
            ps[0].end.update(change)
            self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=0 reason=preflight")[0],
                             "NOT_RUN", change)

    def test_impossible_preflight_refusal_is_invalid(self):
        # The refusal skips stream grammar and the clock, not what no producer can print.
        abort = "RWIN_ABORT row=0 reason=preflight"

        def refused(change):
            ps = plans("fast")[:1]
            ps[0].pre.update(low=0, ok=0)
            change(ps[0])
            return run("fast", ps, terminal=abort)[0]
        self.assertEqual(refused(lambda p: None), "NOT_RUN")

        def poison(p):
            w = p.stream(0)
            w[5] = POISON
            p.words[0] = w
        def backwards(p):
            p.guard["start_hi"] = -200  # tb before ta
        def out_of_order(p):
            p.guard["start_lo"] = 50  # its tb after the next stamp's ta
        cases = [poison, backwards, out_of_order,
                 lambda p: p.end.update(fill0_us=1000),
                 lambda p: p.end.update(done1=0, fill1_us=5),
                 lambda p: p.end.update(pc0=23)]
        for change in cases:
            self.assertEqual(refused(change), "INVALID", change)

        # A CVR outside the reload range is impossible only while SysTick kept its
        # configuration; after a reported change it is an honest refusal.
        for changes, want in ((0, "INVALID"), (1, "NOT_RUN")):
            ps = plans("fast")[:1]
            ps[0].pre.update(cfg_changes=changes, ok=0)
            lines = log("fast", ps, terminal=abort).split("\n")
            i = next(n for n, l in enumerate(lines) if l.startswith("RWIN_S row=0 i=1 "))
            lines[i] = " ".join(f"cvr={2**20}" if f.startswith("cvr=") else f
                                for f in lines[i].split())
            self.assertEqual(verify("\n".join(lines), "fast", COMMIT)[1], want, changes)

    def test_preflight_refusal_without_a_failed_condition_is_invalid(self):
        ps = plans("fast")[:1]
        ps[0].pre.update(ok=0)
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=0 reason=preflight")[0], "INVALID")
        # A refusal must still be well formed: a missing record or chunk stays INVALID.
        ps = plans("fast")[:1]
        ps[0].pre.update(low=0, ok=0)
        ps[0].words[1] = ps[0].stream(1)[:-8]
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=0 reason=preflight")[0], "INVALID")

    def test_preflight_ok_against_the_firmware_conditions_is_invalid(self):
        for change in (dict(fdebug="00000001"), dict(done0=0, fill0_us=0)):
            ps = plans("fast")
            ps[0].end.update(change)
            self.assertEqual(run("fast", ps)[0], "INVALID", change)
        ps = plans("fast")
        ps[0].words[1] = [0xFFFF_FFFF] * E_WORDS[1]
        self.assertEqual(run("fast", ps)[0], "INVALID")
        ps = plans("fast")
        w = ps[0].stream(0)
        ps[0].words[0] = w[:3] + [N0 - 5] + w[4:]  # an edge word among the heartbeats
        self.assertEqual(run("fast", ps)[0], "INVALID")
        self.assertEqual(run("fast", cfg=config("fast", csr=0x10007))[0], "INVALID")

    def test_preflight_refused_but_rows_issued(self):
        ps = plans("fast")
        ps[0].pre.update(low=0, ok=0)
        self.assertEqual(run("fast", ps)[0], "INVALID")

    def test_preflight_missing(self):
        self.assertEqual(run("fast", plans("fast")[1:])[0], "INVALID")

    def test_setup_abort(self):
        boot = f"RWIN_BOOT image=fast commit={COMMIT}\n"
        self.assertEqual(verify(boot + "RWIN_ABORT row=0 reason=dma\n", "fast", COMMIT)[1],
                         "NOT_RUN")
        self.assertEqual(verify(boot + "RWIN_ABORT row=0 reason=late\n", "fast", COMMIT)[1],
                         "INVALID")

    def test_commit_exact(self):
        short = log("fast").replace(f"commit={COMMIT}", f"commit={COMMIT[:7]}")
        self.assertEqual(verify(short, "fast", COMMIT)[1], "INVALID")
        self.assertEqual(run("fast", commit=COMMIT[:7])[0], "INVALID")
        upper = log("fast").replace(f"commit={COMMIT}", f"commit={COMMIT.upper()}")
        self.assertEqual(verify(upper, "fast", COMMIT.upper())[1], "INVALID")

    def test_unterminated_last_record(self):
        text = log("fast").rstrip("\n")
        self.assertEqual(verify(text, "fast", COMMIT)[1], "INVALID")

    def test_marker_twice(self):
        ps = plans("fast")
        ps[1].refused = "no_offer"
        text = log("fast", ps).replace("RWIN_REFUSED row=1 reason=no_offer\n",
                                       "RWIN_REFUSED row=1 reason=no_offer\n" * 2)
        self.assertEqual(verify(text, "fast", COMMIT)[1], "INVALID")
        ps = plans("fast")
        ps[1].deadline = "armed"
        text = log("fast", ps).replace("RWIN_DEADLINE row=1 phase=armed\n",
                                       "RWIN_DEADLINE row=1 phase=armed\n" * 2)
        self.assertEqual(verify(text, "fast", COMMIT)[1], "INVALID")

    def test_refusal_reason_and_kind(self):
        ps = plans("fast")
        ps[1].refused = "whatever"
        self.assertEqual(run("fast", ps)[0], "INVALID")
        ps = plans("fast")
        ps[0].refused = "no_offer"
        self.assertEqual(run("fast", ps)[0], "INVALID")

    def test_config_inside_a_row(self):
        text = log("fast").replace("RWIN_ROW_END row=1\n", config("fast") + "\nRWIN_ROW_END row=1\n", 1)
        self.assertEqual(verify(text, "fast", COMMIT)[1], "INVALID")

    def test_cleanup_bits_consistent(self):
        ps = plans("fast")
        ps[1].cleanup.update(words_safe=0, low=0, blocked=0)
        self.assertEqual(run("fast", ps)[0], "INVALID")

    def test_arm_id_zero(self):
        ps = plans("fast")
        ps[1].arms = dict(ps[1].arms, ref=0)
        self.assertEqual(run("fast", ps)[0], "INVALID")

    def test_error_exit_needs_its_abandoned_row(self):
        ps = plans("fast")[:3]
        ps[2].deadline = "fifo"
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=2 reason=fifo")[0], "UNDECIDED")
        self.assertEqual(run("fast", plans("fast")[:3], terminal="RWIN_ABORT row=2 reason=fifo")[0],
                         "INVALID")

    def test_preflight_ok_contradicted(self):
        ps = plans("fast")
        ps[0].pre.update(low=0)
        self.assertEqual(run("fast", ps)[0], "INVALID")

    def test_rows_out_of_order(self):
        ps = plans("fast")
        ps[1], ps[2] = ps[2], ps[1]
        self.assertEqual(run("fast", ps)[0], "INVALID")

    def test_arm_id_reused(self):
        ps = plans("fast")
        ps[4].arms = dict(ps[3].arms)
        self.assertEqual(run("fast", ps)[0], "INVALID")

    def test_duplicated_field(self):
        text = log("fast").replace("RWIN_ROW_END row=1", "RWIN_ROW_END row=1 row=1")
        self.assertEqual(verify(text, "fast", COMMIT)[1], "INVALID")

    def test_malformed_marker(self):
        text = log("fast").replace("RWIN_ROW_END row=1\n", "RWIN_ROW_END row=1\nRWIN_ROW_EN row=1\n")
        self.assertEqual(verify(text, "fast", COMMIT)[1], "INVALID")

    def test_bad_domains(self):
        for old, new in (("cvr=", "cvr=-"), ("confirmed=1", "confirmed=2"), ("pc0=4", "pc0=0x4")):
            text = log("fast").replace(old, new, 1)
            self.assertEqual(verify(text, "fast", COMMIT)[1], "INVALID", old)

    def test_cvr_out_of_range(self):
        ps = plans("fast")
        lines = ps[1].stamp_lines
        ps[1].stamp_lines = lambda: [l.replace("cvr=", "cvr=1") if " i=3 " in l else l for l in lines()]
        result, out = run("fast", ps)
        self.assertIn("integrity=INVALID", verdict(out, 1))

    def test_short_word_in_capture(self):
        text = log("fast").replace("words=fff00000", "words=fff0000", 1)
        self.assertEqual(verify(text, "fast", COMMIT)[1], "INVALID")

    def test_wrong_image(self):
        self.assertEqual(verify(log("fast"), "slow", COMMIT)[1], "INVALID")

    def test_longest_slow_control_row_fits(self):
        # The latest admitted slow control row: its stimulus ends just before T0 + 1.7 s (the
        # deadline), then cleanup, tail and stop, with the producer's 10 ms checkpoints and its
        # 208-checkpoint cap. It still links and passes.
        def latest(extra_ms=0):
            ps = plans("slow")
            p = ps[9]
            self.assertEqual(p.kind, "control")
            p.checkpoint = 10 * MS
            d = 1_699 * MS - p.stamps["cleanup_lo"] + extra_ms * MS
            p.bracket("cleanup", p.stamps["cleanup_lo"] + d, 2000)
            p.highs1[-1][1] += d
            p.stop += d
            p.bracket("stop", p.stop)
            return ps, p
        ps, p = latest()
        self.assertLessEqual(sum(1 for l in p.stamp_lines() if " name=cp " in l), 208)
        self.assertIn(SENTINEL, p.stream(0))
        self.assertIn(SENTINEL, p.stream(1))
        self.assertIn("result=PASS", verdict(run("slow", ps)[1], 9))
        # A cleanup that took up to the owner's 150 ms request bound: the checkpoints run out
        # before the stop, so the clock link is not proved: UNDECIDED, never FAIL.
        ps, p = latest(120)
        line = verdict(run("slow", ps)[1], 9)
        self.assertIn("result=UNDECIDED", line)
        self.assertIn("timing=UNDECIDED", line)
        # Over the capture budget: UNDECIDED, never FAIL.
        ps, p = latest()
        p.stop = 2_010 * MS
        p.bracket("stop", p.stop)
        line = verdict(run("slow", ps)[1], 9)
        self.assertNotIn("result=PASS", line)
        self.assertNotIn("FAIL", line)

class Envelopes(unittest.TestCase):
    """The firmware's real failure envelopes and protocol cases, as emitted."""

    def test_setup_abort_lease(self):
        boot = f"RWIN_BOOT image=fast commit={COMMIT}\n"
        self.assertEqual(verify(boot + "RWIN_ABORT row=0 reason=lease\n", "fast", COMMIT)[1], "NOT_RUN")
        short = f"RWIN_BOOT image=fast commit={COMMIT[:7]}\n"
        self.assertEqual(verify(short + "RWIN_ABORT row=0 reason=lease\n", "fast", COMMIT[:7])[1], "INVALID")

    def test_preflight_error_exit(self):
        ps = plans("fast")[:1]
        ps[0].deadline = "fifo"
        ps[0].cleanup = dict(words_safe=1, low=1, blocked=1, confirmed=1, fallback=0)
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=0 reason=fifo")[0], "NOT_RUN")
        ps[0].cleanup = dict(words_safe=1, low=1, blocked=0, confirmed=0, fallback=1)
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=0 reason=fifo")[0], "INVALID")
        ps = plans("fast")[:2]
        ps[0].deadline = "fifo"
        ps[0].cleanup = dict(words_safe=1, low=1, blocked=1, confirmed=1, fallback=0)
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=1 reason=cleanup")[0], "INVALID")

    def test_preflight_configuration_change(self):
        ps = plans("fast")
        ps[0].pre.update(cfg_changes=1)
        self.assertEqual(run("fast", ps)[0], "INVALID")
        ps = plans("fast")[:1]
        ps[0].pre.update(cfg_changes=1, ok=0)
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=0 reason=preflight")[0],
                         "NOT_RUN")

    def test_fill_priming_exit(self):
        ps = plans("fast")[:3]
        ps[2].deadline = "fill_tx"
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=2 reason=fill_tx")[0],
                         "UNDECIDED")

    def test_proc0_thread_stall_while_armed(self):
        # proc0's thread stops serving requests with both SysTicks running: the cleanup request
        # times out, the owner trips through the gate itself (fallback=1), skips the fill and
        # aborts. As emitted: no completion, no fill time, the transfers cancelled (no words), or
        # a transfer that ended on its own with its unwritten (poison) tail. The row is
        # UNDECIDED and never trusted, later rows NOT_RUN, the image UNDECIDED.
        for rc, done in (("cancelled", 0), ("ok", 0)):
            ps = plans("fast")[:9]
            stall(ps[8], rc)
            result, out = run("fast", ps, terminal="RWIN_ABORT row=8 reason=cleanup")
            self.assertEqual(result, "UNDECIDED", rc)
            self.assertIn("result=UNDECIDED", verdict(out, 8))
            self.assertIn("integrity=valid", verdict(out, 8))
            self.assertIn("result=NOT_RUN", verdict(out, 9))
        # Without the owner's trip, with a fill claimed, or followed by more rows: INVALID.
        ps = plans("fast")[:9]
        stall(ps[8], "cancelled")
        ps[8].cleanup.update(fallback=0)
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=8 reason=cleanup")[0], "INVALID")
        ps = plans("fast")[:9]
        stall(ps[8], "ok")
        ps[8].end.update(done0=1, fill0_us=40)
        _, out = run("fast", ps, terminal="RWIN_ABORT row=8 reason=cleanup")
        self.assertIn("integrity=INVALID", verdict(out, 8))
        ps = plans("fast")
        stall(ps[8], "cancelled")
        self.assertEqual(run("fast", ps)[0], "INVALID")

    def test_unconfirmed_flag_survives_an_undecodable_row(self):
        # A row whose clock cannot be linked still carries its unconfirmed cleanup to the image
        # rule: rows after it are an envelope error.
        ps = plans("fast")
        stall(ps[8], "cancelled")
        ps[8].checkpoint = 25 * MS
        self.assertEqual(run("fast", ps)[0], "INVALID")

    def test_proc0_thread_stall_with_a_witnessed_high(self):
        ps = plans("fast")[:9]
        stall(ps[8], "ok")
        ps[8].highs0.append([ps[8].en_rise + 2000, ps[8].en_rise + 2000 + 4 * ps[8].cfg["stale"]])
        result, out = run("fast", ps, terminal="RWIN_ABORT row=8 reason=cleanup")
        self.assertNotIn("FAIL", verdict(out, 8))

    def test_deadline_handoff_at_expiry(self):
        # Expired with a confirmed cleanup: the row is abandoned, the campaign goes on.
        ps = plans("fast")
        ps[3].deadline = "deadline"
        result, out = run("fast", ps)
        self.assertEqual(result, "UNDECIDED")
        self.assertIn("result=UNDECIDED", verdict(out, 3))
        self.assertIn("result=PASS", verdict(out, 4))
        # Expired and proc0 did not confirm: the owner's trip and the abort must follow.
        ps = plans("fast")[:4]
        ps[3].deadline = "deadline"
        ps[3].cleanup = dict(words_safe=1, low=1, blocked=0, confirmed=0, fallback=1)
        self.assertEqual(run("fast", ps, terminal="RWIN_ABORT row=3 reason=cleanup")[0],
                         "UNDECIDED")
        self.assertEqual(run("fast", ps, terminal=f"RWIN_END rows=4 log_errors=0")[0], "INVALID")

    def test_latched_arm_is_an_abandoned_row(self):
        # The owner refuses to arm once latched; such a row can only be abandoned, never refused.
        ps = plans("fast")
        ps[1].refused = "latched"
        self.assertEqual(run("fast", ps)[0], "INVALID")
        ps = plans("fast")
        ps[1].deadline = "latched"
        self.assertEqual(run("fast", ps)[0], "UNDECIDED")


class Units(unittest.TestCase):
    def test_link_boundary_20_ms(self):
        chain = V["chain"]
        times, _ = chain([("a", 0, 500_000, 1), ("b", 19_999, 500_000, 20_000)])
        self.assertEqual(times[-1], 4_000_000)
        with self.assertRaises(V["Unproved"]):
            chain([("a", 0, 500_000, 1), ("b", 20_000, 500_000, 20_001)])

    def test_associate_rise_at_the_window_start(self):
        # Pad window start 0, slot [23, 31] in input time; the observed rise [22, 24] maps to
        # pad [-1, 23], outside the window: overlapping, membership unresolved, never missing.
        assoc, four_r, tol = V["associate"], 4000, V["PERIOD_TOL"]
        fitted, window = (23 + tol, 31 - tol), (0, 4 * four_r)
        self.assertEqual(V["slots"](fitted, window, 400, four_r)[0], (23, 31))
        rest = [[25 + n * four_r, 26 + n * four_r, 425 + n * four_r, 426 + n * four_r]
                for n in range(1, 4)]
        r = assoc([[22, 24, 422, 424]] + rest, window, fitted, 400, four_r)
        self.assertEqual((r[0], r[1], r[6]), (0, 0, 1))

    def test_associate_incomplete_observed_pulse(self):
        assoc, four_r = V["associate"], 4000
        fitted, window = (1000, 1002), (0, 9500)
        pulses = [[1000 + n * four_r, 1001 + n * four_r, 1400 + n * four_r, 1401 + n * four_r]
                  for n in range(3)]
        pulses[2][2], pulses[2][3] = 9600, 9601  # its fall leaves the window: not width-scored
        missing, wrong, ambiguous, _, n, _, _ = assoc(pulses, window, fitted, 400, four_r)
        self.assertEqual((missing, wrong, n), (0, 0, 3))
        self.assertEqual(ambiguous, 1)

    def test_associate_one_complete_pulse_per_slot(self):
        assoc, four_r = V["associate"], 4000
        fitted, window = (1000, 1002), (0, 4 * four_r)
        clean = [[1000 + n * four_r, 1001 + n * four_r, 1400 + n * four_r, 1401 + n * four_r]
                 for n in range(4)]
        self.assertEqual(assoc(clean, window, fitted, 400, four_r)[:4], (0, 0, 0, 0))
        # Two pulses in one slot: ambiguous, never a width FAIL from the first.
        two = clean[:1] + [[5000, 5001, 5002, 5003], [5003, 5004, 5400, 5401]] + clean[2:]
        missing, wrong, _, _, _, multi, _ = assoc(two, window, fitted, 400, four_r)
        self.assertEqual((missing, wrong, multi), (0, 0, 1))
        # A rise straddling the slot edge: its wrap is unresolved (K4 sees it), not a width case.
        straddle = clean[:1] + [[4990, 5001, 5400, 5401]] + clean[2:]
        r = assoc(straddle, window, fitted, 400, four_r)
        self.assertEqual((r[0], r[2], r[6]), (0, 0, 1))
        # One cycle outside the slot, the rest clean: still wrap evidence.
        late = clean[:1] + [[5000, 5002 + V["PERIOD_TOL"] + 1, 5400, 5401]] + clean[2:]
        self.assertEqual(assoc(late, window, fitted, 400, four_r)[6], 1)
        # Slots whose complete pulse leaves the window are not scored.
        self.assertEqual(assoc(clean, (0, 3 * four_r + 1200), fitted, 400, four_r)[4], 3)
        # Untrusted coverage: nothing scored.
        self.assertEqual(V["scored"]((0, 10), None), None)

    def test_us_is_outward_for_negative_cycles(self):
        clock = V["Clock"].__new__(V["Clock"])
        clock.rho = (Fraction(199), Fraction(201))
        lo, hi = clock.us(-2010, 2010)
        self.assertEqual(lo, Fraction(-2010, 199))
        self.assertEqual(hi, Fraction(2010, 199))
        self.assertEqual(clock.cycles_at_least(Fraction(1, 3)), 67)

    absence = staticmethod(V["absence"])
    SPAN = (0, 10_000)

    def test_wide_high_is_a_definite_fail(self):
        h = (113, 113, 233, 233)  # pad rise [90, 112], fall [210, 232]
        self.assertEqual(self.absence([h], (100, 100), (200, 200), self.SPAN)[0], "FAIL")

    def test_wholly_ambiguous_pulse_inside_w_def(self):
        h = (143, 161, 188, 191)  # pad rise [120, 160], fall [165, 190]
        self.assertEqual(self.absence([h], (100, 100), (200, 200), self.SPAN)[0], "FAIL")

    def test_possible_overlap(self):
        h = (40, 120, 60, 140)
        self.assertEqual(self.absence([h], (100, 100), (200, 200), self.SPAN)[0], "UNDECIDED")

    def test_zero_width_and_empty_windows(self):
        self.assertEqual(self.absence([], (100, 150), (150, 250), self.SPAN)[0], "UNDECIDED")
        self.assertEqual(self.absence([], (100, 300), (200, 250), self.SPAN)[0], "UNDECIDED")

    def test_margin_only_high(self):
        h = (95, 101, 105, 109)  # possible only in the start margin
        self.assertEqual(self.absence([h], (80, 100), (200, 220), self.SPAN)[0], "UNDECIDED")

    def test_uncovered_window(self):
        self.assertEqual(self.absence([], (100, 100), (200, 200), (0, 150))[0], "UNDECIDED")
        self.assertEqual(self.absence([], (100, 100), (200, 200), None)[0], "UNDECIDED")

    def test_unclosed_high_before_a_later_window(self):
        # A high still high at the last trusted sample 150 cannot fail a window from 300.
        h = (50, 52, 150, None)
        self.assertEqual(self.absence([h], (300, 300), (400, 400), (0, 160))[0], "UNDECIDED")

    def test_unclosed_high_inside(self):
        h = (150, 150, 400, None)
        self.assertEqual(self.absence([h], (100, 100), (200, 200), (0, 400))[0], "FAIL")

    def test_width_band(self):
        wc = V["width_class"]
        self.assertEqual(wc((0, 6, 6008 - 34 + 6, 6008 - 34 + 6), 6008), "matches")
        self.assertEqual(wc((0, 6, 6008 + 28, 6008 + 34), 6008), "matches")
        self.assertEqual(wc((0, 6, 6008 + 30, 6008 + 36), 6008), "unresolved")
        self.assertEqual(wc((0, 6, 3000, 3004), 6008), "differs")

    def test_period_rule(self):
        c = V["consistent"]
        self.assertTrue(c((0, 2), (10012 - 2, 10012), 10012))
        self.assertTrue(c((0, 2), (10012 + 3, 10012 + 4), 10012))
        self.assertFalse(c((0, 2), (10012 + 5, 10012 + 6), 10012))

    def test_link_k_range(self):
        times, _ = V["chain"]([("a", 100, 100_000, 101), ("b", 5100, 99_000, 5101),
                               ("c", 24_100, 299_000, 24_101)])
        self.assertEqual(times[1], 1_001_000)
        self.assertEqual(times[2] - times[1], 3_800_000)  # k = 4

    def test_link_without_a_reload_count(self):
        with self.assertRaises(V["Unproved"]):
            V["chain"]([("a", 100, 500_000, 101), ("b", 1100, 0, 1101), ("c", 3000, 0, 3001)])

    def test_heartbeat_contradicting_level(self):
        with self.assertRaises(V["Invalid"]):
            V["decode"]([0xFFF0_0000, 0xFFFF_FFFF])


class Integrity(unittest.TestCase):
    def test_log_errors(self):
        self.assertEqual(run("fast", terminal=f"RWIN_END rows={len(plans('fast'))} log_errors=1")[0],
                         "INVALID")

    def test_actions_shape(self):
        ps = plans("fast")
        ps[1].actions.update(steps="ok,ok,ok,ok,ok,ok")
        self.assertEqual(run("fast", ps)[0], "INVALID")
        ps = plans("fast")
        ps[7].actions.update(check="ok")
        self.assertEqual(run("fast", ps)[0], "INVALID")



if __name__ == "__main__":
    unittest.main()
