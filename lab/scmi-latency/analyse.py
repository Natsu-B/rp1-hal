#!/usr/bin/env python3
"""Check and summarise the batches of one scmi-latency run.

PASS needs every datum the bounds name. Missing coverage is UNPROVEN, ambiguous timing is
UNDECIDED, and a violated rule is FAIL.
"""

import argparse
import json
import math
import re
import statistics
import struct
import sys
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path

# The header words of src/shared.rs.
MAGIC = int.from_bytes(b"SLAT", "little")
HEADER_WORDS, RECORDS, REQUEST_WORDS, ALARM_WORDS = 32, 256, 9, 5
LAYOUT = [MAGIC, 3, HEADER_WORDS, RECORDS, REQUEST_WORDS, RECORDS, ALARM_WORDS]
# Earlier layouts record neither the batch length nor the tick after an alarm's exit.
EARLIER_LAYOUTS = (
    [MAGIC, 2, HEADER_WORDS, RECORDS, REQUEST_WORDS, RECORDS, 4],
    [MAGIC, 1, HEADER_WORDS, RECORDS, 8, RECORDS, 4],
)
STATE, MODE, PEER, BATCH, EDGE_BEGIN, EDGE_END = 7, 8, 9, 10, 11, 14
STAMP_MIN, STAMP_MAX, ENTRIES57, BUSY57, REQUESTS = 17, 18, 19, 20, 21
ENTRIES53, ENTRIES_ALARM, ARMS, MISSED, LENGTH_US = 22, 23, 24, 25, 26

PEERS = {0: "wfe", 1: "sram", 2: "isram"}
CYCLES_PER_US = 200
WRAP = 1 << 24
# Record ticks are the timer's low word, placed relative to the batch's first edge.
TICK_HALF = 1 << 31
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
# Generators with two parents, whose rate takes longest to choose.
TWO_PARENTS = (4, 5)

MIN_REQUESTS = 10_000
MIN_OVERLAPS = 1_000
STAMP_LIMIT = 60
OVERLAP_LIMIT = 200
PHASE_BIN = 100
OCCUPANCY_LIMIT = 100 * CYCLES_PER_US
# The product's count saturates here.
REQUESTS_MAX = 0xFFFF

# Messages that clock reads do not produce, and how many a run needs in the boot batch's
# condition. Linux sends the first three once per clock when it discovers the clocks.
HEAVY = {
    "CLOCK_ATTRIBUTES": 12,
    "RATE_DESCRIBE": 12,
    "BASE": 5,
    "CONFIG_SET": 4,
    "RATE_SET": 8,
}

# APB reads of IRQ57 for each clock ID, two of them PROC_EVENTS (HW-BOUNDS.md).
RATE_GET_READS = [10, 5, 10, 4, 4, 4, 4, 4, 5, 5, 4, 4]
ROW_MIN = 1_000
# Cycles per peer: the bounds of a 4-read request, the step for each further read, the bound of
# every request.
IRQ57_BOUNDS = {0: (1_300, 1_600, 59, 3_200), 1: (1_900, 2_400, 76, 4_800)}


def apb_reads(message, clock):
    """Reads of a RATE_GET or CONFIG_SET. CONFIG_SET reads a Linux generator's CTRL again."""
    again = message == "CONFIG_SET" and clock >= FIXED_CLOCKS
    return RATE_GET_READS[clock] + again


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
    elapsed: int | None = None

    @property
    def nested(self):
        return bool(self.alarms or self.resets)

    @property
    def message(self):
        if not self.busy:
            return "no request"
        key = (self.header >> 10) & 0xFF, self.header & 0xFF
        return "BASE" if key[0] == 0x10 else MESSAGES.get(key, "other")

    @property
    def clock(self):
        """The clock ID, or None if the message names no clock of the table."""
        if self.message not in MESSAGES.values() or self.header & 0xFF < 3:
            return None
        clock = self.args[1] if self.message == "RATE_SET" else self.args[0]
        return clock if clock < len(RATE_GET_READS) else None

    @property
    def name(self):
        if self.clock is None:
            return self.message
        kind = "fixed" if self.clock < FIXED_CLOCKS else "linux"
        return f"{self.message} {kind}"


@dataclass
class Alarm:
    seq: int
    nested: bool
    target: int
    enter: int
    exit: int
    tick: int | None = None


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

    @property
    def version(self):
        return self.header[1]

    def length(self):
        """Timer ticks between the edges, or None if the layout does not record them."""
        if self.version < LAYOUT[1]:
            return None
        length = self.header[LENGTH_US]
        low = (self.header[EDGE_END] - self.header[EDGE_BEGIN]) % (1 << 32)
        if length != 0xFFFF_FFFF and length != low:
            raise Bad(f"batch length {length} and timer edges {low} disagree")
        return length


def pack(header, requests, lost57, alarms, lost_alarm):
    counts = [len(requests) // header[4], lost57, len(alarms) // header[6], lost_alarm]
    words = [*header, *counts, *requests, *alarms]
    return struct.pack(f"<{len(words)}I", *words)


def parse(data):
    if len(data) % 4:
        raise Bad("partial word")
    words = list(struct.unpack(f"<{len(data) // 4}I", data))
    if len(words) < HEADER_WORDS + 4 or words[: len(LAYOUT)] not in (LAYOUT, *EARLIER_LAYOUTS):
        raise Bad("unexpected layout")
    header, rest = words[:HEADER_WORDS], words[HEADER_WORDS:]
    n57, lost57, n_alarm, lost_alarm = rest[:4]
    rest = rest[4:]
    request_words, alarm_words = header[4], header[6]
    if len(rest) != n57 * request_words + n_alarm * alarm_words:
        raise Bad("record count does not match the length")
    requests, alarms = [], []
    for i in range(n57):
        seq, head, a0, a1, flags, enter, leave, tick, *coarse = rest[i * request_words :][:request_words]
        bits = flags & 1, flags >> 8 & 0xFF, flags >> 16 & 0xFF, flags >> 24
        requests.append(Request(seq, head, (a0, a1), bool(bits[0]), *bits[1:], enter, leave, tick, *coarse))
    for i in range(n_alarm):
        seq, target, enter, leave, *tick = rest[n57 * request_words + i * alarm_words :][:alarm_words]
        alarms.append(Alarm(seq & 0x7FFF_FFFF, bool(seq >> 31), target, enter, leave, *tick))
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
        end_width = signed(hi - lo, 24)
        end = lo + end_width / 2
        self.end_tick = self.ticks(tick)
        self.uncertainty = self.width / 2
        error = self.at(end, tick) - self.end_tick
        if min(self.width, end_width, self.end_tick) <= 0 or abs(error) > (self.width + end_width) / 2:
            raise Bad(f"SysTick and timer disagree by {error} cycles")

    def ticks(self, tick):
        return signed(tick - self.tick, 32) * CYCLES_PER_US

    def at(self, cycle, tick):
        """`cycle` is known modulo 2^24, `tick` places it within 40 ms."""
        coarse = self.ticks(tick)
        delta = cycle - self.middle - coarse
        return coarse + (delta + WRAP / 2) % WRAP - WRAP / 2


    def stamp(self, cycle, lower, upper):
        """Return the unique occurrence of a cycle stamp inside a coarse interval."""
        if not 0 <= cycle < WRAP:
            raise Bad(f"invalid SysTick stamp {cycle}")
        offset = cycle - self.middle
        first = offset + math.ceil((lower - offset) / WRAP) * WRAP
        if first > upper:
            raise Bad("SysTick cycle and tick disagree or stamps are out of order")
        if first + WRAP <= upper:
            return None
        return first

    def request_span(self, request, following):
        lower = self.ticks(request.tick)
        if request.elapsed is not None:
            # Both coarse reads are outside the measured span, including any preemption.
            upper = lower + (request.elapsed + 1) * CYCLES_PER_US
            if request.elapsed == 0xFFFF_FFFF:
                return None, None
            if upper > self.end_tick + CYCLES_PER_US:
                raise Bad("IRQ57 coarse stamps fall outside the batch")
        elif following is not None:
            # In the old layout the next IRQ or the stop edge bounds the exit.
            upper = self.ticks(following.tick) + CYCLES_PER_US
        else:
            upper = self.end_tick
        lower = max(lower, 0) - self.uncertainty
        upper = min(upper, self.end_tick) + self.uncertainty
        enter = self.stamp(request.enter, lower, upper)
        leave = self.stamp(request.exit, lower if enter is None else enter, upper)
        return enter, leave

    def alarm_span(self, alarm):
        """Entry and exit cycles of an alarm, or None if a SysTick wrap leaves them ambiguous."""
        if alarm.tick is None:
            # Earlier layouts: the lap nearest the compare time, right if delivery took < 41.9 ms.
            start = self.at(alarm.enter, alarm.target)
            return start, start + signed(alarm.exit - alarm.enter, 24)
        # The alarm enters after its compare time. The tick read after the exit stamp bounds both.
        lower = self.ticks(alarm.target) - self.uncertainty
        upper = self.ticks(alarm.tick) + CYCLES_PER_US + self.uncertainty
        enter = self.stamp(alarm.enter, lower, upper)
        leave = self.stamp(alarm.exit, lower if enter is None else enter, upper)
        return None if enter is None or leave is None else (enter, leave)


def percentile(values, rank):
    values = sorted(values)
    return values[max(0, -(-rank * len(values) // 100) - 1)]


def p99_over(values, untimed, bound):
    """Whether the p99 of the timed and untimed requests exceeds `bound`: True, False, or None
    if it depends on the untimed ones."""
    total = len(values) + untimed
    allowed = total - -(-99 * total // 100)  # requests that may lie above the p99
    above = sum(value > bound for value in values)
    if above > allowed:
        return True
    return None if above + untimed > allowed else False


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
    def __init__(self, meta):
        self.meta = meta
        self.failures = []
        self.unproven = []
        self.undecided = []
        self.incomplete_occupancy = set()
        self.lines = []
        self.spans = defaultdict(list)  # (mode, peer, name) -> net cycles
        self.nested = defaultdict(list)
        self.rows = defaultdict(list)  # (peer, APB reads) -> net cycles of body batches
        self.untimed = defaultdict(int)  # (peer, APB reads) -> requests of a row without a span
        self.bodies = defaultdict(list)  # peer -> net cycles of every request of body batches
        self.heavy = defaultdict(int)  # (peer, message) -> count
        self.two_parents = 0
        self.requests = defaultdict(int)
        self.differences = defaultdict(list)  # peer -> overlapped minus the batch's earliest
        self.phases = defaultdict(set)
        self.latency = defaultdict(list)  # (peer, nested) -> cycles
        self.occupancy = defaultdict(float)
        self.sequences = []
        self.headers = []
        self.boot_peer = None
        self.earlier_layouts = set()

    def check(self, ok, text):
        if not ok:
            self.failures.append(text)

    def prove(self, ok, text):
        if not ok:
            self.unproven.append(text)

    def counters(self, header, where):
        if self.headers:
            last, first = self.headers[-1], self.headers[0]
            for index in (ENTRIES57, BUSY57, ENTRIES53, ENTRIES_ALARM, ARMS):
                self.check(header[index] >= last[index], f"{where}: counter {index} went back")
            # The wrapper misses a request only in an entry that began without one.
            busy, entries, served = (header[i] - first[i] for i in (BUSY57, ENTRIES57, REQUESTS))
            if header[REQUESTS] < REQUESTS_MAX:
                self.check(
                    0 <= served - busy <= entries - busy,
                    f"{where}: the product served {served} requests, the fixture saw {busy}",
                )
        self.headers.append(header)

    def add(self, batch):
        where = f"batch {batch.sequence}"
        header = batch.header
        mode, peer = batch.condition
        self.check(mode in (0, 1) and peer in PEERS, f"{where}: unknown condition {mode},{peer}")
        self.check(batch.lost == 0, f"{where}: {batch.lost} records lost")
        self.check(header[MISSED] == 0, f"{where}: {header[MISSED]} alarms missed")
        if not self.sequences:
            self.boot_peer = peer
        self.sequences.append(batch.sequence)
        self.counters(header, where)
        stamp = header[STAMP_MIN]
        steps = zip(batch.requests, batch.requests[1:])
        self.check(all(b.seq == a.seq + 1 for a, b in steps), f"{where}: IRQ57 entry not recorded")
        if mode == 0:
            self.check(not batch.alarms, f"{where}: alarm in a body batch")
        length = batch.length()
        if length is None:
            self.earlier_layouts.add(batch.version)
        elif length >= TICK_HALF:
            self.undecided.append(f"{where}: lasts {length} µs, too long to place its records")
            for request in batch.requests:
                self.untime(mode, peer, request)
            return
        timeline = Timeline(header)
        self.requests[mode, peer] += sum(r.busy for r in batch.requests)

        alarms, unplaced = [], set()
        for alarm in batch.alarms:
            try:
                span = timeline.alarm_span(alarm)
            except Bad as error:
                raise Bad(f"{where}: alarm after IRQ57 entry {alarm.seq}: {error}") from error
            if span is None:
                self.undecided.append(f"{where}: alarm after IRQ57 entry {alarm.seq} has an ambiguous SysTick wrap")
                if alarm.nested:
                    unplaced.add(alarm.seq)
            else:
                alarms.append((*span, alarm))
        inside = defaultdict(list)
        for start, end, alarm in alarms:
            inside[alarm.seq].append((start, end))
        samples = []
        previous = None
        for i, request in enumerate(batch.requests):
            following = batch.requests[i + 1] if i + 1 < len(batch.requests) else None
            try:
                start, end = timeline.request_span(request, following)
                if start is None or end is None:
                    self.untime(mode, peer, request, f"{where}: IRQ57 entry {request.seq} has an ambiguous SysTick wrap")
                    continue
                if request.seq & 0x7FFF_FFFF in unplaced:
                    self.untime(mode, peer, request, f"{where}: IRQ57 entry {request.seq} has a nested alarm of unknown time")
                    continue
                if previous is not None and start < previous:
                    raise Bad("IRQ57 spans overlap or are out of order")
                previous = end
                taken = sum(
                    max(0, min(b, end) - max(a, start)) for a, b in inside[request.seq & 0x7FFF_FFFF]
                )
                net = end - start - stamp - taken
                if net < 0:
                    raise Bad("IRQ57 span is shorter than the stamp and nested time")
            except Bad as error:
                raise Bad(f"{where}: entry {request.seq}: {error}") from error
            samples.append((request, start, end, net))

        spans, starts = [], {}
        for request, start, end, net in samples:
            starts[request.seq] = start
            spans.append((start, end))
            table = self.nested if request.nested else self.spans
            table[mode, peer, request.name].append(net)
            if mode == 0 and request.busy and not request.nested:
                self.bodies[peer].append(net)
                if request.message != "RATE_SET" or (request.clock or 0) >= FIXED_CLOCKS:
                    self.heavy[peer, request.message] += 1
                if request.message == "RATE_SET" and request.clock in TWO_PARENTS:
                    self.two_parents += 1
            row = self.row(mode, peer, request)
            if row:
                self.rows[row].append(net)
        if mode == 0:
            self.occupancy[peer] = max(self.occupancy[peer], occupancy(spans))

        latencies = [(start - timeline.ticks(a.target), a) for start, _, a in alarms]
        base = [latency for latency, a in latencies if not a.nested]
        overlapped = sum(a.nested for _, a in latencies)
        self.check(
            base or not overlapped,
            f"{where}: {overlapped} overlapped alarms and none outside IRQ57 to compare them with",
        )
        for latency, alarm in latencies:
            self.latency[peer, alarm.nested].append(latency)
            if alarm.nested and base:
                self.differences[peer].append(latency - min(base))
                if alarm.seq in starts:
                    position = timeline.ticks(alarm.target) - starts[alarm.seq]
                    if position >= 0:
                        self.phases[peer].add(int(position // PHASE_BIN))

    @staticmethod
    def row(mode, peer, request):
        """The APB-read row of a body request, or None."""
        if mode != 0 or not request.busy or request.nested or request.clock is None:
            return None
        if request.message not in ("RATE_GET", "CONFIG_SET"):
            return None
        return peer, apb_reads(request.message, request.clock)

    def untime(self, mode, peer, request, reason=None):
        """A request whose span is unknown: its row and the occupancy are incomplete."""
        if reason:
            self.undecided.append(reason)
        row = self.row(mode, peer, request)
        if row:
            self.untimed[row] += 1
        if mode == 0:
            self.incomplete_occupancy.add(peer)

    def uart(self, text):
        irq_lines = re.findall(r"(?:^|[ \t])SCMI_LAT_IRQ\b([^\r\n]*)", text, re.MULTILINE)
        inventory = sorted(line.strip() for line in irq_lines)
        expected = [f"irq={irq} priority={priority} enabled=1" for irq, priority in ((26, 2), (53, 0), (57, 6))]
        self.check(inventory == expected, "IRQ26/53/57 must be enabled at priorities 2/0/6")
        shared = dict(re.findall(r"SCMI_LAT_SHARED core=(\d) ([^\r\n]+)", text))
        ready = re.findall(r"SCMI_LAT_READY nonce=(\w+) boot_peer=(\d)", text)
        end = re.findall(r"SCMI_LAT_END nonce=(\w+) batches=(\d+)", text)
        self.check(set(shared) == {"0", "1"}, "a core did not report the shared counters")
        self.check(len(set(shared.values())) == 1, "the cores read different shared counters")
        complete = len(ready) == len(end) == 1 and ready[0][0] == end[0][0]
        self.check(complete and int(end[0][1]) == len(self.sequences), "incomplete UART log")
        if complete:
            self.check(int(ready[0][1]) == self.boot_peer, "the boot batch has another condition")
        return shared.get("0", "")

    def final(self, batch, shared):
        """The counters after the last batch, as Linux, proc0 and proc1 read them."""
        if batch is None:
            self.prove(False, "no final header")
            return
        self.counters(batch.header, "final")
        fields = dict(re.findall(r"(\w+)=(\d+)", shared))
        for index, name in (
            (ENTRIES57, "entries57"),
            (BUSY57, "busy57"),
            (REQUESTS, "requests"),
            (ENTRIES53, "entries53"),
            (ENTRIES_ALARM, "alarms"),
            (ARMS, "arms"),
            (MISSED, "missed"),
        ):
            self.check(
                fields.get(name) == str(batch.header[index]),
                f"Linux read {name}={batch.header[index]}, RP1 {fields.get(name)}",
            )

    def finish(self, bounds):
        self.prove(self.headers, "no batches")
        if not self.headers:
            return
        last = self.headers[-1]
        for version in sorted(self.earlier_layouts):
            self.undecided.append(
                f"layout v{version} has no batch length or alarm exit tick: positions assume batches "
                "under 35.8 min and alarm delivery within 41.9 ms"
            )
        self.check(self.sequences == list(range(len(self.sequences))), "batches missing")
        stamp = max(header[STAMP_MAX] for header in self.headers)
        self.check(stamp <= STAMP_LIMIT, f"stamp cost {stamp}")
        self.check(last[ARMS] == last[ENTRIES_ALARM], "an armed alarm did not run")
        self.lines.append(f"stamp min={last[STAMP_MIN]} max={stamp} (min subtracted)")
        for (mode, peer), n in sorted(self.requests.items()):
            self.lines.append(f"requests mode={mode} peer={PEERS.get(peer)} n={n}")
        for mode in (0, 1):
            for peer, name in PEERS.items():
                n = self.requests[mode, peer]
                self.prove(n >= MIN_REQUESTS, f"mode {mode} peer {name}: {n} requests")
        for title, table in (("span", self.spans), ("nested span", self.nested)):
            for (mode, peer, name), values in sorted(table.items()):
                self.lines.append(f"{title} mode={mode} peer={PEERS.get(peer)} {name}: {summary(values)}")
        optional = {(peer, 6) for peer in IRQ57_BOUNDS} if bounds == "irq57" else set()
        for peer, reads in sorted(self.rows.keys() | self.untimed.keys() | optional):
            values = self.rows[peer, reads]
            score = summary(values) if values else "n=0"
            untimed = self.untimed[peer, reads]
            if untimed:
                score += f" untimed={untimed}"
            self.lines.append(f"row peer={PEERS.get(peer)} reads={reads}: {score}")
        for (peer, nested), values in sorted(self.latency.items()):
            self.lines.append(f"alarm peer={PEERS.get(peer)} overlap={int(nested)}: {summary(values)}")
        for peer, name in PEERS.items():
            self.overlap(peer, name)
            used = self.occupancy[peer]
            score = f"{used:.0f} cycles"
            if peer in self.incomplete_occupancy:
                score = f"UNDECIDED (known spans cover at least {score})"
            self.lines.append(f"occupancy 1ms peer={name}: {score}")
        self.presence()
        if bounds == "irq57":
            self.irq57()

    def overlap(self, peer, name):
        values = self.differences[peer]
        self.prove(len(values) >= MIN_OVERLAPS, f"peer {name}: {len(values)} overlaps")
        if not values:
            return
        # Every part of a typical span must have been interrupted.
        typical = statistics.median(self.bodies[peer]) if self.bodies[peer] else 0
        wanted = range(int(-(-typical // PHASE_BIN)))
        holes = [i for i in wanted if i not in self.phases[peer]]
        self.prove(typical and not holes, f"peer {name}: no overlap at {[i * PHASE_BIN for i in holes]}")
        self.lines.append(
            f"overlap difference peer={name}: {summary(values)} "
            f"phase bins={len(wanted) - len(holes)}/{len(wanted)}"
        )
        self.check(max(values) <= OVERLAP_LIMIT, f"peer {name}: overlap adds {max(values):.0f}")

    def presence(self):
        """The heavy messages of the boot batch's condition."""
        self.prove(bool(self.meta.get("load_command")), "run without a load command")
        self.check(
            self.meta.get("heavy_peer", self.boot_peer) == self.boot_peer, "load in another condition"
        )
        for message, least in HEAVY.items():
            n = self.heavy[self.boot_peer, message]
            self.lines.append(f"heavy peer={PEERS.get(self.boot_peer)} {message} n={n}")
            self.prove(n >= least, f"peer {PEERS.get(self.boot_peer)}: {n} of {least} {message}")
        state = "measured" if self.two_parents else "UNPROVEN"
        self.lines.append(f"row RATE_SET two parents: {state} n={self.two_parents}")

    def irq57(self):
        for peer, (p99, maximum, step, overall) in IRQ57_BOUNDS.items():
            name = PEERS[peer]
            for reads in sorted(set(RATE_GET_READS)):
                n = len(self.rows[peer, reads])
                self.prove(n >= ROW_MIN, f"peer {name} reads {reads}: {n} of {ROW_MIN} requests")
            for where, reads in sorted(self.rows.keys() | self.untimed.keys()):
                values, untimed = self.rows[where, reads], self.untimed[where, reads]
                if where != peer:
                    continue
                more = step * (reads - 4)
                row = f"peer {name} reads {reads}"
                over = p99_over(values, untimed, p99 + more)
                if over and not untimed:
                    self.check(False, f"{row}: p99 {percentile(values, 99):.0f} over {p99 + more}")
                elif over:
                    self.check(False, f"{row}: p99 over {p99 + more} even with {untimed} untimed requests within")
                elif over is None:
                    self.undecided.append(f"{row}: p99 against {p99 + more} depends on {untimed} untimed requests")
                if values:
                    self.check(max(values) <= maximum + more, f"{row}: max {max(values):.0f} over {maximum + more}")
            everything = [v for (where, _), values in self.rows.items() if where == peer for v in values]
            if everything:
                # Reported only: the bounds above replace these targets for more than 4 reads.
                high, top = percentile(everything, 99), max(everything)
                met = "met" if high <= p99 and top <= maximum else "MISSED"
                self.lines.append(
                    f"former target peer={name}: p99={high:.0f}/{p99} max={top:.0f}/{maximum} {met}"
                )
            self.check(
                max(self.bodies[peer], default=0) <= overall,
                f"peer {name}: max of all {max(self.bodies[peer], default=0):.0f} over {overall}",
            )
            judged = "judged for the requests seen" if peer == self.boot_peer else "NOT JUDGED, needs the image of this condition"
            self.lines.append(f"all requests peer={name}: {judged}")
        for peer, name in PEERS.items():
            used = self.occupancy[peer]
            self.check(used <= OCCUPANCY_LIMIT, f"peer {name}: {used:.0f} cycles in 1 ms")

    @property
    def verdict(self):
        if self.failures:
            return "FAIL"
        if self.undecided:
            return "UNDECIDED"
        return "UNPROVEN" if self.unproven else "PASS"


def analyse(batches, uart, bounds, meta, final):
    run = Run(meta)
    for batch in sorted(batches, key=lambda b: b.sequence):
        try:
            run.add(batch)
        except Bad as error:
            run.check(False, str(error))
    shared = run.uart(uart)
    run.final(final, shared)
    run.finish(bounds)
    return run


def load(directory):
    """The batches, the final header or None, and the run's description."""
    batches = [parse(path.read_bytes()) for path in sorted(directory.glob("batch-*.bin"))]
    final, meta = directory / "final.bin", directory / "run.json"
    return (
        batches,
        parse(final.read_bytes()) if final.exists() else None,
        json.loads(meta.read_text()) if meta.exists() else {},
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("batches", type=Path, help="directory written by collect.py")
    parser.add_argument("uart", type=Path, help="UART0 log of the same boot")
    parser.add_argument("--bounds", choices=["baseline", "irq57"], default="baseline")
    args = parser.parse_args()
    batches, final, meta = load(args.batches)
    run = analyse(batches, args.uart.read_text(errors="replace"), args.bounds, meta, final)
    print("\n".join(run.lines))
    for failure in run.failures:
        print(f"FAIL {failure}")
    for text in run.undecided:
        print(f"UNDECIDED {text}")
    for text in run.unproven:
        print(f"UNPROVEN {text}")
    boot = PEERS.get(run.boot_peer)
    rows = "none" if run.two_parents else "RATE_SET_two_parents"
    print(f"SCMI_LATENCY bounds={args.bounds} heavy={boot} unproven_rows={rows} result={run.verdict}")
    return {"PASS": 0, "FAIL": 1, "UNPROVEN": 2, "UNDECIDED": 2}[run.verdict]


if __name__ == "__main__":
    sys.exit(main())
