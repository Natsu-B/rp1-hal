#!/usr/bin/env python3
"""Check both Gate C runs from one cold boot."""

import re
import sys
from pathlib import Path

# Hardware procedures copy this file on its own into a campaign directory, so it does not import
# lab/labverify; lab/test_copied_verifiers.py loads it from a directory that holds nothing else.

RUNS = (1, 2)
SMS = 4
DIRECTIONS = ("rx", "tx")
TRIALS = 1_000
TIMEOUTS = 100
# The PIO IRQ lines 50 and 51 as bits of the second NVIC word.
LINES = (1 << (50 - 32), 1 << (51 - 32))


def elapsed32(start, stop):
    """Microseconds from `start` to `stop` on the 32-bit timer, across one wrap."""
    return (stop - start) % (1 << 32)


def require(condition, message):
    # An assert, as before the helpers were named, so the accepted language stays the same.
    assert condition, message


def verify(data):
    (owner,) = re.findall(r"\bPIO_C_READY core=([01])", data)
    peer = 1 - int(owner)
    records = {}
    for marker, body in re.findall(r"\bPIO_C_(\w+) ([^\n]*)", data):
        fields = dict(re.findall(r"(\w+)=([^\s,]+)", body))
        if marker not in ("FORCE", "FIFO", "END", "STACK"):
            continue
        run = int(fields["run"])
        key = (run, marker)
        if marker == "FORCE":
            key += (int(fields["line"]),)
        elif marker == "FIFO":
            key += (int(fields["sm"]), int(fields["line"]), fields["dir"])
        elif marker == "STACK":
            key += (int(fields["core"]),)
        require(key not in records, f"duplicate row {key}")
        records[key] = fields

    for run in RUNS:
        def get(marker, *ids):
            return records.pop((run, marker, *ids))

        def integer(row, name):
            return int(row[name], 0)

        def check(condition, what, row):
            require(condition, f"run {run}: {what}: {row}")

        end = get("END")
        check(integer(end, "pass") == integer(end, "parked") == 1, "END pass or parked", end)
        check(integer(end, "masks") == 0, "END masks left set", end)
        check(elapsed32(integer(end, "start"), integer(end, "end")) < 30_000_000, "END duration", end)
        stack = get("STACK", peer)
        check(integer(end, "stack_free") > 0 and integer(stack, "free") > 0, "stack headroom", (end, stack))
        for line, bit in enumerate(LINES):
            row = get("FORCE", line)
            check(integer(row, "pre0") == integer(row, "pre1") == 0, "FORCE line pending before", row)
            check(integer(row, "p0") == integer(row, "p1") == bit, "FORCE pending bit", row)
            check(integer(row, "quiet0") == integer(row, "quiet1") == 0, "FORCE line pending after", row)
            check(integer(row, "entries") == 1 and integer(row, "cross") == 0, "FORCE handler entries", row)
            check(integer(row, "status") == 0x100, "FORCE status", row)
            check(elapsed32(integer(row, "start"), integer(row, "isr")) <= 1_000, "FORCE latency", row)
            for sm in range(SMS):
                for direction in DIRECTIONS:
                    row = get("FIFO", sm, line, direction)
                    check(row["result"] == "Ok(())", "FIFO result", row)
                    check(integer(row, "n") == integer(row, "entries") == TRIALS, "FIFO trial count", row)
                    check(0 <= integer(row, "min") <= integer(row, "max") <= 50, "FIFO wake latency", row)
                    lo, hi, isr = (integer(row, name) for name in ("lo", "hi", "isr"))
                    check(elapsed32(lo, hi) < 50 and elapsed32(lo, isr) + 1 == integer(row, "max"),
                          "FIFO max differs from its endpoints", row)
                    check(integer(row, "timeouts") == TIMEOUTS, "FIFO timeout count", row)
                    check(1_000 <= integer(row, "tmin") <= integer(row, "tmax") <= 1_050, "FIFO timeout length", row)
                    start, deadline, finish = (integer(row, name) for name in ("start", "deadline", "finish"))
                    check(elapsed32(start, deadline) == 1_000, "FIFO deadline", row)
                    check(elapsed32(start, finish) + 1 == integer(row, "tmax"), "FIFO tmax differs from its endpoints",
                          row)
    require(not records, f"unexpected rows {records}")
    transfers = len(RUNS) * len(LINES) * SMS * len(DIRECTIONS)
    print(f"PIO_C_VERIFY runs={len(RUNS)} force={len(RUNS) * len(LINES)} transfers={transfers * TRIALS} "
          f"timeouts={transfers * TIMEOUTS}")


if __name__ == "__main__":
    verify(Path(sys.argv[1]).read_text(errors="replace"))
