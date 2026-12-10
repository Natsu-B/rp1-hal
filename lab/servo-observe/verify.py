#!/usr/bin/env python3
"""Judge one boot of a servo-observe image from its UART0 capture.

usage: verify.py {wrap,trips} UART0

UART0 is the RP1 log of the boot (a capture with or without the runner's `[time] ` prefixes).
Every row prints one verdict line, `SOBS_VERDICT row=<row> result=<outcome> ...`, and the image
one `SOBS_RESULT image=<image> result=<outcome>`. Outcomes:

- PASS: the stimulus happened and every check of the row held.
- FAIL: the stimulus happened and a check failed (the reason and the captured values follow).
- UNDECIDED: the stimulus happened but the capture cannot decide (a stalled or overflowed
  capture, a sampling gap, a trip outside the PWM's high phase).
- NOT_RUN: the stimulus did not happen (no arm, no line, the image stopped before the row).

The image's result is FAIL if any row failed, else NOT_RUN or UNDECIDED if any row is, else
PASS. The exit status is 0 only for PASS.

wrap (README.md "pwm-wrap"):
- p1_steady: per duty, 64 periods with a clean capture; highs and periods each within 2
  quanta (6 SM cycles at 200 MHz); the period is 4 SM cycles per PWM tick ± 2 quanta.
- p1_update: 1,000 updates. Each captured period is classified against the steady references
  (± TOL_P1 cycles): `old`, `new`, `neither` (FAIL) and, for a period off the reference,
  `split` (FAIL). The two periods before the write must be old (else `new_before_write`); after
  it the sequence must be old* new+ (`revert` otherwise) with a new period among the six
  (`not_seen` otherwise). The number of periods from the write's period to the first new one is
  reported only (`latency`), as is the update call's time.
- p2: 24 windows. Every period of each channel 1,000 ± TOL_P2 samples (20 MHz), every high
  time the requested duty ± TOL_P2, the phase from a GPIO22 rise to the next GPIO23 rise equal
  in all windows ± TOL_P2; in an update window each channel old* new+ as in p1. The periods
  where one channel shows its new duty and the other its old one are reported (`mixed`), not
  judged (docs/pwm.md: one SET_UPDATE per call).
- end: duty 0, both channels stopped, GPIO22 and GPIO23 low.

trips (README.md "trips"), with S = 5,000 µs, M = MONITOR_DELAY_BUDGET_US = 1,000 µs (the
declaration's assumption), W = W_ALLOW = 5 µs (this lab's assumption: it does not measure W)
and SLACK = 50 µs (one sampling turn and its TIMER read):
- trip (20): armed (EN high in every armed sample, PWM high in 30-70 % of them), the trip inside
  a high phase (else UNDECIDED), EN low ≤ W + SLACK after the trip's TIMER read, no EN or PWM
  high sample after it, Blocked with reason Latch and the owner's code.
- audit (20): armed; GPIO22 seen high between the CTRL write and EN's fall (else UNDECIDED);
  EN low ≤ S + M + W + SLACK after the write; no EN or PWM high sample after; CTRL rewritten by
  the FORCE; Blocked with reason PinAudit, GPIO12, CTRL. `restored=1` (no trip; the row wrote
  CTRL back itself) is FAIL.
- end: drop: as trip, with the code DROPPED (0xffff). stop: EN low ≤ W + SLACK after the
  owner's last TIMER read before `status::stop` (`finish` forces on the owner's core), no EN or PWM high after, proc1 Stopped with the row's code, the
  monitor Blocked (its reason reported).
- final: GPIO22 and GPIO23 low in every sample of the last 10 ms.
"""
import argparse
from pathlib import Path
import re
import statistics
import sys

OUTCOMES = ("PASS", "UNDECIDED", "NOT_RUN", "FAIL")

# wrap
P1_UPDATES = 1000
P1_QUANTUM = 3
TOL_P1 = 2 * P1_QUANTUM
P2_WINDOWS = 24
P2_STEADY = 8
P2_PERIOD = 1000
P2_SPAN_US = 850
TOL_P2 = 3

# trips
S_US = 5000
M_US = 1000
W_ALLOW_US = 5
SLACK_US = 50
TRIP_BOUND = W_ALLOW_US + SLACK_US
SLOW_BOUND = S_US + M_US + W_ALLOW_US + SLACK_US
REPS = 20
TRIP_CODE = 0x5B
DROPPED = 0xFFFF


class Outcome(Exception):
    def __init__(self, result, reason):
        super().__init__(reason)
        self.result = result
        self.reason = reason


def fail(reason):
    raise Outcome("FAIL", reason)


def undecided(reason):
    raise Outcome("UNDECIDED", reason)


def not_run(reason):
    raise Outcome("NOT_RUN", reason)


def lines(text):
    """The image's marker lines, without a capture's prefix."""
    out = []
    for line in text.replace("\r", "").splitlines():
        at = line.find("SOBS_")
        if at >= 0:
            out.append(line[at:].strip())
    return out


def fields(line):
    return dict(re.findall(r"(\w+)=(\S+)", line))


def marked(all_lines, prefix):
    return [fields(line) for line in all_lines if line.split(" ", 1)[0] == prefix]


def worst(outcomes):
    return max(outcomes, key=OUTCOMES.index) if outcomes else "NOT_RUN"


# ---- wrap ------------------------------------------------------------------------------------

def decode(word):
    """pio_motion::PwmTicks::from_word: (high, period) in SM cycles."""
    high = 8 + 3 * ((~word) & 0xFFFF)
    period = 8 + 3 * ((~word >> 16) & 0xFFFF)
    return high, period


def words(f):
    return [decode(int(w, 16)) for w in f["words"].split(",")]


def p1_steady(all_lines):
    start = marked(all_lines, "SOBS_WRAP_START")
    if len(start) != 1:
        not_run("no SOBS_WRAP_START line")
    expected = 4 * int(start[0]["period_ticks"])
    steady = {f["duty"]: f for f in marked(all_lines, "SOBS_P1_STEADY")}
    if set(steady) != {"low", "high"}:
        not_run(f"steady captures {sorted(steady)} of low, high")
    refs = {}
    for label, f in steady.items():
        if f["flags"] != "0" or f["stalled"] != "0":
            undecided(f"steady {label}: flags={f['flags']} stalled={f['stalled']}")
        pairs = words(f)
        highs = [h for h, _ in pairs]
        periods = [p for _, p in pairs]
        if max(highs) - min(highs) > TOL_P1 or max(periods) - min(periods) > TOL_P1:
            undecided(f"steady {label}: highs {min(highs)}..{max(highs)} periods "
                      f"{min(periods)}..{max(periods)} spread more than {TOL_P1} cycles")
        ref = (statistics.median_low(highs), statistics.median_low(periods))
        if abs(ref[1] - expected) > TOL_P1:
            fail(f"steady {label}: period {ref[1]} cycles, want {expected}±{TOL_P1}")
        refs[int(f["ticks"])] = ref
    return refs, (f"low_high={refs[min(refs)][0]} high_high={refs[max(refs)][0]} "
                  f"period={refs[min(refs)][1]} expected_period={expected}")


def classify(pair, refs, old, new):
    high, period = pair
    if abs(period - refs[old][1]) > TOL_P1:
        return "split"
    if abs(high - refs[old][0]) <= TOL_P1:
        return "old"
    if abs(high - refs[new][0]) <= TOL_P1:
        return "new"
    return "neither"


def sequence(classes, values, where):
    """old* new+ after the write; the reason of the first violation, if any."""
    for kind in ("split", "neither"):
        if kind in classes:
            i = classes.index(kind)
            fail(f"{where}: {kind} at period {i}: {values[i]}")
    if "new" not in classes:
        fail(f"{where}: not_seen: {values}")
    first = classes.index("new")
    if "old" in classes[first:]:
        fail(f"{where}: revert: {classes} {values}")
    return first


def p1_update(all_lines, refs):
    updates = marked(all_lines, "SOBS_P1_UPDATE")
    done = marked(all_lines, "SOBS_P1_DONE")
    latency, undecided_n, call_us = {}, 0, []
    for f in updates:
        old, new = int(f["from"]), int(f["to"])
        where = f"update {f['i']} {old}->{new}"
        if old not in refs or new not in refs:
            fail(f"{where}: no steady reference")
        if f["flags"] != "0" or f["stalled"] != "0":
            undecided_n += 1
            continue
        pairs = words(f)
        classes = [classify(p, refs, old, new) for p in pairs]
        if classes[0] != "old" or classes[1] != "old":
            fail(f"{where}: new_before_write: {classes[:2]} {pairs[:2]}")
        first = 2 + sequence(classes[2:], pairs[2:], where)
        # The write lands in period 2 + seen_to_write_us // 50 (50 µs periods); measured only.
        write_period = 2 + int(f["seen_to_write_us"]) // 50
        key = first - write_period
        latency[key] = latency.get(key, 0) + 1
        call_us.append(int(f["write_us"]))
    if len(updates) < P1_UPDATES:
        reason = done[0]["result"] if done else "no SOBS_P1_DONE"
        not_run(f"{len(updates)} of {P1_UPDATES} updates ({reason})")
    if undecided_n:
        undecided(f"{undecided_n} updates with a stalled or overflowed capture")
    hist = ",".join(f"{k}:{v}" for k, v in sorted(latency.items()))
    return f"updates={len(updates)} latency_periods={hist} update_call_us={min(call_us)}..{max(call_us)}"


def p2_window(f, refs):
    where = f"window {f['w']}"
    lists = {}
    for name in ("a_rise", "a_fall", "b_rise", "b_fall"):
        text = f.get(name, "")
        lists[name] = [int(v) for v in text.split(",")] if text else []
    if f["overflow"] != "0":
        undecided(f"{where}: {f['overflow']} edges beyond the list")
    if int(f["span_us"]) > P2_SPAN_US:
        undecided(f"{where}: transfer took {f['span_us']} µs (a stalled sampler)")
    update = f["kind"] == "update"
    new = {"a": int(f["a"]), "b": int(f["b"])}
    old = {"a": new["b"], "b": new["a"]} if update else new
    out = {}
    for ch in ("a", "b"):
        rises, falls = lists[f"{ch}_rise"], lists[f"{ch}_fall"]
        if len(rises) < 3:
            undecided(f"{where}: {len(rises)} rises on {ch}")
        for x, y in zip(rises, rises[1:]):
            if abs(y - x - P2_PERIOD) > TOL_P2:
                fail(f"{where}: split on {ch}: period {y - x} samples at {x}")
        highs = []
        for x, y in zip(rises, rises[1:]):
            fall = [v for v in falls if x < v < y]
            if len(fall) != 1:
                fail(f"{where}: split on {ch}: {len(fall)} falls in the period at {x}")
            highs.append((x, fall[0] - x))
        classes, values = [], []
        for x, high in highs:
            values.append(high)
            if abs(high - refs[old[ch]]) <= TOL_P2:
                classes.append("old")
            elif abs(high - refs[new[ch]]) <= TOL_P2:
                classes.append("new")
            else:
                classes.append("neither")
        if update:
            first = sequence(classes, values, f"{where} {ch}")
            out[ch] = (highs, classes, first)
        else:
            if any(c != "old" for c in classes):
                fail(f"{where}: {ch} highs {values}, want {refs[old[ch]]}±{TOL_P2}")
            out[ch] = (highs, classes, None)
    phases = []
    for x in lists["a_rise"]:
        later = [v for v in lists["b_rise"] if x <= v < x + P2_PERIOD]
        if later:
            phases.append((later[0] - x) % P2_PERIOD)
    mixed = 0
    if update:
        a_highs, a_classes, _ = out["a"]
        b_highs, b_classes, _ = out["b"]
        b_at = {x: c for (x, _), c in zip(b_highs, b_classes)}
        for (x, _), c in zip(a_highs, a_classes):
            pair = [b for b in b_at if x <= b < x + P2_PERIOD]
            if pair and b_at[pair[0]] != c:
                mixed += 1
    return phases, mixed


def p2(all_lines):
    windows = marked(all_lines, "SOBS_P2_WINDOW")
    if len(windows) < P2_WINDOWS:
        end = marked(all_lines, "SOBS_WRAP_END")
        reason = end[0]["p2"] if end else "no SOBS_WRAP_END"
        if not windows:
            not_run(f"no window ({reason})")
    # The requested duties as samples of the 1,000-sample period.
    start = marked(all_lines, "SOBS_WRAP_START")[0]
    ticks = int(start["period_ticks"])
    refs = {int(start[k]): int(start[k]) * P2_PERIOD // ticks for k in ("low", "high")}
    phases, mixed = [], []
    for f in windows:
        ph, mx = p2_window(f, refs)
        phases.extend(ph)
        if f["kind"] == "update":
            mixed.append(mx)
    if not phases:
        undecided("no phase sample")
    centre = statistics.median_low(phases)
    off = [p for p in phases if abs(p - centre) > TOL_P2]
    if off:
        fail(f"phase {centre} samples, {len(off)} periods off by more than {TOL_P2}: {off[:8]}")
    if len(windows) < P2_WINDOWS:
        not_run(f"{len(windows)} of {P2_WINDOWS} windows")
    return f"windows={len(windows)} phase_samples={centre} mixed_periods={sum(mixed)} mixed_per_update={mixed}"


def wrap_end(all_lines):
    end = marked(all_lines, "SOBS_WRAP_END")
    if len(end) != 1:
        not_run("no SOBS_WRAP_END line")
    f = end[0]
    if f["gpio22"] != "0" or f["gpio23"] != "0":
        fail(f"pads after the end: gpio22={f['gpio22']} gpio23={f['gpio23']}")
    return f"p1={f['p1']} p2={f['p2']}"


def verify_wrap(all_lines):
    rows = []
    refs = None
    try:
        refs, detail = p1_steady(all_lines)
        rows.append(("p1_steady", "PASS", detail))
    except Outcome as o:
        rows.append(("p1_steady", o.result, o.reason))
    if refs is None:
        rows.append(("p1_update", "NOT_RUN", "no steady reference"))
    else:
        rows.append(run_row("p1_update", lambda: p1_update(all_lines, refs)))
    rows.append(run_row("p2", lambda: p2(all_lines)))
    rows.append(run_row("end", lambda: wrap_end(all_lines)))
    return rows


# ---- trips -----------------------------------------------------------------------------------

def armed(f, where):
    if f.get("armed") != "1":
        not_run(f"{where}: not armed")
    n, en, pwm = int(f["armed_samples"]), int(f["armed_en_high"]), int(f["armed_pwm_high"])
    if n == 0 or en != n:
        fail(f"{where}: EN high in {en} of {n} armed samples")
    if not 0.3 * n <= pwm <= 0.7 * n:
        fail(f"{where}: PWM high in {pwm} of {n} armed samples, want 30-70 %")


def after_clean(f, where):
    """No EN or PWM high sample from W_ALLOW_US after EN fell on (the image counts them)."""
    if f["en_high_after"] != "0" or f["pwm_high_after"] != "0":
        fail(f"{where}: after EN fell: en_high={f['en_high_after']} pwm_high={f['pwm_high_after']}")


def latch(f, where, code):
    if f["blocked"] != "1" or f["trip_arm"] != f["arm"]:
        fail(f"{where}: blocked={f['blocked']} trip_arm={f['trip_arm']} arm={f['arm']}")
    if f["reason"] != "Latch" or f["code_core"] != "1" or f["code"] != str(code):
        fail(f"{where}: record reason={f['reason']} core={f['code_core']} code={f['code']}, "
             f"want Latch 1 {code}")


def falls_within(f, where, bound):
    if f["en_low"] != "1":
        fail(f"{where}: EN did not fall")
    latency = int(f["en_low_us"])
    if not 0 <= latency <= bound:
        fail(f"{where}: EN low after {latency} µs, bound {bound}")
    return latency


def trip_row(f):
    where = f"trip {f['rep']}"
    armed(f, where)
    if f["done"] != "1":
        fail(f"{where}: the owner did not answer")
    if f["in_high"] != "1":
        undecided(f"{where}: the trip came outside a high phase")
    latency = falls_within(f, where, TRIP_BOUND)
    after_clean(f, where)
    latch(f, where, TRIP_CODE)
    return latency


def audit_row(f):
    where = f"audit {f['rep']}"
    armed(f, where)
    if f["restored"] == "1":
        fail(f"{where}: no trip within the bound and margin; the row restored CTRL itself")
    if int(f["pwm_high_before"]) == 0:
        undecided(f"{where}: GPIO22 not seen high after the write ({f['samples_before']} samples)")
    latency = falls_within(f, where, SLOW_BOUND)
    after_clean(f, where)
    if f["ctrl_after"] == f["written"]:
        fail(f"{where}: CTRL still {f['written']} after EN fell")
    if (f["blocked"], f["trip_arm"], f["reason"], f["pin"], f["register"]) != (
            "1", f["arm"], "PinAudit", "12", "Ctrl"):
        fail(f"{where}: record blocked={f['blocked']} arm={f['trip_arm']} reason={f['reason']} "
             f"pin={f['pin']} register={f['register']}, want PinAudit 12 Ctrl")
    return latency


def end_row(f):
    where = f"end {f.get('kind')}"
    armed(f, where)
    if f["done"] != "1":
        fail(f"{where}: the owner did not answer")
    if f["kind"] == "drop":
        latency = falls_within(f, where, TRIP_BOUND)
        after_clean(f, where)
        latch(f, where, DROPPED)
    else:
        # `stop` enters `finish`, which forces from the owner's core (docs/safety.md §5).
        latency = falls_within(f, where, TRIP_BOUND)
        after_clean(f, where)
        if f["state"] != "Some(Stopped)" or f["stop_reason"] != str(TRIP_CODE):
            fail(f"{where}: proc1 state {f['state']} reason {f['stop_reason']}, "
                 f"want Some(Stopped) {TRIP_CODE}")
        if f["blocked"] != "1":
            fail(f"{where}: the monitor did not block the arm")
    return f"latency_us={latency} record_reason={f['reason']}"


def repeated(rows, row_name, check):
    if not rows:
        return (row_name, "NOT_RUN", "no line")
    outcomes, reasons, latencies = [], [], []
    for f in rows:
        try:
            latencies.append(check(f))
            outcomes.append("PASS")
        except Outcome as o:
            outcomes.append(o.result)
            reasons.append(o.reason)
    if len(rows) < REPS:
        outcomes.append("NOT_RUN")
        reasons.append(f"{len(rows)} of {REPS} rows")
    result = worst(outcomes)
    counts = " ".join(f"{k.lower()}={outcomes.count(k)}" for k in OUTCOMES)
    span = f"latency_us={min(latencies)}..{max(latencies)}" if latencies else "latency_us=none"
    detail = f"{counts} {span}"
    if reasons:
        detail += f" first={reasons[0]}"
    return (row_name, result, detail)


def final(all_lines):
    end = marked(all_lines, "SOBS_TRIPS_END")
    if len(end) != 1:
        not_run("no SOBS_TRIPS_END line")
    f = end[0]
    if int(f["samples"]) == 0 or f["gpio22_high"] != "0" or f["gpio23_high"] != "0":
        fail(f"pads at the end: samples={f['samples']} gpio22_high={f['gpio22_high']} "
             f"gpio23_high={f['gpio23_high']}")
    return f"samples={f['samples']}"


def verify_trips(all_lines):
    if len(marked(all_lines, "SOBS_TRIPS_START")) != 1:
        return [("trips", "NOT_RUN", "no SOBS_TRIPS_START line")]
    rows = [
        repeated(marked(all_lines, "SOBS_TRIP"), "trip", trip_row),
        repeated(marked(all_lines, "SOBS_AUDIT"), "audit", audit_row),
    ]
    end = marked(all_lines, "SOBS_END")
    rows.append(run_row("end", lambda: end_row(end[0]) if len(end) == 1 else not_run("no SOBS_END line")))
    rows.append(run_row("final", lambda: final(all_lines)))
    return rows


def run_row(name, check):
    try:
        return (name, "PASS", check())
    except Outcome as o:
        return (name, o.result, o.reason)
    except (KeyError, ValueError, IndexError) as error:
        return (name, "FAIL", f"malformed line: {error!r}")


def verify(image, text):
    if re.search(r"panicked|PANIC|HardFault", text):
        return [("image", "FAIL", "the capture records a panic or fault")]
    all_lines = lines(text)
    return verify_wrap(all_lines) if image == "wrap" else verify_trips(all_lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("image", choices=("wrap", "trips"))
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
