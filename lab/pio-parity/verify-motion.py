#!/usr/bin/env python3
"""Verify the frozen Gate E acceptance bounds against UART0 observations."""
import argparse
import re
import sys
from pathlib import Path

MASK = (1 << 32) - 1
DIGITAL = (0, 1, 2, 3, 4, 13, 14)
PWM = tuple(range(5, 13))


def require(condition, message):
    if not condition:
        raise ValueError(message)


def span(begin, end):
    return (end - begin) & MASK


def signed(value):
    return (value + (1 << 31)) % (1 << 32) - (1 << 31)


def between(lower, upper, limits, message):
    require(limits[0] <= lower <= upper <= limits[1],
            f"{message} [{lower},{upper}] outside {limits}")


def digest(pattern, count):
    value = 2166136261
    for i in range(count):
        value = ((value ^ pattern[i % 4]) * 16777619) & MASK
    return value


def table(rows, tag, keys, values):
    data = rows.pop(tag, [])
    result = {}
    for row in data:
        key = tuple(row[k] for k in keys)
        require(key not in result, f"duplicate {tag} {key}")
        result[key] = row
    require(set(result) == set(values), f"{tag} rows {sorted(result)} != {sorted(values)}")
    return result


def duration(row):
    between(span(row["start"], row["stop"]), span(row["start"], row["stop"]),
            (1, 29_999_999), "unit duration in µs")


def timer_window(row, nominal):
    a, b, c, d = (row[k] for k in "abcd")
    require(all(0 <= v <= MASK for v in (a, b, c, d)), "timer width")
    require(all(span(x, y) < 30_000_000 for x, y in [(a, b), (c, d), (a, d)]),
            "invalid timer ordering")
    pair = max(0, signed(c - b) - 1), span(a, d) + 1
    require(pair == (row["lo"], row["hi"]), "timer endpoint calculation")
    between(*pair, (nominal * 99 // 100, nominal * 101 // 100), "timer window in µs")


def digital(rows):
    populations = table(rows, "ENCODER", ("case",), [(i,) for i in range(5)])
    windows = table(rows, "WINDOW", ("case", "i"), [(i, j) for i in range(4) for j in range(10)])
    for i, (pattern, us, direction) in enumerate([
        ((1, 3, 2, 0), 100, 1), ((2, 3, 1, 0), 100, -1),
        ((1, 3, 2, 0), 1000, 1), ((2, 3, 1, 0), 1000, -1),
        ((3, 0, 3, 0), 100, 1),
    ]):
        row = populations[i,]
        count = 100 if i == 4 else 10_000
        invalid = 100 if i == 4 else 0
        duration(row)
        require((row["count"], row["direction"], row["us"], row["digest"]) ==
                (count, direction, us, digest(pattern, count)), f"encoder sequence {i}")
        require(row["invalid_samples"] == invalid, f"observed invalid samples {i}")
        require(row["detected"] == invalid, f"detected invalid samples {i}")
        require(row["errors"] == 0 and row["quiet"] == 1, f"encoder errors or extra edges {i}")
        require(row["position"] == (0 if i == 4 else direction * count), "position or direction")
        require(row["sample_div"] == 100 and row["source_div"] == us * 20, "encoder divider")
        if i != 4:
            for j in range(10):
                timer_window(windows[i, j], us * 1000)

    steps = table(rows, "STEP", ("i",), [(0,), (1,)])
    for i in range(2):
        row = steps[i,]
        duration(row)
        require((row["direction"], row["count"], row["quiet"], row["prefill"], row["sample_ns"]) ==
                (1 - i, 1000, 1000, 3, 100), "step count, idle, or prefill")
        for field, limits in [("p", (99_000, 101_000)), ("h", (8_000, 12_000))]:
            between((row[field + "min"] - 1) * 100, (row[field + "max"] + 1) * 100,
                    limits, f"step {field} in ns")
        for a, b in [("d0", "rise"), ("fall", "d1")]:
            observed = span(row[a], row[b])
            between((observed - 1) * 100, (observed + 1) * 100,
                    (18_000, 22_000), f"DIR {a}/{b} in ns")
        require(span(row["rise"], row["fall"]) > 98_000 * 10, "truncated step train")
    require(steps[0,]["d1"] == steps[1,]["d0"], "DIR boundary")

    row = table(rows, "SYNC", (), [()])[()]
    duration(row)
    require((row["prefill0"], row["prefill1"], row["quiet"], row["sample_ns"]) ==
            (1, 1, 1000, 100), "synchronized prefill or quiet")
    diff = signed(row["rise1"] - row["rise0"])
    between((diff - 1) * 100, (diff + 1) * 100, (-2000, 2000), "synchronized STEP skew in ns")
    for i in range(2):
        high = span(row[f"rise{i}"], row[f"fall{i}"])
        between((high - 1) * 100, (high + 1) * 100, (8000, 12000), "synchronized STEP high")


def pwm(rows):
    samples = table(rows, "PWM", ("case",), [(i,) for i in range(5, 11)])
    windows = table(rows, "WINDOW", ("case", "i"), [(i, j) for i in range(5, 11) for j in range(10)])
    for i in range(5, 11):
        row = samples[i,]
        hz = 1000 if i < 8 else 10_000
        duty = (25, 50, 75)[(i - 5) % 3]
        require((row["hz"], row["duty"], row["count"], row["invalid"], row["dma_words"]) ==
                (hz, duty, 10_000, 0, 9990), "PWM sequence or bandwidth")
        require((row["sample_hz"], row["sample_cycles"]) == (20_000_000, 3), "PWM clock")
        duration(row)
        period = 20_000_000 // hz
        for field, nominal in [("h", period * duty // 100), ("p", period)]:
            between(row[field + "min"] - 3, row[field + "max"] + 3,
                    (nominal - 20, nominal + 20), f"PWM {field} in SM cycles")
        for j in range(10):
            timer_window(windows[i, j], 1_000_000_000 // hz)

    timeouts = table(rows, "TIMEOUT", ("case",), [(11,), (12,)])
    for i, duty in [(11, 0), (12, 100)]:
        row = timeouts[i,]
        elapsed = row["stop"] - row["start"]
        require((row["duty"], row["flags"], row["empty"], row["stalled"], row["before"], row["after"]) ==
                (duty, 0, 1, 0, duty // 100, duty // 100), "PWM stuck or timeout retirement")
        require((row["lo"], row["hi"]) == (elapsed - 1, elapsed + 1), "timeout endpoints")
        between(row["lo"], row["hi"], (1000, 1050), "PWM timeout in µs")


def verify(lines, profile, runs=2):
    expected = DIGITAL if profile == "digital" else PWM
    logs = {}
    for line in lines:
        if not line.startswith("PIO_E_"):
            continue
        parts = line.split()
        tag = parts[0][6:]
        fields = {}
        for field in parts[1:]:
            key, value = field.split("=", 1)
            require(key not in fields, f"duplicate {key} in {line}")
            fields[key] = int(value) if re.fullmatch(r"-?\d+", value) else value
        logs.setdefault(tag, []).append(fields)
    require(logs.pop("READY", []) == [dict(profile=profile, clock=200_000_000, quantum_us=1)],
            "fixture readiness")
    boot, = logs.pop("BOOT", [])
    require(boot["clock"] == 200_000_000 and boot["stack0_free"] > 0, "proc0 clock/stack")
    by_run = [{} for _ in range(runs)]
    for tag, entries in logs.items():
        for row in entries:
            run = row.pop("run")
            require(1 <= run <= runs, f"unexpected run {run}")
            by_run[run - 1].setdefault(tag, []).append(row)
    for n, rows in enumerate(by_run, 1):
        begin, = rows.pop("BEGIN", [])
        end, = rows.pop("END", [])
        require((begin["profile"], end["profile"], begin["start"]) ==
                (profile, profile, end["start"]), "run boundaries")
        require(end["pass"] == 1 and end["error"] == "none" and end["stack_free"] > 0,
                f"firmware run {n} failed: {end}")
        require(tuple(r["case"] for r in rows.pop("CASE", [])) == expected, "case order")
        (digital if profile == "digital" else pwm)(rows)
        require(not rows, f"unexpected records {rows.keys()}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("capture", type=Path)
    parser.add_argument("profile", choices=("digital", "pwm"))
    parser.add_argument("--runs", type=int, choices=(1, 2), default=2)
    args = parser.parse_args()
    try:
        verify(args.capture.read_text().splitlines(), args.profile, args.runs)
    except (ValueError, KeyError, TypeError) as error:
        print(f"FAIL {error}", file=sys.stderr)
        return 1
    print(f"PASS Gate E {args.profile} runs={args.runs}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
