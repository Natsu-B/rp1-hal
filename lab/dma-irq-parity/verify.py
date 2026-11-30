#!/usr/bin/env python3
"""Score counted IRQ40 rows from one cold boot."""
import re
import sys
from pathlib import Path

MASK = (1 << 32) - 1
TRIALS = 1000
RECOVERY = 100
LIMIT = 50
CASE_LIMIT = 30_000_000


def fields(line):
    entries = re.findall(r"(\w+)=([^\s]+)", line)
    row = dict(entries)
    if len(row) != len(entries):
        raise ValueError(f"duplicate field: {line}")
    return row


def expected(suite, trials=TRIALS, recovery=RECOVERY):
    matrix = {}
    for mode in ("wfe", "async"):
        if suite == "recovery":
            matrix["pair", 0, 0, 1, mode] = (trials, 2)
            matrix["timeout", 0, 0, 1, mode] = (recovery, 1)
            matrix["cancel", 0, 0, 1, mode] = (recovery, 1)
            matrix["cancel-reuse", 0, 0, 1, mode] = (recovery, 1)
            matrix["cancel-tx", 0, 0, 257, mode] = (recovery, 1)
            matrix["stop", 0, 0, 1, mode] = (recovery, 1)
            matrix["fault", 7, 0, 4, mode] = (recovery, 1)
            matrix["fault-reuse", 7, 0, 1, mode] = (recovery, 1)
            continue
        for channel in range(8):
            for length in (1, 257):
                matrix["sram", channel, 0, length, mode] = (trials, 1)
        for kind in ("tx", "rx"):
            for channel in (0, 7):
                for sm in range(4):
                    for length in (1, 257):
                        matrix[kind, channel, sm, length, mode] = (trials, 1)
    return matrix


def require(predicate, context):
    if not predicate:
        raise ValueError(context)


HASH_FIELDS = (
    "core", "run", "seq", "ch", "sm", "words", "n", "pending", "opposite",
    "notify", "wait", "wake", "ack", "paired", "bad", "max", "lo", "hi", "isr", "tmin", "tmax", "elapsed",
)


def checksum(row):
    value = 2_166_136_261
    for field in (*row["kind"].encode(), *row["mode"].encode(), *(int(row[k]) for k in HASH_FIELDS)):
        value = ((value ^ field) * 16_777_619) & MASK
    return value


def verify(data, core, suite, trials=TRIALS, recovery=RECOVERY):
    rows = {1: [], 2: []}
    ends = {}
    stacks = {}
    ready = 0
    for line in data.splitlines():
        if not line.startswith(("D_IRQ_ROW ", "D_IRQ_END ", "D_IRQ_READY ", "D_IRQ_STACK ")):
            continue
        columns = line.split()
        if columns[0] == "D_IRQ_ROW" and "=" not in columns[1]:
            _, kind, mode, *values = columns
            row = dict(zip((*HASH_FIELDS, "hash"), values, strict=True), kind=kind, mode=mode)
        else:
            row = fields(line)
        require(int(row["core"]) == core, line)
        if line.startswith("D_IRQ_READY "):
            require(row["suite"] == suite, line)
            require(int(row["hz"]) == 200_000_000 and int(row["quantization_us"]) == 1, line)
            ready += 1
        elif line.startswith("D_IRQ_STACK "):
            run = int(row["run"])
            free = int(row["owner_free"]), int(row["peer_free"])
            require(run in rows and run not in stacks and min(free) > 0, line)
            stacks[run] = free
        elif line.startswith("D_IRQ_END "):
            run = int(row["run"])
            require(run in rows and run not in ends, line)
            ends[run] = row
        else:
            run = int(row["run"])
            require(run not in ends, line)
            rows[run].append(row)
    require(ready == 1 and set(ends) == set(stacks) == {1, 2}, (ready, ends, stacks))
    for run, end in sorted(ends.items()):
        require(end["pass"] == "1" and end["error"] == "none", end)
        elapsed = (int(end["end"]) - int(end["start"])) & MASK
        require(elapsed > 0, end)
        matrix = expected(suite, trials, recovery)
        executed = 0
        notifications = 0
        pending = 0
        maximum = 0
        for sequence, row in enumerate(rows[run], start=1):
            def n(key):
                return int(row[key])

            require(n("hash") == checksum(row), row)
            key = row["kind"], n("ch"), n("sm"), n("words"), row["mode"]
            number, width = matrix.pop(key)
            total = number * width
            require(n("seq") == sequence and n("n") == number, row)
            require(0 < n("elapsed") <= min(CASE_LIMIT, elapsed), row)
            require(n("opposite") == n("bad") == 0 and 0 <= n("pending") <= number, row)
            require(n("notify") == total, row)
            cancel = row["kind"] in ("cancel", "cancel-tx")
            # WFE can only wait between the drain steps of a full TX FIFO.
            if row["mode"] == "wfe":
                require(n("wake") == 0 and 0 <= n("wait") <= (number if row["kind"] == "cancel-tx" else 0), row)
            elif cancel:
                # A stop proven inside try_cancel needs no wait. Every real wait needs its wake.
                # Between drain steps, a wake can also race the end of its short wait.
                late = number - n("wait") if row["kind"] == "cancel-tx" else 0
                require(0 <= n("wait") <= number, row)
                require(n("wait") <= n("wake") <= n("wait") + late + n("ack"), row)
            else:
                # Each fault may deliver its stop proof separately from the fault itself.
                late_stops = number if row["kind"] == "fault" else 0
                require(n("wait") == number, row)
                require(0 <= n("wake") - total - n("ack") <= late_stops, row)
            require(n("paired") == (number if row["kind"] == "pair" else 0), row)
            ack = row["kind"] not in ("sram", "fault", "fault-reuse")
            require(0 <= n("ack") <= (total if ack else 0), row)
            require(0 < n("max") <= LIMIT, row)
            require(((n("hi") - n("lo")) & MASK) + 1 <= LIMIT, row)
            require(((n("isr") - n("lo")) & MASK) + 1 == n("max"), row)
            if row["kind"] == "timeout":
                require(1_000 <= n("tmin") <= n("tmax") <= 1_050, row)
            else:
                require(n("tmin") == n("tmax") == 0, row)
            if cancel and not (row["mode"] == "wfe" and row["kind"] == "cancel"):
                unproven = " await after cancel unproven" if n("wait") == 0 else ""
                print(
                    f"D_IRQ_CANCEL core={core} run={run} kind={row['kind']} mode={row['mode']} "
                    f"n={number} wait={n('wait')} wake={n('wake')} ack={n('ack')}{unproven}"
                )
            executed += number
            notifications += total
            pending += n("pending")
            maximum = max(maximum, n("max"))
        require(not matrix and len(rows[run]) == int(end["rows"]), matrix)
        print(
            f"D_IRQ_VERIFY core={core} suite={suite} run={run} trials={executed} "
            f"notify={notifications} peer_pending={pending} peer_isr=0 max={maximum} "
            f"stack_free={stacks[run][0]},{stacks[run][1]}"
        )


if __name__ == "__main__":
    log, core, suite, *options = sys.argv[1:]
    require(suite in ("transfer", "recovery") and options in ([], ["--diagnostic"]), sys.argv)
    limits = (16, 5) if options else (TRIALS, RECOVERY)
    verify(Path(log).read_text(), int(core), suite, *limits)
