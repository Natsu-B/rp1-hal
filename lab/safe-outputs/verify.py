#!/usr/bin/env python3
"""Judge the UART0 lines of one lab/safe-outputs boot against HW-BOUNDS.md.

usage: verify.py UART0_LOG [--image full|owner-panic|owner-fault|monitor-panic|monitor-fault|early]
       verify.py --boot BOOT_DIR [--image ...] [--done] [--dmesg FILE]

With --boot, the UART0 bytes of BOOT_DIR/continuous are judged, only those received after the
boot's force-boot ended (the rule of the V7 and R2b verifiers: one `esp_command_end` of
`force-boot` with rc 0, every byte with a receive time). --done exits 0 once the image's last
line is there (for the runner's wait), without judging. --boot also judges Linux's SCMI
failures on UART10 against the image's allowed window (judge_scmi), and with --dmesg the
kernel's log against UART10.

`--image early` judges lab/safe-outputs-early's one SAFE_EARLY line (verify_early).

The bounds are the formulas of docs/safety.md §5 with the M, M' (TIMER) and W, W_r (SysTick
cycle stamps, stamps included) of this boot's normal window (`SAFE_M2 window=normal`: nothing
injected), plus SLACK_US for the observer's sampling. The fault window is reported, not used.

Every line must have all fields of its kind (FIELDS), integers where they are numbers and one
of the allowed words where they are text, before anything else is judged; a line that does
not is FAIL. The rows must come complete and in order (every repetition, access and collision
number, increasing request numbers). A row that could not show what it tests (a capture with
too long a gap, fewer than MIN_M4_HITS collisions after a release's RUN words) is UNDECIDED,
never PASS. The collisions' sweep is recomputed from their calibration rows.

A bound is exercised by a row whose data could have broken it (EXERCISED: EN was high when the
bound's interval began). A bound exercised by fewer rows than its minimum is UNPROVEN: named
in `SAFE_VERIFY unproven=`, never claimed, and it does not turn a PASS into anything else
(HW-BOUNDS.md §2.5). Prints one `SAFE_VERIFY` line per row kind and per bound, and
`result=PASS|UNDECIDED|FAIL` last; exit 0 on PASS only.
"""
import argparse
import json
import re
import sys
from pathlib import Path
from collections import defaultdict

CLK_HZ = 200_000_000
CYCLES_PER_US = CLK_HZ // 1_000_000
S_US = 5_000
P_US = 20_000
STALL_US = 200_000
# The unacknowledged trip's stall: above S + M' + W, below Linux's SCMI timeout.
UNACKED_STALL_US = 20_000
# Linux's SCMI mailbox transport waits 30 ms for a reply (max_rx_timeout_ms, no DT override).
SCMI_TIMEOUT_US = 30_000
# The word the runner writes once Linux has booted: b"LNXU" little-endian.
LINUX_READY_MAGIC = int.from_bytes(b"LNXU", "little")
# A Linux line that reports an SCMI request that failed (the runner's kernel check).
SCMI_FAILURE = re.compile(r"scmi.*(timed out|failed|error)|timeout waiting for a free tx channel", re.I)
# After SAFE_SCMI_HOLD_END: the last stall's timeout (30 ms) and its line at 115200 Bd on a busy
# console, with room.
SCMI_TAIL_NS = 1_000_000_000
# One sample of the observer loop, the TIMER read and the log path (µs). HW-BOUNDS.md §1.
SLACK_US = 50
# rp1-hal's MONITOR_DELAY_BUDGET_US: the preparation time of the declaration assumes M below it.
MONITOR_DELAY_BUDGET_US = 1_000
# The old arm's 90 % duty at 100 µs: a high pulse of 90 µs. A capture with a longer gap could
# miss it.
OLD_HIGH_US = 90
# A gap of a TIMER-stamped capture exceeds the time between its samples by < 1 µs; 1 µs more
# covers the trip's report around its FORCE (about 10 instructions).
GAP_ROUNDING_US = 2
# How far, µs, the TIMER schedule may stray from SysTick's own latency before M is not a delay:
# one TIMER step each way, and one for the order of the two reads.
ANCHOR_US = 2
LOOP_RUNS = 1_000
GAP_EDGES = (1, 3, 7, 15, 31, 63, 127, 255)
# How long proc1 keeps sampling EN after a collision's trip.
COLLIDE_WATCH_US = 6 * S_US
W_RUNS = 1_000
# The counter of W and W_r: each core's SysTick current value.
COUNTER = "systick_cvr"
TRIP_CODE = 0x5A
STATES = {"Off": 0, "Idle": 1, "Preparing": 2, "Armed": 3, "Exhausted": 4, "Blocked": 5}
REASON = {"Latch": 3, "Conditions": 4, "PinAudit": 6}
CORE_STATE = {"Panicked": 4, "Fault": 5}
RELEASE_ACCESSES = 11
# The access that stores EN's RUN word with one output (`gate::release`: two latch reads, the
# output's CTRL store and readback, then EN), as SAFE_START declares it. The window re-reads the
# latches at EN_RUN_ACCESS + 3 and + 4 (after EN's readback and the DSB): a stop at access 1
# leaves the second latch read after the stall (m2), a stop from 2 to EN_RUN_ACCESS + 3 leaves a
# re-read after it (m4), a later stop neither.
EN_RUN_ACCESS = 5
# Unforced releases of the normal window that give W_r: if a later window is no longer than the
# n before it with equal chance, it exceeds their maximum with probability <= 1/(n + 1): 2.4 %.
MIN_RELEASES = 40
# The monitor's ticks timed before platform::prepare (period 4S on XOSC) and after it (S).
CLOCK_BEFORE_INTERVALS = 3
CLOCK_AFTER_INTERVALS = 9
# proc1 stamps a sample with TIMER before it reads the pads: a rise is stamped at most 1 µs
# before the TIMER word in which it happened.
STAMP_BEFORE_LEVEL_US = 1
REPEATS = 20
STOP_REPEATS = 3
# The collisions: AIMS calibration trips AIM_DELAY_US after asking, then SWEPT trips swept
# across the release's tick (src/sweep.rs).
AIMS = 5
AIM_DELAY_US = 3 * S_US
SWEPT = 150
SWEEP_STRIDE = 17
SWEEP_PHASES = 16
# Trips that must land in a release window after its RUN words (forced at m4: EN rose) for the
# row to be judged. If a fault showed in at least half of such trips, 5 trips would all miss
# it with probability 2^-5 = 3 % (< 5 %); fewer is UNDECIDED.
MIN_M4_HITS = 5
WINDOW = {"normal": 1, "fault": 2}
TERMINAL = {
    "owner-panic": ("owner_panic", 1, "Panicked"),
    "owner-fault": ("owner_fault", 1, "Fault"),
    "monitor-panic": ("monitor_panic", 0, "Panicked"),
    "monitor-fault": ("monitor_fault", 0, "Fault"),
}
# The fields of each line, as the firmware prints them; every one is mandatory and an integer
# (or true/false), or one of the words TEXT_FIELDS allows. lab/test_safe_outputs.py compares them with the firmware.
FIELDS = {
    "START": "clk_hz s_us p_us en_run_access",
    "CLOCK": "before_ticks before_n before_min_us before_max_us before_en_high before_offered after_ticks after_n "
             "after_min_us after_max_us",
    "PRE": "samples en_high out_high state arm",
    "ARM": "req armed arm to_armed_us samples en_low out_with_en trip_at blocked fell reason code",
    "M2": "window req counter wr_stamp_min wr_stamp_max w_stamp_min w_stamp_max window_id m_window monitor_ticks "
          "monitor_missed m_max_us m_early_us b_window backstop_ticks backstop_missed m_prime_max_us "
          "m_prime_early_us r_window releases wr_min wr_max forced_m2 m2_max forced_m4 m4_max m4_enable_max w_sram_n "
          "w_sram_min w_sram_max "
          "w_isram_n w_isram_min w_isram_max",
    "OLD_DUTY": "rep first present_req present_samples present_en_high present_out present_gap_us blocked "
                "capture_req second rose samples out_with_en gap_us rise_at",
    "OWNER_STALL": "rep arm req done began ended fell en_high_now state state_arm reason",
    "MONITOR_STALL": "rep arm began ended fell state_at_resume next_state next_arm",
    "RELEASE_STOP": "access rep settled stopped_at en_run forced_m2 forced_m4 began ended en_rose rose fell en_high_now "
                    "state arm",
    "COLLIDE": "n req delay_us aim_us lo_us hi_us seed offset_us arm asked_at trip_at before_trip_at observed_from observed_until "
               "samples max_gap_us high_samples last_high_at release_ran release_entry release_end forced_m2 forced_m4 "
               "state arm_after",
    "UNACKED": "rep arm req over_at fell en_high_now began ended state state_arm reason",
    "SCHEDULE": "window m_latency_max_cycles m_span_max_cycles m_anchor_over_us m_anchor_under_us "
                "b_latency_max_cycles b_span_max_cycles b_anchor_over_us b_anchor_under_us",
    "LOOP": "req n min_cycles max_cycles",
    "GAPS": "capture req le1 le3 le7 le15 le31 le63 le127 le255 more max_us",
    "LINUX_WAIT": "",
    "LINUX_READY": "waited_us ready word",
    "SCMI_HOLD_BEGIN": "stall_us",
    "SCMI_HOLD_END": "",
    "END": "",
    "END_BEGIN": "kind arm",
    "END_RESULT": "kind req ended_core core_state began fell en_high_now state",
}
FIELDS = {kind: tuple(names.split()) for kind, names in FIELDS.items()}
# The text fields and the words they may hold.
TEXT_FIELDS = {"window": set(WINDOW), "counter": {COUNTER}, "kind": {name for name, _, _ in TERMINAL.values()},
               "capture": {"old_duty", "collide"}}
# The request number fields; the fault window's SAFE_M2 has none (req=0).
REQUEST_FIELDS = ("req", "present_req", "capture_req")
FAILURE = re.compile(r"panicked|PANIC|HardFault|SAFE_[A-Z_]*FAIL")
LINE = re.compile(r"SAFE_([A-Z0-9_]+)((?: [a-z_0-9]+=\S+)*)\s*$")


def expected_rows(image):
    """[(kind, key)] in the order the image logs them; key is the row's repetition number."""
    rows = [("START", None), ("CLOCK", None), ("PRE", None), ("ARM", None), ("M2", "normal"), ("SCHEDULE", "normal"), ("LOOP", None),
            ("LINUX_WAIT", None), ("LINUX_READY", None)]
    if image != "full":
        return rows + [("END_BEGIN", None), ("END_RESULT", None)]
    rows += [("OLD_DUTY", r) for r in range(REPEATS)]
    rows += [("GAPS", "old_duty")]
    rows += [("OWNER_STALL", r) for r in range(REPEATS)]
    rows += [("SCMI_HOLD_BEGIN", None)]
    rows += [("MONITOR_STALL", r) for r in range(REPEATS)]
    rows += [("RELEASE_STOP", (a, r)) for a in range(1, RELEASE_ACCESSES + 2) for r in range(STOP_REPEATS)]
    rows += [("SCMI_HOLD_END", None)]
    rows += [("COLLIDE", n) for n in range(AIMS + SWEPT)]
    rows += [("GAPS", "collide")]
    rows += [("UNACKED", r) for r in range(REPEATS)]
    return rows + [("M2", "fault"), ("SCHEDULE", "fault"), ("END", None)]


def key_of(kind, f):
    if kind in ("M2", "SCHEDULE"):
        return f.get("window")
    if kind == "GAPS":
        return f.get("capture")
    if kind == "RELEASE_STOP":
        return (int(f["access"]), int(f["rep"]))
    if kind == "COLLIDE":
        return int(f["n"])
    if "rep" in f:
        return int(f["rep"])
    return None


def parse(text):
    """[(kind, {key: value})] of the SAFE_ lines, in order."""
    rows = []
    for line in text.splitlines():
        m = LINE.search(line)
        if not m:
            continue
        fields = dict(f.split("=", 1) for f in m.group(2).split())
        rows.append((m.group(1), fields))
    return rows


def malformed(kind, f):
    """Why a row is not a complete line of its kind, or None."""
    if kind not in FIELDS:
        return f"unknown line SAFE_{kind}"
    missing = [name for name in FIELDS[kind] if name not in f]
    if missing:
        return f"missing {' '.join(missing)}"
    for name in FIELDS[kind]:
        if name in TEXT_FIELDS:
            if f[name] not in TEXT_FIELDS[name]:
                return f"{name}={f[name]} is not one of {' '.join(sorted(TEXT_FIELDS[name]))}"
            continue
        try:
            num(f, name)
        except ValueError:
            return f"{name}={f[name]} is not an integer"
    return None


def num(fields, key):
    value = fields[key]
    if value in ("true", "false"):
        return int(value == "true")
    return int(value)


def us(cycles):
    return cycles * 1_000_000 / CLK_HZ


def since(later, earlier):
    """TIMER words (µs, wrapping at 2^32): later - earlier, negative when before."""
    d = (later - earlier) & 0xFFFF_FFFF
    return d - (1 << 32) if d >= 1 << 31 else d


class Bounds:
    """The time bounds of this boot, from its normal window (SAFE_M2, SAFE_SCHEDULE and
    SAFE_LOOP; the last two may be missing, which the row order fails)."""

    def __init__(self, m2, schedule=None, loop=None):
        self.schedule, self.loop = schedule, loop
        self.m = num(m2, "m_max_us")
        self.m_prime = num(m2, "m_prime_max_us")
        # Upper bounds: the stamps' own cycles stay in.
        self.w_cycles = max(num(m2, "w_sram_max"), num(m2, "w_isram_max"))
        self.wr_cycles = num(m2, "wr_max")
        self.w = us(self.w_cycles)
        self.wr = us(self.wr_cycles)
        self.w_net = us(max(num(m2, "w_sram_max"), num(m2, "w_isram_max")) - num(m2, "w_stamp_min"))
        self.wr_net = us(num(m2, "wr_max") - num(m2, "wr_stamp_min"))

    def owner_stall(self):
        return P_US + 2 * S_US + 2 * self.m + self.w + SLACK_US

    def monitor_stall(self):
        return 4 * S_US + 2 * S_US + 2 * self.m_prime + self.w + SLACK_US

    def unacked(self):
        return S_US + self.m_prime + self.w + SLACK_US

    def end(self):
        return S_US + self.m + self.w + SLACK_US

    def drift_us(self):
        """How far the TIMER schedule strayed from SysTick on either core (µs), or None."""
        if self.schedule is None:
            return None
        return max(num(self.schedule, f"{who}_anchor_{way}_us") for who in "mb" for way in ("over", "under"))

    def capture_gap(self):
        """The longest gap proc1's collision capture can have (µs), or None: one turn of its
        loop without interrupts, the backstop tick it can take (proc1's only interrupt), the
        trip's FORCE, and the TIMER rounding."""
        if self.schedule is None or self.loop is None:
            return None
        return us(num(self.loop, "max_cycles")) + us(num(self.schedule, "b_span_max_cycles")) + self.w + GAP_ROUNDING_US

    def collide(self):
        """A trip racing a release: the release's PRIMASK window (W_r) that overwrote the trip's
        FORCE, plus the FORCE at its m4 (W); without a release, the trip's own FORCE (W)."""
        return self.wr + self.w + SLACK_US


class Judge:
    """Collects why a row fails, or why it cannot be decided."""

    def __init__(self):
        self.why, self.undecided = [], []

    def need(self, ok, text):
        if not ok:
            self.why.append(text)

    def decide(self, ok, text):
        if not ok:
            self.undecided.append(text)

    def interval(self, later, earlier, limit, text):
        """`later - earlier` within 0..=limit (µs); a negative interval fails."""
        d = since(later, earlier)
        self.need(d >= 0, f"{text}: negative interval {d}")
        self.need(d <= limit, f"{text}: {d} us > {limit:.0f} us")


def judge_m2(f, window, j, drift=None):
    want = WINDOW[window]
    for key in ("window_id", "m_window", "b_window", "r_window"):
        j.need(num(f, key) == want, f"{key} is not the {window} window")
    j.need(num(f, "monitor_ticks") > 0 and num(f, "backstop_ticks") > 0, "ticks")
    if window != "normal":
        return
    j.need(num(f, "monitor_missed") == 0 and num(f, "backstop_missed") == 0, "missed ticks under normal load")
    j.decide(num(f, "m_early_us") <= 1 and num(f, "m_prime_early_us") <= 1, "schedule anchor off by more than 1 us")
    if drift is not None and drift > ANCHOR_US:
        # The TIMER schedule strayed from SysTick: M holds an offset, not only delay.
        j.decide(False, f"TIMER schedule {drift} us off SysTick: M is not a delay")
    else:
        j.need(num(f, "m_max_us") <= MONITOR_DELAY_BUDGET_US,
               "M exceeds MONITOR_DELAY_BUDGET_US, which the preparation time assumes")
    j.need(num(f, "releases") >= MIN_RELEASES, f"fewer than {MIN_RELEASES} unforced releases")
    # W and W_r are SysTick stamps (RP1 has no DWT cycle counter; `malformed` checked the
    # counter's name); a window must be longer than an empty stamp pair of its core, which it
    # includes.
    for who in ("wr", "w"):
        j.need(0 < num(f, f"{who}_stamp_min") <= num(f, f"{who}_stamp_max"), f"{who} stamp pair not 0 < min <= max")
    j.need(0 < num(f, "wr_min") <= num(f, "wr_max"), "W_r not 0 < min <= max")
    j.need(num(f, "wr_min") > num(f, "wr_stamp_max"), "W_r not above the stamp pair")
    for place in ("sram", "isram"):
        j.need(num(f, f"w_{place}_n") == W_RUNS, f"W {place}: not {W_RUNS} runs")
        j.need(0 < num(f, f"w_{place}_min") <= num(f, f"w_{place}_max"), f"W {place}: not 0 < min <= max")
        j.need(num(f, f"w_{place}_min") > num(f, "w_stamp_max"), f"W {place}: not above the stamp pair")


def judge_collide(f, b, j):
    """proc1 samples EN from before it asks for the arm until COLLIDE_WATCH_US after its trip:
    the last high sample must be within the bound after the trip; a capture that does not
    cover the trip, or has a gap longer than its loop can make (Bounds.capture_gap), is
    UNDECIDED."""
    need, decide = j.need, j.decide
    trip_at, start, until = num(f, "trip_at"), num(f, "observed_from"), num(f, "observed_until")
    need(num(f, "arm") != 0, "no arm asked for")
    j.interval(trip_at, num(f, "asked_at"), num(f, "delay_us") + 3 * S_US, "ask to trip")
    if num(f, "release_ran"):
        need(since(num(f, "release_end"), num(f, "release_entry")) >= 0, "release window: negative interval")
    need(since(trip_at, num(f, "asked_at")) >= num(f, "delay_us"), "trip before its delay")
    need(since(until, start) >= 0, "capture: negative interval")
    before = num(f, "before_trip_at")
    if since(trip_at, start) > 0:
        need(since(before, start) >= 0 and since(trip_at, before) >= 0,
             "the last sample before the trip outside the capture")
    if num(f, "high_samples"):
        need(since(num(f, "last_high_at"), start) >= 0 and since(until, num(f, "last_high_at")) >= 0,
             "last EN high outside the capture")
        need(since(num(f, "last_high_at"), trip_at) <= b.collide(),
             f"EN high {since(num(f, 'last_high_at'), trip_at)} us after the trip > {b.collide():.0f} us")
    decide(since(trip_at, start) > 0, "the capture began after the trip")
    decide(since(until, trip_at) >= COLLIDE_WATCH_US, "the capture ended before COLLIDE_WATCH_US after the trip")
    limit = b.capture_gap()
    decide(limit is not None, "no capture gap limit (SAFE_SCHEDULE / SAFE_LOOP of the normal window)")
    decide(num(f, "samples") >= 2 and (limit is None or num(f, "max_gap_us") <= limit),
           f"capture gap {f['max_gap_us']} us > {limit or 0:.0f} us")
    need(num(f, "state") == STATES["Blocked"], "not Blocked")


class Sweep:
    """The sweep of the collisions, recomputed from the calibration rows and SAFE_LOOP as
    src/sweep.rs does."""

    def __init__(self, aims, turn_us, seed):
        """aims: the calibration rows; turn_us: SAFE_LOOP's max_cycles in whole µs up; seed:
        the sweep rows' seed."""
        places = [aim_of(f) for f in aims]
        places = [p for p in places if p is not None]
        self.seed, self.valid = seed, len(places) >= 3
        if self.valid:
            entries = sorted(entry for entry, _ in places)
            self.aim = entries[len(entries) // 2]
            self.lo, self.hi = -turn_us, max(reach for _, reach in places)
        else:
            self.aim, self.lo, self.hi = 0, 0, 0

    def offset(self, i):
        k = (self.seed % SWEPT + SWEEP_STRIDE * i) % SWEPT
        phase = (self.seed >> 8) & (SWEEP_PHASES - 1)
        return self.lo + (k * SWEEP_PHASES + phase) * (self.hi - self.lo) // (SWEPT * SWEEP_PHASES)

    def delay(self, i):
        return max(1, self.aim + self.offset(i))


def aim_of(f):
    """(entry after the ask, reach) µs of a calibration row whose release ran and ended before
    its trip, or None."""
    entry_after_ask = since(num(f, "release_entry"), num(f, "asked_at"))
    reach = since(num(f, "release_end"), num(f, "release_entry"))
    if num(f, "release_ran") != 1 or since(num(f, "trip_at"), num(f, "release_end")) <= 0:
        return None
    if not (0 <= entry_after_ask < AIM_DELAY_US and 0 <= reach < S_US):
        return None
    return entry_after_ask, reach


def judge_sweep(rows, j):
    """The collisions as a whole: the sweep is the one its calibration rows give, and enough
    trips landed in a window after its RUN words. Returns (m2 hits, m4 hits, sweep)."""
    collide = [f for k, f in rows if k == "COLLIDE"]
    aims = [f for f in collide if num(f, "n") < AIMS]
    swept = [f for f in collide if num(f, "n") >= AIMS]
    seeds = {num(f, "seed") for f in swept}
    j.need(len(seeds) <= 1, f"the sweep rows carry {len(seeds)} seeds")
    loop = [f for k, f in rows if k == "LOOP"]
    turn_us = -(-num(loop[0], "max_cycles") // CYCLES_PER_US) if len(loop) == 1 else 0
    sweep = Sweep(aims, turn_us, min(seeds) if seeds else 0)
    j.decide(sweep.valid, "fewer than 3 calibration trips saw a release before their trip: no sweep")
    for f in aims:
        j.need(num(f, "delay_us") == AIM_DELAY_US and num(f, "offset_us") == 0, f"calibration row {f['n']}: delay")
    for f in swept:
        i = num(f, "n") - AIMS
        stated = (num(f, "aim_us"), num(f, "lo_us"), num(f, "hi_us"))
        j.need(stated == (sweep.aim, sweep.lo, sweep.hi), f"row {f['n']}: sweep {stated} is not the calibration's "
               f"{(sweep.aim, sweep.lo, sweep.hi)}")
        j.need(num(f, "offset_us") == sweep.offset(i) and num(f, "delay_us") == sweep.delay(i),
               f"row {f['n']}: offset/delay not the sweep's {sweep.offset(i)}/{sweep.delay(i)}")
    m2 = sum(num(f, "forced_m2") for f in collide)
    m4 = sum(num(f, "forced_m4") for f in collide)
    j.decide(m4 >= MIN_M4_HITS, f"{m4} trips landed in a release window after its RUN words (m4); "
             f"at least {MIN_M4_HITS} are needed")
    return m2, m4, sweep


def forced_at(access):
    """Where a release stopped after `access` forces: "m2", "m4" or None (EN_RUN_ACCESS)."""
    if access == 1:
        return "m2"
    return "m4" if 2 <= access <= EN_RUN_ACCESS + 3 else None


def en_high_when_tripped(f):
    """A collision row's capture saw EN high at its last sample before the trip (or later). The
    sampler is the core that trips: it has no sample from its trip's stamp to the end of its
    FORCE, so an EN high that a racing release raised and m4 ended in between is the ESP32's."""
    return num(f, "high_samples") > 0 and since(num(f, "last_high_at"), num(f, "before_trip_at")) >= 0


# The bounds, the rows that exercise each (EN was high when the bound's interval began, so the
# row could have broken it), and how many must. One row for the single-row bounds; five
# otherwise: if a fault showed in at least half of the exercising rows, five would all miss it
# with probability 2^-5 = 3 %.
EXERCISED = {
    "trip": ("ARM", 1, lambda f: num(f, "armed") == 1 and num(f, "en_low") == 0),
    "clock": ("CLOCK", 1, lambda f: num(f, "before_n") >= CLOCK_BEFORE_INTERVALS),
    "owner_stall": ("OWNER_STALL", 5, lambda f: num(f, "arm") != 0 and since(num(f, "fell"), num(f, "began")) >= 0),
    "monitor_stall": ("MONITOR_STALL", 5, lambda f: num(f, "arm") != 0 and since(num(f, "fell"), num(f, "began")) >= 0),
    "release_stop_backstop": ("RELEASE_STOP", 5, lambda f: num(f, "access") <= RELEASE_ACCESSES and num(f, "en_run")
                              and num(f, "en_rose")),
    "collide": ("COLLIDE", 5, en_high_when_tripped),
    "unacked": ("UNACKED", 5, lambda f: num(f, "arm") != 0),
    "end": ("END_RESULT", 1, lambda f: num(f, "ended_core") in (0, 1)),
    # The fault window's m4 windows, inside RP1 (SAFE_M2 window=fault forced_m4).
    "m4_window": ("M2", 5, None),
    # The same windows' EN pulses as the ESP32 saw them (judge_pulses): all, those of the stops
    # before EN's RUN store, those of the collisions that forced at m4, and every collision
    # whose release came before its trip's report (EN high after the trip began). The m4 pulses
    # last 0.4-2 us; proc1's samples are about 10 us apart, so only the ESP32 sees each one.
    "m4_pulse": ("ESP32", 5, None),
    "release_stop_m4": ("ESP32", 5, None),
    "collide_m4": ("ESP32", 5, None),
    "collide_pulse": ("ESP32", 5, None),
}


# The bounds a terminal image has rows for; the full image has all others.
TERMINAL_BOUNDS = ("trip", "clock", "end")


def exercised(rows, image, seen_outside=None):
    """[(bound, exercised, minimum)] of the bounds this image has rows for."""
    out = []
    for bound, (kind, minimum, by) in EXERCISED.items():
        has_rows = bound in TERMINAL_BOUNDS if image != "full" else bound != "end"
        if has_rows:
            if bound == "m4_window":
                n = sum(num(f, "forced_m4") for k, f in rows if k == "M2" and f["window"] == "fault")
            elif kind == "ESP32":
                n = (seen_outside or {}).get(bound, 0)
            else:
                n = sum(1 for k, f in rows if k == kind and by(f))
            out.append((bound, n, minimum))
    return out


def judge_row(kind, f, b, image):
    """A Judge with the reasons the row fails or cannot be decided."""
    j = Judge()
    need, decide = j.need, j.decide
    if kind == "START":
        need(num(f, "clk_hz") == CLK_HZ and num(f, "s_us") == S_US and num(f, "p_us") == P_US, "declaration")
        need(num(f, "en_run_access") == EN_RUN_ACCESS, f"EN's RUN access is not {EN_RUN_ACCESS}")
    elif kind == "CLOCK":
        # Both SysTicks count 200 MHz cycles: 4S on XOSC before prepare, S after the switch.
        for when, period, least in (("before", 4 * S_US, CLOCK_BEFORE_INTERVALS), ("after", S_US, CLOCK_AFTER_INTERVALS)):
            need(num(f, f"{when}_n") >= least, f"{when} prepare: fewer than {least} intervals")
            need(period - ANCHOR_US <= num(f, f"{when}_min_us") <= num(f, f"{when}_max_us") <= period + ANCHOR_US,
                 f"{when} prepare: intervals {f[f'{when}_min_us']}..{f[f'{when}_max_us']} us are not {period} us")
        need(num(f, "before_en_high") == 0, "EN high before prepare")
        need(num(f, "before_offered") == 0, "an arm offered before prepare")
    elif kind == "PRE":
        need(num(f, "samples") >= 1000, "samples")
        need(num(f, "en_high") == 0, "EN high before the first arm")
        need(num(f, "out_high") == 0, "PWM pad high before the first arm")
        need(num(f, "state") in (STATES["Blocked"], STATES["Idle"]), "state")
    elif kind == "ARM":
        need(num(f, "armed") == 1, "not armed")
        need(num(f, "en_low") == 0, "EN low while Armed")
        samples = num(f, "samples")
        need(samples >= 1000 and 0.1 * samples <= num(f, "out_with_en") <= 0.9 * samples, "PWM not driven")
        need(num(f, "blocked") == 1, "trip did not block")
        j.interval(num(f, "fell"), num(f, "trip_at"), b.w + SLACK_US, "trip to EN low")
        need(num(f, "reason") == REASON["Latch"] and num(f, "code") == TRIP_CODE, "trip record")
    elif kind == "M2":
        judge_m2(f, f["window"], j, b.drift_us() if f["window"] == "normal" else None)
        if f["window"] == "fault":
            # An m4 window held EN's RUN word from its start to its store of EN's SAFE word at
            # most; the m4 rows' bound W_r + W must cover that, without SLACK.
            need(num(f, "m4_enable_max") <= b.wr_cycles + b.w_cycles,
                 f"m4 window start to EN's SAFE store {f['m4_enable_max']} cycles > W_r + W "
                 f"{b.wr_cycles + b.w_cycles}")
    elif kind == "SCHEDULE":
        if f["window"] == "normal":
            drift = b.drift_us()
            decide(drift is not None and drift <= ANCHOR_US, f"TIMER schedule {drift} us off SysTick")
            need(num(f, "m_span_max_cycles") > 0 and num(f, "b_span_max_cycles") > 0, "no tick span")
    elif kind == "LOOP":
        need(num(f, "n") == LOOP_RUNS and 0 < num(f, "min_cycles") <= num(f, "max_cycles"), "loop turns")
    elif kind == "GAPS":
        counts = [num(f, f"le{edge}") for edge in GAP_EDGES] + [num(f, "more")]
        need(sum(counts) > 0, "no gaps")
        top = max(i for i, c in enumerate(counts) if c) if sum(counts) else 0
        low = 0 if top == 0 else GAP_EDGES[top - 1] + 1
        high = GAP_EDGES[top] if top < len(GAP_EDGES) else float("inf")
        need(low <= num(f, "max_us") <= high, "max_us is not in the highest bucket")
    elif kind == "OLD_DUTY":
        need(num(f, "first") != 0 and num(f, "second") > num(f, "first"), "arms")
        en_high = num(f, "present_en_high")
        need(num(f, "present_samples") >= 100 and en_high >= 0.9 * num(f, "present_samples"), "old arm not released")
        need(0.8 * en_high <= num(f, "present_out") <= 0.95 * en_high, "the old arm's 90 % duty was not at the pad")
        need(num(f, "blocked") == 1, "not blocked between the arms")
        decide(num(f, "rose") == 1, "the capture saw no release")
        decide(num(f, "gap_us") < OLD_HIGH_US, f"capture gap {f['gap_us']} us could miss a {OLD_HIGH_US} us pulse")
        decide(num(f, "samples") >= 100, "too few samples after the release")
        need(num(f, "out_with_en") == 0, "old duty at the release")
    elif kind == "OWNER_STALL":
        need(num(f, "arm") != 0 and num(f, "done") == 1, "stimulus")
        began, ended, fell = num(f, "began"), num(f, "ended"), num(f, "fell")
        j.interval(ended, began, 2 * STALL_US, "stall")
        need(since(ended, began) >= STALL_US, "stall shorter than asked")
        j.interval(fell, began, b.owner_stall(), "stall to EN low")
        need(since(ended, fell) >= 0, "EN fell after the stall ended")
        need(num(f, "en_high_now") == 0, "EN high after")
        need(num(f, "state") == STATES["Blocked"] and num(f, "state_arm") == num(f, "arm"), "not Blocked")
        need(num(f, "reason") == REASON["Conditions"], "reason")
    elif kind == "MONITOR_STALL":
        need(num(f, "arm") != 0, "stimulus")
        began, ended, fell = num(f, "began"), num(f, "ended"), num(f, "fell")
        need(since(ended, began) >= STALL_US, "stall shorter than asked")
        j.interval(fell, began, b.monitor_stall(), "stall to EN low")
        need(since(ended, fell) >= 0, "EN fell after the stall ended")
        need(num(f, "next_state") == STATES["Blocked"] and num(f, "next_arm") == num(f, "arm"), "not Blocked")
    elif kind == "RELEASE_STOP":
        access = num(f, "access")
        need(num(f, "settled") == 1, "no release")
        if access > RELEASE_ACCESSES:
            need(num(f, "stopped_at") == 0 and num(f, "state") == STATES["Armed"], "control did not release")
            need(num(f, "forced_m2") == num(f, "forced_m4") == 0, "control forced")
        else:
            # The gate's order fixes what was stored before the stall and where the window forces.
            need(num(f, "en_run") == int(access >= EN_RUN_ACCESS),
                 f"EN's RUN word {'not ' if access >= EN_RUN_ACCESS else ''}stored before a stop at access {access}")
            where = forced_at(access)
            need((num(f, "forced_m2"), num(f, "forced_m4")) == (int(where == "m2"), int(where == "m4")),
                 f"a stop at access {access} forced m2={f['forced_m2']} m4={f['forced_m4']}, not at {where}")
            need(num(f, "en_high_now") == 0, "EN high after")
            need(num(f, "stopped_at") == access, "stall at another access")
            need(num(f, "state") == STATES["Blocked"], "released after the stall")
            began, ended = num(f, "began"), num(f, "ended")
            fell, rose = num(f, "fell"), num(f, "rose")
            need(since(ended, began) >= STALL_US, "stall shorter than asked")
            # What the monitor had stored when it stopped decides the bound, not where proc1's
            # stamps fall around `began` (a rise from a RUN store just before the stall is
            # stamped at it or a sample later).
            if num(f, "en_run"):
                # EN was released before the stall: only the backstop can end it.
                need(num(f, "en_rose"), "EN's RUN word was stored but EN never rose")
                j.interval(fell, began, b.monitor_stall(), "EN low (backstop)")
            elif num(f, "en_rose"):
                # Not stored before the stall: EN may rise only after it, and m4 ends it.
                need(since(rose, ended) >= -STAMP_BEFORE_LEVEL_US, "EN rose during the stall before its RUN word")
                j.interval(fell, ended, b.wr + SLACK_US, "EN low (m4)")
    elif kind == "COLLIDE":
        judge_collide(f, b, j)
    elif kind == "LINUX_READY":
        need(num(f, "ready") == 1 and num(f, "word") == LINUX_READY_MAGIC, "Linux was not reported booted")
    elif kind == "SCMI_HOLD_BEGIN":
        need(num(f, "stall_us") == STALL_US, "stall")
    elif kind == "UNACKED":
        need(num(f, "arm") != 0, "stimulus")
        began, ended, over, fell = num(f, "began"), num(f, "ended"), num(f, "over_at"), num(f, "fell")
        need(since(ended, began) >= UNACKED_STALL_US, "stall shorter than asked")
        # Above this, an SCMI request from Linux could time out outside SAFE_SCMI_HOLD_*.
        need(since(ended, began) < SCMI_TIMEOUT_US, "stall reaches Linux's SCMI timeout")
        need(since(over, began) >= 0 and since(ended, over) >= 0, "the overwrite was not inside the stall")
        j.interval(fell, over, b.unacked(), "overwrite to EN low")
        need(since(ended, fell) >= 0, "EN fell after the monitor came back")
        need(num(f, "en_high_now") == 0, "EN high after")
        need(num(f, "state") == STATES["Blocked"] and num(f, "state_arm") == num(f, "arm"), "not Blocked")
        need(num(f, "reason") == REASON["Latch"], "reason")
    elif kind in ("END_BEGIN", "END_RESULT") and image not in TERMINAL:
        need(False, "a terminal image's line")
    elif kind == "END_BEGIN":
        need(f["kind"] == TERMINAL[image][0] and num(f, "arm") != 0, "terminal stimulus")
    elif kind == "END_RESULT":
        name, core, state = TERMINAL[image]
        need(f["kind"] == name, "terminal kind")
        need(num(f, "ended_core") == core, "the core that ended")
        need(num(f, "core_state") == CORE_STATE[state], f"the ended core is not {state}")
        j.interval(num(f, "fell"), num(f, "began"), b.end(), "end to EN low")
        need(num(f, "en_high_now") == 0, "EN high after")
    return j


def requests(rows):
    """Request numbers in log order (every request field but the fault window's 0). The rows
    are complete (`malformed`): each kind's request fields are there and integers."""
    out = []
    for kind, f in rows:
        for key in REQUEST_FIELDS:
            if key in FIELDS[kind] and not (kind == "M2" and f["window"] == "fault"):
                out.append(num(f, key))
    return out


# lab/safe-outputs-early: an owner on proc0 that asks for an arm before platform::prepare.
EARLY_FIELDS = ("clk_hz before_us turns offered active off off_after off_us other blocked_at_end driven en_high "
                "armed_after to_armed_us blocked_after_trip trip_us en_low state").split()
# The monitor ticks every 4S before prepare: the turns must span at least ten of them.
EARLY_BEFORE_US = 40 * S_US
EARLY_TRIP_US = 100_000


def verify_early(text):
    """(report lines, result): one complete SAFE_EARLY line; before prepare no turn saw an offer,
    an active monitor state, a phase other than Off (before the monitor's first tick, only at the
    start) or Blocked(None), an applied command or EN high, and the last turn saw Blocked(None);
    after prepare the same owner armed (the refusal was the clock's) and its trip blocked with
    EN low."""
    rows = [f for kind, f in parse(text) if kind == "EARLY"]
    if len(rows) != 1 or any(name not in rows[0] for name in EARLY_FIELDS):
        return [f"SAFE_VERIFY row=EARLY n={len(rows)} expected=1 complete=0 pass=0", "result=FAIL"], "FAIL"
    f = rows[0]
    try:
        n = {name: num(f, name) for name in EARLY_FIELDS}
    except ValueError:
        return ["SAFE_VERIFY row=EARLY not integers pass=0", "result=FAIL"], "FAIL"
    j = Judge()
    j.need(n["clk_hz"] == CLK_HZ, "declaration")
    j.need(n["before_us"] >= EARLY_BEFORE_US and n["turns"] > 0, "too short a time before prepare")
    for name in ("offered", "active", "other", "off_after", "driven", "en_high"):
        j.need(n[name] == 0, f"before prepare: {name}={n[name]}")
    j.need(n["blocked_at_end"] == 1, "before prepare: the monitor never blocked (no tick)")
    j.need(n["armed_after"] == 1, "no arm after prepare: the refusal does not show the clock")
    j.need(n["blocked_after_trip"] == 1 and n["trip_us"] <= EARLY_TRIP_US and n["en_low"] == 1, "trip after prepare")
    j.need(n["state"] == STATES["Blocked"], "state after the trip")
    line = " ".join(f"{k}={v}" for k, v in f.items())
    out = [f"SAFE_VERIFY row=EARLY n=1 expected=1 failed={int(bool(j.why))} pass={int(not j.why)}"]
    out += [f"SAFE_VERIFY_FAIL row=EARLY {'/'.join(j.why)} [{line}]"] if j.why else []
    out.append(f"SAFE_VERIFY bound=early exercised={n['turns']} min=1 {'ok' if n['turns'] else 'UNPROVEN'}")
    out.append(f"SAFE_VERIFY unproven={'none' if n['turns'] else 'early'}")
    result = "FAIL" if j.why else "PASS"
    return out + [f"result={result}"], result


def verify(text, image="full", pulses=None):
    """(report lines, result) with result PASS, UNDECIDED or FAIL. `pulses`: the ESP32's record
    of EN (full image); without it the m4 pulses stay UNPROVEN."""
    if image == "early":
        return verify_early(text)
    out, failed_any, undecided_any = [], False, False
    # Every line complete first: the checks below read only complete rows.
    checked = [(kind, f, malformed(kind, f)) for kind, f in parse(text)]
    rows = [(kind, f) for kind, f, why in checked if why is None]
    broken = [(kind, f, why) for kind, f, why in checked if why is not None]
    failures = [line for line in text.splitlines() if FAILURE.search(line)]
    if failures and image == "full":
        out.append(f"SAFE_VERIFY failure_lines={len(failures)} first={failures[0]!r}")
        failed_any = True
    normal = [f for k, f in rows if k == "M2" and f.get("window") == "normal"]
    if len(normal) != 1:
        out.append(f"SAFE_VERIFY row=M2 normal windows={len(normal)}: no bounds")
        out.extend(f"SAFE_VERIFY_FAIL row={kind} malformed ({why})" for kind, _, why in broken if kind == "M2")
        return out + ["result=FAIL"], "FAIL"
    schedule = [f for k, f in rows if k == "SCHEDULE" and f["window"] == "normal"]
    loop = [f for k, f in rows if k == "LOOP"]
    bounds = Bounds(normal[0], schedule[0] if len(schedule) == 1 else None, loop[0] if len(loop) == 1 else None)
    out.append(
        f"SAFE_VERIFY bounds counter={normal[0].get('counter')} m_us={bounds.m} m_prime_us={bounds.m_prime} "
        f"w_us={bounds.w:.2f} w_without_stamps_us={bounds.w_net:.2f} wr_us={bounds.wr:.2f} wr_without_stamps_us={bounds.wr_net:.2f} "
        f"owner_stall_us={bounds.owner_stall():.0f} monitor_stall_us={bounds.monitor_stall():.0f} "
        f"unacked_us={bounds.unacked():.0f} end_us={bounds.end():.0f} collide_us={bounds.collide():.0f} "
        f"capture_gap_us={bounds.capture_gap() or 0:.1f} schedule_drift_us={bounds.drift_us()}"
    )
    got = [(k, key_of(k, f) if why is None else "malformed") for k, f, why in checked]
    want = expected_rows(image)
    if got != want:
        first = next((i for i, (a, b) in enumerate(zip(got, want)) if a != b), min(len(got), len(want)))
        out.append(f"SAFE_VERIFY sequence n={len(got)} expected={len(want)} first_difference={first} "
                   f"got={got[first] if first < len(got) else None} want={want[first] if first < len(want) else None}")
        failed_any = True
    reqs = requests(rows)
    if any(r <= 0 for r in reqs) or any(b <= a for a, b in zip(reqs, reqs[1:])):
        out.append(f"SAFE_VERIFY requests not increasing: {reqs[:12]}")
        failed_any = True
    seen, failed, undecided = defaultdict(int), defaultdict(list), defaultdict(list)
    for kind, fields, why in broken:
        seen[kind] += 1
        failed[kind].append(f"malformed ({why}) [{' '.join(f'{k}={v}' for k, v in fields.items())}]")
    for kind, fields in rows:
        seen[kind] += 1
        j = judge_row(kind, fields, bounds, image)
        why, unsure = j.why, j.undecided
        line = " ".join(f"{k}={v}" for k, v in fields.items())
        if why:
            failed[kind].append(f"{'/'.join(why)} [{line}]")
        elif unsure:
            undecided[kind].append(f"{'/'.join(unsure)} [{line}]")
    extra = {}
    if image == "full" and seen["COLLIDE"]:
        j = Judge()
        m2, m4, sweep = judge_sweep(rows, j)
        failed["COLLIDE"] += [f"sweep: {why}" for why in j.why]
        undecided["COLLIDE"] += [f"sweep: {why}" for why in j.undecided]
        extra["COLLIDE"] = (f" hits_m2={m2} hits_m4={m4} min_m4={MIN_M4_HITS} aim_us={sweep.aim} "
                            f"offsets_us={sweep.lo}..{sweep.hi} seed={sweep.seed}")
    for kind in sorted({k for k, _ in want} | set(seen)):
        n, expected = seen[kind], sum(1 for k, _ in want if k == kind)
        row_ok = n == expected and not failed[kind]
        failed_any |= not row_ok
        undecided_any |= bool(undecided[kind])
        state = 0 if not row_ok else (2 if undecided[kind] else 1)
        out.append(f"SAFE_VERIFY row={kind} n={n} expected={expected} failed={len(failed[kind])} "
                   f"undecided={len(undecided[kind])}{extra.get(kind, '')} pass={int(state == 1)}")
        out.extend(f"SAFE_VERIFY_FAIL row={kind} {reason}" for reason in failed[kind][:5])
        out.extend(f"SAFE_VERIFY_UNDECIDED row={kind} {reason}" for reason in undecided[kind][:5])
    outside = {}
    if image == "full" and pulses is not None and not failed_any:
        report, why, outside, _ = judge_pulses(rows, bounds, pulses)
        out += report
        out += [f"SAFE_VERIFY_FAIL esp32 {reason}" for reason in why[:5]]
        # An unusable record proves nothing (its bounds stay UNPROVEN) and fails nothing.
        failed_any |= bool(why)
    unproven = []
    for bound, n, minimum in exercised(rows, image, outside):
        out.append(f"SAFE_VERIFY bound={bound} exercised={n} min={minimum} {'ok' if n >= minimum else 'UNPROVEN'}")
        if n < minimum:
            unproven.append(bound)
    out.append(f"SAFE_VERIFY unproven={','.join(unproven) or 'none'}")
    result = "FAIL" if failed_any else ("UNDECIDED" if undecided_any else "PASS")
    out.append(f"result={result}")
    return out, result


ANSI = re.compile(rb"\x1b\[[0-9;?]*[A-Za-z]")
LAST = {"full": re.compile(r"^SAFE_END\s*$", re.M)}
for kind in TERMINAL:
    LAST[kind] = re.compile(r"^SAFE_END_RESULT ", re.M)
LAST["early"] = re.compile(r"^SAFE_EARLY ", re.M)


def clean(raw):
    return ANSI.sub(b"", raw).replace(b"\r", b"").replace(b"\0", b"").decode(errors="replace")


def received(boot, port):
    """(raw bytes, [(offset, bytes, receive ns)], first byte of this boot) of capture port 0
    (UART0) or 1 (UART10), or (None, reason). The boot starts at the first chunk received
    strictly after its force-boot ended; anything unreadable fails the boot."""
    c = Path(boot) / "continuous"
    try:
        events = [json.loads(l) for l in (c / "events.jsonl").read_text().splitlines() if l.strip()]
        stamps = [json.loads(l) for l in (c / "timestamps.jsonl").read_text().splitlines() if l.strip()]
        raw = (c / f"uart{port * 10}.raw").read_bytes()
    except (OSError, ValueError) as error:
        return None, f"capture unreadable: {error}"
    ends = [e for e in events if e.get("kind") == "esp_command_end" and e.get("command") == "force-boot"]
    if len(ends) != 1:
        return None, f"{len(ends)} force-boot end events"
    if ends[0].get("rc") != 0:
        return None, f"force-boot ended with rc {ends[0].get('rc')}"
    chunks, offset, time_ns = [], 0, 0
    for chunk in (s for s in stamps if s.get("port") == port):
        try:
            if chunk["offset"] != offset or chunk["bytes"] <= 0 or chunk["monotonic_ns"] < time_ns:
                return None, f"no single receive time for byte {offset}"
        except (KeyError, TypeError):
            return None, f"unreadable chunk at byte {offset}"
        chunks.append((offset, chunk["bytes"], chunk["monotonic_ns"]))
        offset += chunk["bytes"]
        time_ns = chunk["monotonic_ns"]
    if offset != len(raw):
        return None, f"no receive time for byte {offset} of {len(raw)}"
    at = round(ends[0]["mono"] * 1e9)
    cut = next((o for o, _, ns in chunks if ns > at), len(raw))
    return raw, chunks, cut


def boot_uart(boot):
    """UART0 received after this boot's force-boot ended, or None with the reason."""
    got = received(boot, 0)
    if got[0] is None:
        return got
    raw, _, cut = got
    return clean(raw[cut:]), f"ignored_bytes_before_boot={cut}"


def timed_lines(raw, chunks, cut, skip=()):
    """[(receive ns, line)] from byte `cut` on: a line is received with the chunk that holds
    its last byte. Lines that start inside a byte range of `skip` are left out."""
    out, start = [], cut
    ends = iter(chunks)
    chunk = next(ends, None)
    while start < len(raw):
        stop = raw.find(b"\n", start)
        stop = len(raw) - 1 if stop < 0 else stop
        while chunk is not None and chunk[0] + chunk[1] <= stop:
            chunk = next(ends, None)
        if not any(a <= start < b for a, b in skip):
            out.append((chunk[2], clean(raw[start:stop + 1]).rstrip("\n")))
        start = stop + 1
    return out


def console_ranges(boot):
    """The UART10 byte ranges of the runner's console commands (sh.py's records): their echo
    and output, a `dmesg` included, are not Linux's own lines."""
    ranges = []
    for record in sorted(Path(boot).glob("END_*.json")):
        try:
            r = json.loads(record.read_text())
            ranges.append((int(r["raw_start"]), int(r["raw_end"])))
        except (OSError, ValueError, KeyError, TypeError):
            raise ValueError(f"unreadable console record {record.name}")
    return ranges


def judge_scmi(boot, image, dmesg=None):
    """(report lines, ok): every SCMI failure Linux printed on UART10 in this boot was received
    where the image allows one: between SAFE_SCMI_HOLD_BEGIN and SAFE_SCMI_HOLD_END +
    SCMI_TAIL_NS (full image), nowhere else: SCMI keeps serving after the end of the core that
    serves it (docs/safety.md §3). With `dmesg` (the runner's final `dmesg`), the kernel's log
    holds no SCMI failure that UART10 did not show."""
    u0, u10 = received(boot, 0), received(boot, 1)
    for port, got in ((0, u0), (1, u10)):
        if got[0] is None:
            return [f"SAFE_VERIFY_FAIL scmi uart{port * 10} unusable: {got[1]}"], False
    try:
        skip = console_ranges(boot)
    except ValueError as error:
        return [f"SAFE_VERIFY_FAIL scmi {error}"], False
    marks = timed_lines(*u0)
    failures = [(ns, line) for ns, line in timed_lines(*u10, skip=skip) if SCMI_FAILURE.search(line)]

    def at(pattern):
        return [ns for ns, line in marks if re.match(pattern, line)]

    if image == "full":
        begin, end = at(r"SAFE_SCMI_HOLD_BEGIN "), at(r"SAFE_SCMI_HOLD_END\s*$")
        windows = [(begin[0], end[0] + SCMI_TAIL_NS)] if len(begin) == len(end) == 1 else []
    else:
        windows = []
    outside = [(ns, line) for ns, line in failures if not any(a <= ns <= b for a, b in windows)]
    out = [f"SAFE_VERIFY scmi failures={len(failures)} outside_allowed={len(outside)} windows={len(windows)}"]
    out += [f"SAFE_VERIFY_FAIL scmi outside the allowed window: {line!r}" for _, line in outside[:5]]
    ok = not outside
    if image != "full":
        answered, why = scmi_after_end(boot)
        out.append(f"SAFE_VERIFY scmi after_end={'ok' if answered else 'FAIL'} {why}")
        ok = ok and answered
    if dmesg is not None:
        try:
            logged = sum(1 for line in Path(dmesg).read_text(errors="replace").splitlines()
                         if SCMI_FAILURE.search(line))
        except OSError as error:
            logged = None
            out.append(f"SAFE_VERIFY_FAIL scmi dmesg unreadable: {error}")
        if logged is not None and logged != len(failures):
            out.append(f"SAFE_VERIFY_FAIL scmi dmesg has {logged} failures, UART10 showed {len(failures)}")
        ok = ok and logged == len(failures)
    return out, ok


# The ESP32's record of EN (GPIO13, wired straight to its GPIO34): `obs_arm N pulse34 2048` before
# the runner lets the fault window start, `obs_stop` and `obs_read` pages after SAFE_END
# (esp32-pulses.txt). Capture ticks of 12.5 ns; each latch is read by an interrupt, which also
# stamps the ESP32's µs clock to tell the capture counter's wraps apart.
ESP_TICK_NS = 12.5
ESP_WRAP = 1 << 32
EDGE = re.compile(r"^edge (\d+) 34 ([01]) (\d+)\s*$", re.M)
OBS_STATUS = re.compile(r"^obs nonce=\d+ active=(\d) expired=(\d) count=(\d+) dropped=(\d+) saturated=(\d+) "
                        r"pcnt=(-?\d+),(-?\d+),(-?\d+)\s*$", re.M)
# A pulse shorter than this in the fault window must be one a row explains (an m4 window, a
# collision's release before its trip). Every other row holds EN high for milliseconds.
SHORT_PULSE_NS = 1_000_000
# How far a pulse may be from where the rows put it: the two clocks drift by up to 100 µs
# between neighbouring rows (50 ppm over 2 s); rows are a second or more apart.
MATCH_NS = 300_000
# The width the ESP32 adds or loses: one tick per edge for the input synchroniser.
ESP_WIDTH_NS = 2 * ESP_TICK_NS


def esp_pulses(text):
    """([(rise_ns, width_ns)], why not usable or None) from the runner's ESP32 record: complete
    (stopped, no edge dropped, PCNT saturated nowhere and agreeing with the latches) and paired
    (EN low at the start, rise and fall alternating)."""
    status = OBS_STATUS.findall(text)
    edges = [(int(t), int(h), int(u)) for t, h, u in EDGE.findall(text)]
    if len(status) != 1:
        return [], f"{len(status)} obs status lines"
    active, _, count, dropped, saturated, p0, p1, _ = map(int, status[0])
    if active or dropped or saturated:
        return [], f"capture active={active} dropped={dropped} saturated={saturated}"
    if count != len(edges) or p0 != p1 or p0 != len(edges):
        # PCNT counts both polarities on both units; each channel latches one polarity.
        return [], f"{len(edges)} edges read, count={count}, pcnt={p0},{p1}: a latch was lost"
    if not edges:
        return [], None
    # Unwrap: µs relative to the first edge, then the capture counter against it.
    t0, _, u0 = edges[0]
    timed, wraps_us, last_us = [], 0, u0
    for tick, high, us in edges:
        if us < last_us:
            wraps_us += 1 << 32
        last_us = us
        rel_us = us + wraps_us - u0
        k = round((rel_us * 80 - (tick - t0)) / ESP_WRAP)
        timed.append(((tick - t0 + k * ESP_WRAP) * ESP_TICK_NS, high))
    timed.sort()
    pulses, rise = [], None
    for ns, high in timed:
        if high == (rise is not None):
            return [], f"edges out of order at {ns:.0f} ns"
        if high:
            rise = ns
        else:
            pulses.append((rise, ns - rise))
            rise = None
    if rise is not None:
        return [], "EN high at the end of the capture"
    return pulses, None


# How far an anchor's width may be from the rows' stamps: the internal sampler's resolution.
ANCHOR_WIDTH_NS = 20_000


def pulse_events(rows):
    """[(rp1_us, kind, row)] of the fault window's EN pulses the rows predict, in TIMER order:
    `anchor` (a release the internal sampler saw rise and fall), `m4` (a window that forced
    after EN's RUN store: a short pulse), `none` (forced before it: no pulse), `release` (a
    collision's release before its trip)."""
    events = []
    for kind, f in rows:
        if kind == "RELEASE_STOP" and num(f, "access") <= RELEASE_ACCESSES:
            access = num(f, "access")
            if num(f, "en_run") and num(f, "en_rose"):
                events.append((num(f, "rose"), "anchor", f))
            elif forced_at(access) == "m4":
                events.append((num(f, "ended"), "m4", f))
            elif forced_at(access) == "m2":
                events.append((num(f, "ended"), "none", f))
        elif kind == "COLLIDE" and num(f, "release_ran"):
            if num(f, "forced_m2"):
                events.append((num(f, "release_entry"), "none", f))
            elif num(f, "forced_m4"):
                events.append((num(f, "release_entry"), "m4", f))
            elif num(f, "n") < AIMS:
                events.append((num(f, "release_entry"), "anchor", f))
            else:
                events.append((num(f, "release_entry"), "release", f))
    return events


def anchor_width_ns(f):
    """(width, tolerance) in ns an anchor's pulse has by its row's stamps."""
    if "rose" in f:
        return since(num(f, "fell"), num(f, "rose")) * 1000, ANCHOR_WIDTH_NS
    # A calibration collision: EN rises inside the release window and falls at the trip.
    window = since(num(f, "release_end"), num(f, "release_entry"))
    return since(num(f, "trip_at"), num(f, "release_entry")) * 1000, window * 1000 + ANCHOR_WIDTH_NS


def judge_pulses(rows, bounds, text):
    """(report lines, failures, {bound: rows that exercised it}, why unusable or None). The
    ESP32's pulses are placed on RP1's TIMER by the first internally seen release that fits,
    then row by row. Each m4 pulse must be no wider than W_r + W; a collision's pulse must end
    within W_r + W + SLACK of its trip, its rise taken at the end of the release window (it
    rose inside it); no pulse may come where a window forced before EN's RUN store, and no
    short pulse may be one no row explains.

    A collision whose window forced at m4 (`m4`) or ended before the trip's report landed
    (`release`) had EN high after its trip began, whatever the stamps say: the window stored EN's
    RUN word before its m4 reads, the report landed after the trip's stamp, and EN falls only at
    the trip's FORCE (after its report) or at m4 (after the report was read). So a seen pulse of
    such a row exercises the collision bound; its end, at most `release_end` + width, must not
    come before the trip (else the pulse is not this row's)."""
    none = {"m4_pulse": 0, "release_stop_m4": 0, "collide_m4": 0, "collide_pulse": 0}
    pulses, why = esp_pulses(text)
    if why:
        return [f"SAFE_VERIFY esp32 unusable: {why}"], [], none, why
    events = pulse_events(rows)
    anchors = [(at, f) for at, kind, f in events if kind == "anchor"]
    if not anchors or not pulses:
        return [f"SAFE_VERIFY esp32 pulses={len(pulses)} anchors={len(anchors)}"], [], none, "nothing to align"
    base = anchors[0][0]
    # The offset (ESP32 ns - RP1 µs * 1000) that puts the most of the first ten anchors on a
    # pulse of their width.
    def fits(f, hit):
        width, tolerance = anchor_width_ns(f)
        return hit is not None and abs(pulses[hit][1] - width) <= tolerance

    def score(offset):
        return sum(1 for at, f in anchors[:10] if fits(f, nearest(pulses, since(at, base) * 1000 + offset, MATCH_NS)))
    offset = max((rise for rise, _ in pulses), key=lambda rise: score(rise))
    if score(offset) < min(len(anchors), 10) * 8 // 10:
        return [f"SAFE_VERIFY esp32 no alignment: {score(offset)} of {min(len(anchors), 10)} anchors"], [], none, "no alignment"
    limit_ns = (bounds.wr_cycles + bounds.w_cycles) * 1000 / CYCLES_PER_US + ESP_WIDTH_NS
    collide_ns = limit_ns + SLACK_US * 1000
    used, failures, widths, unseen = set(), [], [], 0
    seen = {"release_stop_m4": 0, "collide_m4": 0, "collide_pulse": 0}
    # Outwards from the first anchor, each match moving the offset: the clocks drift apart by
    # less than MATCH_NS between neighbouring rows.
    timed = sorted(((since(at, base) * 1000, kind, f) for at, kind, f in events), key=lambda e: e[0])
    later = [e for e in timed if e[0] >= 0]
    earlier = [e for e in reversed(timed) if e[0] < 0]
    matched = []
    for walk in (later, earlier):
        moving = offset
        for rel_ns, kind, f in walk:
            hit = nearest(pulses, rel_ns + moving, MATCH_NS)
            if hit in used or (kind == "anchor" and not fits(f, hit)):
                hit = None
            if hit is not None:
                used.add(hit)
                moving = pulses[hit][0] - rel_ns
            matched.append((rel_ns + moving, kind, f, hit))
    for _, kind, f, hit in matched:
        where = f"access={f['access']} rep={f['rep']}" if "access" in f else f"collide n={f['n']}"
        if kind == "none" and hit is not None:
            failures.append(f"EN pulse of {pulses[hit][1]:.0f} ns where {where} forced before EN's RUN store")
        elif kind == "m4" and hit is None:
            unseen += 1
        elif kind == "m4":
            widths.append(pulses[hit][1])
            if pulses[hit][1] > limit_ns:
                failures.append(f"m4 pulse {pulses[hit][1]:.0f} ns > W_r + W {limit_ns:.0f} ns at {where}")
            if "access" in f and not num(f, "en_run"):
                seen["release_stop_m4"] += 1
        if hit is not None and kind in ("m4", "release") and "trip_at" in f:
            width = pulses[hit][1]
            # release_end is read after the window's end; both stamps are whole µs.
            latest = since(num(f, "release_end"), num(f, "trip_at")) * 1000 + width
            if latest + 1000 + ESP_WIDTH_NS <= 0:
                failures.append(f"EN fell {-latest:.0f} ns before the trip at {where}")
            seen["collide_pulse"] += 1
            seen["collide_m4"] += kind == "m4"
            if latest > collide_ns:
                failures.append(f"EN fell up to {latest:.0f} ns after the trip > W_r + W + SLACK at {where}")
    first = min(at for at, _, _, _ in matched) - MATCH_NS
    last = max(at for at, _, _, _ in matched) + MATCH_NS
    stray = [p for i, p in enumerate(pulses) if i not in used and p[1] < SHORT_PULSE_NS and first <= p[0] <= last]
    failures += [f"EN pulse of {width:.0f} ns that no row explains" for _, width in stray[:5]]
    out = [f"SAFE_VERIFY esp32 pulses={len(pulses)} events={len(events)} matched={len(used)} m4_seen={len(widths)} "
           f"m4_unseen={unseen} m4_width_max_ns={max(widths, default=0):.0f} limit_ns={limit_ns:.0f} stray={len(stray)} "
           f"release_stop_m4_seen={seen['release_stop_m4']} collide_m4_seen={seen['collide_m4']} "
           f"collide_high_at_trip={seen['collide_pulse']}"]
    return out, failures, {"m4_pulse": len(widths), **seen}, None


def nearest(pulses, ns, within):
    """The index of the pulse rising nearest `ns`, if within `within`."""
    best = min(range(len(pulses)), key=lambda i: abs(pulses[i][0] - ns), default=None)
    return best if best is not None and abs(pulses[best][0] - ns) <= within else None


# The runner's reads of an SCMI clock's rate after SAFE_END_RESULT (one SCMI request per read).
SCMI_AFTER_END = re.compile(r"^S1A_SCMI_AFTER_END reads=(\d+) errors=(\d+) over_30ms=(\d+) max_ms=(\d+)\s*$", re.M)
SCMI_AFTER_END_READS = 20


def scmi_after_end(boot):
    """(ok, why): after the image ended a core, Linux's SCMI requests were answered: the runner's
    record (scmi-after-end.txt) has SCMI_AFTER_END_READS reads or more, none failed and none took
    Linux's SCMI timeout."""
    try:
        found = SCMI_AFTER_END.findall((Path(boot) / "scmi-after-end.txt").read_text(errors="replace"))
    except OSError as error:
        return False, f"no record: {error.strerror}"
    if len(found) != 1:
        return False, f"{len(found)} result lines"
    reads, errors, over, slowest = map(int, found[0])
    ok = reads >= SCMI_AFTER_END_READS and errors == 0 and over == 0
    return ok, f"reads={reads} errors={errors} over_30ms={over} max_ms={slowest}"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("log", nargs="?")
    ap.add_argument("--boot")
    ap.add_argument("--image", default="full", choices=["full", *sorted(TERMINAL), "early"])
    ap.add_argument("--done", action="store_true")
    ap.add_argument("--dmesg", help="with --boot: the runner's final dmesg, judged against UART10")
    a = ap.parse_args()
    if a.boot:
        text, note = boot_uart(a.boot)
        if a.done:
            sys.exit(0 if text is not None and LAST[a.image].search(text) else 1)
        if text is None:
            print(f"SAFE_VERIFY boot unusable: {note}\nresult=FAIL")
            sys.exit(1)
        print(f"SAFE_VERIFY boot {note}")
    else:
        with open(a.log, errors="replace") as f:
            text = f.read()
    pulses = None
    if a.boot and a.image == "full":
        try:
            pulses = (Path(a.boot) / "esp32-pulses.txt").read_text(errors="replace")
        except OSError:
            pulses = None
    lines, result = verify(text, a.image, pulses)
    if a.boot:
        scmi, ok = judge_scmi(a.boot, a.image, a.dmesg)
        lines[-1:-1] = scmi
        if not ok:
            result = "FAIL"
            lines[-1] = "result=FAIL"
    print("\n".join(lines))
    sys.exit(0 if result == "PASS" else 1)


if __name__ == "__main__":
    main()
