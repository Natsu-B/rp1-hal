#!/usr/bin/env python3
"""Judge one boot of a release-window image (README.md).

usage: verify.py {fast,slow} UART0 --commit HEX

UART0 is the boot's UART0 capture (one boot per file, README "Bench and preflight"). HEX is the
full 40-digit commit the image was built from; the image's embedded commit must equal it.

Records. Every line holding `RWIN_` must be one record: `RWIN_<KIND>` and `key=value` fields,
each field once, exactly the fields of its kind (RECORDS), each value of its type (decimal
unsigned, 0/1, a word, 8-digit hex). Anything else makes the image INVALID. Order:

    RWIN_BOOT, RWIN_CONFIG, the preflight row, the scheduled rows in id order, RWIN_END or
    RWIN_ABORT (last; an abort names the row it stopped in).

A row is `RWIN_ROW`, then either `RWIN_REFUSED` (NOT_RUN: refused before any output-changing
call), or `RWIN_DEADLINE` and `RWIN_CLEANUP` (abandoned: a proc0 deadline or a step that did not
happen, UNDECIDED), or its evidence (RWIN_S stamps, RWIN_ARMS, RWIN_ACTIONS, RWIN_READBACK,
RWIN_OWNER, RWIN_FINAL, RWIN_END_CAPTURE, RWIN_CAP chunks of both streams, RWIN_CLEANUP), then
`RWIN_ROW_END`. Stamps: `RWIN_S row i name ta cvr tb` with TIMER µs (64
bit), proc1's SysTick CVR; names are the brackets of STAMPS (<name>_lo, <name>_hi, in that
order and once each) or `cp` (checkpoints).

Arithmetic (README "Time bases", "Interval rules"): cycles of clk_sys; PIO time 0 = the start
gate's clear, the common start, inside the start stamps. Stamp admitted when tb - ta <= 2.
Link: elapsed = cvr_a - cvr_b + k * 10**6, k >= 0 the unique integer with elapsed in
[195 * max(0, ta_b - tb_a - 1), 205 * (tb_b - ta_a + 1)]; links over 20 ms are not admitted.
Row ratio rho = cycles / TIMER span, the span widened by the guards, within [199, 201]. µs
criteria convert cycles with rho (outward). CPU bracket [lo, hi] -> PIO
[lo - start_hi, hi - start_lo]. Input -> pad: subtract d in [1, 23]. Period: 4R in
[p_lo - 2, p_hi + 2]. Width `matches` E: input width interval within [E - 34, E + 34].
"""
import argparse
from fractions import Fraction
import math
import re
import sys
from pathlib import Path

N0 = 0x000F_FFFF
TAG_LOW, TAG_HIGH, SENTINEL, POISON = 0xFFF0_0000, 0xFFFF_FFFF, 0xFFFF_FFFE, 0x8000_0001
HB = 2 * N0 + 6  # heartbeat interval, cycles
PERIOD = 10**6  # SysTick reload period, cycles
RVR, CSR_BITS, TICK_CYCLES = 999_999, 0b111, 50
GUARD_US, LINK_US = 2, 20_000
RHO_LINK, RHO_ROW = (195, 205), (199, 201)
D_MIN, D_MAX = 1, 23  # pad -> synchronized input, cycles
WIDTH_TOL, PERIOD_TOL = 34, 2
TAIL_US, FINAL_US, CAP_US, FILL_US = 25_000, 10_000, 2_000_000, 1_000
FIRST_SAMPLE = 4  # PIO cycle of the first record's sample after the gate's clear
GATE_PROVED = 3  # RWIN_END_CAPTURE gate: 1 both SMs held at the entry, 2 both released past it
PUSH_AFTER = {"edge": 2, "beat": 3}  # cycles from a record's sample to its PUSH
RECORD_PCS = {6, 7, 10, 11, 14, 15, 19, 20}  # local PCs: a record assembled or being pushed
ARM_MAX = 1 << 28

# Program L at offset 0 (README "Program L"); jump targets are relocated by the offset.
PROGRAM = [0x2054, 0x80A0, 0xA047, 0x00CD, 0x00CA, 0x0044, 0xA0CA, 0x8020, 0xA022, 0x0004, 0x4020,
           0x8020, 0xA022, 0x00D2, 0x4020, 0x8020, 0xA022, 0x0004, 0x004D, 0xA0CB, 0x8020, 0xA022, 0x000D]

IMAGES = {
    "fast": dict(R=2503, stale=1502, check=751, settle_us=101, K=8, H=8, K2=16,
                 release=60, control=10, every=7, band_hi_us=101 + 25, phase_coverage=False),
    "slow": dict(R=185003, stale=111002, check=55501, settle_us=7401, K=4, H=3, K2=4,
                 release=40, control=5, every=9, band_hi_us=7401 + 740, phase_coverage=True),
}
E_WORDS = (560, 256)
STEP2 = 400  # control step 2: 100 ticks
CONTROL_STEPS = (8, 16, 16, 16, 4, 4)  # periods of steps 1..6

STAMPS = {
    "preflight": ("start", "stop"),
    "release": ("start", "stale", "ref", "idle", "prep", "armed", "check", "cleanup", "stop"),
    "control": ("start", "stale", "ref", "idle", "prep", "armed", "s1", "s2", "s3", "s4", "s5",
                "s6", "cleanup", "stop"),
    "final": ("fstart", "start", "fend", "stop"),
}

U, B, W, H8, HEXS, LIST = "u", "b", "w", "h8", "hexs", "list"
RECORDS = {
    "RWIN_BOOT": dict(image=W, commit=W),
    "RWIN_CONFIG": dict(R=U, stale=U, check=U, settle_us=U, k=U, h=U, k2=U, n0=H8, e0=U, e1=U,
                        offset=U, program=LIST, rows=U, tick_cycles=U, tick_ctrl=U, rvr=U, csr=U),
    "RWIN_ROW": dict(row=U, kind=W),
    "RWIN_REFUSED": dict(row=U, reason=W),
    "RWIN_S": dict(row=U, i=U, name=W, ta=U, cvr=U, tb=U),
    "RWIN_ARMS": dict(row=U, ref=U, rel=U),
    "RWIN_ACTIONS": dict(row=U, stale=W, check=W, steps=LIST),
    "RWIN_READBACK": dict(row=U, duty=U, en=B, mode=U, range=U, upd_clear=B),
    "RWIN_OWNER": dict(row=U, pwm_writes=U, svc_request=U, prep_arm=U, svc_idle=U,
                       idle_phase=W, duty0=B, svc_prep=U, svc_armed=U, prep_phase=W, armed_arm=U,
                       poll_ok=B, cfg_changes=U),
    "RWIN_PREFLIGHT": dict(row=U, force=B, input22=B, input23=B, low=B, cfg_changes=U, ok=B),
    "RWIN_FINAL": dict(row=U, start_state=W, end_state=W, start_safe=B, end_safe=B, inflight=B,
                       ack=B, forced=B, cfg_changes=U),
    "RWIN_END_CAPTURE": dict(row=U, pc0=U, pc1=U, fdebug=H8, done0=B, done1=B, fill0_us=U,
                             fill1_us=U, gate=U, reclaim0=W, reclaim1=W),
    "RWIN_CAP": dict(row=U, sm=U, at=U, words=HEXS),
    "RWIN_CLEANUP": dict(row=U, words_safe=B, low=B, blocked=B, confirmed=B, fallback=B),
    "RWIN_DEADLINE": dict(row=U, phase=W),
    "RWIN_ROW_END": dict(row=U),
    "RWIN_END": dict(rows=U, log_errors=U),
    "RWIN_ABORT": dict(row=U, reason=W),
}
STATES = {"off", "idle", "preparing", "armed", "exhausted", "blocked"}
ROW_RECORDS = {
    "preflight": ("RWIN_PREFLIGHT", "RWIN_END_CAPTURE"),
    "release": ("RWIN_ARMS", "RWIN_ACTIONS", "RWIN_READBACK", "RWIN_OWNER", "RWIN_END_CAPTURE",
                "RWIN_CLEANUP"),
    "final": ("RWIN_FINAL", "RWIN_END_CAPTURE"),
}
ROW_RECORDS["control"] = ROW_RECORDS["release"]
# The firmware's refusal reasons (an offer that never came) and abandonment phases (a proc0
# deadline, or an error exit that left an open row).
REFUSALS = {"no_offer", "exhausted"}
EXITS = {"sms", "fifo", "n0", "dma_start", "sync_start", "fill_tx", "fill_start"}
PHASES = {"deadline", "armed_ref", "prepare", "armed", "exhausted", "no_offer", "latched"} | EXITS
ABORTS = EXITS | {"preflight", "final", "cleanup", "reclaim"}
SETUP = {"pwm", "safety", "pio", "install", "sm0", "sm1", "dma", "lease"}
RANK = {"FAIL": 0, "INVALID": 1, "NOT_RUN": 2, "UNDECIDED": 3, "PASS": 4}


class Invalid(Exception):
    """Grammar, domain or an impossible chronology."""


class Unproved(Exception):
    """Evidence needed for a timed verdict is missing (UNDECIDED)."""


def relocated(offset):
    out = []
    for w in PROGRAM:
        if w >> 13 == 0:  # JMP: the low 5 bits are the address
            w = (w & ~0x1F) | ((w & 0x1F) + offset)
        out.append(w)
    return out


def schedule(image):
    """Row kinds by id: 0 preflight, 1.. release/control (control every `every`th), final."""
    cfg = IMAGES[image]
    n = cfg["release"] + cfg["control"]
    kinds = ["control" if i % cfg["every"] == 0 else "release" for i in range(1, n + 1)]
    assert kinds.count("control") == cfg["control"]
    return ["preflight"] + kinds + ["final"]


# ---- program L --------------------------------------------------------------------------------


def decode(words, n0=N0):
    """One stream's row words -> (edges, t_last, last_push). Edges are (kind, lo, hi): the
    change at the synchronized input lies in (lo, hi]. t_last is the last record's sample and
    last_push the cycle of its PUSH. Raises Invalid on a grammar violation."""
    tag_low = (~n0) & 0xFFFF_FFFF
    if not words or words[0] != tag_low:
        raise Invalid("first record is not the low heartbeat")
    high, seg, base, prev = False, FIRST_SAMPLE, 0, FIRST_SAMPLE - 1
    edges, t_last, push = [], None, None
    for w in words:
        if not 0 <= w <= 0xFFFF_FFFF:
            raise Invalid("record outside 32 bits")
        if w in (tag_low, TAG_HIGH):
            if (w == TAG_HIGH) != high:
                raise Invalid("heartbeat tag contradicts the level")
            s = seg + 2 * base
            seg, base, prev, t_last, push = s + 6, n0, s, s, s + PUSH_AFTER["beat"]
            continue
        if w > base:
            raise Invalid(f"record {w:#x} above the segment base")
        k = base - w
        s = seg + 2 * k
        lo = s - 2 if k > 0 else prev
        edges.append(("fall" if high else "rise", lo, s))
        high = not high
        seg, base, prev, t_last = s + (4 if high else 5), n0, s, s
        push = s + PUSH_AFTER["edge"]
    return edges, t_last, push


def split_stream(words):
    """(row words, has_sentinel). Poison or a non-sentinel after the sentinel is INVALID."""
    if POISON in words:
        raise Invalid("poison word in the lease (an unwritten element)")
    if SENTINEL not in words:
        return list(words), False
    i = words.index(SENTINEL)
    if any(w != SENTINEL for w in words[i:]):
        raise Invalid("a non-sentinel word after the sentinel")
    return list(words[:i]), True


def highs_of(edges, span):
    """Highs on the input: (r_lo, r_hi, f_lo, f_hi), closed change intervals. An unclosed high
    has f_lo = the last trusted sample (it was still high there) and f_hi = None (+inf)."""
    out, rise = [], None
    for kind, lo, hi in edges:
        if kind == "rise":
            rise = (lo + 1, hi)
        else:
            out.append((rise[0], rise[1], lo + 1, hi))
            rise = None
    if rise is not None:
        out.append((rise[0], rise[1], span[1] if span else rise[1], None))
    return out


def pad_r(h):
    return (h[0] - D_MAX, h[1] - D_MIN)


def pad_f(h):
    """Pad fall interval; +inf upper end for an unclosed high."""
    return (h[2] - D_MAX, math.inf if h[3] is None else h[3] - D_MIN)


def pad_cover(span):
    """Pad instants whose level the valid input span [lo, hi] shows."""
    return (span[0] - D_MIN, span[1] - D_MAX)


# ---- time -------------------------------------------------------------------------------------


def stamps_possible(stamps, reload=True):
    """Invalid unless the TIMER reads run forwards, within and across stamps, and (with
    `reload`) every CVR lies inside the reload range: chain()'s Invalid checks, for a row whose
    times are not chained. chain() keeps its own order, where a guard or link left unproved
    first is UNDECIDED."""
    for name, ta, cvr, tb in stamps:
        if reload and not 0 <= cvr < PERIOD:
            raise Invalid(f"stamp {name}: CVR {cvr} outside the reload range")
        if tb < ta:
            raise Invalid(f"stamp {name}: TIMER runs backwards")
    for (na, _, _, tb_a), (nb, ta_b, _, _) in zip(stamps, stamps[1:]):
        if ta_b < tb_a:
            raise Invalid(f"stamps {na} -> {nb}: TIMER out of order")


def chain(stamps):
    """Chain times (cycles from the first stamp's CVR read) and the row's ratio interval for
    [(name, ta, cvr, tb)]."""
    for name, ta, cvr, tb in stamps:
        if not 0 <= cvr < PERIOD:
            raise Invalid(f"stamp {name}: CVR {cvr} outside the reload range")
        if tb < ta:
            raise Invalid(f"stamp {name}: TIMER runs backwards")
        if tb - ta > GUARD_US:
            raise Unproved(f"stamp {name}: guard span {tb - ta} µs")
    times = [0]
    for (na, ta_a, cvr_a, tb_a), (nb, ta_b, cvr_b, tb_b) in zip(stamps, stamps[1:]):
        if ta_b < tb_a:
            raise Invalid(f"stamps {na} -> {nb}: TIMER out of order")
        if tb_b - ta_a > LINK_US:
            raise Unproved(f"link {na} -> {nb}: {tb_b - ta_a} µs without a checkpoint")
        lo = RHO_LINK[0] * max(0, ta_b - tb_a - 1)
        hi = RHO_LINK[1] * (tb_b - ta_a + 1)
        base = cvr_a - cvr_b
        ks = range(max(0, -((base - lo) // PERIOD)), (hi - base) // PERIOD + 1)
        if len(ks) != 1:
            raise Unproved(f"link {na} -> {nb}: {len(ks)} admissible reload counts")
        times.append(times[-1] + base + ks[0] * PERIOD)
    span_lo, span_hi = stamps[-1][1] - stamps[0][3] - 1, stamps[-1][3] - stamps[0][1] + 1
    if span_lo < 1000:
        raise Unproved("row shorter than 1 ms of TIMER")
    rho = (Fraction(times[-1], span_hi), Fraction(times[-1], span_lo))
    if not (RHO_ROW[0] <= rho[0] and rho[1] <= RHO_ROW[1]):
        raise Invalid(f"clock ratio {float(rho[0]):.3f}..{float(rho[1]):.3f} cycles/µs")
    return times, rho


class Clock:
    """Named CPU brackets of one row, in chain cycles and mapped to PIO time."""

    def __init__(self, stamps, kind):
        times, self.rho = chain(stamps)
        self.at = {}
        for (name, *_), t in zip(stamps, times):
            if name != "cp":
                self.at[name] = t
        self.s_lo, self.s_hi = self.at["start_lo"], self.at["start_hi"]
        self.start_width = self.s_hi - self.s_lo

    def pio(self, name):
        """PIO interval of the instant `name` (a bracket end)."""
        t = self.at[name]
        return (t - self.s_hi, t - self.s_lo)

    def cycles_at_least(self, us):
        """Cycles that prove at least `us` µs elapsed (at the row's highest ratio)."""
        return math.ceil(us * self.rho[1])

    def cycles_at_most(self, us):
        return math.floor(us * self.rho[0])

    def us(self, lo, hi):
        """µs interval of a cycle interval, outward for either sign."""
        lo_us = min(Fraction(lo) / self.rho[0], Fraction(lo) / self.rho[1])
        hi_us = max(Fraction(hi) / self.rho[0], Fraction(hi) / self.rho[1])
        return (lo_us, hi_us)


# ---- interval predicates ----------------------------------------------------------------------


def absence(highs, a, b, span, skip=()):
    """B8 on pad intervals: no high in the window from start interval a to end interval b.
    highs from a trusted stream; span its valid input span (None: untrusted, never FAIL)."""
    if span is None:
        return "UNDECIDED", "capture not trusted"
    a_lo, a_hi = a
    b_lo, b_hi = b
    possible = False
    for h in highs:
        if any(h is s for s in skip):
            continue
        r_lo, r_hi = pad_r(h)
        f_lo, f_hi = pad_f(h)
        if a_hi < b_lo and r_hi < b_lo and f_lo > a_hi:
            return "FAIL", f"high rise [{r_lo},{r_hi}] fall [{f_lo},{f_hi}] in the window"
        if r_lo < b_hi and f_hi > a_lo:
            possible = True
    if a_hi >= b_lo:
        return "UNDECIDED", "empty or zero-width window"
    if possible:
        return "UNDECIDED", "possible overlap"
    cover = pad_cover(span)
    if not (cover[0] <= a_lo and b_hi <= cover[1]):
        return "UNDECIDED", "capture does not cover the window"
    return "PASS", ""


def high_over(highs, a, b, span):
    """The stream is proved high over the whole pad window [a, b]: one high that rose
    definitely before a and falls definitely after b, inside valid coverage."""
    if span is None:
        return False
    cover = pad_cover(span)
    if not (cover[0] <= a):
        return False
    for h in highs:
        if pad_r(h)[1] < a and pad_f(h)[0] > b:
            return h[3] is not None or pad_cover(span)[1] >= b
    return False


def at_least(interval, bound):
    lo, hi = interval
    return "PASS" if lo >= bound else "FAIL" if hi < bound else "UNDECIDED"


def consistent(r1, r2, period):
    """B2 for the input rise intervals r1 -> r2."""
    return r2[0] - r1[1] - PERIOD_TOL <= period <= r2[1] - r1[0] + PERIOD_TOL


def width_class(h, expected):
    if h[3] is None:
        return "unclosed"
    w_lo, w_hi = h[2] - h[1], h[3] - h[0]
    if expected - WIDTH_TOL <= w_lo and w_hi <= expected + WIDTH_TOL:
        return "matches"
    if w_hi < expected - WIDTH_TOL or w_lo > expected + WIDTH_TOL:
        return "differs"
    return "unresolved"


# ---- records ----------------------------------------------------------------------------------

LINE = re.compile(r"(RWIN_[A-Z_]+)((?: [A-Za-z0-9_]+=[^ ]*)*)$")
DOMAIN = {
    U: re.compile(r"0|[1-9][0-9]{0,19}"), B: re.compile(r"[01]"),
    W: re.compile(r"[a-z0-9_.]{1,40}"), H8: re.compile(r"[0-9a-f]{8}"),
    HEXS: re.compile(r"[0-9a-f]{8}(?:,[0-9a-f]{8}){0,31}"), LIST: re.compile(r"[0-9a-z_]+(?:,[0-9a-z_]+)*"),
}


def parse(text):
    """[(kind, fields)] for every line that holds `RWIN_`; Invalid on a malformed one."""
    out = []
    lines = text.split("\n")
    for raw in lines[:-1]:
        i = raw.find("RWIN_")
        if i < 0:
            continue
        m = LINE.fullmatch(raw[i:].rstrip("\r"))
        if not m or m.group(1) not in RECORDS:
            raise Invalid(f"malformed record: {raw[i:i + 60]!r}")
        kind, spec = m.group(1), RECORDS[m.group(1)]
        pairs = re.findall(r" ([A-Za-z0-9_]+)=([^ ]*)", m.group(2))
        keys = [k for k, _ in pairs]
        if len(set(keys)) != len(keys) or set(keys) != set(spec):
            raise Invalid(f"{kind}: fields {keys}")
        f = {}
        for k, v in pairs:
            if not DOMAIN[spec[k]].fullmatch(v):
                raise Invalid(f"{kind}: {k}={v!r} outside its domain")
            if spec[k] == U:
                v = int(v)
            elif spec[k] == B:
                v = v == "1"
            elif spec[k] == H8:
                v = int(v, 16)
            elif spec[k] == HEXS:
                v = [int(x, 16) for x in v.split(",")]
            elif spec[k] == LIST:
                v = v.split(",")
            f[k] = v
        out.append((kind, f))
    if "RWIN_" in lines[-1]:
        raise Invalid("a record without its line end")
    return out


def check_config(f, image):
    cfg = IMAGES[image]
    want = dict(R=cfg["R"], stale=cfg["stale"], check=cfg["check"], settle_us=cfg["settle_us"],
                k=cfg["K"], h=cfg["H"], k2=cfg["K2"], n0=N0, e0=E_WORDS[0], e1=E_WORDS[1],
                rows=len(schedule(image)), tick_cycles=TICK_CYCLES, rvr=RVR)
    for k, v in want.items():
        if f[k] != v:
            raise Invalid(f"config {k}={f[k]} (want {v})")
    if f["csr"] & CSR_BITS != CSR_BITS or f["tick_ctrl"] & 3 != 3:
        raise Invalid("config: SysTick or TIMER tick not running as admitted")
    if not 0 <= f["offset"] <= 32 - len(PROGRAM):
        raise Invalid("config: program offset")
    if [int(w, 16) if re.fullmatch(r"[0-9a-f]{4}", w) else -1 for w in f["program"]] \
            != relocated(f["offset"]):
        raise Invalid("config: program words")


def group(recs, image, commit):
    """(rows, terminal, setup): the header and row envelope, Invalid if malformed."""
    if [k for k, _ in recs[:2]] == ["RWIN_BOOT", "RWIN_ABORT"] and len(recs) == 2 \
            and recs[1][1]["row"] == 0 and recs[1][1]["reason"] in SETUP:
        boot = recs[0][1]
        if boot["image"] != image or not re.fullmatch(r"[0-9a-f]{40}", boot["commit"]) \
                or boot["commit"] != commit:
            raise Invalid("setup abort from another image or commit")
        return [], recs[1], True
    if [k for k, _ in recs[:2]] != ["RWIN_BOOT", "RWIN_CONFIG"]:
        raise Invalid("no boot and config records first")
    boot = recs[0][1]
    if boot["image"] != image:
        raise Invalid(f"image {boot['image']}")
    if not re.fullmatch(r"[0-9a-f]{40}", boot["commit"]) or boot["commit"] != commit:
        raise Invalid(f"commit {boot['commit']} is not {commit}")
    if sum(1 for k, _ in recs if k == "RWIN_BOOT") != 1:
        raise Invalid("more than one boot")
    check_config(recs[1][1], image)
    rows = []
    terminal = rows_into(recs[2:], recs[1][1], rows)
    return rows, terminal, False


def rows_into(recs, config, rows):
    cur, terminal = None, None
    for kind, f in recs:
        if terminal is not None:
            raise Invalid("records after the terminal line")
        if kind in ("RWIN_END", "RWIN_ABORT"):
            if cur is not None:
                raise Invalid("terminal line inside a row")
            if kind == "RWIN_ABORT" and f["reason"] not in ABORTS:
                raise Invalid(f"abort reason {f['reason']}")
            if kind == "RWIN_END" and f["log_errors"]:
                raise Invalid(f"{f['log_errors']} record writes failed or were dropped")
            terminal = (kind, f)
            continue
        if kind == "RWIN_ROW":
            if cur is not None:
                raise Invalid("row without RWIN_ROW_END")
            cur = dict(id=f["row"], kind=f["kind"], recs={}, stamps=[], caps={0: [], 1: []},
                       refused=None, deadline=None, offset=config["offset"], config=config,
                       ended=False)
            continue
        if cur is None or f.get("row") != cur["id"]:
            raise Invalid(f"{kind} outside its row")
        if kind == "RWIN_ROW_END":
            cur["ended"] = True
            rows.append(cur)
            cur = None
        elif kind == "RWIN_S":
            if f["i"] != len(cur["stamps"]):
                raise Invalid("stamp index out of order")
            cur["stamps"].append((f["name"], f["ta"], f["cvr"], f["tb"]))
        elif kind == "RWIN_CAP":
            if f["sm"] not in (0, 1) or f["at"] != len(cur["caps"][f["sm"]]):
                raise Invalid("capture chunk out of order")
            cur["caps"][f["sm"]] += f["words"]
        elif kind == "RWIN_REFUSED":
            if cur["refused"] is not None or cur["kind"] not in ("release", "control") \
                    or f["reason"] not in REFUSALS:
                raise Invalid(f"refusal {f['reason']} in a {cur['kind']} row")
            cur["refused"] = f["reason"]
        elif kind == "RWIN_DEADLINE":
            if cur["deadline"] is not None or f["phase"] not in PHASES:
                raise Invalid(f"deadline phase {f['phase']}")
            cur["deadline"] = f["phase"]
        elif kind in cur["recs"]:
            raise Invalid(f"{kind} twice in row {cur['id']}")
        elif kind == "RWIN_CLEANUP" and (
                f["confirmed"] != (f["words_safe"] and f["low"] and f["blocked"])
                or f["fallback"] == f["confirmed"]):
            raise Invalid("cleanup confirmed= disagrees with its parts or its fallback trip")
        elif kind == "RWIN_ARMS" and not (f["ref"] and f["rel"]):
            raise Invalid("arm id 0")
        elif kind == "RWIN_ACTIONS" and not (
                (cur["kind"] == "release" and f["check"] != "none" and f["steps"] == ["none"])
                or (cur["kind"] == "control" and f["check"] == "none" and len(f["steps"]) == 6
                    and set(f["steps"]) <= {"ok", "err"})):
            raise Invalid(f"actions of a {cur['kind']} row")
        else:
            cur["recs"][kind] = f
    if cur is not None:
        raise Invalid("last row not closed")
    if terminal is None:
        raise Invalid("no terminal line")
    return terminal


# ---- one row ----------------------------------------------------------------------------------


class Row:
    def __init__(self, row, image):
        self.row, self.cfg, self.image, self.kind = row, IMAGES[image], image, row["kind"]
        self.checks, self.integrity, self.cause = {}, "valid", []
        self.counts, self.measured, self.qualified = False, {}, False
        self.unconfirmed = self.lost = False

    def put(self, name, result, detail=""):
        self.checks[name] = (result, detail)

    def result(self):
        if self.integrity != "valid":
            return "INVALID"
        results = [r for r, _ in self.checks.values()]
        if "FAIL" in results:
            return "FAIL"
        if self.row["refused"] is not None:
            return "NOT_RUN"
        if "UNDECIDED" in results or not results:
            return "UNDECIDED"
        return "PASS"


def shape(row):
    """Raise Invalid unless the row has exactly its records, stamps and captures."""
    kind = row["kind"]
    if row["refused"] is not None:
        if row["recs"] or row["stamps"] or any(row["caps"].values()) or row["deadline"]:
            raise Invalid("a refused row with evidence")
        return
    if row["deadline"] is not None:
        if set(row["recs"]) != {"RWIN_CLEANUP"} or row["stamps"] or any(row["caps"].values()):
            raise Invalid("an abandoned row prints only its cleanup")
        return
    if set(row["recs"]) != set(ROW_RECORDS[kind]):
        raise Invalid(f"records {sorted(row['recs'])}")
    names = [s[0] for s in row["stamps"] if s[0] != "cp"]
    want = [n + side for n in STAMPS[kind] for side in ("_lo", "_hi")]
    if names != want:
        raise Invalid(f"stamps {names}")
    end = row["recs"]["RWIN_END_CAPTURE"]
    for sm in (0, 1):
        # The producer prints a stream's words only when its transfer returned the claims.
        want = E_WORDS[sm] if end[f"reclaim{sm}"] == "ok" else 0
        if len(row["caps"][sm]) != want:
            raise Invalid(f"stream {sm}: {len(row['caps'][sm])} words")


def quiet(words):
    """The firmware's quiet stream (owner.rs `quiet`): low heartbeats, then only sentinels."""
    i = next((n for n, w in enumerate(words) if w != TAG_LOW), len(words))
    return i > 0 and i < len(words) and all(w == SENTINEL for w in words[i:])


def preflight_failures(row):
    """The preflight conditions the firmware checks that the records show failed: its own
    flags, the admitted configuration, the recorder cycle and both streams' quiet sequence."""
    pre, end = row["recs"]["RWIN_PREFLIGHT"], row["recs"]["RWIN_END_CAPTURE"]
    out = [k for k in ("force", "input22", "input23", "low") if not pre[k]]
    if pre["cfg_changes"]:
        out.append("cfg_changes")
    if row["config"]["csr"] != CSR_BITS:
        # The host admits any CSR with these bits set; the firmware's preflight wants exactly 7.
        out.append("csr")
    if end["fdebug"] & 3:
        out.append("stall")
    for sm in (0, 1):
        if not end[f"done{sm}"]:
            out.append(f"fill{sm}")
        if end[f"reclaim{sm}"] != "ok":
            out.append(f"reclaim{sm}")
        elif not quiet(row["caps"][sm]):
            out.append(f"stream{sm}")
    return out


def end_capture_possible(row, sm):
    """Invalid unless stream sm's END_CAPTURE fields can come from the producer."""
    end = row["recs"]["RWIN_END_CAPTURE"]
    if not end[f"done{sm}"] and end[f"fill{sm}_us"]:
        raise Invalid(f"stream {sm}: a fill time without its completion")
    if end[f"fill{sm}_us"] >= FILL_US:
        raise Invalid(f"stream {sm}: fill time {end[f'fill{sm}_us']} us is not below the bound")
    if not 0 <= end[f"pc{sm}"] - row["offset"] < len(PROGRAM):
        raise Invalid(f"stream {sm}: PC {end[f'pc{sm}']} outside program L")


def capture(j, clock, t_need):
    """Decode both streams. {sm: (edges, span)}; span None = not trusted."""
    row, out = j.row, {}
    end = row["recs"]["RWIN_END_CAPTURE"]
    offset = row["offset"]
    stop_hi = clock.pio("stop_hi")[1]
    cap = clock.cycles_at_most(CAP_US)
    clean = row["recs"].get("RWIN_CLEANUP")
    unconfirmed = clean is not None and not clean["confirmed"]
    for sm in (0, 1):
        end_capture_possible(row, sm)
        if unconfirmed and end[f"done{sm}"]:
            raise Invalid(f"stream {sm}: a fill after an unconfirmed cleanup")
        if unconfirmed or end[f"reclaim{sm}"] != "ok":
            # No fill (unconfirmed cleanup) or no claims back: the words, if printed, are not
            # judged at all (an unwritten tail is expected there, not poison).
            why = ("cleanup not confirmed: no fill, no low tail" if unconfirmed
                   else f"reclaim {end[f'reclaim{sm}']}: no words")
            j.cause.append(f"sm{sm}: {why}")
            j.put(f"capture{sm}", "UNDECIDED", why)
            out[sm] = ([], None)
            continue
        words, sentinel = split_stream(row["caps"][sm])
        edges, t_last, push = decode(words)
        pc = end[f"pc{sm}"] - offset
        if push > stop_hi:
            raise Invalid(f"stream {sm}: last PUSH after the stop")
        span, why = (FIRST_SAMPLE, t_last), ""
        if end["gate"] != GATE_PROVED:
            # Without the gate the start bracket does not bound the common start.
            span, why = None, f"start gate {end['gate']} not proved"
        elif end["fdebug"] >> sm & 1 or pc in RECORD_PCS:
            span, why = None, "stall or record PC at the stop"
        elif not end[f"done{sm}"]:
            span, why = None, "fill completion not observed in time"
        elif clock.pio("stop_hi")[1] - t_last >= HB:
            # A sound detector of one lost word, but it cannot tell a heartbeat due inside the
            # stop bracket (not yet pushed when the SM stopped) from one lost in the tail.
            span, why = None, ("cannot exclude a dropped word: the next heartbeat was due "
                               "inside the stop bracket")
        elif not sentinel:
            why = "overlength: no sentinel"
        elif t_last < t_need:
            why = "no timed end sample"
        elif clock.pio("stop_hi")[1] > cap:
            why = "row longer than the capture budget"
        if why:
            j.cause.append(f"sm{sm}: {why}")
            # A coverage loss never passes; a trusted prefix can still carry a FAIL.
            j.put(f"capture{sm}", "UNDECIDED", why)
        out[sm] = (edges, span)
    return out


def judge_row(row, image):
    j = Row(row, image)
    # Recorded before anything else is judged: the image-level abort rule needs it on every path.
    clean = row["recs"].get("RWIN_CLEANUP")
    end = row["recs"].get("RWIN_END_CAPTURE")
    j.unconfirmed = clean is not None and not clean["confirmed"]
    j.lost = end is not None and (end["reclaim0"] != "ok" or end["reclaim1"] != "ok")
    if row["refused"] is not None:
        try:
            shape(row)
        except Invalid as e:
            j.integrity = "INVALID"
            j.cause.append(str(e))
        return j
    if row["deadline"] is not None:
        try:
            shape(row)
        except Invalid as e:
            raise_invalid(j, str(e))
            return j
        j.put("deadline", "UNDECIDED", f"row abandoned in {row['deadline']}")
        return j
    try:
        shape(row)
        recs = row["recs"]
        if j.kind == "preflight":
            # Before any stream grammar: an honest refusal need not decode as an accepted
            # stream, and ok=1 is checked against the firmware's own conditions only.
            failed = preflight_failures(row)
            if not recs["RWIN_PREFLIGHT"]["ok"]:
                if not failed:
                    raise Invalid("preflight ok=0 without a failed condition")
                # What no producer can print, refusal or not: impossible stamps and capture
                # fields, and poison in a stream whose transfer completed.
                stamps_possible(row["stamps"], reload=not recs["RWIN_PREFLIGHT"]["cfg_changes"])
                for sm in (0, 1):
                    end_capture_possible(row, sm)
                    if recs["RWIN_END_CAPTURE"][f"reclaim{sm}"] == "ok" and POISON in row["caps"][sm]:
                        raise Invalid(f"stream {sm}: poison word in a completed transfer")
                j.put("preflight", "UNDECIDED", "refused: " + ",".join(failed))
                return j
            if failed:
                raise Invalid("preflight ok=1 contradicts its evidence: " + ",".join(failed))
        clock = Clock(row["stamps"], j.kind)
        for name in STAMPS[j.kind]:
            if clock.at[name + "_hi"] < clock.at[name + "_lo"]:
                raise Invalid(f"bracket {name} reversed")
        if j.kind == "final":
            t_need = clock.cycles_at_least(FINAL_US) + D_MAX + 2
        elif j.kind == "preflight":
            t_need = FIRST_SAMPLE
        else:
            t_need = clock.pio("cleanup_hi")[1] + D_MAX
        tail = clock.at["stop_lo"] - (clock.at["cleanup_hi"] if "cleanup_hi" in clock.at
                                      else clock.at["start_hi"] + clock.cycles_at_least(FINAL_US))
        streams = capture(j, clock, t_need)
    except Invalid as e:
        j.integrity = "INVALID"
        j.cause.append(str(e))
        return j
    except Unproved as e:
        j.put("timing", "UNDECIDED", f"clock: {e}")
        return j
    if tail < clock.cycles_at_least(TAIL_US):
        j.put("tail", "UNDECIDED", "stop less than 25 ms after the last required instant")
    j.measured["start_width"] = clock.start_width
    (e0, span0), (e1, span1) = streams[0], streams[1]
    h0, h1 = highs_of(e0, span0), highs_of(e1, span1)
    if j.kind == "preflight":
        # The firmware cannot see the stop PC or the host's timing bounds: a stream the host
        # does not trust leaves an honest ok=1 unproved, not contradicted.
        trusted = span0 is not None and span1 is not None
        j.put("preflight", "PASS" if trusted else "UNDECIDED",
              "" if trusted else "a stream not trusted")
        return j
    if j.kind == "final":
        return judge_final(j, clock, h0, h1, span0, span1)
    clean = recs["RWIN_CLEANUP"]
    if not clean["confirmed"]:
        j.put("cleanup", "UNDECIDED", "cleanup not confirmed (the campaign must abort here)")
    owner = recs["RWIN_OWNER"]
    if owner["cfg_changes"]:
        j.integrity = "INVALID"
        j.cause.append("SysTick or TIMER configuration changed during the row")
        return j
    stale_proof(j, clock, h0, span0)
    r1(j, clock, h0, span0)
    r2_r3(j, clock, h1, span1)
    fit = j.measured.get("fit")
    if j.kind == "release":
        r4(j, clock, h0, span0, fit)
    else:
        control(j, clock, h0, h1, span0, span1, fit)
    return j


def stale_proof(j, clock, h0, span0):
    cfg, recs = j.cfg, j.row["recs"]
    four_r = 4 * cfg["R"]
    rb, owner, acts, arms = (recs["RWIN_READBACK"], recs["RWIN_OWNER"], recs["RWIN_ACTIONS"],
                             recs["RWIN_ARMS"])
    p = {"P1": acts["stale"] == "ok"}
    p["P4"] = (rb["duty"] == cfg["stale"] and rb["en"] and rb["mode"] == 1
               and rb["range"] == cfg["R"] - 1 and rb["upd_clear"])
    p["P5"] = owner["pwm_writes"] == 0
    p["P6"] = (owner["prep_arm"] == arms["rel"] and owner["armed_arm"] == arms["rel"]
               and arms["rel"] > arms["ref"] and owner["idle_phase"] == "preparing"
               and owner["svc_idle"] == owner["svc_request"] + 1
               and owner["svc_prep"] == owner["svc_idle"] + 1 and owner["duty0"]
               and owner["svc_armed"] >= owner["svc_prep"]
               # The timed IDLE-to-prepared opportunity: at least settle µs between the end
               # of the idle call and the start of the prepared call (outward µs bound).
               and clock.us(clock.at["prep_lo"] - clock.at["idle_hi"], 0)[0] >= cfg["settle_us"]
               and owner["prep_phase"] == "preparing")
    ref_lo = clock.pio("ref_lo")
    trip = None
    if span0 is not None and owner["poll_ok"]:
        trip = next((h for h in h0 if pad_r(h)[1] < ref_lo[0] and pad_f(h)[0] > ref_lo[1]), None)
    p["P2"] = p["P3"] = False
    if trip is not None:
        j.measured["anchor"] = trip
        i = h0.index(trip)
        ref = h0[max(0, i - cfg["K"]):i]
        after = clock.pio("stale_hi")[1] + four_r
        p["P2"] = (len(ref) == cfg["K"] and pad_r(ref[0])[0] > after
                   and all(width_class(h, 4 * cfg["stale"]) == "matches" for h in ref)
                   and all(consistent(a[:2], b[:2], four_r) for a, b in zip(ref + [trip], (ref + [trip])[1:])))
        if p["P2"]:
            j.measured["fit"] = fit(ref, four_r)
        fall = pad_f(trip)
        idle = clock.pio("idle_lo")
        base, _ = absence(h0, fall, idle, span0, skip=(trip,))
        p["P3"] = base == "PASS" and idle[0] - fall[1] >= 2 * four_r
    for name, ok in sorted(p.items()):
        j.put(name, "PASS" if ok else "UNDECIDED", "" if ok else "stale_proof")
    j.qualified = all(p.values())


def fit(ref, four_r):
    """Input-time phase interval [lo, hi] of wraps (rise n at lo + n*4R .. hi + n*4R) from
    the P2 rises, allowing 1 cycle of synchronizer phase per edge."""
    lo, hi = -math.inf, math.inf
    for n, h in enumerate(ref):
        lo, hi = max(lo, h[0] - n * four_r - 1), min(hi, h[1] - n * four_r + 1)
    return (lo, hi) if lo <= hi else None


def r1(j, clock, h0, span0):
    anchor = j.measured.get("anchor")
    end = clock.pio(("check" if j.kind == "release" else "s1") + "_lo")
    if anchor is None:
        j.put("R1", "UNDECIDED", "no reference fall")
        return
    res, why = absence(h0, pad_f(anchor), end, span0, skip=(anchor,))
    a = pad_f(anchor)
    seen = [h for h in h0 if h is not anchor and pad_r(h)[1] > a[0] and pad_r(h)[0] < end[1]]
    stale = 4 * j.cfg["stale"]
    j.measured["r1_classes"] = [
        "stale" if width_class(h, stale) == "matches"
        else "runt" if h[3] is not None and h[3] - h[0] < stale - WIDTH_TOL else "other"
        for h in seen]
    j.put("R1", res, why)


def r2_r3(j, clock, h1, span1):
    """R3: A_ref's EN fall wholly inside the reference trip bracket; EN low, fully captured,
    from that fall to the one associated rise; that rise wholly inside [prep_lo, cleanup_lo];
    high through cleanup_lo and its fall inside the cleanup bracket. R2 on that rise."""
    owner = j.row["recs"]["RWIN_OWNER"]
    arms = j.row["recs"]["RWIN_ARMS"]
    if span1 is None:
        j.put("R3", "UNDECIDED", "EN capture not trusted")
        j.put("R2", "UNDECIDED", "EN capture not trusted")
        return
    ref_lo, ref_hi = clock.pio("ref_lo"), clock.pio("ref_hi")
    prep, clean = clock.pio("prep_lo"), clock.pio("cleanup_lo")
    a_ref = next((h for h in h1 if pad_r(h)[1] < ref_lo[0]), None)
    # Inner bounds: the fall lies inside the trip bracket for every common start in
    # [s_lo, s_hi] (the two stamps move together with it).
    if a_ref is None or not (pad_f(a_ref)[0] >= ref_lo[1] and pad_f(a_ref)[1] <= ref_hi[0]):
        j.put("R3", "UNDECIDED", "stimulus: A_ref's EN fall not inside the reference trip")
        j.put("R2", "UNDECIDED", "no reference")
        return
    later = [h for h in h1 if h is not a_ref]
    cover = pad_cover(span1)
    if not later:
        # A missing rise is a FAIL only for an opportunity the record proves: Armed read for
        # A_rel itself, after the prepared call, with the whole interval captured.
        proved = (owner["armed_arm"] == arms["rel"] and clock.at["armed_lo"] >= clock.at["prep_hi"]
                  and cover[0] <= pad_f(a_ref)[0] and cover[1] >= clean[1])
        j.put("R3", "FAIL" if proved else "UNDECIDED", "Armed(A_rel) read but no EN rise")
        j.put("R2", "UNDECIDED", "no rise")
        return
    definite = [h for h in later if pad_r(h)[0] > ref_hi[1] and pad_r(h)[1] < clean[0]]
    if len(later) > 1:
        j.put("R3", "FAIL" if len(definite) > 1 else "UNDECIDED", f"{len(later)} EN highs")
        j.put("R2", "UNDECIDED", "rise not unique")
        return
    rel = later[0]
    r = pad_r(rel)
    if r[1] < prep[0]:
        j.put("R3", "FAIL", "EN rose before the prepared call")
    elif r[0] < prep[1] or r[1] > clean[0]:
        j.put("R3", "UNDECIDED", "EN rise not wholly inside [prepared, cleanup]")
    else:
        low, why = absence(h1, pad_f(a_ref), r, span1, skip=(a_ref, rel))
        f = pad_f(rel)
        clean_hi = clock.pio("cleanup_hi")
        if f[1] < clean[0]:
            j.put("R3", "FAIL", "EN fell before the cleanup")
        elif f[0] < clean[1] or cover[1] < clean[1]:
            j.put("R3", "UNDECIDED", "EN high through the cleanup not proved")
        elif f[1] > clean_hi[0]:
            j.put("R3", "UNDECIDED", "EN fall not inside the cleanup bracket")
        else:
            j.put("R3", low, why)
    idle = (clock.pio("idle_lo")[0], clock.pio("idle_hi")[1])
    age = clock.us(r[0] - idle[1], r[1] - idle[0])
    j.measured["age_us"] = age
    j.measured["rise_pad"] = r
    j.put("R2", at_least(age, j.cfg["settle_us"] - 1))
    # Hold: H periods from the first Armed read to the first stimulus (CPU instants only).
    first = "check_lo" if j.kind == "release" else "s1_lo"
    if clock.at[first] - clock.at["armed_hi"] < j.cfg["H"] * 4 * j.cfg["R"]:
        j.put("hold", "UNDECIDED", "stimulus: hold shorter than H periods")
    if clock.at["armed_lo"] < clock.at["prep_hi"]:
        raise_invalid(j, "Armed read before the prepared call returned")


def raise_invalid(j, why):
    j.integrity = "INVALID"
    j.cause.append(why)


def slots(fitted, window, width, four_r):
    """Expected input-time wrap rise intervals whose complete pulse (rise to the latest
    matching fall), mapped to pad time, lies inside the pad window."""
    if fitted is None or window is None:
        return []
    lo, hi = window
    out, n = [], math.ceil((lo + D_MAX - fitted[0]) / four_r)
    while True:
        s = (fitted[0] + n * four_r - PERIOD_TOL, fitted[1] + n * four_r + PERIOD_TOL)
        if s[1] + width + WIDTH_TOL - D_MIN > hi:
            return out
        if s[0] - D_MAX >= lo:
            out.append(s)
        n += 1


def scored(window, span):
    """The pad window cut to the trusted coverage (None: nothing scored)."""
    if span is None:
        return None
    cover = pad_cover(span)
    lo, hi = max(window[0], cover[0]), min(window[1], cover[1])
    return (lo, hi) if lo < hi else None


def associate(h0, window, expected, width, four_r):
    """Slots of the pad window and their pulses. Returns
    (missing, wrong, ambiguous, extra, n, multi, wrap):

    - a pulse touches a slot when its input rise interval overlaps it, wherever its pad
      interval lies (a rise overlapping a slot at the window edge is never `missing`);
    - `wrap`: a touching rise not wholly inside the slot, or whose pad rise is not wholly in
      the window: its slot (wrap) membership is unresolved. K4 and K1/K2 both see it;
    - `multi`: several pulses touch one slot;
    - a hit is one pulse wholly in its slot whose complete pad interval, fall included, lies in
      the window; only a hit is width-classified (`wrong` or, if not definite, `ambiguous`);
      an unclosed pulse or a fall past the window is `ambiguous` (width only);
    - `extra`: a closed pulse wholly inside the window that touches no slot and lies on no wrap.

    K4 uses the count and membership evidence (missing, extra, multi, wrap) and n; a width
    discrepancy (`wrong`, `ambiguous`) is K1/K2's alone."""
    sl = slots(expected, window, width, four_r)
    if window is None:
        return 0, 0, 0, 0, 0, 0, 0
    lo, hi = window
    used, missing, wrong, ambiguous, multi, wrap = set(), 0, 0, 0, 0, 0
    for s in sl:
        touch = [i for i, h in enumerate(h0) if h[0] <= s[1] and h[1] >= s[0]]
        if not touch:
            missing += 1
            continue
        used.update(touch)
        if len(touch) > 1:
            multi += 1
            continue
        h = h0[touch[0]]
        if h[0] < s[0] or h[1] > s[1] or pad_r(h)[0] < lo or pad_r(h)[1] > hi:
            wrap += 1
            continue
        if h[3] is None or pad_f(h)[1] > hi:
            ambiguous += 1
            continue
        c = width_class(h, width)
        if c == "differs":
            wrong += 1
        elif c != "matches":
            ambiguous += 1

    def aligned(h):
        n = round((h[0] - expected[0]) / four_r)
        return (h[0] <= expected[1] + n * four_r + PERIOD_TOL
                and h[1] >= expected[0] + n * four_r - PERIOD_TOL)
    extra = sum(1 for i, h in enumerate(h0) if i not in used and h[3] is not None
                and pad_r(h)[0] >= lo and pad_f(h)[1] <= hi
                and (expected is None or not aligned(h)))
    return missing, wrong, ambiguous, extra, len(sl), multi, wrap


def r4(j, clock, h0, span0, fitted):
    cfg, four_r = j.cfg, 4 * j.cfg["R"]
    acts = j.row["recs"]["RWIN_ACTIONS"]
    if acts["check"] != "ok":
        j.put("check", "UNDECIDED", "stimulus: drive_local(check) refused")
        j.measured["R4"] = False
        return
    window = scored((clock.pio("check_hi")[1] + four_r, clock.pio("cleanup_lo")[0] - four_r), span0)
    missing, wrong, ambiguous, extra, n, multi, wrap = associate(h0, window, fitted,
                                                                 4 * cfg["check"], four_r)
    ok = span0 is not None and n >= cfg["K2"] and not (missing or wrong or ambiguous or extra
                                                        or multi or wrap)
    j.measured["R4"] = ok
    if not ok:
        j.cause.append(f"R4: {n} slots, missing={missing} wrong={wrong} extra={extra}")
        return
    bin_of(j, clock, fitted, four_r)


def bin_of(j, clock, fitted, four_r):
    wrap = (fitted[0] - D_MAX, fitted[1] - D_MIN)  # pad time of wrap 0
    idle = (clock.pio("idle_lo")[0], clock.pio("idle_hi")[1])
    x, y = idle[0] - wrap[1], idle[1] - wrap[0]
    j.measured["phi_i"] = (x % four_r, (x % four_r) + (y - x))
    r = j.measured.get("rise_pad")
    if r is not None:
        j.measured["phi_r"] = ((r[0] - wrap[1]) % four_r, (r[0] - wrap[1]) % four_r + r[1] - r[0] + wrap[1] - wrap[0])
    width = four_r / 10
    lo = x % four_r
    b = int(lo // width)
    if lo + (y - x) < (b + 1) * width:
        j.measured["bin"] = b


def control(j, clock, h0, h1, span0, span1, fitted):
    """K1/K2 need their own step's call, EN proved high over the scored window and the
    reference fit before a missing or wrong pulse is a FAIL; K4 needs steps 1, 2 and 5; K3
    needs only the zero call (step 6)."""
    cfg, four_r = j.cfg, 4 * j.cfg["R"]
    steps = j.row["recs"]["RWIN_ACTIONS"]["steps"]
    windows = {n: scored((clock.pio(f"s{n}_hi")[1] + four_r, clock.pio(f"s{n + 1}_lo")[0] - four_r),
                         span0) for n in (1, 2, 3, 4, 5)}
    widths = {1: 4 * cfg["stale"], 2: STEP2, 5: 4 * cfg["stale"]}
    res = {n: associate(h0, windows[n], fitted, widths[n], four_r) for n in (1, 2, 5)}
    for name, n in (("K1", 1), ("K2", 2)):
        missing, wrong, ambiguous, extra, count, multi, wrap = res[n]
        w = windows[n]
        if steps[n - 1] != "ok":
            j.put(name, "UNDECIDED", f"stimulus: step {n} refused")
        elif fitted is None or count == 0:
            j.put(name, "UNDECIDED", "no scored slot (capture or reference fit)")
        elif not high_over(h1, w[0], w[1], span1):
            j.put(name, "UNDECIDED", f"EN high over step {n} not proved")
        elif missing or wrong:
            j.put(name, "FAIL", f"missing={missing} wrong={wrong}")
        elif ambiguous or multi or wrap:
            j.put(name, "UNDECIDED", "ambiguous slot")
        else:
            j.put(name, "PASS")
    if any(steps[n - 1] != "ok" for n in (1, 2, 5)):
        j.put("K4", "UNDECIDED", "stimulus: a period step refused")
    else:
        # Period: every scored slot of steps 1, 2 and 5 holds its one pulse and nothing else.
        # Count and membership evidence only (missing, extra, several pulses on a slot, a rise
        # whose wrap is unresolved): a width discrepancy is K1/K2's, not a period observation.
        bad = [n for n in (1, 2, 5)
               if res[n][4] == 0 or res[n][0] or res[n][3] or res[n][5] or res[n][6]]
        j.put("K4", "UNDECIDED" if bad else "PASS", f"period: steps {bad}" if bad else "")
    j.measured["short_steps"] = {
        n: sum(1 for h in h0 if windows[n] and windows[n][0] <= pad_r(h)[0]
               and pad_r(h)[1] <= windows[n][1]) for n in (3, 4)}
    if steps[5] != "ok":
        j.put("K3", "UNDECIDED", "stimulus: zero call refused")
        return
    a = (clock.pio("s6_hi")[0] + 2 * four_r, clock.pio("s6_hi")[1] + 2 * four_r)
    b = clock.pio("cleanup_lo")
    res3, why = absence(h0, a, b, span0)
    if res3 == "PASS" and not high_over(h1, a[0], b[1], span1):
        res3, why = "UNDECIDED", "stimulus: EN high over the window not proved"
    j.put("K3", res3, why)


def judge_final(j, clock, h0, h1, span0, span1):
    f = j.row["recs"]["RWIN_FINAL"]
    # The supported pad interval starts where coverage starts: the first low record's sample
    # (PIO cycle FIRST_SAMPLE) less the shortest pad delay. Before it only the forced-low
    # premise of the OP_FINAL readback holds; F1 scores FINAL_US from there.
    a = (FIRST_SAMPLE - D_MIN,) * 2
    b = (a[0] + clock.cycles_at_least(FINAL_US),) * 2
    r0, w0 = absence(h0, a, b, span0)
    r1_, w1 = absence(h1, a, b, span1)
    j.put("F1", min(r0, r1_, key=RANK.get), w0 or w1)
    if f["cfg_changes"]:
        raise_invalid(j, "configuration changed")
    in_window = (clock.at["fstart_hi"] <= clock.at["start_lo"]
                 and clock.at["fend_lo"] >= clock.at["start_hi"] + clock.cycles_at_least(FINAL_US))
    ok = (f["start_state"] in ("blocked", "idle") and f["end_state"] in ("blocked", "idle")
          and f["start_safe"] and f["end_safe"] and not f["inflight"] and f["ack"] and f["forced"])
    j.put("F2", "PASS" if ok and in_window else "FAIL" if not ok else "UNDECIDED",
          "" if ok and in_window else "final state" if not ok else "checkpoints not around the window")
    return j


# ---- image ------------------------------------------------------------------------------------


def verify(text, image, commit):
    """(lines, result)."""
    try:
        rows, terminal, setup = group(parse(text), image, commit)
    except Invalid as e:
        return [f"RWIN_RESULT image={image} result=INVALID cause={str(e).replace(' ', '_')}"], \
            "INVALID"
    if setup:
        return [f"RWIN_RESULT image={image} result=NOT_RUN cause=setup_"
                f"{terminal[1]['reason']}"], "NOT_RUN"
    envelope = None
    kinds = schedule(image)
    ids = [r["id"] for r in rows]
    if ids != list(range(len(ids))) or len(ids) > len(kinds) \
            or any(r["kind"] != kinds[r["id"]] for r in rows):
        envelope = "row ids or kinds out of schedule"
        rows = [r for r in rows if r["id"] < len(kinds) and r["kind"] == kinds[r["id"]]]
    arms = [a for r in rows for a in ((r["recs"]["RWIN_ARMS"]["ref"], r["recs"]["RWIN_ARMS"]["rel"])
                                       if "RWIN_ARMS" in r["recs"] else ())]
    if arms != sorted(arms) or len(set(arms)) != len(arms) or any(a >= ARM_MAX for a in arms):
        envelope = envelope or "arm ids not increasing"
    judged = [judge_row(r, image) for r in rows]
    out = []
    pre = judged[0] if judged and judged[0].kind == "preflight" else None
    if pre is None:
        envelope = envelope or "no preflight row"
    elif pre.integrity != "valid":
        envelope = envelope or "preflight record invalid"
    elif rows[0]["deadline"] is not None:
        # An error exit in the preflight's recorder start: nothing was armed. NOT_RUN only as
        # the producer emits it: the abandoned row with a confirmed cleanup, then its abort.
        clean = rows[0]["recs"]["RWIN_CLEANUP"]
        if not envelope and len(rows) == 1 and clean["confirmed"] and terminal \
                and terminal[0] == "RWIN_ABORT" and terminal[1]["row"] == 0 \
                and terminal[1]["reason"] == rows[0]["deadline"] in EXITS:
            return [f"RWIN_RESULT image={image} result=NOT_RUN cause=preflight_"
                    f"{rows[0]['deadline']}"], "NOT_RUN"
        envelope = envelope or "preflight abandoned outside its error envelope"
    elif not rows[0]["recs"]["RWIN_PREFLIGHT"]["ok"]:
        # The only NOT_RUN after CONFIG: the image refused at its preflight, issued nothing,
        # and aborted naming that row.
        if not envelope and len(rows) == 1 and terminal and terminal[0] == "RWIN_ABORT" \
                and terminal[1]["row"] == 0 and terminal[1]["reason"] == "preflight":
            return [f"RWIN_RESULT image={image} result=NOT_RUN cause=image_preflight"], "NOT_RUN"
        envelope = envelope or "work after a refused preflight"
    kind, term = terminal or (None, None)
    if kind == "RWIN_END" and term["rows"] != len(rows):
        envelope = envelope or "RWIN_END row count"
    if kind == "RWIN_ABORT" and term["reason"] in EXITS \
            and (not rows or rows[-1]["deadline"] != term["reason"]):
        envelope = envelope or "an error exit without its abandoned row"
    missing = [i for i in range(len(rows), len(kinds))]
    aborted = kind == "RWIN_ABORT" and bool(rows) and term["row"] == rows[-1]["id"]
    if kind == "RWIN_ABORT" and not aborted:
        envelope = envelope or "abort does not name the last row"
    if any(j.unconfirmed for j in judged[:-1]) or (judged and judged[-1].unconfirmed and not aborted):
        envelope = envelope or "an unconfirmed cleanup not followed by its abort"
    if any(j.lost for j in judged[:-1]) or (judged and judged[-1].lost and not aborted):
        envelope = envelope or "a failed reclaim not followed by its abort"
    # Detector rule: qualified control rows' K1/K2/K3 FAILs.
    fired = all(not (j.qualified and j.integrity == "valid" and j.checks.get(k, ("",))[0] == "FAIL")
                for j in judged if j.kind == "control" for k in ("K1", "K2", "K3"))
    if not fired:
        for j in judged:
            for k in ("R1", "K3", "F1"):
                if j.checks.get(k, ("",))[0] == "PASS":
                    j.put(k, "UNDECIDED", "detector")
    bins = [0] * 10
    for j in judged:
        cfg, age, b = j.cfg, j.measured.get("age_us"), j.measured.get("bin")
        judged_r = all(j.checks.get(k, ("",))[0] in ("PASS", "FAIL") for k in ("R1", "R2", "R3"))
        if (j.kind == "release" and j.integrity == "valid" and j.qualified and judged_r
                and j.measured.get("R4") and age and b is not None
                and cfg["settle_us"] - 1 <= age[0] and age[1] <= cfg["band_hi_us"]):
            j.counts = True
            bins[b] += 1
    for j in judged:
        res = j.result()
        if envelope and res == "FAIL":
            # A witnessed FAIL is still published under a broken image envelope.
            res = "FAIL(envelope_invalid)"
        detail = ";".join(f"{k}={v[0]}" for k, v in sorted(j.checks.items()))
        m = j.measured
        extra = ""
        if "age_us" in m:
            extra += f" age_us={float(m['age_us'][0]):.2f}..{float(m['age_us'][1]):.2f}"
        if "bin" in m:
            extra += f" bin={m['bin']}"
        if "phi_i" in m:
            extra += f" phi_i={m['phi_i'][0]:.0f}..{m['phi_i'][1]:.0f}"
        if "phi_r" in m:
            extra += f" phi_r={m['phi_r'][0]:.0f}..{m['phi_r'][1]:.0f}"
        if m.get("r1_classes"):
            extra += f" r1_highs={','.join(m['r1_classes'])}"
        if "short_steps" in m:
            extra += f" step3_pulses={m['short_steps'][3]} step4_pulses={m['short_steps'][4]}"
        if "start_width" in m:
            extra += f" start_width={m['start_width']}"
        if "RWIN_OWNER" in j.row["recs"]:
            o = j.row["recs"]["RWIN_OWNER"]
            # Which call may have published PREPARED: the labelled one only if no service()
            # ran between it and the first Armed read.
            extra += f" prep_by={'labelled' if o['svc_armed'] == o['svc_prep'] else 'ambiguous'}"
        reasons = "|".join(f"{k}:{v[1]}".replace(" ", "_") for k, v in sorted(j.checks.items())
                           if v[0] != "PASS" and v[1])
        issued = "NOT_RUN" if j.row["refused"] is not None else "issued"
        out.append(f"RWIN_VERDICT row={j.row['id']} kind={j.kind} issued={issued} "
                   f"integrity={j.integrity} result={res} counts={int(j.counts)} "
                   f"checks={detail or '-'}{extra} reasons={reasons or '-'} "
                   f"cause={'|'.join(c.replace(' ', '_') for c in j.cause) or '-'}")
    for i in missing:
        out.append(f"RWIN_VERDICT row={i} kind={kinds[i]} result="
                   f"{'NOT_RUN' if aborted else 'UNDECIDED'} cause=absent")
    coverage = all(n >= 2 for n in bins)
    # fast: Armed follows IDLE by one proc0 progress tick (about 5 ms), outside its age band,
    # and φ_I is wider than a bin, so its bins and ages are reported only (README "Coverage").
    required = IMAGES[image]["phase_coverage"]
    out.append(f"RWIN_COVERAGE bins={','.join(map(str, bins))} met={int(coverage)} "
               f"required={int(required)} detector={int(fired)}")
    results = [j.result() for j in judged]
    if envelope:
        result = "INVALID"
    elif "FAIL" in results:
        result = "FAIL"
    elif missing or kind != "RWIN_END" or (required and not coverage) or not fired \
            or any(r != "PASS" for r in results):
        result = "UNDECIDED"
    else:
        result = "PASS"
    out.append(f"RWIN_RESULT image={image} result={result}"
               + (f" cause={envelope.replace(' ', '_')}" if envelope else ""))
    return out, result


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("image", choices=sorted(IMAGES))
    ap.add_argument("uart0", type=Path)
    ap.add_argument("--commit", required=True)
    args = ap.parse_args(argv[1:])
    lines, result = verify(args.uart0.read_text(errors="replace"), args.image, args.commit)
    print("\n".join(lines))
    return 0 if result == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
