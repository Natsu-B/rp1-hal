#!/usr/bin/env python3
"""Judge one boot of a servo-observe image from its UART0 capture.

usage: verify.py {wrap,trips,trips-stop} UART0

UART0 is the RP1 log of the boot (a capture with or without the runner's `[time] ` prefixes).
`trips` is the default trips image (its last row drops the owner's `Safe`), `trips-stop` the
`end-stop` one.

The capture is read once, strictly: its `SOBS_` records must come in the image's order, each
exactly once where the order says so, each with exactly its fields (no field twice, none
missing, none extra), numbers where numbers belong and 0 or 1 in flags; the header must match
the image and this verifier's plan; the capture must end with a newline and record no panic or
fault. Otherwise the image's result is INVALID and no row is judged.

Every row then prints `SOBS_VERDICT row=<row> result=<outcome> ...` and the image
`SOBS_RESULT image=<image> result=<outcome>`. Outcomes, worst first:

- FAIL: the stimulus happened and a check on valid evidence failed.
- INVALID: the capture is malformed (above).
- NOT_RUN: the stimulus was not issued (no arm, not ready, not issued, the image ended first).
- UNDECIDED: the stimulus was issued but the capture cannot decide (a lost or stalled capture,
  a sampling gap at the deadline, too few periods, a trip outside the high phase).
- PASS.

A repeated row judges every trial first and takes the worst; the exit status is 0 only for PASS.

All times are a lab criterion measured at the observing core from the lab's own timestamp, not
the origins of docs/safety.md §5 (README.md, "What the numbers are").

wrap (README.md "wrap"); words decode as `pio_motion::PwmTicks::from_word` (SM cycles, 200 MHz):
- p1_steady: per duty, 64 complete words with a clean capture; highs and periods within TOL_P1;
  each high the requested width (4 cycles per PWM tick) and both periods 4 × period_ticks, ±TOL_P1.
- p1_update: 1,000 updates. A word is `split` if its high is not below its period or its period
  is off the common steady period; else `old`, `new` (the steady references ± TOL_P1) or
  `neither`. The two words read before the write must be old (`new_before_write` for a valid new
  width there); the six after are old* new+ (`revert` for an old one after a new one), and a
  complete clean window without a new word is `not_seen`. Every one of these is FAIL. The
  latency from the write's period to the first new word is reported when the write's TIMER
  bracket lies inside one period, not judged. Not issued is NOT_RUN, a capture lost after the
  write UNDECIDED.
- p2: 8 steady windows, then 16 update windows. A window with a stall inside it, a stall seen
  when the transfer ended, an overflowed edge list or fewer than 16,000 samples is UNDECIDED.
  Complete periods (rise to rise, one fall between) must be 1,000 ± TOL_P2 samples (else
  `split`). Steady: at least 12 per channel, every high the requested duty ± TOL_P2. Update, per
  channel and its own write's bracket: at least 2 complete old periods before it and 2 complete
  new ones after it (else UNDECIDED), old* new+, no new period before the write. Phase: each
  GPIO22 rise paired with the first unused GPIO23 rise within one period; phases compared
  modulo the period, all within TOL_P2 of their circular median. Periods where one channel
  shows its new duty and the other its old one are reported (`mixed`).
- end: both pins stopped and GPIO inputs: OEOVER not 3 and PAD OD set on GPIO12 and GPIO13,
  their RIO output enables clear; GPIO22 and GPIO23 input buffers enabled (else UNDECIDED); both
  low in every sample of 1 ms.

trips (README.md "trips"), with S = 5,000 µs, M = 1,000 µs (the declaration's assumption),
W = 5 µs (this lab's assumption) and SLACK = 50 µs; EN's fall is bracketed by its last high
and first low sample from the stimulus time:
- every row: armed (else NOT_RUN): EN high in every armed sample, GPIO22 high in 30-70 % of
  them with 19-21 rising edges in 1 ms, the RUN words plain; ready right before the stimulus and
  issued (else NOT_RUN); the owner's answer (else UNDECIDED; the campaign ends). EN fell after
  a witnessed high sample (else UNDECIDED). No fall is FAIL only if the capture reached the bound
  with no gap above GAP_US before it, else UNDECIDED (a capture lost after issuance). By the
  bound if its first
  low sample is, late (FAIL) if its last high sample is past the bound, UNDECIDED if the gap
  between them straddles it. From W after the fall, OBSERVE_US covered with no gap above
  GAP_US (else UNDECIDED) and no EN or GPIO22 high sample (else FAIL). Its cleanup confirmed
  (else FAIL; the campaign ends).
- trip (20): the call ≤ HIGH_PHASE_US after a GPIO22 rising edge (else UNDECIDED); bound
  W + SLACK; the monitor's record Blocked, Latch, core 1, code 0x5b. `attribution=owner` when
  no SysTick of either core came between the call and EN's fall, else `ambiguous` (reported).
- audit (20): CTRL read back as written, GPIO22 high in every sample from 2 µs after the write
  until EN fell, and EN's high interval after the write longer than one PWM high time (else
  UNDECIDED: the forced high is not told from the PWM's); bound S + M + W + SLACK; CTRL FORCEd
  safe; record Blocked, PinAudit, GPIO12, CTRL.
- end: drop: as trip without the high phase, code DROPPED (0xffff). stop: bound W + SLACK from
  the owner's last TIMER read before `status::stop`, proc1 Stopped with 0x5b, the arm Blocked,
  the record Conditions with no pin and no code.
- final: both pins on the gate's safe-low words (CTRL OUTOVER = 2, OEOVER = 3; PAD as released,
  OD clear), the gate Blocked, GPIO22 and GPIO23 low in every sample of 10 ms with no gap above
  GAP_US.
"""
import argparse
from pathlib import Path
import re
import statistics
import sys

OUTCOMES = ("PASS", "UNDECIDED", "NOT_RUN", "INVALID", "FAIL")

# wrap
STEADY_WORDS = 64
P1_UPDATES = 1000
BINS = 50
P1_BEFORE, P1_AFTER = 2, 6
TOL_P1 = 6
P1_PERIOD_US = 50
P2_STEADY, P2_UPDATE = 8, 16
P2_SAMPLES = 16000
P2_PERIOD = 1000
P2_PER_US = 20
TOL_P2 = 3
P2_MIN_STEADY = 12
P2_MIN_SIDE = 2
# The write's sample index: TIMER's 1 µs and the SM's start before the first TIMER read.
P2_BRACKET = 2 * P2_PER_US
PLAN_WRAP = dict(period_ticks=2500, low=625, high=1875, updates=P1_UPDATES, bins=BINS,
                 steady_windows=P2_STEADY, update_windows=P2_UPDATE, p2_sm_hz=20_000_000)

# trips
S_US, M_US, W_US, SLACK_US = 5000, 1000, 5, 50
TRIP_BOUND = W_US + SLACK_US
SLOW_BOUND = S_US + M_US + W_US + SLACK_US
OBSERVE_US = 1000
GAP_US = 20
HIGH_US = 25
HIGH_PHASE_US = HIGH_US - 5
REPS = 20
TRIP_CODE, DROPPED, CLEANUP_CODE = 0x5B, 0xFFFF, 0xC1
SAFE_LOW = 2 << 12 | 3 << 14
PAD_OD, PAD_IE = 1 << 7, 1 << 6
PLAN_TRIPS = dict(period_ticks=2500, duty=1250, code=TRIP_CODE, cleanup_code=CLEANUP_CODE, reps=REPS)


class Invalid(ValueError):
    pass


class Outcome(Exception):
    def __init__(self, result, reason):
        super().__init__(reason)
        self.result = result
        self.reason = reason


def need(ok, reason):
    if not ok:
        raise Invalid(reason)


def fail(reason):
    raise Outcome("FAIL", reason)


def undecided(reason):
    raise Outcome("UNDECIDED", reason)


def not_run(reason):
    raise Outcome("NOT_RUN", reason)


def worst(outcomes):
    return max(outcomes, key=OUTCOMES.index) if outcomes else "NOT_RUN"


# ---- the strict reader -------------------------------------------------------------------------

INT = re.compile(r"-?\d+")
HEX = re.compile(r"0x[0-9a-f]{8}")


class Record(dict):
    """One record: its tag and fields, read once."""

    def __init__(self, tag, fields, line):
        super().__init__(fields)
        self.tag = tag
        self.line = line

    def int(self, key):
        value = self[key]
        need(INT.fullmatch(value), f"{self.tag}: {key}={value} is not a number")
        return int(value)

    def hex(self, key):
        value = self[key]
        need(HEX.fullmatch(value), f"{self.tag}: {key}={value} is not a 32-bit hex word")
        return int(value, 16)

    def flag(self, key):
        value = self[key]
        need(value in ("0", "1"), f"{self.tag}: {key}={value} is not 0 or 1")
        return value == "1"

    def ints(self, key):
        value = self[key]
        if value == "none":
            return []
        parts = value.split(",")
        need(all(INT.fullmatch(p) and not p.startswith("-") for p in parts),
             f"{self.tag}: {key} is not a list of indices")
        return [int(p) for p in parts]

    def words(self):
        value = self["words"]
        parts = value.split(",") if value else []
        need(all(re.fullmatch(r"[0-9a-f]{8}", p) for p in parts), f"{self.tag}: malformed words")
        need(len(parts) == self.int("n"), f"{self.tag}: {len(parts)} words, n={self['n']}")
        return [int(p, 16) for p in parts]


def records(text):
    """Every `SOBS_` record of the capture, in order."""
    need(not re.search(r"panicked|PANIC|HardFault|fault-continuation", text),
         "the capture records a panic or fault")
    text = text.replace("\r", "")
    need(text.endswith("\n"), "the last record is cut off")
    out = []
    for line in text.splitlines():
        at = line.find("SOBS_")
        if at < 0:
            continue
        line = line[at:].strip()
        tag, _, rest = line.partition(" ")
        if tag == "SOBS_BOOT":
            need(re.match(r"PLAT_INIT ok=1( |$)", rest), "SOBS_BOOT without PLAT_INIT ok=1")
            out.append(Record(tag, {}, line))
            continue
        fields = {}
        for token in rest.split():
            key, sep, value = token.partition("=")
            need(sep and re.fullmatch(r"\w+", key), f"{tag}: malformed field {token!r}")
            need(key not in fields, f"{tag}: field {key} twice")
            fields[key] = value
        out.append(Record(tag, fields, line))
    return out


class Reader:
    def __init__(self, recs):
        self.recs = recs
        self.at = 0

    def peek(self):
        return self.recs[self.at].tag if self.at < len(self.recs) else None

    def take(self, tag, *shapes):
        """The next record: `tag`, with exactly the fields of one of `shapes`."""
        need(self.at < len(self.recs), f"capture ends before {tag}")
        rec = self.recs[self.at]
        need(rec.tag == tag, f"expected {tag}, got {rec.tag} (record {self.at})")
        if shapes:
            need(any(set(rec) == set(shape) for shape in shapes),
                 f"{tag}: fields {sorted(rec)} match no record of the image")
        self.at += 1
        return rec

    def end(self):
        need(self.at == len(self.recs), f"unexpected {self.peek()} after the end")


def plan(rec, want):
    for key, value in want.items():
        need(rec.int(key) == value, f"{rec.tag}: {key}={rec[key]}, the plan says {value}")


# ---- wrap ------------------------------------------------------------------------------------

STEADY = ("duty", "ticks", "result", "flags", "stalled", "n", "words")
UPDATE = ("i", "from", "to", "phase_us", "issued", "result", "seen_to_write_us", "write_us",
          "flags", "stalled", "n", "words")
WINDOW = ("w", "kind", "a", "b", "issued", "result", "write_from_us", "write0_us", "write1_us",
          "span_us", "poll_gap_us", "stall_in_window", "stall_at_done", "stall_after", "a_rise",
          "a_fall", "b_rise", "b_fall", "overflow", "first", "samples")
WRAP_END = ("p1", "p2", "ctrl12", "ctrl13", "pad12", "pad13", "rio_oe", "pad22", "pad23",
            "samples", "gpio22_high", "gpio23_high")
WRAP_START = ("clk_sys",) + tuple(PLAN_WRAP)


def read_wrap(recs):
    r = Reader(recs)
    r.take("SOBS_BOOT")
    start = r.take("SOBS_WRAP_START", WRAP_START)
    plan(start, PLAN_WRAP)
    need(start.int("clk_sys") == 200_000_000, "SOBS_WRAP_START: clk_sys is not 200 MHz")
    steady, updates, windows = [], [], []
    p1_done = p2_done = None
    if r.peek() != "SOBS_WRAP_END":
        for label in ("low", "high"):
            if r.peek() != "SOBS_P1_STEADY":
                break
            rec = r.take("SOBS_P1_STEADY", STEADY)
            need(rec["duty"] == label, f"steady {rec['duty']} where {label} belongs")
            steady.append(rec)
            if rec["result"] != "ok":
                break
        complete = len(steady) == 2 and all(s["result"] == "ok" for s in steady)
        while complete and r.peek() == "SOBS_P1_UPDATE":
            rec = r.take("SOBS_P1_UPDATE", UPDATE)
            need(rec.int("i") == len(updates), f"update {rec['i']} where {len(updates)} belongs")
            need(len(updates) < P1_UPDATES, "more updates than the plan")
            updates.append(rec)
            if rec["result"] != "ok":
                break
        p1_done = r.take("SOBS_P1_DONE", ("result",))
        ended = (steady and steady[-1]["result"] != "ok") or (updates and updates[-1]["result"] != "ok")
        full = complete and len(updates) == P1_UPDATES and not ended
        need((p1_done["result"] == "ok") == full,
             f"SOBS_P1_DONE result={p1_done['result']} with {len(steady)} steady and {len(updates)} updates")
        while r.peek() == "SOBS_P2_WINDOW":
            rec = r.take("SOBS_P2_WINDOW", WINDOW)
            w = len(windows)
            need(rec.int("w") == w, f"window {rec['w']} where {w} belongs")
            need(w < P2_STEADY + P2_UPDATE, "more windows than the plan")
            need(rec["kind"] == ("steady" if w < P2_STEADY else "update"),
                 f"window {w} is {rec['kind']}")
            windows.append(rec)
            if rec["result"] != "ok":
                break
        p2_done = r.take("SOBS_P2_DONE", ("result",))
        full = len(windows) == P2_STEADY + P2_UPDATE and windows[-1]["result"] == "ok"
        need((p2_done["result"] == "ok") == full,
             f"SOBS_P2_DONE result={p2_done['result']} with {len(windows)} windows")
    end = r.take("SOBS_WRAP_END", WRAP_END)
    r.end()
    for rec in steady + updates + windows:
        for key in ("issued", "stall_in_window", "stall_at_done", "stall_after", "stalled"):
            if key in rec:
                rec.flag(key)
        for key in rec:
            if key.endswith("_us") or key in ("i", "from", "to", "ticks", "flags", "n", "w", "a", "b",
                                             "overflow", "first", "samples"):
                rec.int(key)
        if "words" in rec:
            rec.words()
        for key in ("a_rise", "a_fall", "b_rise", "b_fall"):
            if key in rec:
                rec.ints(key)
    for key in ("ctrl12", "ctrl13", "pad12", "pad13", "rio_oe", "pad22", "pad23"):
        end.hex(key)
    for key in ("samples", "gpio22_high", "gpio23_high"):
        end.int(key)
    return start, steady, updates, p1_done, windows, p2_done, end


def decode(word):
    """pio_motion::PwmTicks::from_word, without its validity check: (high, period) in cycles."""
    return 8 + 3 * ((~word) & 0xFFFF), 8 + 3 * ((~word >> 16) & 0xFFFF)


def p1_steady(start, steady):
    if len(steady) < 2 and not any(s["result"] != "ok" for s in steady):
        not_run(f"{len(steady)} of 2 steady captures")
    refs, periods = {}, []
    for rec in steady:
        label = rec["duty"]
        if rec["result"] != "ok":
            undecided(f"steady {label}: capture {rec['result']}")
        if rec.int("flags") or rec.flag("stalled"):
            undecided(f"steady {label}: flags={rec['flags']} stalled={rec['stalled']}")
        pairs = [decode(w) for w in rec.words()]
        need(len(pairs) == STEADY_WORDS, f"steady {label}: {len(pairs)} words")
        highs = [h for h, _ in pairs]
        per = [p for _, p in pairs]
        if any(h >= p for h, p in pairs):
            fail(f"steady {label}: a word whose high is not below its period")
        if max(highs) - min(highs) > TOL_P1 or max(per) - min(per) > TOL_P1:
            undecided(f"steady {label}: highs {min(highs)}..{max(highs)} periods {min(per)}..{max(per)} "
                      f"spread more than {TOL_P1} cycles")
        high = statistics.median_low(highs)
        want = 4 * rec.int("ticks")
        if abs(high - want) > TOL_P1:
            fail(f"steady {label}: high {high} cycles, the requested {want}±{TOL_P1}")
        refs[rec.int("ticks")] = high
        periods += per
    period = statistics.median_low(periods)
    expected = 4 * start.int("period_ticks")
    if abs(period - expected) > TOL_P1 or max(periods) - min(periods) > TOL_P1:
        fail(f"steady periods {min(periods)}..{max(periods)} cycles, want {expected}±{TOL_P1}")
    return (refs, period), f"low_high={refs[min(refs)]} high_high={refs[max(refs)]} period={period}"


def classify(pair, refs, period, old, new):
    high, length = pair
    if high >= length or abs(length - period) > TOL_P1:
        return "split"
    if abs(high - refs[old]) <= TOL_P1:
        return "old"
    if abs(high - refs[new]) <= TOL_P1:
        return "new"
    return "neither"


def p1_one(rec, refs, period):
    """(outcome, reason, latency or None)."""
    where = f"update {rec['i']} {rec['from']}->{rec['to']}"
    old, new = rec.int("from"), rec.int("to")
    need(old in refs and new in refs and old != new, f"{where}: not a change between the duties")
    if not rec.flag("issued"):
        return "NOT_RUN", f"{where}: not issued ({rec['result']})", None
    if rec["result"] != "ok":
        return "UNDECIDED", f"{where}: capture {rec['result']} after the write", None
    if rec.int("flags") or rec.flag("stalled"):
        return "UNDECIDED", f"{where}: flags={rec['flags']} stalled={rec['stalled']}", None
    pairs = [decode(w) for w in rec.words()]
    need(len(pairs) == P1_BEFORE + P1_AFTER, f"{where}: {len(pairs)} words")
    classes = [classify(p, refs, period, old, new) for p in pairs]
    for kind in ("split", "neither"):
        if kind in classes:
            i = classes.index(kind)
            return "FAIL", f"{where}: {kind} at word {i}: {pairs[i]}", None
    if "new" in classes[:P1_BEFORE]:
        return "FAIL", f"{where}: new_before_write: {classes}", None
    after = classes[P1_BEFORE:]
    if "new" not in after:
        return "FAIL", f"{where}: not_seen: {classes}", None
    first = after.index("new")
    if "old" in after[first:]:
        return "FAIL", f"{where}: revert: {classes}", None
    # The write lies inside the period of word 2 when its bracket, from the read of word 1 (at
    # most 2 µs after that period began), ends before the period does.
    late = rec.int("seen_to_write_us") + rec.int("write_us") + 2
    latency = first - 1 if late < P1_PERIOD_US - 2 else None
    return "PASS", "", latency


def p1_update(updates, refs_period):
    refs, period = refs_period
    outcomes, reasons, latency, unresolved, call = [], {}, {}, 0, []
    bins = {}
    for rec in updates:
        result, reason, lat = p1_one(rec, refs, period)
        outcomes.append(result)
        reasons.setdefault(result, reason)
        if result == "PASS":
            direction = "down" if rec.int("to") < rec.int("from") else "up"
            bins.setdefault(direction, set()).add(rec.int("phase_us"))
            call.append(rec.int("write_us"))
            if lat is None:
                unresolved += 1
            else:
                latency[lat] = latency.get(lat, 0) + 1
    if len(updates) < P1_UPDATES and not (updates and updates[-1]["result"] != "ok"):
        outcomes.append("NOT_RUN")
        reasons.setdefault("NOT_RUN", f"{len(updates)} of {P1_UPDATES} updates")
    elif len(updates) < P1_UPDATES:
        outcomes.append("NOT_RUN")
        reasons.setdefault("NOT_RUN", f"{P1_UPDATES - len(updates)} updates not run after the image's error")
    counts = " ".join(f"{k.lower()}={outcomes.count(k)}" for k in OUTCOMES if k != "INVALID")
    hist = ",".join(f"{k}:{v}" for k, v in sorted(latency.items())) or "none"
    cover = " ".join(f"bins_{d}={len(bins.get(d, ()))}" for d in ("down", "up"))
    detail = (f"{counts} {cover} latency_periods={hist} latency_unresolved={unresolved} "
              f"update_call_us={min(call, default=0)}..{max(call, default=0)}")
    result = worst(outcomes)
    if result != "PASS":
        detail += f" first={reasons[result]}"
    return result, detail


def periods(rises, falls, where):
    """Complete periods (rise, next rise, high); a rise-to-rise without exactly one fall is split."""
    out = []
    for x, y in zip(rises, rises[1:]):
        inside = [v for v in falls if x < v < y]
        if abs(y - x - P2_PERIOD) > TOL_P2 or len(inside) != 1:
            fail(f"{where}: split: {y - x} samples, {len(inside)} falls from {x}")
        out.append((x, y, inside[0] - x))
    return out


def circular(d):
    return (d + P2_PERIOD // 2) % P2_PERIOD - P2_PERIOD // 2


def pair_rises(a, b):
    """Each GPIO22 rise with the first unused GPIO23 rise within one period after it."""
    pairs, used = [], 0
    for x in a:
        while used < len(b) and b[used] < x:
            used += 1
        if used < len(b) and b[used] < x + P2_PERIOD:
            pairs.append((x, b[used]))
            used += 1
    return pairs


def p2_window(rec, duty):
    """(phases, mixed) of one complete window; raises the window's outcome otherwise."""
    w = rec.int("w")
    where = f"window {w}"
    update = rec["kind"] == "update"
    if rec["result"] != "ok":
        if update and not rec.flag("issued"):
            not_run(f"{where}: not issued ({rec['result']})")
        undecided(f"{where}: capture {rec['result']}")
    if update:
        need(rec.flag("issued"), f"{where}: complete without its write")
    if rec.flag("stall_in_window") or rec.flag("stall_at_done"):
        undecided(f"{where}: stall in the window (in={rec['stall_in_window']} at_done={rec['stall_at_done']})")
    if rec.int("overflow"):
        undecided(f"{where}: {rec['overflow']} edges beyond the list")
    if rec.int("samples") != P2_SAMPLES:
        undecided(f"{where}: {rec['samples']} samples")
    lists = {k: rec.ints(k) for k in ("a_rise", "a_fall", "b_rise", "b_fall")}
    first = rec.int("first")
    for ch in ("a", "b"):
        merged = sorted([(v, 1) for v in lists[f"{ch}_rise"]] + [(v, 0) for v in lists[f"{ch}_fall"]])
        need(all(first <= v < P2_SAMPLES for v, _ in merged), f"{where}: {ch} edge out of range")
        need(len({v for v, _ in merged}) == len(merged), f"{where}: {ch} edges repeat")
        need(all(e1[1] != e2[1] for e1, e2 in zip(merged, merged[1:])),
             f"{where}: {ch} rises and falls do not alternate")
    new = {"a": rec.int("a"), "b": rec.int("b")}
    old = {"a": new["b"], "b": new["a"]} if update else new
    brackets = {"a": (rec.int("write_from_us"), rec.int("write0_us")),
                "b": (rec.int("write0_us"), rec.int("write1_us"))}
    classes = {}
    for ch in ("a", "b"):
        per = periods(lists[f"{ch}_rise"], lists[f"{ch}_fall"], f"{where} {ch}")
        kinds = []
        for x, y, high in per:
            if abs(high - duty[old[ch]]) <= TOL_P2:
                kinds.append("old")
            elif update and abs(high - duty[new[ch]]) <= TOL_P2:
                kinds.append("new")
            else:
                fail(f"{where} {ch}: neither: high {high} samples at {x}, want "
                     f"{duty[old[ch]]}" + (f" or {duty[new[ch]]}" if update else "") + f"±{TOL_P2}")
        classes[ch] = {x: k for (x, _, _), k in zip(per, kinds)}
        if not update:
            if len(per) < P2_MIN_STEADY:
                undecided(f"{where} {ch}: {len(per)} complete periods")
            continue
        lo = brackets[ch][0] * P2_PER_US - P2_BRACKET
        hi = brackets[ch][1] * P2_PER_US + P2_BRACKET
        if "new" in kinds and "old" in kinds[kinds.index("new"):]:
            fail(f"{where} {ch}: revert: {kinds}")
        if any(k == "new" and y <= lo for (x, y, _), k in zip(per, kinds)):
            fail(f"{where} {ch}: new_before_write (write from sample {lo})")
        before = sum(1 for (x, y, _), k in zip(per, kinds) if k == "old" and y <= lo)
        after = sum(1 for (x, y, _), k in zip(per, kinds) if k == "new" and x >= hi)
        if before < P2_MIN_SIDE or after < P2_MIN_SIDE:
            undecided(f"{where} {ch}: {before} old periods before the write and {after} new after, "
                      f"want {P2_MIN_SIDE} each")
    pairs = pair_rises(lists["a_rise"], lists["b_rise"])
    phases = [(y - x) % P2_PERIOD for x, y in pairs]
    mixed = sum(1 for x, y in pairs if x in classes["a"] and y in classes["b"]
                and classes["a"][x] != classes["b"][y])
    return phases, mixed


def p2(start, windows, done):
    ticks = start.int("period_ticks")
    duty = {start.int(k): start.int(k) * P2_PERIOD // ticks for k in ("low", "high")}
    outcomes, reasons, phases, mixed = [], {}, [], []
    for rec in windows:
        try:
            ph, mx = p2_window(rec, duty)
            phases += ph
            if rec["kind"] == "update":
                mixed.append(mx)
            outcomes.append("PASS")
        except Outcome as o:
            outcomes.append(o.result)
            reasons.setdefault(o.result, o.reason)
    if len(windows) < P2_STEADY + P2_UPDATE:
        outcomes.append("NOT_RUN")
        reasons.setdefault("NOT_RUN", f"{len(windows)} of {P2_STEADY + P2_UPDATE} windows ({done['result']})")
    centre = None
    if phases:
        ref = phases[0]
        centre = (ref + statistics.median_low(circular(p - ref) for p in phases)) % P2_PERIOD
        off = [p for p in phases if abs(circular(p - centre)) > TOL_P2]
        if off:
            outcomes.append("FAIL")
            reasons.setdefault("FAIL", f"phase {centre} samples, {len(off)} pairs off by more than {TOL_P2}: {off[:8]}")
    elif "PASS" in outcomes:
        outcomes.append("UNDECIDED")
        reasons.setdefault("UNDECIDED", "no phase pair")
    counts = " ".join(f"{k.lower()}={outcomes.count(k)}" for k in OUTCOMES if k != "INVALID")
    result = worst(outcomes)
    detail = (f"{counts} windows={len(windows)} phase_samples={centre} mixed_periods={sum(mixed)} "
              f"mixed_per_update={','.join(map(str, mixed)) or 'none'}")
    if result != "PASS":
        detail += f" first={reasons[result]}"
    return result, detail


def wrap_end(end):
    for gpio in (12, 13):
        ctrl, pad = end.hex(f"ctrl{gpio}"), end.hex(f"pad{gpio}")
        if ctrl >> 14 & 3 == 3 or not pad & PAD_OD or end.hex("rio_oe") >> gpio & 1:
            fail(f"GPIO{gpio} output not disabled: ctrl=0x{ctrl:08x} pad=0x{pad:08x} rio_oe={end['rio_oe']}")
    for gpio in (22, 23):
        if not end.hex(f"pad{gpio}") & PAD_IE:
            undecided(f"GPIO{gpio} input buffer off: pad=0x{end.hex(f'pad{gpio}'):08x}")
    if end.int("samples") == 0:
        undecided("no end sample")
    if end.int("gpio22_high") or end.int("gpio23_high"):
        fail(f"pads after the end: gpio22_high={end['gpio22_high']} gpio23_high={end['gpio23_high']}")
    return f"p1={end['p1']} p2={end['p2']} samples={end['samples']}"


def run_row(name, check):
    try:
        result = check()
        if isinstance(result, tuple):
            return (name,) + result
        return (name, "PASS", result)
    except Outcome as o:
        return (name, o.result, o.reason)


def verify_wrap(recs):
    start, steady, updates, _, windows, p2_done, end = read_wrap(recs)
    rows = []
    refs = None
    try:
        refs, detail = p1_steady(start, steady)
        rows.append(("p1_steady", "PASS", detail))
    except Outcome as o:
        rows.append(("p1_steady", o.result, o.reason))
    if refs is None:
        rows.append(("p1_update", "NOT_RUN", "no steady reference"))
    else:
        rows.append(run_row("p1_update", lambda: p1_update(updates, refs)))
    rows.append(run_row("p2", lambda: p2(start, windows, p2_done or {"result": "not_run"})))
    rows.append(run_row("end", lambda: wrap_end(end)))
    return rows


# ---- trips -----------------------------------------------------------------------------------

ARMED = ("arm", "armed_samples", "armed_en_high", "armed_pwm_high", "armed_rises", "armed_gap_us", "run_words")
RECORD = ("blocked", "trip_arm", "reason", "code_core", "code", "pin", "register")
WATCH = ("watch_from_us", "watch_to_us", "samples", "gap_before_us", "unwitnessed", "en_fell", "en_last_high_us", "en_low_us",
         "en_high_after", "pwm_high_after", "gap_after_us", "covered_us", "pwm_low", "pwm_low_us",
         "monitor_tick")
OWNER = ("ready", "issued", "acked", "owner_armed", "rise_seen", "rise_to_call_us", "owner_tick")
AUDIT = ("ready", "issued", "written", "readback", "ctrl_after", "pwm_low_after_write")
STOP = ("stop_state", "stop_reason")
CLEANUP = ("row", "rep", "early", "ctrl12", "ctrl13", "pad12", "pad13", "words_safe", "low_samples",
           "high_samples", "blocked", "confirmed")
TRIPS_END = ("samples", "max_gap_us", "gpio22_high", "gpio23_high", "run_known", "run12", "run13",
             "ctrl12", "ctrl13", "pad_run12", "pad_run13", "pad12", "pad13", "state")
FLAGS = ("run_words", "ready", "issued", "acked", "owner_armed", "rise_seen", "owner_tick", "en_fell",
         "pwm_low", "monitor_tick", "pwm_low_after_write", "early", "words_safe", "blocked",
         "confirmed", "armed")


def shapes(head, stimulus, extra=()):
    """The field sets of one row: not armed, armed but not ready, and complete."""
    return (head + ("armed",), head + ("armed",) + ARMED + ("ready",) + RECORD,
            head + ("armed",) + ARMED + stimulus + WATCH + extra + RECORD)


def check_numbers(rec):
    for key, value in rec.items():
        if key in FLAGS:
            rec.flag(key)
        elif key in ("written", "readback", "ctrl_after", "ctrl12", "ctrl13", "pad12", "pad13",
                     "run12", "run13", "pad_run12", "pad_run13"):
            rec.hex(key)
        elif key in ("reason", "register", "pin", "code", "code_core", "trip_arm", "state", "row",
                     "kind", "stop_state", "stop_reason") and not INT.fullmatch(value):
            need(re.fullmatch(r"[\w()]+", value), f"{rec.tag}: {key}={value}")
        else:
            rec.int(key)


def read_trips(recs, variant):
    r = Reader(recs)
    r.take("SOBS_BOOT")
    start = r.take("SOBS_TRIPS_START", tuple(PLAN_TRIPS) + ("end",))
    plan(start, PLAN_TRIPS)
    need(start["end"] == variant, f"SOBS_TRIPS_START end={start['end']}, the image is {variant}")
    rows, abort = [], None
    order = [("SOBS_TRIP", "trip", rep) for rep in range(REPS)]
    order += [("SOBS_AUDIT", "audit", rep) for rep in range(REPS)]
    order += [("SOBS_END", "end", 0)]
    for tag, row, rep in order:
        if r.peek() != tag:
            break
        if tag == "SOBS_AUDIT":
            rec = r.take(tag, *shapes(("rep",), AUDIT))
        elif tag == "SOBS_TRIP":
            rec = r.take(tag, *shapes(("rep",), OWNER))
        else:
            rec = r.take(tag, *shapes(("kind",), OWNER, STOP if variant == "stop" else ()))
            need(rec["kind"] == variant, f"SOBS_END kind={rec['kind']}, the image is {variant}")
        if "rep" in rec:
            need(rec.int("rep") == rep, f"{tag} rep={rec['rep']} where {rep} belongs")
        check_numbers(rec)
        clean = r.take("SOBS_CLEANUP", CLEANUP)
        check_numbers(clean)
        need((clean["row"], clean.int("rep")) == (row, rep), f"SOBS_CLEANUP of {clean['row']} {clean['rep']} after {row} {rep}")
        rows.append((row, rec, clean))
        if r.peek() == "SOBS_ABORT":
            abort = r.take("SOBS_ABORT", ("row", "rep", "reason"))
            need((abort["row"], abort.int("rep")) == (row, rep), "SOBS_ABORT names another row")
            need(abort["reason"] in ("cleanup", "owner"), f"SOBS_ABORT reason={abort['reason']}")
            break
    need(abort is not None or len(rows) == len(order),
         f"{len(rows)} of {len(order)} rows without SOBS_ABORT")
    if abort is not None:
        row, rec, clean = rows[-1]
        acked = rec.get("acked", "1") == "1"
        want = "cleanup" if not clean.flag("confirmed") else None if acked else "owner"
        need(abort["reason"] == want, f"SOBS_ABORT reason={abort['reason']}, the row says {want}")
    else:
        need(all(c.flag("confirmed") and (rec.get("acked", "1") == "1") for _, rec, c in rows),
             "a row with an unconfirmed cleanup or no answer, but no SOBS_ABORT")
    end = r.take("SOBS_TRIPS_END", TRIPS_END)
    check_numbers(end)
    r.end()
    return rows, abort, end


def safe_words(end):
    need(end.flag("run_known"), "SOBS_TRIPS_END: the RUN words were never seen")
    return end.hex("run12") & 0x1F | SAFE_LOW, end.hex("run13") & 0x1F | SAFE_LOW


def armed(rec, where):
    if not rec.flag("armed"):
        not_run(f"{where}: no fresh arm")
    n, en, pwm, rises = (rec.int(k) for k in ("armed_samples", "armed_en_high", "armed_pwm_high", "armed_rises"))
    if not rec.flag("run_words"):
        fail(f"{where}: the released CTRL words are not the plain RUN words")
    if n == 0 or en != n:
        fail(f"{where}: EN high in {en} of {n} armed samples")
    if not 0.3 * n <= pwm <= 0.7 * n or not 19 <= rises <= 21:
        fail(f"{where}: PWM high in {pwm} of {n} armed samples with {rises} rises, want 30-70 % and 19-21")
    if rec.int("armed_gap_us") > GAP_US:
        undecided(f"{where}: armed sampling gap {rec['armed_gap_us']} µs")
    if not rec.flag("ready"):
        not_run(f"{where}: not armed or not on the RUN words right before the stimulus")
    if not rec.flag("issued"):
        not_run(f"{where}: not issued")


def en_fall(rec, where, bound):
    """EN's latency: the first low sample's time, judged against `bound` by its bracket."""
    if not rec.flag("en_fell"):
        # No fall is a failure only if the capture covered the bound without a gap; a capture
        # that ended or paused before it cannot tell.
        if rec.int("watch_to_us") < bound or rec.int("gap_before_us") > GAP_US:
            undecided(f"{where}: EN not seen low, capture to {rec['watch_to_us']} µs with gap "
                      f"{rec['gap_before_us']} µs, bound {bound}")
        fail(f"{where}: EN did not fall by {rec['watch_to_us']} µs, bound {bound}")
    if rec.int("unwitnessed"):
        undecided(f"{where}: EN low before any high sample")
    low, high = rec.int("en_low_us"), rec.int("en_last_high_us")
    if low <= 0:
        undecided(f"{where}: EN's first low sample {low} µs, not after the stimulus")
    if low > bound:
        if high > bound:
            fail(f"{where}: EN high at {high} µs, past the bound {bound}")
        undecided(f"{where}: EN fell between {high} and {low} µs, across the bound {bound}")
    if rec.int("covered_us") < OBSERVE_US or rec.int("gap_after_us") > GAP_US:
        undecided(f"{where}: after EN fell {rec['covered_us']} µs covered, gap {rec['gap_after_us']} µs")
    if rec.int("en_high_after") or rec.int("pwm_high_after"):
        fail(f"{where}: after EN fell: en_high={rec['en_high_after']} pwm_high={rec['pwm_high_after']}")
    return low


def cleaned(clean, where, safe):
    words_safe = (clean.hex("ctrl12"), clean.hex("ctrl13")) == safe
    if not clean.flag("confirmed") or not words_safe:
        fail(f"{where}: cleanup not confirmed: ctrl12={clean['ctrl12']} ctrl13={clean['ctrl13']} "
             f"words_safe={clean['words_safe']} high={clean['high_samples']} blocked={clean['blocked']}")


def owner_answered(rec, where):
    if not rec.flag("acked"):
        undecided(f"{where}: the owner did not answer; the campaign ended")


def latch(rec, where, code):
    if rec["blocked"] != "1" or rec["trip_arm"] != rec["arm"]:
        fail(f"{where}: blocked={rec['blocked']} trip_arm={rec['trip_arm']} arm={rec['arm']}")
    if (rec["reason"], rec["code_core"], rec["code"]) != ("Latch", "1", str(code)):
        fail(f"{where}: record reason={rec['reason']} core={rec['code_core']} code={rec['code']}, want Latch 1 {code}")


def attribution(rec):
    return "owner" if not rec.flag("monitor_tick") and not rec.flag("owner_tick") else "ambiguous"


def trip_row(rec, clean, safe):
    where = f"trip {rec['rep']}"
    cleaned(clean, where, safe)
    armed(rec, where)
    owner_answered(rec, where)
    if not rec.flag("rise_seen") or rec.int("rise_to_call_us") > HIGH_PHASE_US:
        undecided(f"{where}: the call was not within {HIGH_PHASE_US} µs of a rising edge")
    latency = en_fall(rec, where, TRIP_BOUND)
    latch(rec, where, TRIP_CODE)
    return latency, rec.int("pwm_low_us") if rec.flag("pwm_low") else None, attribution(rec)


def audit_row(rec, clean, safe):
    where = f"audit {rec['rep']}"
    cleaned(clean, where, safe)
    armed(rec, where)
    if rec.hex("readback") != rec.hex("written"):
        undecided(f"{where}: CTRL read back {rec['readback']}, written {rec['written']}")
    if not rec.flag("en_fell"):
        en_fall(rec, where, SLOW_BOUND)
    if rec.flag("pwm_low_after_write"):
        undecided(f"{where}: GPIO22 low after the write while EN was high")
    if rec.int("en_last_high_us") <= HIGH_US + 5:
        undecided(f"{where}: forced interval {rec['en_last_high_us']} µs, not longer than a PWM high time")
    latency = en_fall(rec, where, SLOW_BOUND)
    if rec.hex("ctrl_after") != safe[0]:
        fail(f"{where}: CTRL {rec['ctrl_after']} after EN fell, want 0x{safe[0]:08x}")
    if (rec["blocked"], rec["trip_arm"], rec["reason"], rec["pin"], rec["register"]) != (
            "1", rec["arm"], "PinAudit", "12", "Ctrl"):
        fail(f"{where}: record blocked={rec['blocked']} arm={rec['trip_arm']} reason={rec['reason']} "
             f"pin={rec['pin']} register={rec['register']}, want PinAudit 12 Ctrl")
    return latency, rec.int("pwm_low_us") if rec.flag("pwm_low") else None, "monitor"


def end_row(rec, clean, safe):
    where = f"end {rec['kind']}"
    cleaned(clean, where, safe)
    armed(rec, where)
    owner_answered(rec, where)
    latency = en_fall(rec, where, TRIP_BOUND)
    if rec["kind"] == "drop":
        latch(rec, where, DROPPED)
    else:
        if (rec["stop_state"], rec["stop_reason"]) != ("Some(Stopped)", str(TRIP_CODE)):
            fail(f"{where}: proc1 {rec['stop_state']} reason {rec['stop_reason']}, want Some(Stopped) {TRIP_CODE}")
        if rec["blocked"] != "1" or rec["trip_arm"] != rec["arm"]:
            fail(f"{where}: the monitor did not block the arm")
        # A core's end is recorded as Conditions; the ended core is its status word.
        if (rec["reason"], rec["pin"], rec["register"], rec["code"]) != ("Conditions", "none", "none", "none"):
            fail(f"{where}: record reason={rec['reason']} pin={rec['pin']} register={rec['register']} "
                 f"code={rec['code']}, want Conditions without pin or code")
    return latency, rec.int("pwm_low_us") if rec.flag("pwm_low") else None, attribution(rec)


def judged(name, trials, check, safe, planned):
    outcomes, reasons, lat, pwm, attr = [], {}, [], [], {}
    for rec, clean in trials:
        try:
            latency, pwm_low, who = check(rec, clean, safe)
            outcomes.append("PASS")
            lat.append(latency)
            if pwm_low is not None:
                pwm.append(pwm_low)
            attr[who] = attr.get(who, 0) + 1
        except Outcome as o:
            outcomes.append(o.result)
            reasons.setdefault(o.result, o.reason)
    if len(trials) < planned:
        outcomes.append("NOT_RUN")
        reasons.setdefault("NOT_RUN", f"{planned - len(trials)} of {planned} not run: the campaign ended")
    result = worst(outcomes)
    counts = " ".join(f"{k.lower()}={outcomes.count(k)}" for k in OUTCOMES if k != "INVALID")
    detail = (f"{counts} en_low_us={min(lat, default=0)}..{max(lat, default=0)} "
              f"pwm_low_us={min(pwm, default=0)}..{max(pwm, default=0)} "
              + " ".join(f"attribution_{k}={v}" for k, v in sorted(attr.items())))
    if result != "PASS":
        detail += f" first={reasons[result]}"
    return (name, result, detail.strip())


def final(end, safe):
    words = (end.hex("ctrl12"), end.hex("ctrl13"))
    if words != safe:
        fail(f"end CTRL ctrl12={end['ctrl12']} ctrl13={end['ctrl13']}, want 0x{safe[0]:08x} 0x{safe[1]:08x}")
    for gpio in (12, 13):
        if end.hex(f"pad{gpio}") != end.hex(f"pad_run{gpio}") or end.hex(f"pad{gpio}") & PAD_OD:
            fail(f"end PAD{gpio}={end[f'pad{gpio}']}, want {end[f'pad_run{gpio}']} with OD clear")
    if end["state"] != "Blocked":
        fail(f"the gate is {end['state']} at the end")
    if end.int("samples") == 0 or end.int("max_gap_us") > GAP_US:
        undecided(f"end: {end['samples']} samples, gap {end['max_gap_us']} µs")
    if end.int("gpio22_high") or end.int("gpio23_high"):
        fail(f"pads at the end: gpio22_high={end['gpio22_high']} gpio23_high={end['gpio23_high']}")
    return f"samples={end['samples']} driven_low=1"


def verify_trips(recs, variant):
    rows, _, end = read_trips(recs, variant)
    safe = safe_words(end)
    by = {k: [(rec, clean) for row, rec, clean in rows if row == k] for k in ("trip", "audit", "end")}
    out = [judged("trip", by["trip"], trip_row, safe, REPS),
           judged("audit", by["audit"], audit_row, safe, REPS),
           judged("end", by["end"], end_row, safe, 1)]
    out.append(run_row("final", lambda: final(end, safe)))
    return out


def verify(image, text):
    """Rows `(name, result, detail)`; one INVALID row if the capture is malformed."""
    try:
        recs = records(text)
        if image == "wrap":
            return verify_wrap(recs)
        return verify_trips(recs, "stop" if image == "trips-stop" else "drop")
    except (Invalid, KeyError, ValueError, IndexError) as error:
        return [("capture", "INVALID", str(error))]


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("image", choices=("wrap", "trips", "trips-stop"))
    parser.add_argument("uart0", type=Path)
    args = parser.parse_args()
    rows = verify(args.image, args.uart0.read_text(errors="replace"))
    for name, result, detail in rows:
        print(f"SOBS_VERDICT row={name} result={result} {detail}")
    result = worst([r for _, r, _ in rows])
    print(f"SOBS_RESULT image={args.image} result={result}")
    return 0 if result == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
