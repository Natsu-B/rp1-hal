#!/usr/bin/env python3
"""Judge one boot of the pio-deadman probe against its hardware bounds.

usage: verify.py UART0_LOG [--esp32-trip JSON] [--esp32-rearm JSON] [--esp32-hiz JSON]

UART0_LOG holds one boot from reset to DEADMAN_END. Each JSON file is the output of
`lab/edge-observer/observe.py dump` for a capture of profile `34` armed before the row and
stopped after its reply; an optional `window_s` key holds the runner's arm-to-stop time,
which must stay below the observer's 5 s expiry. The bounds are recomputed here from the
interpreter formulas, not taken from the log. A row without its data is UNPROVEN, which is not
a pass. DEADMAN_EXCESS lines report each CPU-timed row's excess over the interpreter (HP1's
measurement of the APB and synchroniser cost, not a gate); rows that do not pass get a
DEADMAN_DETAIL line; the last line is the single `DEADMAN_VERIFY result=PASS|FAIL ...` verdict. Missing or
contradictory DWELL reports require independent review before accepting the measurement.
"""
import argparse
import json
import re
import sys
from pathlib import Path

CLK_SYS_HZ = 200_000_000
TIMEOUT_US = 20
TOKEN = (TIMEOUT_US * CLK_SYS_HZ // 1_000_000 - 48) // 3
# Coarse sanity gates over the interpreter, from the structural count in HW-BOUNDS.md:
# 2 × (APB accesses × 50 + instructions × 7 + synchroniser stages + SysTick reads × 2).
GATE_PUSH = 2 * (5 * 50 + 35 * 7 + 5 + 2 * 2)
GATE_LATCH = 2 * (9 * 50 + 68 * 7 + 2 + 2 * 2)
GATE_RESTORE = 2 * (5 * 50 + 35 * 7 + 5 + 2 * 2)
RESTORE_GATE_CYCLES = 12
# N=0 loop: MOV STATUS, JMP !X, PULL, OUT, JMP run. Restoring just before each
# instruction in turn leaves 5, 9, 8, 7, or 6 cycles to SET PINS low.
RESTORE_INTERP = (5, 9)
SLOPE = 5 * 7
SKEW = 4
TRIALS = 100
REARMS = 10_000
CONTROL_TRIALS = 10
CONTROL_WATCH_US = 100 * TIMEOUT_US
LATE_PUSH = 4_000 + 2_000


def bound(queued):
    """Interpreter: last push to low, at most, with `queued` words after the push."""
    return 3 + 5 * queued + 3 * (TOKEN + 1) + 2


# The interpreter's range for a push into an empty FIFO, and the gated range around it.
PUSH_INTERP = (bound(1) - 2, bound(1))
PUSH = (PUSH_INTERP[0] - SKEW, PUSH_INTERP[1] + GATE_PUSH)


def latch_cycles(level):
    """Interpreter: from the clear to the latch, with `level` tokens left at the clear."""
    return 3 * TOKEN + 5 * max(level, 1) + 6


def latch_range(level):
    return latch_cycles(level) - SKEW, latch_cycles(level) + GATE_LATCH


ROWS = ["SETUP", "TRIP", "CONTROL_N0", "PRIMASK", "OVERRUN", "FORCE", "REARM", "HIZ", "DWELL"]


def parse(text):
    rows = {}
    for line in text.splitlines():
        match = re.search(r"\bDEADMAN_([A-Z0-9_]+)\b(.*)$", line)
        if match:
            fields = dict(re.findall(r"(\w+)=(\S+)", match.group(2)))
            rows.setdefault(match.group(1), []).append(fields)
    return rows


def num(fields, key):
    return int(fields[key], 0)


class Judge:
    def __init__(self):
        self.results = {}

    def row(self, name, checks):
        """checks: a list of (condition, message), a function returning one, or None for
        missing data. A malformed line fails its row."""
        if checks is None:
            self.results[name] = ("UNPROVEN", "no data")
            return
        if callable(checks):
            try:
                checks = checks()
            except (KeyError, ValueError, TypeError, IndexError) as error:
                self.results[name] = ("FAIL", f"malformed: {error!r}")
                return
        failed = [message for ok, message in checks if not ok]
        self.results[name] = ("FAIL", "; ".join(failed)) if failed else ("PASS", "")


def within(fields, low_key, high_key, low, high):
    return low <= num(fields, low_key) <= num(fields, high_key) <= high


def one(rows, name):
    lines = rows.get(name, [])
    return lines[0] if len(lines) == 1 else None


def capture(path):
    if path is None:
        return None
    data = json.loads(Path(path).read_text())
    return data


def end_checks(rows):
    end = one(rows, "END")
    release = one(rows, "RELEASE")
    if end is None:
        return [(False, "exactly one END required")]
    return [
        (end.get("pass") == "1" and end.get("forced") == "0", "END pass and FORCE state"),
        (num(end, "rows") == num(end, "passed") == len(ROWS), "END row counts"),
        (release is not None and release.get("pass") == "1", "exactly one successful RELEASE required"),
    ]


def dwell_width(fields):
    return num(fields, "width_min"), num(fields, "width_max")


def dwell_spread(dwell, previous):
    """a37: compare extrema at each level across trials and, for counted, both boots."""
    checks = []
    for level in (1, 8):
        spans = [dwell_width(fields) for fields in dwell + previous if num(fields, "level") == level]
        checks.append((bool(spans) and max(high for _, high in spans) - min(low for low, _ in spans) <= 2,
                       f"GPIO13 level {level} spread exceeds two cycles or is missing"))
    return checks


def dwell_report(fields, level):
    expected = 3 * TOKEN + 5 * level
    low, high = dwell_width(fields)
    return (num(fields, "trials") == 20 and num(fields, "expected") == expected
            and 0 < low <= high and low % 2 == high % 2 == 0)


def matches_sampler(fields, expected):
    low, high = dwell_width(fields)
    slack = expected % 2
    return expected - slack <= low <= high <= expected + slack and low % 2 == high % 2 == 0


def dwell_review(rows, previous_dwell):
    """Review the evidence required by the DWELL observation-point decision."""
    levels = rows.get("DWELL_LEVEL", [])
    by_level = {num(fields, "level"): fields for fields in levels}
    paths = rows.get("DWELL_PATH", [])
    by_path = {(num(fields, "pin"), fields["drive"], num(fields, "level")): fields
               for fields in paths}
    drives = ("4mA-slow", "12mA-fast")
    expected_paths = {(pin, drive, level) for pin in (13, 23) for drive in drives for level in (1, 8)}
    checks = [
        (len(levels) == 8 and set(by_level) == set(range(1, 9)), "one GPIO13 report per level 1..8"),
        (len(paths) == 8 and set(by_path) == expected_paths, "one report per pin, drive, and endpoint"),
    ]
    if not all(ok for ok, _ in checks):
        return checks
    checks += dwell_spread(rows.get("DWELL", []), previous_dwell)
    for level, fields in sorted(by_level.items()):
        expected = 3 * TOKEN + 5 * level
        checks.append((num(fields, "pin") == 13 and dwell_report(fields, level)
                       and matches_sampler(fields, expected), f"GPIO13 level {level} report"))
    for level in (1, 8):
        expected = 3 * TOKEN + 5 * level
        slow, fast = (by_path[13, drive, level] for drive in drives)
        checks.append((dwell_width(slow) == dwell_width(fast), f"GPIO13 level {level} changed with drive"))
        for drive in drives:
            direct, loopback = (by_path[pin, drive, level] for pin in (13, 23))
            checks.append((dwell_report(direct, level) and matches_sampler(direct, expected),
                           f"GPIO13 level {level} {drive} comparison"))
            # a37 expects the +4..+7 cycle excess to recur. Allow one sampler tick
            # on either end for this review check.
            checks.append((dwell_report(loopback, level)
                           and within(loopback, "width_min", "width_max", expected + 2, expected + 9),
                           f"GPIO23 level {level} {drive} comparison did not reproduce the excess"))
    return checks


def judge(text, esp32_trip=None, esp32_rearm=None, esp32_hiz=None, previous_dwell=None):
    rows = parse(text)
    j = Judge()

    setup = one(rows, "SETUP")
    readbacks = rows.get("SETUP_READBACK", [])
    j.row("SETUP", None if setup is None else lambda: [
        (num(setup, "clk_hz") == CLK_SYS_HZ, "clk_sys"),
        (num(setup, "token") == TOKEN, "token"),
        (num(setup, "bound1") == bound(1) and num(setup, "bound8") == bound(8), "bounds"),
        (num(setup, "gate_push") == GATE_PUSH, "gate"),
        (num(setup, "readback") == 1, "SETUP readback cases"),
        (sorted(fields.get("case", "") for fields in readbacks) == ["jointx", "sideset"],
         "one jointx and one sideset readback"),
    ] + [
        (fields.get("pass") == "1" and fields.get("build") == "ok"
         and int(fields["read_exec"], 0) == int(fields["expected_exec"], 0)
         and int(fields["read_shift"], 0) == int(fields["expected_shift"], 0),
         f"readback {fields.get('case')}")
        for fields in readbacks
    ] + [
        # TX_LESSTHAN (bit 5 clear) with N = 1, read back from EXECCTRL.
        (num(setup, "execctrl") & 0x3F == 0x01, "EXECCTRL bits 5..0"),
        (num(setup, "latched") == 1, "starts latched"),
        (num(setup, "ctrl13") & 0xF01F == 7, "GPIO13 routed to PIO without overrides"),
        (num(setup, "pad13") & 0x8C == 0, "GPIO13 pad driving, no pull"),
        (num(setup, "pad23") & 0xCC == 0xC8, "GPIO23 pad isolated input with pull-up"),
    ])

    trip = one(rows, "TRIP")
    j.row("TRIP", None if trip is None or esp32_trip is None else lambda: [
        (num(trip, "trials") == TRIALS and num(trip, "pulses") == TRIALS, "trials and pulses"),
        (within(trip, "lat_min", "lat_max", *PUSH), "latency outside the push range"),
        (num(trip, "status") == 1, "STATUS_N"),
    ] + observer(esp32_trip, 2 * TRIALS))

    control = one(rows, "CONTROL_N0")
    j.row("CONTROL_N0", None if control is None else lambda: [
        (num(control, "trials") == CONTROL_TRIALS, "trials"),
        (num(control, "held") == CONTROL_TRIALS, "N = 0 dropped the pin: the control failed"),
        (within(control, "restore_min", "restore_max", 0, RESTORE_GATE_CYCLES + GATE_RESTORE),
         "restore latency"),
        (num(control, "width_min") >= CONTROL_WATCH_US * 200, "pulse shorter than the watch"),
    ])

    primask = one(rows, "PRIMASK")
    j.row("PRIMASK", None if primask is None else lambda: [
        (num(primask, "trials") == TRIALS, "trials"),
        (num(primask, "covered") == TRIALS, "proc0 PRIMASK did not cover every trip"),
        (num(primask, "ack_timeouts") == 0, "proc0 did not acknowledge a hold"),
        (num(primask, "proc0_expired") == 0, "proc0 ended a hold without the release"),
        (within(primask, "lat_min", "lat_max", *PUSH), "latency outside the push range"),
    ])

    overrun = one(rows, "OVERRUN")
    j.row("OVERRUN", None if overrun is None else lambda: [
        (num(overrun, "trials") == TRIALS, "trials"),
        (num(overrun, "refused") == TRIALS, "a late feed was accepted"),
        (num(overrun, "stale_held") == TRIALS, "a stale token raised the pin"),
        (within(overrun, "lat_min", "lat_max", *PUSH), "latency outside the push range"),
        (num(overrun, "late") == LATE_PUSH, "late push time"),
    ])

    force = one(rows, "FORCE")
    j.row("FORCE", None if force is None else lambda: [(num(force, "low") == 1, "net not low")])

    rearm = one(rows, "REARM")
    levels = rows.get("REARM_LEVEL", [])

    def rearm_checks():
        by_level = {num(fields, "level"): fields for fields in levels}
        checks = [
            (len(levels) == 9 and sorted(by_level) == list(range(9)), "one line per level"),
            (num(rearm, "rearms") == REARMS, "re-arm count"),
            (num(rearm, "high_samples") == 0, "CPU saw the net high"),
            (num(rearm, "pulses") == 0, "the PIO sampler saw a pulse"),
            (num(rearm, "audits") == REARMS // 1000 and num(rearm, "forced") == 1, "FORCE words"),
            (rearm["error"] == "None", f"error {rearm['error']}"),
        ]
        for level, fields in sorted(by_level.items()):
            share = REARMS // 9 + (1 if level < REARMS % 9 else 0)
            checks.append((num(fields, "count") == share, f"level {level} count"))
            checks.append((within(fields, "latch_min", "latch_max", *latch_range(level)),
                           f"level {level} latch time"))
        return checks + observer(esp32_rearm, 0)

    j.row("REARM", None if rearm is None or not levels or esp32_rearm is None else rearm_checks)

    hiz = one(rows, "HIZ")
    j.row("HIZ", None if hiz is None or esp32_hiz is None else lambda: [
        (num(hiz, "pulses") == 1, "the PIO sampler missed the Hi-Z control"),
        (num(hiz, "rise_cycles") < 100 * 200, "no rise within 100 µs"),
    ] + observer(esp32_hiz, 2))

    dwell = rows.get("DWELL", [])

    def dwell_checks():
        by_level = {num(fields, "level"): fields for fields in dwell}
        checks = [(len(dwell) == 2 and sorted(by_level) == [1, 8], "one line for each of 1 and 8")]
        for level, fields in sorted(by_level.items()):
            expected = 3 * TOKEN + 5 * level
            checks += [
                (num(fields, "trials") == TRIALS and num(fields, "levels") == TRIALS,
                 f"level {level} trials"),
                (num(fields, "expected") == expected, f"level {level} expectation"),
                (within(fields, "width_min", "width_max", expected - 4, expected + 4),
                 f"level {level} width"),
            ]
        # Changed after data (2026-12-01, accepted by an independent review): the same ±4 and
        # formula, observed on GPIO13's own input; plus the slope, 5 cycles per word ± 2.
        checks += [(fields.get("pin") == "13", f"level {level} not observed on GPIO13")
                   for level, fields in sorted(by_level.items())]
        if sorted(by_level) == [1, 8]:
            single, eight = by_level[1], by_level[8]
            slope = (num(eight, "width_min") - num(single, "width_max"),
                     num(eight, "width_max") - num(single, "width_min"))
            checks.append((all(SLOPE - 2 <= x <= SLOPE + 2 for x in slope), f"slope {slope}"))
        jmp = one(rows, "DWELL_JMP")
        checks.append((jmp is not None and jmp.get("measure") == "13" and jmp.get("after") == "23",
                       "sampler JMP pin readback (13 while measuring, 23 after)"))
        return checks

    j.row("DWELL", None if not dwell else dwell_checks)

    j.row("DWELL_REVIEW", lambda: dwell_review(rows, previous_dwell or []))
    j.row("END", lambda: end_checks(rows))
    errors = rows.get("ROW_ERROR", [])
    return j.results, j.results["END"][0] == "PASS", errors


def observer(dump, edges):
    state = dump["state"]
    window = dump.get("window_s")
    # The observer reports all three PCNT units; profile `34` uses the first, the others stay 0.
    pcnt = dump["pcnt"]
    return [
        (window is not None and window < 5.0, f"arm to stop took {window} s"),
        (state.get("expired", 1) == 0, "ESP32 capture expired"),
        (state.get("active", 1) == 0, "ESP32 capture not stopped"),
        (len(pcnt) >= 1 and all(count == 0 for count in pcnt[1:]), f"ESP32 PCNT on unused units {pcnt}"),
        (pcnt[0] == edges, f"ESP32 PCNT {pcnt[0]} != {edges}"),
        (all(channel == 34 for _, channel, _ in dump.get("edges", [])), "ESP32 edge on another pin"),
        (len(dump.get("edges", [])) <= pcnt[0], "more recorded edges than PCNT counted"),
    ]


def excesses(text):
    """HP1's measured result, reported, not gated. For a CPU-timed row, `min`/`max` bound the
    overhead of every trial (SysTick span minus the SM's own time: APB, synchronisers, polling,
    not separable): min = shortest span − interpreter maximum, max = longest span − interpreter
    minimum. For DWELL, the sampler's width minus the interpreter's width."""
    rows = parse(text)
    out = []

    def add(name, low, high):
        out.append(f"DEADMAN_EXCESS row={name} min={low} max={high} unit=cycles")

    for name in ("TRIP", "PRIMASK", "OVERRUN"):
        fields = one(rows, name)
        if fields:
            try:
                add(name, num(fields, "lat_min") - PUSH_INTERP[1], num(fields, "lat_max") - PUSH_INTERP[0])
            except (KeyError, ValueError):
                pass
    control = one(rows, "CONTROL_N0")
    if control:
        try:
            add("CONTROL_N0", num(control, "restore_min") - RESTORE_INTERP[1],
                num(control, "restore_max") - RESTORE_INTERP[0])
        except (KeyError, ValueError):
            pass
    for fields in rows.get("REARM_LEVEL", []):
        try:
            level = num(fields, "level")
            add(f"REARM_L{level}", num(fields, "latch_min") - latch_cycles(level),
                num(fields, "latch_max") - latch_cycles(level))
        except (KeyError, ValueError):
            pass
    for fields in rows.get("DWELL", []):
        try:
            expected = 3 * TOKEN + 5 * num(fields, "level")
            add(f"DWELL_L{num(fields, 'level')}", num(fields, "width_min") - expected,
                num(fields, "width_max") - expected)
        except (KeyError, ValueError):
            pass
    # Report only, declared before data: GPIO13's own input for L = 1..8. The sampler returns
    # even widths: an even expectation must read exactly, an odd one ±1.
    for fields in rows.get("DWELL_LEVEL", []):
        try:
            level = num(fields, "level")
            expected = 3 * TOKEN + 5 * level
            low, high = num(fields, "width_min"), num(fields, "width_max")
            match = int(matches_sampler(fields, expected))
            out.append(f"DEADMAN_REPORT row=DWELL_LEVEL level={level} min={low - expected}"
                       f" max={high - expected} match={match}")
        except (KeyError, ValueError):
            pass
    # Report only: the GPIO23 path carries the net's edge asymmetry, not the SM's time.
    for fields in rows.get("DWELL_PATH", []):
        try:
            expected = 3 * TOKEN + 5 * num(fields, "level")
            add(f"DWELL_PATH_P{fields['pin']}_{fields['drive']}_L{num(fields, 'level')}",
                num(fields, "width_min") - expected, num(fields, "width_max") - expected)
        except (KeyError, ValueError):
            pass
    return out


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("uart0", type=Path)
    parser.add_argument("--esp32-trip")
    parser.add_argument("--esp32-rearm")
    parser.add_argument("--esp32-hiz")
    parser.add_argument("--compare-dwell", type=Path, help="first counted boot UART0 log")
    args = parser.parse_args()
    uart = args.uart0.read_text(errors="replace")
    previous = None
    if args.compare_dwell is not None:
        previous = parse(args.compare_dwell.read_text(errors="replace")).get("DWELL", [])
        if sorted(fields.get("level", "") for fields in previous) != ["1", "8"]:
            parser.error("--compare-dwell requires both first-boot DWELL rows")
    results, ended, errors = judge(
        uart,
        capture(args.esp32_trip),
        capture(args.esp32_rearm),
        capture(args.esp32_hiz),
        previous,
    )
    for line in excesses(uart):
        print(line)
    for name in (*ROWS, "DWELL_REVIEW", "END"):
        verdict, detail = results[name]
        if verdict != "PASS":
            print(f"DEADMAN_DETAIL row={name} result={verdict} detail={detail!r}")
    for error in errors:
        print(f"DEADMAN_DETAIL row_error={error}")
    review = "PASS" if results["DWELL_REVIEW"][0] == "PASS" else "REQUIRED"
    passed = not errors and all(verdict == "PASS" for verdict, _ in results.values())
    rows = ",".join(f"{name}:{results[name][0]}" for name in ROWS)
    print(f"DEADMAN_VERIFY result={'PASS' if passed else 'FAIL'} end={int(ended)}"
          f" errors={len(errors)} rows={rows} dwell_review={review}")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
