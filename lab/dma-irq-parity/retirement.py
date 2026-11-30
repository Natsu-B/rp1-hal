#!/usr/bin/env python3
"""Decide from repeated runs whether the request retirement stays in ISRAM.

    retirement.py LABEL=LOG...   LABEL is IMAGE:PLACEMENT:FIRST, FIRST the load of run 1

Both placements of an image run under both loads, and every load twice: once as run 1 of a boot
and once as run 2. The value of a row is its slowest retirement. Its spread is the larger
difference between the repeats of one placement, plus the counter step. A placement is faster in
a row only if its slowest repeat beats the fastest repeat of the other one by more than the spread.
ISRAM is kept only if `keep` holds. Every other outcome, a tie included, removes the attribute.
"""
import sys
from pathlib import Path

import verify

STEP = 1_000_000_000 // verify.HZ
LOADS = ("idle", "loaded")
# Retirement runs only for a PIO transfer. The memory rows show what else differs.
MEMORY = ("sram", "fault", "fault-reuse")


def require(ok, context):
    if not ok:
        raise ValueError(context)


def read(logs):
    """{(image, row, load): {placement: [slowest retirement in ns of each repeat]}}"""
    table = {}
    for label, text in logs:
        image, placement, first = label.split(":")
        require(placement in ("isram", "shared") and first in LOADS, label)
        for line in text.splitlines():
            if not line.startswith("D_IRQ_ROW "):
                continue
            row = verify.parse(line)
            require(int(row["hash"]) == verify.checksum(row), line)
            if row["kind"] == "pair":
                continue
            load = LOADS[(LOADS.index(first) + int(row["run"]) - 1) % 2]
            key = image, (row["kind"], row["ch"], row["sm"], row["words"], row["mode"]), load
            value = int(row["rmax"]) * 1_000_000_000 // verify.HZ
            table.setdefault(key, {"isram": [], "shared": []})[placement].append(value)
    require(table, "no rows")
    for key, values in table.items():
        require(len(values["isram"]) == len(values["shared"]) == 2, (key, values))
    return table


def judge(values):
    isram, shared = values["isram"], values["shared"]
    spread = max(max(v) - min(v) for v in (isram, shared)) + STEP
    if max(isram) + spread < min(shared):
        return "faster", spread
    if max(shared) + spread < min(isram):
        return "slower", spread
    return "even", spread


def keep(pio, memory):
    """Half of the PIO rows are faster and none is slower, and the memory rows show no such gap."""
    return (
        2 * pio.count("faster") >= len(pio)
        and "slower" not in pio
        and 4 * memory.count("faster") <= len(memory)
    )


def main(arguments):
    logs = [(label, Path(path).read_text()) for label, path in (a.split("=", 1) for a in arguments)]
    pio, memory = [], []
    for (image, row, load), values in sorted(read(logs).items()):
        verdict, spread = judge(values)
        (memory if row[0] in MEMORY else pio).append(verdict)
        isram, shared = values["isram"], values["shared"]
        print(
            f"D_IRQ_RETIRE image={image} row={'/'.join(row)} load={load} isram={isram} shared={shared} "
            f"difference={min(shared) - max(isram)} spread={spread} isram_is={verdict}"
        )
    for name, rows in (("pio", pio), ("memory", memory)):
        counts = " ".join(f"{verdict}={rows.count(verdict)}" for verdict in ("faster", "even", "slower"))
        print(f"D_IRQ_RETIRE_ROWS kind={name} {counts}")
    print(f"D_IRQ_PLACEMENT decision={'keep' if keep(pio, memory) else 'remove'}")


if __name__ == "__main__":
    main(sys.argv[1:])
