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
HZ = 200_000_000
# Drop stops a request ACK that has not finished after this time. The D_IRQ_TIME rows held to
# it time one path: the recovery image's RX0 probe, a PIO RX transfer on channel 0, from its
# retirement step to IRQ40's read of the stopped ACK. The transfer image has no timing rows,
# and the other ACKs (cancel, stop, fault, TX and two-channel rows) are only counted or fall
# inside a retirement time, so the bound is not checked for them.
DROP_ACK_US = 20

# Stack that the worst interrupt nesting needs below any thread depth. Static upper bounds of the
# linked handlers in bytes, from stack_bound.py. One level per priority, each with a 36-byte
# exception frame.
FRAME = 36
SCMI, DEVICE, DEFAULT, FAULT, PCIE, HARDFAULT = 208, 72, 8, 120, 40, 88


def nesting(*levels):
    return sum(levels) + FRAME * len(levels)


# (owner, peer) static nesting bound, by owner core. Proc0 also runs SCMI and the PCIe reset
# detector. A peer has no device handler of its own, only the default one at that priority.
# stack_bound.py requires the linked images to give exactly these values.
STACK_NESTING = {
    0: (nesting(SCMI, DEVICE, FAULT, PCIE, HARDFAULT), nesting(DEFAULT, FAULT, HARDFAULT)),
    1: (nesting(DEVICE, FAULT, HARDFAULT), nesting(SCMI, DEFAULT, FAULT, PCIE, HARDFAULT)),
}

# Floors: the static nesting bounds of earlier builds of this fixture, which its earlier
# hardware runs were judged against. 1,020 and 964 bytes count the SCMI handler at 520 bytes
# (the device handler at 64), 396 bytes is the proc1 owner's bound with the device handler at
# 80 bytes. A build that links a smaller handler keeps that headroom instead of lowering the gate.
EARLIER_NESTING = {0: (1020, 324), 1: (396, 964)}


def stack_margin(core):
    """(owner, peer) free bytes that each run must leave: the larger of the static nesting bound
    and its floor."""
    return tuple(map(max, STACK_NESTING[core], EARLIER_NESTING[core]))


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
    "notify", "wait", "wake", "ack", "paired", "bad", "max", "lo", "hi", "isr", "tmin", "tmax", "rmax", "elapsed",
)


def checksum(row):
    value = 2_166_136_261
    for field in (*row["kind"].encode(), *row["mode"].encode(), *(int(row[k]) for k in HASH_FIELDS)):
        value = ((value ^ field) * 16_777_619) & MASK
    return value


PREFIXES = ("D_IRQ_ROW ", "D_IRQ_END ", "D_IRQ_READY ", "D_IRQ_STACK ", "D_IRQ_TIME ", "D_IRQ_WAIT ")


def parse(line):
    name, *columns = line.split()
    if name == "D_IRQ_ROW":
        kind, mode, *values = columns
        return dict(zip((*HASH_FIELDS, "hash"), values, strict=True), kind=kind, mode=mode)
    return fields(line)


def verify(data, core, suite, trials=TRIALS, recovery=RECOVERY):
    rows = {1: [], 2: []}
    ends = {}
    stacks = {}
    times = {}
    cancels = {}
    # Cancel rows in which no wait ended by IRQ40 happened: the stimulus is missing, which proves
    # nothing either way. Counted and reported, never a failure.
    unproven = 0
    # Runs whose longest timed request ACK (the RX0 probe only) reached the Drop bound. Each one
    # fails the verification.
    exceeded = []
    ready = 0
    for line in data.splitlines():
        if not line.startswith(PREFIXES):
            continue
        row = parse(line)
        require(int(row["core"]) == core, line)
        if line.startswith("D_IRQ_READY "):
            require(row["suite"] == suite, line)
            require(int(row["hz"]) == HZ and int(row["quantization_us"]) == 1, line)
            ready += 1
        elif line.startswith("D_IRQ_STACK "):
            run = int(row["run"])
            free = int(row["owner_free"]), int(row["peer_free"])
            enough = all(have >= need for have, need in zip(free, stack_margin(core)))
            require(run in rows and run not in stacks and enough, (line, stack_margin(core)))
            stacks[run] = free
        elif line.startswith("D_IRQ_TIME "):
            run = int(row["run"])
            require(run in rows and run not in times, line)
            # A trial counts only if IRQ40 found its ACK stopped inside the measured interval.
            require(int(row["n"]) == int(row["acks"]) == recovery, line)
            require(0 < int(row["max"]), line)
            times[run] = int(row["max"])
        elif line.startswith("D_IRQ_WAIT "):
            key = int(row["run"]), {"0": "wfe", "1": "async"}[row["async"]]
            returns = {name: int(row[name]) for name in ("drain", "now", "irq", "expired")}
            require(key[0] in rows and key not in cancels, line)
            require(min(returns.values()) >= 0 and sum(returns.values()) == recovery, line)
            cancels[key] = returns
        elif line.startswith("D_IRQ_END "):
            run = int(row["run"])
            require(run in rows and run not in ends, line)
            ends[run] = row
        else:
            run = int(row["run"])
            require(run not in ends, line)
            rows[run].append(row)
    require(ready == 1 and set(ends) == set(stacks) == {1, 2}, (ready, ends, stacks))
    require(set(times) == ({1, 2} if suite == "recovery" else set()), times)
    modes = {(run, mode) for run in times for mode in ("wfe", "async")}
    require(set(cancels) == modes, cancels)
    for run, end in sorted(ends.items()):
        require(end["pass"] == "1" and end["error"] == "none", end)
        elapsed = (int(end["end"]) - int(end["start"])) & MASK
        require(elapsed > 0, end)
        matrix = expected(suite, trials, recovery)
        executed = 0
        notifications = 0
        pending = 0
        maximum = 0
        retire = 0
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
            if row["kind"] == "cancel-tx":
                returns = cancels[run, row["mode"]]
                require(returns["irq"] == n("wait"), (row, returns))
            # WFE can only wait between the drain steps of a full TX FIFO. In both modes that wait
            # counts only if IRQ40 ended it before its limit.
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
            if row["kind"] in ("tx", "rx"):
                require(n("ack") == number, row)
            require(0 < n("max") <= LIMIT, row)
            require(((n("hi") - n("lo")) & MASK) + 1 <= LIMIT, row)
            require(((n("isr") - n("lo")) & MASK) + 1 == n("max"), row)
            if row["kind"] == "timeout":
                require(1_000 <= n("tmin") <= n("tmax") <= 1_050, row)
            else:
                require(n("tmin") == n("tmax") == 0, row)
            if cancel and not (row["mode"] == "wfe" and row["kind"] == "cancel"):
                missing = n("wait") == 0
                unproven += missing
                note = " wait after cancel unproven" if missing else ""
                split = ""
                if row["kind"] == "cancel-tx":
                    split = "".join(f" {name}={count}" for name, count in returns.items())
                print(
                    f"D_IRQ_CANCEL core={core} run={run} kind={row['kind']} mode={row['mode']} "
                    f"n={number} wait={n('wait')} wake={n('wake')} ack={n('ack')}{split}{note}"
                )
            if row["kind"] == "pair":
                require(n("rmax") == 0, row)
            else:
                require(0 < n("rmax"), row)
                retire = max(retire, n("rmax"))
            executed += number
            notifications += total
            pending += n("pending")
            maximum = max(maximum, n("max"))
        require(not matrix and len(rows[run]) == int(end["rows"]), matrix)
        print(
            f"D_IRQ_VERIFY core={core} suite={suite} run={run} trials={executed} "
            f"notify={notifications} peer_pending={pending} peer_isr=0 max={maximum} "
            f"stack_free={stacks[run][0]},{stacks[run][1]} "
            f"stack_margin={stack_margin(core)[0]},{stack_margin(core)[1]} "
            f"retire_max_ns={retire * 1_000_000_000 // HZ}"
        )
        if run in times:
            high = times[run] * 1_000_000_000 // HZ
            within = high < DROP_ACK_US * 1_000
            if not within:
                exceeded.append((run, high))
            print(
                f"D_IRQ_ACK core={core} run={run} max_ns={high} "
                f"{'within' if within else 'EXCEEDS'} the {DROP_ACK_US} us Drop bound"
            )
    require(not exceeded, f"request ACK at or over the {DROP_ACK_US} us Drop bound (run, ns): {exceeded}")
    print(f"D_IRQ_RESULT core={core} suite={suite} pass=1 unproven={unproven}")


if __name__ == "__main__":
    log, core, suite, *options = sys.argv[1:]
    require(suite in ("transfer", "recovery") and options in ([], ["--diagnostic"]), sys.argv)
    limits = (16, 5) if options else (TRIALS, RECOVERY)
    verify(Path(log).read_text(), int(core), suite, *limits)
