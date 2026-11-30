#!/usr/bin/env python3
"""Check and summarise the batches of one scmi-latency run."""

import argparse
import re
import statistics
import struct
import sys
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path

# The header words of src/shared.rs.
MAGIC = int.from_bytes(b"SLAT", "little")
HEADER_WORDS, RECORDS, REQUEST_WORDS, ALARM_WORDS = 32, 256, 8, 4
LAYOUT = [MAGIC, 1, HEADER_WORDS, RECORDS, REQUEST_WORDS, RECORDS, ALARM_WORDS]
STATE, MODE, PEER, BATCH, EDGE_BEGIN, EDGE_END = 7, 8, 9, 10, 11, 14
STAMP_MIN, STAMP_MAX, ENTRIES57, BUSY57, REQUESTS = 17, 18, 19, 20, 21
ENTRIES53, ENTRIES_ALARM, ARMS, MISSED = 22, 23, 24, 25

PEERS = {0: "wfe", 1: "sram", 2: "isram"}
CYCLES_PER_US = 200
WRAP = 1 << 24
MESSAGES = {
    (0x14, 0): "VERSION",
    (0x14, 1): "ATTRIBUTES",
    (0x14, 2): "MESSAGE_ATTRIBUTES",
    (0x14, 3): "CLOCK_ATTRIBUTES",
    (0x14, 4): "RATE_DESCRIBE",
    (0x14, 5): "RATE_SET",
    (0x14, 6): "RATE_GET",
    (0x14, 7): "CONFIG_SET",
}
FIXED_CLOCKS = 4

MIN_REQUESTS = 10_000
MIN_OVERLAPS = 1_000
STAMP_LIMIT = 60
OVERLAP_LIMIT = 200
# Cycles per peer: (p99 and max of RATE_GET and CONFIG_SET, max of every request).
IRQ57_BOUNDS = {0: (1_300, 1_600, 3_200), 1: (1_900, 2_400, 4_800)}
OCCUPANCY_LIMIT = 100 * CYCLES_PER_US


class Bad(Exception):
    pass


@dataclass
class Request:
    seq: int
    header: int
    args: tuple
    busy: bool
    alarms: int
    resets: int
    delay: int
    enter: int
    exit: int
    tick: int

    @property
    def nested(self):
        return bool(self.alarms or self.resets)

    @property
    def name(self):
        if not self.busy:
            return "no request"
        key = (self.header >> 10) & 0xFF, self.header & 0xFF
        name = "BASE" if key[0] == 0x10 else MESSAGES.get(key, "other")
        if key[0] == 0x14 and 3 <= key[1] <= 7:
            clock = self.args[1] if key[1] == 5 else self.args[0]
            name += " fixed" if clock < FIXED_CLOCKS else " linux"
        return name


@dataclass
class Alarm:
    seq: int
    nested: bool
    target: int
    enter: int
    exit: int


@dataclass
class Batch:
    header: list
    requests: list
    alarms: list
    lost: int

    @property
    def sequence(self):
        return self.header[BATCH]

    @property
    def condition(self):
        return self.header[MODE], self.header[PEER]


def pack(header, requests, lost57, alarms, lost_alarm):
    counts = [len(requests) // REQUEST_WORDS, lost57, len(alarms) // ALARM_WORDS, lost_alarm]
    words = [*header, *counts, *requests, *alarms]
    return struct.pack(f"<{len(words)}I", *words)


def parse(data):
    if len(data) % 4:
        raise Bad("partial word")
    words = list(struct.unpack(f"<{len(data) // 4}I", data))
    if len(words) < HEADER_WORDS + 4 or words[: len(LAYOUT)] != LAYOUT:
        raise Bad("unexpected layout")
    header, rest = words[:HEADER_WORDS], words[HEADER_WORDS:]
    n57, lost57, n_alarm, lost_alarm = rest[:4]
    rest = rest[4:]
    if len(rest) != n57 * REQUEST_WORDS + n_alarm * ALARM_WORDS:
        raise Bad("record count does not match the length")
    requests, alarms = [], []
    for i in range(n57):
        seq, head, a0, a1, flags, enter, leave, tick = rest[i * REQUEST_WORDS :][:REQUEST_WORDS]
        bits = flags & 1, flags >> 8 & 0xFF, flags >> 16 & 0xFF, flags >> 24
        requests.append(Request(seq, head, (a0, a1), bool(bits[0]), *bits[1:], enter, leave, tick))
    for i in range(n_alarm):
        seq, target, enter, leave = rest[n57 * REQUEST_WORDS + i * ALARM_WORDS :][:ALARM_WORDS]
        alarms.append(Alarm(seq & 0x7FFF_FFFF, bool(seq >> 31), target, enter, leave))
    return Batch(header, requests, alarms, lost57 + lost_alarm)


def signed(value, bits):
    half = 1 << (bits - 1)
    return (value + half) % (1 << bits) - half


class Timeline:
    """Cycles since the batch's first timer edge."""

    def __init__(self, header):
        self.tick, lo, hi = header[EDGE_BEGIN : EDGE_BEGIN + 3]
        self.width = signed(hi - lo, 24)
        self.middle = lo + self.width / 2
        tick, lo, hi = header[EDGE_END : EDGE_END + 3]
        end = lo + signed(hi - lo, 24) / 2
        error = self.at(end, tick) - self.ticks(tick)
        self.uncertainty = (self.width + signed(hi - lo, 24)) / 2
        if self.width <= 0 or abs(error) > self.uncertainty:
            raise Bad(f"SysTick and timer disagree by {error} cycles")

    def ticks(self, tick):
        return signed(tick - self.tick, 32) * CYCLES_PER_US

    def at(self, cycle, tick):
        """`cycle` is known modulo 2^24, `tick` places it within 40 ms."""
        coarse = self.ticks(tick)
        delta = cycle - self.middle - coarse
        return coarse + (delta + WRAP / 2) % WRAP - WRAP / 2


def percentile(values, rank):
    values = sorted(values)
    return values[max(0, -(-rank * len(values) // 100) - 1)]


def summary(values):
    return (
        f"n={len(values)} min={min(values):.0f} p50={statistics.median(values):.0f} "
        f"p99={percentile(values, 99):.0f} max={max(values):.0f}"
    )


def occupancy(spans, window=1_000 * CYCLES_PER_US):
    """The most IRQ57 cycles in any window. Spans are sorted and do not overlap."""

    def busy(start):
        return sum(max(0, min(b, start + window) - max(a, start)) for a, b in spans[low:high])

    best = low = high = 0
    starts = sorted([a for a, _ in spans] + [b - window for _, b in spans])
    for start in starts:
        while low < len(spans) and spans[low][1] <= start:
            low += 1
        high = max(high, low)
        while high < len(spans) and spans[high][0] < start + window:
            high += 1
        best = max(best, busy(start))
    return best


class Run:
    def __init__(self):
        self.failures = []
        self.lines = []
        self.spans = defaultdict(list)  # (mode, peer, message) -> net cycles
        self.nested = defaultdict(list)
        self.requests = defaultdict(int)
        self.differences = defaultdict(list)  # peer -> overlapped minus the batch's earliest
        self.phases = defaultdict(set)
        self.latency = defaultdict(list)  # (peer, nested) -> cycles
        self.occupancy = defaultdict(float)
        self.sequences = []
        self.last = None

    def check(self, ok, text):
        if not ok:
            self.failures.append(text)

    def add(self, batch):
        where = f"batch {batch.sequence}"
        header = batch.header
        mode, peer = batch.condition
        self.check(mode in (0, 1) and peer in PEERS, f"{where}: unknown condition {mode},{peer}")
        self.check(batch.lost == 0, f"{where}: {batch.lost} records lost")
        self.check(header[MISSED] == 0, f"{where}: {header[MISSED]} alarms missed")
        self.sequences.append(batch.sequence)
        if self.last:
            for index in (ENTRIES57, BUSY57, ENTRIES53, ENTRIES_ALARM, ARMS):
                self.check(header[index] >= self.last[index], f"{where}: counter {index} went back")
        self.last = header
        stamp = header[STAMP_MIN]
        timeline = Timeline(header)
        steps = zip(batch.requests, batch.requests[1:])
        self.check(all(b.seq == a.seq + 1 for a, b in steps), f"{where}: IRQ57 entry not recorded")
        self.requests[mode, peer] += sum(r.busy for r in batch.requests)

        alarms = [(timeline.at(a.enter, a.target), a) for a in batch.alarms]
        inside = defaultdict(list)
        for start, alarm in alarms:
            inside[alarm.seq].append((start, start + signed(alarm.exit - alarm.enter, 24)))
        spans, starts = [], {}
        for request in batch.requests:
            start = timeline.at(request.enter, request.tick)
            end = start + signed(request.exit - request.enter, 24)
            early = start - timeline.ticks(request.tick)
            if not -timeline.width <= early <= 50 * CYCLES_PER_US:
                raise Bad(f"{where}: IRQ57 cycle and tick disagree by {early}")
            starts[request.seq] = start
            spans.append((start, end))
            taken = sum(
                max(0, min(b, end) - max(a, start)) for a, b in inside[request.seq & 0x7FFF_FFFF]
            )
            table = self.nested if request.nested else self.spans
            table[mode, peer, request.name].append(end - start - stamp - taken)
        if mode == 0:
            self.check(not batch.alarms, f"{where}: alarm in a body batch")
            self.occupancy[peer] = max(self.occupancy[peer], occupancy(spans))

        latencies = [(start - timeline.ticks(a.target), a) for start, a in alarms]
        base = [latency for latency, a in latencies if not a.nested]
        for latency, alarm in latencies:
            self.latency[peer, alarm.nested].append(latency)
            if alarm.nested and base:
                self.differences[peer].append(latency - min(base))
                if alarm.seq in starts:
                    position = timeline.at(alarm.enter, alarm.target) - starts[alarm.seq]
                    self.phases[peer].add(int(position // 100))

    def uart(self, text):
        shared = dict(re.findall(r"SCMI_LAT_SHARED core=(\d) ([^\r\n]+)", text))
        ready = re.findall(r"SCMI_LAT_READY nonce=(\w+)", text)
        end = re.findall(r"SCMI_LAT_END nonce=(\w+) batches=(\d+)", text)
        self.check(set(shared) == {"0", "1"}, "a core did not report the shared counters")
        self.check(len(set(shared.values())) == 1, "the cores read different shared counters")
        complete = len(ready) == len(end) == 1 and ready[0] == end[0][0]
        self.check(complete and int(end[0][1]) == len(self.sequences), "incomplete UART log")

    def finish(self, bounds):
        self.check(self.last is not None, "no batches")
        if self.last is None:
            return
        self.check(self.sequences == list(range(len(self.sequences))), "batches missing")
        self.check(self.last[STAMP_MAX] <= STAMP_LIMIT, f"stamp cost {self.last[STAMP_MAX]}")
        self.check(self.last[ARMS] == self.last[ENTRIES_ALARM], "an armed alarm did not run")
        self.lines.append(f"stamp min={self.last[STAMP_MIN]} max={self.last[STAMP_MAX]} (min subtracted)")
        for (mode, peer), n in sorted(self.requests.items()):
            self.lines.append(f"requests mode={mode} peer={PEERS.get(peer)} n={n}")
        for mode in (0, 1):
            for peer, name in PEERS.items():
                n = self.requests[mode, peer]
                self.check(n >= MIN_REQUESTS, f"mode {mode} peer {name}: {n} requests")
        for title, table in (("span", self.spans), ("nested span", self.nested)):
            for (mode, peer, name), values in sorted(table.items()):
                self.lines.append(f"{title} mode={mode} peer={PEERS.get(peer)} {name}: {summary(values)}")
        for (peer, nested), values in sorted(self.latency.items()):
            self.lines.append(f"alarm peer={PEERS.get(peer)} overlap={int(nested)}: {summary(values)}")
        for peer, name in PEERS.items():
            values = self.differences[peer]
            self.check(len(values) >= MIN_OVERLAPS, f"peer {name}: {len(values)} overlaps")
            if values:
                self.lines.append(
                    f"overlap difference peer={name}: {summary(values)} phase bins={len(self.phases[peer])}"
                )
                self.check(max(values) <= OVERLAP_LIMIT, f"peer {name}: overlap adds {max(values):.0f}")
            self.lines.append(f"occupancy 1ms peer={name}: {self.occupancy[peer]:.0f} cycles")
        if bounds == "irq57":
            self.irq57()

    def irq57(self):
        for peer, (p99, maximum, overall) in IRQ57_BOUNDS.items():
            name = PEERS[peer]
            fast = [
                value
                for (mode, where, message), values in self.spans.items()
                if mode == 0 and where == peer and message.split()[0] in ("RATE_GET", "CONFIG_SET")
                for value in values
            ]
            every = [
                value
                for (mode, where, message), values in self.spans.items()
                if mode == 0 and where == peer and message != "no request"
                for value in values
            ]
            if not fast:
                self.check(False, f"peer {name}: no RATE_GET or CONFIG_SET")
                continue
            self.check(percentile(fast, 99) <= p99, f"peer {name}: p99 {percentile(fast, 99):.0f}")
            self.check(max(fast) <= maximum, f"peer {name}: max {max(fast):.0f}")
            self.check(max(every) <= overall, f"peer {name}: max of all {max(every):.0f}")
        for peer, name in PEERS.items():
            used = self.occupancy[peer]
            self.check(used <= OCCUPANCY_LIMIT, f"peer {name}: {used:.0f} cycles in 1 ms")


def analyse(batches, uart, bounds):
    run = Run()
    for batch in sorted(batches, key=lambda b: b.sequence):
        try:
            run.add(batch)
        except Bad as error:
            run.check(False, str(error))
    run.uart(uart)
    run.finish(bounds)
    return run


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("batches", type=Path, help="directory written by collect.py")
    parser.add_argument("uart", type=Path, help="UART0 log of the same boot")
    parser.add_argument("--bounds", choices=["baseline", "irq57"], default="baseline")
    args = parser.parse_args()
    batches = [parse(path.read_bytes()) for path in sorted(args.batches.glob("batch-*.bin"))]
    run = analyse(batches, args.uart.read_text(errors="replace"), args.bounds)
    print("\n".join(run.lines))
    for failure in run.failures:
        print(f"FAIL {failure}")
    print(f"SCMI_LATENCY bounds={args.bounds} {'FAIL' if run.failures else 'PASS'}")
    return bool(run.failures)


if __name__ == "__main__":
    sys.exit(main())
