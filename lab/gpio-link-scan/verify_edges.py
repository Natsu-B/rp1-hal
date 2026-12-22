#!/usr/bin/env python3
"""Verify one normalized UART0 trace from gpio-link-scan --features edges."""
import argparse
from pathlib import Path
import statistics

# HW, GPIO link priority-2 preemption campaign, 2026-12-22, e031a751,
# HW-BOUNDS.md "GPIO priority 2" (ten trials, observed 1–2 us).
# The bound ends at hook entry. Capture and wake deltas are reports only.
HOOK_US = 10
PINS = (3 << 12) | (3 << 22)
A = (1 << 12) | (1 << 22)


class Missing(ValueError):
    """Insufficient timing evidence."""


def require(condition, rule):
    if not condition:
        raise ValueError(rule)


def numbers(fields):
    require(all(v.isascii() and v.isdecimal() for v in fields), "unsigned fields")
    values = list(map(int, fields))
    require(all(v < 2**64 for v in values), "word range")
    return values


def verify(text, nonce):
    require(0 < nonce < 2**32, "request")
    rows = [line.split() for line in text.splitlines() if line.startswith("GE ")]
    if not rows:
        raise Missing("no trace")
    for row in rows:
        require(row[:2] == ["GE", str(nonce)], "nonce")
        require(row[2:] != ["END", "FAIL"], "firmware")
    require(rows[0][2:] == ["BEGIN", str(PINS), "0"], "bias or park")
    if rows[-1][2:] != ["END", "PASS"]:
        raise Missing("end")
    trace = iter(rows[1:-1])

    def read(kind, index, event=False):
        row = next(trace, [])
        require(row[2:4] == [kind, str(index)], f"{kind} order or count")
        if len(row) < 16:
            raise Missing(f"{kind} fields")
        require(len(row) == 16, "extra field")
        values = numbers(row[4:])
        if not event:
            require(values[8:] == [0]*4, "unexpected event")
        return values[:8], values[8:]

    def check_event(event, high, lost, start, end):
        at, level, cause, missed = event
        require((level, cause) == (int(high), 1 if high else 2), "level or cause")
        require(missed == lost, "evictions")
        require(start <= at <= end, "capture interval")

    previous = 0
    durations = {}
    hook, capture, wake = [], [], []
    for kind in ("RAW", "RISE"):
        durations[kind] = []
        for i in range(10):
            fields, event = read(kind, i, kind == "RISE")
            drive, entry, exit_tick, returned, cycles, count, flags, reserved = fields
            require(count == 1 and flags == 7 and reserved == 0, "pending, preemption, clear or count")
            require(previous < drive <= entry <= exit_tick <= returned, "handler brackets")
            require(entry - drive <= HOOK_US, "hook latency")
            if not cycles:
                raise Missing("SysTick")
            require(cycles < 2**24, "SysTick width")
            durations[kind].append(cycles)
            if kind == "RISE":
                check_event(event, True, 0, entry, exit_tick)
                hook.append(entry - drive)
                capture.append(event[0] - drive)
            previous = returned

    drives = []
    for i in range(16):
        fields, event = read("PAIR", i, True)
        drive, after, levels, a, b, empty, x, y = fields
        high = i % 2 == 0
        require(previous < drive <= after, "drive order")
        require(levels == (PINS if high else 0), "loopbacks")
        require([a, b, empty, x, y] == [i+1, i+1, 1, 0, 0], "publications or prompt drain")
        check_event(event, high, 0, drive, after)
        drives.append(drive)
        previous = after
    for i in range(8):
        fields, event = read("DRAIN", i, True)
        require(not any(fields), "drain fields")
        # The last post-service sample is inclusive. Earlier windows are half-open.
        end = drives[i+9]-1 if i < 7 else previous
        check_event(event, i % 2 == 0, 8 if i == 0 else 0, drives[i+8], end)

    for i in range(2):
        fields, event = read("FRESH", i, True)
        drive, after = fields[:2]
        require(previous < drive <= after and fields[2:] == [PINS, 17, 17, 1, 1, 0], "fresh edge")
        if i == 0:
            fresh = fields
        require(fields == fresh, "fresh pair")
        check_event(event, True, 0, drive, after)
    previous = after

    for mode in range(2):
        fields, _ = read("QUIET", mode)
        start, deadline, returned, idle, timeout, wfe, empty, reserved = fields
        require(previous <= start < deadline <= returned, "timeout bracket")
        require([idle, timeout, empty, reserved] == [1, 1, 1, 0], "WouldBlock or timeout")
        require(bool(wfe) == bool(mode), "quiet WFE")
        previous = returned
    for mode in range(2):
        fields, event = read("WAKE", mode, True)
        start, target, drive, returned, wfe, empty, levels, count = fields
        require(previous <= start < target <= drive <= returned, "scheduled toggle")
        # The firmware's own wait deadline. A final probe there still returns the event.
        require(returned < target + 1000, "woke only at the deadline")
        require(bool(wfe) == bool(mode), "wake WFE")
        require([empty, levels, count] == [1, PINS if mode else A, 18+mode], "wake recovery")
        check_event(event, bool(mode), 0, drive, returned)
        wake.append(returned - event[0])
        previous = returned
    require(next(trace, None) is None, "extra row")

    def stats(samples):
        return f"{min(samples)}/{statistics.median(samples):g}/{max(samples)}"

    return (f"min/median/max hook_us={stats(hook)} capture_us={stats(capture)} "
            f"raw_cycles={stats(durations['RAW'])} managed_cycles={stats(durations['RISE'])} "
            f"wake_us={stats(wake)} poll_us={wake[0]} blocking_us={wake[1]}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("uart0", type=Path)
    parser.add_argument("--nonce", type=int, required=True)
    args = parser.parse_args()
    try:
        print(verify(args.uart0.read_text(), args.nonce))
    except (Missing, OSError, UnicodeError) as error:
        parser.exit(2, f"VERIFY_GPIO_EDGES_INCONCLUSIVE {error}\n")
    except ValueError as error:
        parser.exit(1, f"VERIFY_GPIO_EDGES_FAIL {error}\n")
    print("VERIFY_GPIO_EDGES_PASS")


if __name__ == "__main__":
    main()
