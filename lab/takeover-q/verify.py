#!/usr/bin/env python3
"""Judge one `takeover-q-client run` from its log directory (boot.txt and records.bin).

  verify.py bar2-keep DIR

The plan of every trial, what each saved value must be, and every line of boot.txt are computed
again from the seed and compared with the log. The last line is

  TQ RESULT run=... boots=n/1 cells=n/2 controls=ok|incomplete class=none|B|X|U verdict=PASS|FAIL|UNQUALIFIED ...

with exit status 0, 1 or 2. FAIL: a wrong value, also in a control and also if the boot is incomplete.
UNQUALIFIED: no wrong value, but something is missing or does not fit; nothing is known then.
"""
from collections import namedtuple
from functools import lru_cache
from pathlib import Path
import re
import struct
import sys
import zlib

M32, M64 = 0xffffffff, 0xffffffffffffffff
DIRTY, CLEAN = 1, 2
SUBSET = "bar2-keep"
NOT_IMPLEMENTED = "Q3,overwrite,DDR,K2,K3a,K3b,K3c,K4a,K4b"
FULL = (500, 200)

# Places: the owner word, 15 lanes as low and high half, the block's sequence and payload.
OWNER, LANES, SEQ, PLACES = 0, 15, 31, 40
CELL = "path=BAR2 arm=keep"
UNIT_TRIALS = 220
ROWS = ("Q1", "Q2")
PLANNED = (20, 200)
# Control, how O releases, which store is missing.
LINES = (("K0", 0, "mixed"), ("K0", 1, "mixed"), ("K1a", 0, "CLEAN"),
         ("K1b", 0, "lo"), ("K1b", 0, "hi"), ("K1b", 0, "u64"))
CUTS = ("body", "last", "CLEAN", "DIRTY")
BODY, LAST, CUT_CLEAN, CUT_DIRTY = range(4)
VALID, INVALID, UNEXPLAINED, LOCK, END = range(5)
SIGKILL = 9
WORST = {"B": 0, "X": 1, "U": 2}


class Malformed(ValueError):
    """The log does not fit together. Never a pass."""


# --- the plan ------------------------------------------------------------------------------

def mix(x):
    x = (x ^ (x >> 16)) * 0x85ebca6b & M32
    x = (x ^ (x >> 13)) * 0xc2b2ae35 & M32
    return x ^ (x >> 16)


class Rng:
    """SplitMix64."""

    def __init__(self, seed, stream, index):
        self.state = stream << 32 | index
        self.state = seed ^ self.next()

    def next(self):
        self.state = self.state + 0x9e3779b97f4a7c15 & M64
        z = self.state
        z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9 & M64
        z = (z ^ (z >> 27)) * 0x94d049bb133111eb & M64
        return z ^ (z >> 31)

    def below(self, n):
        return (self.next() >> 32) * n >> 32

    def shuffled(self, n):
        out = list(range(n))
        for i in range(n - 1, 0, -1):
            j = self.below(i + 1)
            out[i], out[j] = out[j], out[i]
        return out


TRIAL, UNIT, CPUS = 1, 2, 3


@lru_cache(maxsize=8)
def unit_order(seed, unit):
    return Rng(seed, UNIT, unit).shuffled(UNIT_TRIALS)


@lru_cache(maxsize=8)
def cpu_order(seed, block):
    return Rng(seed, CPUS, block).shuffled(16)


def slots(shape):
    units, controls = shape
    return 2 * len(LINES) * controls + units * UNIT_TRIALS


def place_of(shape, slot):
    """('control', post, line, index) or ('measure', unit, position)."""
    units, controls = shape
    before, measured = len(LINES) * controls, units * UNIT_TRIALS
    if slot < before:
        return ("control", False, *divmod(slot, controls))
    if slot < before + measured:
        return ("measure", *divmod(slot - before, UNIT_TRIALS))
    return ("control", True, *divmod(slot - before - measured, controls))


def lane_value(trial, op):
    n = trial * 256 + op
    return mix(n), mix(n | 1 << 31)


def baseline(trial):
    lanes = [half for i in range(LANES) for half in lane_value(trial, 128 + i)]
    seq = 2 * trial
    return [0, *lanes, seq, *(mix(seq << 3 | i) for i in range(8))]


# A store: place, the values from there on, and whether its writer completed it itself.
Store = namedtuple("Store", "place values done")
Plan = namedtuple("Plan", "trial where row cut chain control stores held middle cpu_o cpu_s cpu_m move late20")


def plan(seed, shape, slot, trial):
    where = place_of(shape, slot)
    control, part, chain = None, "", 0
    if where[0] == "control":
        control, row, part = LINES[where[2]]
        index = where[3]
        cut = {"K1a": CUT_CLEAN, "K1b": LAST}.get(control, CUT_CLEAN if index % 2 else LAST)
    else:
        _, unit, position = where
        code = unit_order(seed, unit)[position]
        row, quota = int(code >= 20), code % 20
        cut = BODY if quota < 9 else LAST if quota < 14 else CUT_CLEAN if quota < 19 else CUT_DIRTY
        # Chain 1 only takes the lock and releases it; chain 2 also makes one lane store.
        if quota in (0, 9):
            chain = 1 + ((quota == 9) ^ (unit % 2))
    rng = Rng(seed, TRIAL, trial)
    rng.below(50_001)  # the spin before O's script
    lanes = [(rng.below(LANES), rng.below(2)) for _ in range(1 + rng.below(60))]
    if control == "K1b":
        lanes[-1] = (lanes[-1][0], int(part == "u64"))
    elif len(lanes) == 1 and cut == BODY:
        lanes[-1] = (lanes[-1][0], 0)
    stores = [(OWNER, (DIRTY,))]
    group = 1 + rng.below(8)
    for i, (lane, pair) in enumerate(lanes):
        value = lane_value(trial, i)
        stores += [(1 + 2 * lane, value)] if pair else [(1 + 2 * lane + h, (value[h],)) for h in (0, 1)]
        group -= 1
        if group == 0:
            group = 1 + rng.below(8)
    in_body = len(stores) - 1
    stores.append((OWNER, (CLEAN,)))
    last = {CUT_DIRTY: 0, LAST: in_body - (part == "lo"), CUT_CLEAN: in_body + 1}.get(cut)
    if cut == BODY:
        last = 1 + rng.below(in_body - 1)
    del stores[last + 1:]
    # O reads link SRAM after its DIRTY, and after its lane stores only on the way to CLEAN.
    done = [i < last and (i == 0 or cut == CUT_CLEAN) for i in range(last + 1)]
    stores = [Store(*store, d) for store, d in zip(stores, done)]
    held = None
    if control:
        held = (0, (last + 1) // 2, last)[index % 3] if control == "K0" else last

    choice = rng.below(4)
    cpu_o, cpu_s = divmod(cpu_order(seed, slot // 16)[slot % 16], 4)
    target = (cpu_o + 1 + rng.below(3)) % 4
    move = target if choice >= 2 and not control and cut != CUT_DIRTY else None
    cpu_m = rng.below(4)
    m_lane, m_pair = rng.below(LANES), rng.below(2)
    rng.below(2)  # where S's first pass starts
    late20 = rng.below(100) == 0 and not control
    middle = Store(1 + 2 * m_lane, lane_value(trial, 160)[:1 + m_pair], False) if chain == 2 else None
    return Plan(trial, where, row, cut, chain, control, stores, held, middle, cpu_o, cpu_s, cpu_m, move, late20)


# --- the saved values ----------------------------------------------------------------------

PARTS = (("boundary", 40), ("baseline", 41), ("arm", 11), ("o", 4), ("m", 4), ("s", 2), ("pass1", 30),
         ("late", 31), ("late20", 31), ("fence", 4), ("bad", 2), ("evid", 9), ("held", 2))
START, BIT, VALUES = {}, {}, 0
for _i, (_name, _len) in enumerate(PARTS):
    START[_name], BIT[_name] = VALUES, 1 << _i
    VALUES += _len
LOGGED_ONLY = {START["arm"] + 9, START["s"], START["fence"] + 2, START["fence"] + 3, START["bad"]}


class Expected:
    """The value and presence of everything a trial saves, and the memory it leaves."""

    def __init__(self, before, trial):
        self.present, self.values, self.end = 0, [0] * VALUES, baseline(trial)
        self.save("boundary", before)
        self.save("baseline", self.end)

    def save(self, part, values):
        self.present |= BIT[part]
        self.values[START[part]:START[part] + len(values)] = values


def put(memory, store):
    memory[store.place:store.place + len(store.values)] = store.values


def expect_invalid(before, trial):
    e = Expected(before, trial)
    e.save("arm", e.end[SEQ:])
    e.save("fence", [e.end[SEQ], 0])
    e.save("bad", [0, 0])
    return e


def expect_end(before, trial):
    e = Expected(before, trial)
    e.end = [CLEAN, *before[1:SEQ], *e.end[SEQ:]]
    e.save("baseline", e.end)
    return e


def expect_trial(before, p):
    """As if every store landed in its place, also in a control: see `witness`."""
    e = expect_invalid(before, p.trial)
    memory = baseline(p.trial)
    for store in p.stores:
        put(memory, store)
    e.save("o", [0, DIRTY if p.cut != CUT_DIRTY else 0, DIRTY if p.cut == CUT_CLEAN else 0, 0])
    if p.chain:
        e.save("m", [memory[OWNER], memory[OWNER], DIRTY, 0] if p.middle else [0] * 4)
        if p.middle:
            memory[OWNER] = DIRTY
            put(memory, p.middle)
    e.save("s", [memory[OWNER]] * 2)
    e.save("pass1", memory[1:SEQ])
    e.save("late", memory[:SEQ])
    if p.late20:
        e.save("late20", memory[:SEQ])
    if p.control:
        e.save("held", (*p.stores[p.held].values, 0)[:2])
    e.end = memory
    return e


# --- the records ---------------------------------------------------------------------------

HEAD = struct.Struct("<4sHBB3I8B3I3Q3II")
DIFF = struct.Struct("<HI")
Record = namedtuple("Record", "kind contended trial slot present cpus ended last_store middle_locked locked "
                              "late_ns late20_ns trial_us crc values")


def records(data):
    """Each record as it stands in the log, `values` still as {index: value}."""
    at = 0
    while at < len(data):
        if len(data) - at < HEAD.size:
            raise Malformed("records.bin ends inside a record")
        head = HEAD.unpack_from(data, at)
        magic, length, kind, contended = head[:4]
        if magic != b"TQ5S" or length < HEAD.size or (length - HEAD.size) % DIFF.size or at + length > len(data):
            raise Malformed(f"no record at byte {at}")
        values = {}
        for i, value in DIFF.iter_unpack(data[at + HEAD.size:at + length]):
            if i >= VALUES or values and i <= max(values):
                raise Malformed(f"bad value list at byte {at}")
            values[i] = value
        if kind > END or contended > 1:
            raise Malformed(f"unknown record kind at byte {at}")
        yield Record(kind, contended, *head[4:7], head[7:15], head[15:18], *head[18:24], head[24], values)
        at += length


def restore(record, expected):
    """All saved values. The checksum fails if this plan is not the one of the writer."""
    bad = START["bad"] + 1
    if record.values.get(bad, 0) or expected.values[bad]:
        expected.save("evid", baseline(record.trial)[SEQ:])
    values = list(expected.values)
    for i, value in record.values.items():
        if values[i] == value:
            raise Malformed(f"trial {record.trial}: value {i} is listed but as expected")
        values[i] = value
    if zlib.crc32(struct.pack(f"<{VALUES}I", *values)) != record.crc:
        raise Malformed(f"trial {record.trial}: checksum")
    return values


Difference = namedtuple("Difference", "check place got want cls")


def place_name(place):
    if place == OWNER:
        return "OWNER"
    if place < SEQ:
        return f"L{(place - 1) // 2}.{('lo', 'hi')[(place - 1) % 2]}"
    return "seq" if place == SEQ else f"w{place - SEQ - 1}"


def witness(p):
    """Exactly the differences that a trial of a control must show."""
    if p.control not in ("K1a", "K1b"):
        return []
    memory, held = baseline(p.trial), p.stores[p.held]
    for store in p.stores[:p.held]:
        put(memory, store)
    check = "dec" if p.control == "K1a" else "pass1"
    return [Difference(check, place_name(held.place + i), memory[held.place + i], value, "B")
            for i, value in enumerate(held.values)]


def history_class(p, first, place, got, seen, helped):
    """X if a store that its writer had completed is missing or came undone, B if only others
    are, U for a value that nobody stored there. H completes the store it makes: at once in K0,
    and in the other controls before the reads that are `helped`."""
    history = [(first[place], True)]
    if p:
        stores = list(p.stores)
        if p.control == "K0" or p.control and helped:
            stores[p.held] = stores[p.held]._replace(done=True)
        stores += ([Store(OWNER, (DIRTY,), True), p.middle] if p.middle else [])
        history += [(s.values[place - s.place], s.done) for s in stores
                    if s.place <= place < s.place + len(s.values)]
    at = [i for i, (value, _) in enumerate(history) if value == got]
    if not at:
        return "U"
    # Every newer store is missing. If the newest had been seen, the old one may instead have
    # landed late. The worse of the two counts.
    return "X" if any(done for _, done in history[at[-1] + (not seen):]) else "B"


def differences(record, values, expected, p, prior):
    before, start = expected.values[:PLACES], baseline(record.trial)
    first = baseline(prior.trial) if prior else before

    def replaced(place, got):
        return "X" if got == before[place] else "U"

    def seen(place):
        part, at = ("s", 1) if place == OWNER else ("pass1", place - 1)
        i = START[part] + at
        return bool(record.present & BIT[part]) and values[i] == expected.values[i]

    out, index = [], -1
    for part, length in PARTS:
        for at in range(length):
            index += 1
            got, want = values[index], expected.values[index]
            if (got == want or not record.present & BIT[part] or index in LOGGED_ONLY
                    or got == 0 and record.kind != VALID and part in "om"):
                continue
            check, place = part, place_name(at)
            if part == "boundary":
                cls = history_class(prior, first, at, got, True, True)
            elif part == "baseline":
                place, cls = ("UNUSED", "U") if at == PLACES else (place, replaced(at, got))
            elif part == "arm":
                place, cls = (("ACCEPTED", "BAD")[at - 9], "U") if at >= 9 else (
                    place_name(SEQ + at), replaced(SEQ + at, got))
            elif part in "om":
                check = {"o": ("conf.o0", "conf.o1", "conf.o2", "release.o"),
                         "m": ("dec.m", "conf.m0", "conf.m1", "release.m")}[part][at]
                place = "result" if at == 3 else "OWNER"
                cls = ("U" if at == 3 else replaced(OWNER, got) if check == "conf.o0"
                       else "X" if got == 0 else "U")
            elif part == "s":
                check, place, cls = "dec", "OWNER", history_class(p, start, OWNER, got, False, False)
            elif part == "pass1":
                place, cls = place_name(1 + at), history_class(p, start, 1 + at, got, False, False)
            elif part in ("late", "late20"):
                cls = history_class(p, start, at, got, seen(at), True)
            elif part == "fence":
                place, cls = ("seq", replaced(SEQ, got)) if at == 0 else ("result", "X")
            elif part == "bad":
                place, cls = "BAD", "X"
            elif part == "evid":
                place, cls = place_name(SEQ + at), "X"
            else:
                place, cls = "readback", "U"
            out.append(Difference(check, place, got, want, cls))
    return out


# --- the boot ------------------------------------------------------------------------------

class Cell:
    def __init__(self):
        self.valid = self.invalid = self.viol = self.unexpl = self.moved = self.same_cpu = 0
        self.cuts, self.chains, self.gaps = [0] * 4, [0] * 3, []


class Boot:
    """Judge the records in order and write the lines that boot.txt must hold."""

    def __init__(self, seed, shape):
        self.seed, self.shape, self.lines = seed, shape, []
        self.cells = [Cell(), Cell()]
        self.controls_passed = 0
        self.control = [0, 0, 0]  # ran, witnessed, invalid
        self.classes, self.problems = set(), []
        self.slot, self.trial = 0, 1
        self.end, self.prior = [0] * PLACES, None
        self.boundary_last, self.stopped, self.complete = "none", None, False
        self.listed_cells = False

    def diff(self, trial, p, d):
        row, cut = ("-", "-") if p is None else (p.control or ROWS[p.row], CUTS[p.cut])
        self.lines.append(f"TQ DIFF boot=1 trial={trial} row={row} {CELL} cut={cut} check={d.check} loc={d.place} "
                          f"got={d.got:#010x} want={d.want:#010x} class={d.cls}")

    def measured(self):
        before = len(LINES) * self.shape[1]
        return before <= self.slot < before + self.shape[0] * UNIT_TRIALS

    def list_cells(self):
        self.listed_cells = True
        for row, cell, planned in zip(ROWS, self.cells, PLANNED):
            gaps = sorted(cell.gaps)
            gap = f"{gaps[0]}/{gaps[len(gaps) // 2]}/{gaps[-1]}" if gaps else "-"
            body, last, clean, dirty = cell.cuts
            self.lines.append(
                f"TQ CELL boot=1 row={row} {CELL} planned={planned * self.shape[0]} valid={cell.valid} "
                f"invalid={cell.invalid} viol={cell.viol} unexpl={cell.unexpl} last={last} body={body} clean={clean} "
                f"dirty={dirty} chainA={cell.chains[1]} chainB={cell.chains[2]} mig={cell.moved} "
                f"same_cpu={cell.same_cpu} gap_ns={gap}")

    def list_control(self, post, line):
        name, row, position = LINES[line]
        ran, witnessed, _ = self.control
        good = ran == witnessed == self.shape[1]
        self.controls_passed += good
        self.control = [0, 0, 0]
        self.lines.append(f"TQ CTL boot=1 pass={'post' if post else 'pre'} ctl={name} {CELL} rel={ROWS[row]} order=- "
                          f"pos={position} planned={self.shape[1]} ran={ran} witnessed={witnessed} "
                          f"verdict={'PASS' if good else 'FAIL'}")

    def harness(self, record, p, values):
        """What a valid record must show about the harness itself."""
        released = SIGKILL if p.row == 0 else 0
        o_end = p.cpu_o if p.move is None else p.move
        wanted = [
            ((p.cpu_o, p.cpu_o, o_end, p.cpu_s, p.cpu_s, p.cpu_s, p.cpu_m, p.cpu_m if p.chain else 255),
             record.cpus, "CPUs"),
            ((released, released if p.chain else M32, 0 if p.control else M32), record.ended, "wait status"),
        ]
        for want, got, name in wanted:
            if want != got:
                self.problems.append(f"trial {p.trial}: {name} {got}, planned {want}")
        if record.late_ns < 1_000_000 or p.late20 and record.late20_ns < 20_000_000:
            self.problems.append(f"trial {p.trial}: a late pass was early")
        if not 0 < record.last_store <= record.locked or p.chain and not (
                record.last_store <= record.middle_locked <= record.locked):
            self.problems.append(f"trial {p.trial}: the clock shows another order of owners")
        if not p.chain and not record.contended:
            self.problems.append(f"trial {p.trial}: S did not contend")
        counts = [values[START[part] + at] for part, at in (("arm", 9), ("fence", 2), ("bad", 0))]
        if counts[1] == 0 or counts != sorted(counts):
            self.problems.append(f"trial {p.trial}: RP1 counted its reads as {counts}")

    def feed(self, record):
        if self.stopped or self.complete:
            raise Malformed("a record follows the end of the boot")
        if (record.trial, record.slot) != (self.trial, self.slot):
            raise Malformed(f"record of trial {record.trial}, slot {record.slot}; "
                            f"expected trial {self.trial}, slot {self.slot}")
        if (record.kind == END) != (self.slot == slots(self.shape)):
            raise Malformed(f"trial {record.trial}: an end record in the wrong place")
        if record.kind == END:
            return self.finish(record)
        if self.slot == len(LINES) * self.shape[1] + self.shape[0] * UNIT_TRIALS and not self.listed_cells:
            self.list_cells()
        p = plan(self.seed, self.shape, self.slot, self.trial)
        invalid = record.kind == INVALID
        expected = expect_invalid(self.end, self.trial) if invalid else expect_trial(self.end, p)
        values = restore(record, expected)
        found = differences(record, values, expected, p, self.prior)
        boundary = [d for d in found if d.check == "boundary"]
        own = [d for d in found if d.check != "boundary"]
        if record.kind == LOCK:
            own.append(Difference("lock", "byte15", 1, 0, "U"))
        for d in boundary:
            self.diff(self.prior.trial if self.prior else self.trial, self.prior, d)
        # What a control must show is neither a line nor a violation. Anything else is both.
        planned = [] if invalid else witness(p)
        shown = all(d in own for d in planned)
        own = [d for d in own if d not in planned]
        for d in own:
            self.diff(self.trial, p, d)

        full = record.present == expected.present
        if record.kind in (VALID, INVALID) and not full:
            self.problems.append(f"trial {self.trial}: parts {record.present:#x}, expected {expected.present:#x}")
        if record.kind == VALID:
            self.harness(record, p, values)
        violated, lost, limit = bool(boundary or own), False, False
        if boundary and self.prior and not self.prior.control:
            self.cells[self.prior.row].viol += 1
        if p.control:
            _, post, line, _ = p.where
            if invalid:
                self.control[2] += 1
                limit = self.control[2] * 100 > self.shape[1]
            else:
                witnessed = record.kind == VALID and shown and not own and full
                self.control[0] += 1
                self.control[1] += witnessed
                lost = not witnessed
            if violated or lost or limit or self.control[0] == self.shape[1]:
                self.list_control(post, line)
        else:
            cell = self.cells[p.row]
            cell.viol += bool(own)
            if record.kind == VALID:
                cell.valid += 1
                cell.cuts[p.cut] += 1
                cell.chains[p.chain] += 1
                cell.moved += p.move is not None
                cell.same_cpu += (p.cpu_o if p.move is None else p.move) == p.cpu_s
                cell.gaps.append(max(record.locked - record.last_store, 0))
            elif invalid:
                cell.invalid += 1
                limit = cell.invalid * 100 > PLANNED[p.row] * self.shape[0]
            elif record.kind == UNEXPLAINED:
                cell.unexpl += 1
        if violated:
            self.classes |= {d.cls for d in boundary + own}
        self.stopped = ("unexplained" if record.kind == UNEXPLAINED else "violation" if violated
                        else "control" if lost else "supervisor" if limit else None)
        if self.stopped:
            text = {"violation": "wrong_value", "control": "not_witnessed", "supervisor": "invalid_limit"}
            self.lines.append(f"TQ STOP boot=1 trial={self.trial} why={self.stopped} "
                              f"text={text.get(self.stopped, '*')}")
            if self.measured():
                self.list_cells()
            self.list_boot()
        self.end, self.prior = expected.end, None if invalid else p
        self.slot += not invalid
        self.trial += 1

    def finish(self, record):
        expected = expect_end(self.end, self.trial)
        values = restore(record, expected)
        found = differences(record, values, expected, None, self.prior)
        for d in found:
            if d.check == "boundary" and self.prior:
                self.diff(self.prior.trial, self.prior, d)
            else:
                self.diff(self.trial, None, d)
        self.classes |= {d.cls for d in found}
        good = not found and record.present == expected.present
        self.boundary_last = "ok" if good else "bad"
        self.complete = good
        self.stopped = None if good else "violation"
        self.list_boot()

    def list_boot(self):
        trials = self.trial if self.stopped and self.boundary_last == "none" else self.trial - 1
        verdict = "FAIL" if self.classes else "PASS" if self.complete else "UNQUALIFIED"
        self.lines.append(f"TQ BOOT boot=1 trials={trials} boundary_last={self.boundary_last} verdict={verdict}")


RUN = re.compile(
    r"TQ RUN run=bar2-keep(-fake|-pilot)? boot=1 seed=([0-9a-f]{16}) commit=([0-9a-f]{40}) client=[0-9a-f]{64} "
    r"image=[0-9a-f]{64} note=[0-9a-f]{64} kernel=\S+ page=\d+ units=(\d{1,4}) controls=(\d{1,4})")


def same(line, want):
    """A line of the log against the computed one. Only the reason of an unexplained stop is free."""
    if want.endswith("why=unexplained text=*"):
        return line.startswith(want[:-1]) and len(line) > len(want) - 1
    return line == want


def judge(text, data):
    """The TQ RESULT line, its exit status and the reasons against a pass."""
    reasons, boot, kind = [], None, None
    lines = text.splitlines()
    try:
        head = RUN.fullmatch(lines[0]) if lines else None
        if not head:
            raise Malformed("boot.txt does not begin with one TQ RUN line")
        kind, shape = head[1] or "", (int(head[4]), int(head[5]))
        if kind:
            reasons.append(f"a {kind[1:]} run never counts")
        if not all(1 <= n <= 2000 for n in shape):
            raise Malformed("impossible size")
        if shape != FULL:
            reasons.append(f"size {shape[0]}/{shape[1]} instead of {FULL[0]}/{FULL[1]}")
        boot = Boot(int(head[2], 16), shape)
        for record in records(data):
            boot.feed(record)
        if not boot.complete and not boot.stopped:
            reasons.append("the boot has no end")
        if len(lines) - 1 != len(boot.lines) or not all(map(same, lines[1:], boot.lines)):
            at = next((i for i, pair in enumerate(zip(lines[1:], boot.lines)) if not same(*pair)),
                      min(len(lines) - 1, len(boot.lines)))
            reasons.append(f"line {at + 2} of boot.txt differs from the records")
    except Malformed as error:
        reasons.append(str(error))
    classes = set(boot.classes) if boot else set()
    if boot:
        reasons += boot.problems[:5]
        if boot.stopped:
            reasons.append(f"stopped at trial {boot.trial - 1}: {boot.stopped}")
        if boot.stopped == "control":
            reasons.append("a control did not show the difference it makes: the detector or the harness is broken")
    # A violation that only the text reports counts as well.
    for line in lines:
        if "TQ DIFF" in line:
            told = re.search(r"class=([BXU])\b", line)
            classes.add(told[1] if told else "U")
        elif "why=violation" in line or "verdict=FAIL" in line and "TQ BOOT" in line:
            classes.add("U") if not classes else None
    failed = bool(classes)
    if boot and boot.stopped == "unexplained" or "why=unexplained" in text:
        classes.add("U")
    controls = boot is not None and boot.controls_passed == 2 * len(LINES)
    cells = 0
    if boot:
        cells = sum(cell.valid == planned * boot.shape[0] and not cell.viol and not cell.unexpl
                    for cell, planned in zip(boot.cells, PLANNED))
    complete = boot is not None and boot.complete and controls and cells == 2
    if not complete and not reasons:
        reasons.append("something is missing")
    verdict = "FAIL" if failed else "PASS" if complete and not reasons else "UNQUALIFIED"
    result = (f"TQ RESULT run={SUBSET}{kind or ''} boots={int(complete)}/1 cells={cells}/2 "
              f"controls={'ok' if controls else 'incomplete'} class={max(classes, key=WORST.get, default='none')} "
              f"verdict={verdict} not_implemented={NOT_IMPLEMENTED}")
    return result, {"PASS": 0, "FAIL": 1, "UNQUALIFIED": 2}[verdict], reasons


def main(argv):
    if len(argv) != 2:
        print("usage: verify.py bar2-keep DIR", file=sys.stderr)
        return 2
    if argv[0] != SUBSET:
        print(f"TQ RESULT run={argv[0]} verdict=UNQUALIFIED text=not_implemented")
        return 2
    directory = Path(argv[1])
    try:
        text = (directory / "boot.txt").read_text(errors="replace")
        data = (directory / "records.bin").read_bytes()
    except OSError as error:
        print(f"TQ RESULT run={SUBSET} verdict=UNQUALIFIED text=unreadable")
        print(error, file=sys.stderr)
        return 2
    result, status, reasons = judge(text, data)
    for reason in reasons:
        print(f"reason: {reason}", file=sys.stderr)
    if status == 1:
        print("A wrong value: stop, do not freeze the layout.", file=sys.stderr)
    print(result)
    return status


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
