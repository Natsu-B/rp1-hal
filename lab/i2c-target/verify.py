#!/usr/bin/env python3
"""Require every target row, its counts and the frozen latency bounds."""

import argparse
import itertools
import re
from pathlib import Path

COUNTS = (10_000, 10_000, 1_000, 100, 100, 100, 100)
KEYS = (
    "phase ctrl khz irq kind n stops nacks rx_n rx_max rd_n rd_max "
    "service_n service_max timeout_n timeout_max"
).split()
ROW = re.compile(r"TARGET_ROW " + " ".join(key + r"=(\d+)" for key in KEYS))


def require(condition, message):
    if not condition:
        raise ValueError(message)


def verify(log):
    expected = {
        (phase, controller, khz, irq, kind)
        for phase, controller, khz, irq, kind in itertools.product(
            range(2), (2, 3), (100, 400), range(2), range(len(COUNTS))
        )
    }
    observed = set()
    maxima = dict(rx=0, rd=0, service=0, timeout=0)
    for line in log.splitlines():
        if not line.startswith("TARGET_ROW"):
            continue
        match = ROW.fullmatch(line)
        require(match, f"malformed row {line!r}")
        row = dict(zip(KEYS, map(int, match.groups())))
        key = tuple(row[name] for name in KEYS[:5])
        require(key in expected - observed, f"unexpected or duplicate row {key}")
        observed.add(key)
        kind = row["kind"]
        rx = kind in (0, 2, 6)
        tx = kind in (1, 2, 5)
        quiet = kind in (3, 4)
        n = COUNTS[kind]
        require(row["n"] == n, line)
        require(row["stops"] == (0 if quiet else n), line)
        require(row["nacks"] == (n if kind == 3 else 0), line)
        require(row["timeout_n"] == (n if quiet else 0), line)
        require(row["timeout_max"] <= 50, line)
        require(row["service_n"] >= n if tx else row["service_n"] == 0, line)
        require(row["service_max"] < 1_000, line)
        for source, active in (("rx", rx), ("rd", tx)):
            if row["irq"] and active:
                require(row[source + "_n"] > 0 and 1 <= row[source + "_max"] <= 50, line)
            else:
                require(row[source + "_n"] == row[source + "_max"] == 0, line)
        for metric in maxima:
            maxima[metric] = max(maxima[metric], row[metric + "_max"])
    require(observed == expected, f"missing rows {sorted(expected - observed)}")

    ten_bit_rows = re.findall(
        r"^TARGET_TEN_BIT phase=(\d+) ctrl=(\d+) controller=([01]) target=([01]) wire=([01])$",
        log, re.M,
    )
    require(len(ten_bit_rows) == 4, f"ten-bit rows {ten_bit_rows}")
    ten_bit_seen = set()
    for phase, controller, controller_support, target_support, wire in (
        tuple(map(int, row)) for row in ten_bit_rows
    ):
        require((phase, controller) in {(0, 2), (0, 3), (1, 2), (1, 3)} - ten_bit_seen,
                f"unexpected ten-bit row {phase} {controller}")
        require(wire == controller_support * target_support, "missing ten-bit wire result")
        ten_bit_seen.add((phase, controller))
        print(f"ten_bit phase={phase} controller={controller} "
              f"controller_support={controller_support} target_support={target_support} wire={wire}")

    for phase in range(2):
        matches = []
        for marker in ("BEGIN", "DONE"):
            matches.append(re.findall(rf"^TARGET_{marker} phase={phase} requests=(\d+)$", log, re.M))
        require(all(len(values) == 1 for values in matches), f"phase markers {phase}: {matches}")
        before, after = (int(values[0]) for values in matches)
        require(after >= before and (phase == 0 or after > before), f"SCMI counters {before} {after}")
        print(f"phase={phase} scmi_requests={after - before}")
    print(f"rows={len(observed)} upper_us={maxima}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    args = parser.parse_args()
    try:
        verify(args.log.read_text(errors="replace"))
    except ValueError as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
