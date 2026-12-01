#!/usr/bin/env python3
"""Judge one boot of the pio-deadman probe against its hardware bounds.

usage: verify.py UART0_LOG [--esp32-trip JSON] [--esp32-rearm JSON] [--esp32-hiz JSON]

UART0_LOG holds one boot from reset to DEADMAN_END. Each JSON file is the output of
`lab/edge-observer/observe.py dump` for a capture of profile `34` armed before the row and
stopped after its reply. The bounds are recomputed here from the interpreter formulas, not
taken from the log. A row without its data is UNPROVEN, which is not a pass.
"""
import argparse
import json
import re
import sys
from pathlib import Path

CLK_SYS_HZ = 200_000_000
TIMEOUT_US = 20
TOKEN = (TIMEOUT_US * CLK_SYS_HZ // 1_000_000 - 48) // 3
ALLOWANCE = 250
SKEW = 4
TRIALS = 100
REARMS = 10_000
CONTROL_TRIALS = 10
CONTROL_WATCH_US = 100 * TIMEOUT_US
LATE_PUSH = 4_000 + 2_000


def bound(queued):
    """Interpreter: last push to low, at most, with `queued` words after the push."""
    return 3 + 5 * queued + 3 * (TOKEN + 1) + 2


PUSH = (bound(1) - 2 - SKEW, bound(1) + ALLOWANCE)


def latch_range(level):
    words = max(level, 1)
    cycles = 3 * TOKEN + 5 * words + 6
    return cycles - SKEW, cycles + ALLOWANCE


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
        """checks: list of (condition, message); None for missing data."""
        if checks is None:
            self.results[name] = ("UNPROVEN", "no data")
            return
        failed = [message for ok, message in checks if not ok]
        self.results[name] = ("FAIL", "; ".join(failed)) if failed else ("PASS", "")


def within(fields, low_key, high_key, low, high):
    return num(fields, low_key) >= low and num(fields, high_key) <= high


def one(rows, name):
    lines = rows.get(name, [])
    return lines[0] if len(lines) == 1 else None


def capture(path):
    if path is None:
        return None
    data = json.loads(Path(path).read_text())
    return data


def judge(text, esp32_trip=None, esp32_rearm=None, esp32_hiz=None):
    rows = parse(text)
    j = Judge()

    setup = one(rows, "SETUP")
    j.row("SETUP", None if setup is None else [
        (num(setup, "clk_hz") == CLK_SYS_HZ, "clk_sys"),
        (num(setup, "token") == TOKEN, "token"),
        (num(setup, "bound1") == bound(1) and num(setup, "bound8") == bound(8), "bounds"),
        (num(setup, "allowance") == ALLOWANCE, "allowance"),
        # TX_LESSTHAN (bit 5 clear) with N = 1, read back from EXECCTRL.
        (num(setup, "execctrl") & 0x3F == 0x01, "EXECCTRL bits 5..0"),
        (num(setup, "latched") == 1, "starts latched"),
        (num(setup, "ctrl13") & 0xF01F == 7, "GPIO13 routed to PIO without overrides"),
        (num(setup, "pad13") & 0x8C == 0, "GPIO13 pad driving, no pull"),
        (num(setup, "pad23") & 0xCC == 0xC8, "GPIO23 pad isolated input with pull-up"),
    ])

    trip = one(rows, "TRIP")
    if trip is None:
        j.row("TRIP", None)
    else:
        checks = [
            (num(trip, "trials") == TRIALS and num(trip, "pulses") == TRIALS, "trials and pulses"),
            (within(trip, "lat_min", "lat_max", *PUSH), "latency outside the push range"),
            (num(trip, "status") == 1, "STATUS_N"),
        ]
        if esp32_trip is None:
            j.row("TRIP", None)
        else:
            checks += observer(esp32_trip, 2 * TRIALS)
            j.row("TRIP", checks)

    control = one(rows, "CONTROL_N0")
    j.row("CONTROL_N0", None if control is None else [
        (num(control, "trials") == CONTROL_TRIALS, "trials"),
        (num(control, "held") == CONTROL_TRIALS, "N = 0 dropped the pin: the control failed"),
        (within(control, "restore_min", "restore_max", 0, ALLOWANCE + 12), "restore latency"),
        (num(control, "width_min") >= CONTROL_WATCH_US * 200, "pulse shorter than the watch"),
    ])

    primask = one(rows, "PRIMASK")
    j.row("PRIMASK", None if primask is None else [
        (num(primask, "trials") == TRIALS, "trials"),
        (num(primask, "covered") == TRIALS, "proc0 PRIMASK did not cover every trip"),
        (within(primask, "lat_min", "lat_max", *PUSH), "latency outside the push range"),
    ])

    overrun = one(rows, "OVERRUN")
    j.row("OVERRUN", None if overrun is None else [
        (num(overrun, "trials") == TRIALS, "trials"),
        (num(overrun, "refused") == TRIALS, "a late feed was accepted"),
        (num(overrun, "stale_held") == TRIALS, "a stale token raised the pin"),
        (within(overrun, "lat_min", "lat_max", *PUSH), "latency outside the push range"),
        (num(overrun, "late") == LATE_PUSH, "late push time"),
    ])

    force = one(rows, "FORCE")
    j.row("FORCE", None if force is None else [(num(force, "low") == 1, "net not low")])

    rearm = one(rows, "REARM")
    levels = {num(f, "level"): f for f in rows.get("REARM_LEVEL", [])}
    if rearm is None or sorted(levels) != list(range(9)) or esp32_rearm is None:
        j.row("REARM", None)
    else:
        checks = [
            (num(rearm, "rearms") == REARMS, "re-arm count"),
            (num(rearm, "high_samples") == 0, "CPU saw the net high"),
            (num(rearm, "pulses") == 0, "the PIO sampler saw a pulse"),
            (num(rearm, "audits") == REARMS // 1000 and num(rearm, "forced") == 1, "FORCE words"),
            (rearm["error"] == "None", f"error {rearm['error']}"),
        ]
        for level, fields in sorted(levels.items()):
            share = REARMS // 9 + (1 if level < REARMS % 9 else 0)
            checks.append((num(fields, "count") == share, f"level {level} count"))
            checks.append((within(fields, "latch_min", "latch_max", *latch_range(level)),
                           f"level {level} latch time"))
        checks += observer(esp32_rearm, 0)
        j.row("REARM", checks)

    hiz = one(rows, "HIZ")
    if hiz is None or esp32_hiz is None:
        j.row("HIZ", None)
    else:
        checks = [
            (num(hiz, "pulses") == 1, "the PIO sampler missed the Hi-Z control"),
            (num(hiz, "rise_cycles") < 100 * 200, "no rise within 100 µs"),
        ]
        checks += observer(esp32_hiz, 2)
        j.row("HIZ", checks)

    dwell = {num(f, "level"): f for f in rows.get("DWELL", [])}
    if sorted(dwell) != [1, 8]:
        j.row("DWELL", None)
    else:
        checks = []
        for level, fields in dwell.items():
            expected = 3 * TOKEN + 5 * level
            checks += [
                (num(fields, "trials") == TRIALS and num(fields, "levels") == TRIALS,
                 f"level {level} trials"),
                (num(fields, "expected") == expected, f"level {level} expectation"),
                (within(fields, "width_min", "width_max", expected - 4, expected + 4),
                 f"level {level} width"),
            ]
        j.row("DWELL", checks)

    end = rows.get("END", [])
    errors = rows.get("ROW_ERROR", [])
    ended = len(end) == 1 and num(end[0], "pass") == 1 and num(end[0], "forced") == 0
    return j.results, ended, errors


def observer(dump, edges):
    state = dump["state"]
    return [
        (state.get("expired", 1) == 0, "ESP32 capture expired"),
        (state.get("active", 1) == 0, "ESP32 capture not stopped"),
        (len(dump["pcnt"]) == 1, "ESP32 profile is not one pin"),
        (dump["pcnt"][0] == edges, f"ESP32 PCNT {dump['pcnt'][0]} != {edges}"),
    ]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("uart0", type=Path)
    parser.add_argument("--esp32-trip")
    parser.add_argument("--esp32-rearm")
    parser.add_argument("--esp32-hiz")
    args = parser.parse_args()
    results, ended, errors = judge(
        args.uart0.read_text(errors="replace"),
        capture(args.esp32_trip),
        capture(args.esp32_rearm),
        capture(args.esp32_hiz),
    )
    for name in ROWS:
        verdict, detail = results[name]
        print(f"DEADMAN_VERIFY row={name} result={verdict}" + (f" detail={detail!r}" if detail else ""))
    for error in errors:
        print(f"DEADMAN_VERIFY row_error={error}")
    passed = ended and not errors and all(results[name][0] == "PASS" for name in ROWS)
    print(f"DEADMAN_VERIFY end={int(ended)} result={'PASS' if passed else 'FAIL'}")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
