#!/usr/bin/env python3
"""Report how long IRQ57 held off proc0's sampler, per mode and SCMI message.

A diagnostic: it prints numbers and applies sanity checks only.

Boundaries. Every stamp of the sampler has an entry word read right before and right after it
(the product's published SCMI word, request count in the high half, plus the lab's IRQ53 count);
when the two agree the boundary is certified and the counts at the stamp are exact. A stamp whose
reads differ is no boundary: the firmware extends the interval to the next certified stamp and
records how many passes it spans (k). It records an interval if and only if the entry word moved
between its boundaries; every other pass, whatever its length, is a quiet pass in its class's
histogram (the baseline). Records joined by an uncertified boundary would form one group whose
total is exact but whose split is not (`ambiguous`); the firmware no longer writes such records
except at a batch edge.

Samples. A sample is a single record, both boundaries certified, exactly one IRQ57 entry,
not a batch edge (the RUNNING acknowledgement or the STOP poll), paired one-to-one, in send
order, with one of Linux's traced commands on the RP1 SCMI instance, whose begin, command and
end events belong together, with a successful response, and with quiet-pass baselines for the
classes it spans. Its identity (clock, direction) is the wrapper's capture of the request in
`wrapped` mode (a trace payload that disagrees is counted as trace_payload_mismatch, for
information) and the trace's request payload otherwise, where a payload that is not the
stimulus's request leaves the sample unattributed, except the one known trace artifact
(`reply_in_request`), which is left out of the rows and counted as trace_artifacts; outside `wrapped` mode the firmware's own
stable header must also match the command, or the sample is unattributed. Held off = raw
interval - the sum of the quiet lengths of the passes it spans (its first pass's class, then
steady passes and the pass after any poll inside). A class's quiet length is the lower edge of
the histogram bin holding its median, except for steady passes when the mean derived from the
batch lengths lies inside that bin (`SCMI_PREEMPT_PASS_CHECK`, see `Baselines`); a bin edge can
be up to one bin width short. The sampling cadence is one quiet pass
of the class, which differs per class (`SCMI_PREEMPT_BASELINE`; `baseline_n=` counts a row's
samples per baseline composition), and k passes for a spanned interval, so rows are split by k
(`spans=`): quote spans=1; spans>=2 samples serve completeness. The checks certify the
accounting and the attribution of every entry, not an error bound on the subtraction: extra
time in an interrupted pass stays in its sample. In `wrapped` mode the
calibrated span = raw span - the stamp cost (an empty shared-SRAM call between two stamps) and
outside = held off - calibrated span. Rows print each of these inputs. The firmware's SCMI header
counts as evidence only when no IRQ57 ran between the end stamp and its read; `wrapped` samples
need it for the wrapper's span.

Exit status: 0 OK: no sanity check failed, no batch was rejected (even one without entries),
every IRQ57 entry of every measured window is a sample (boot included) or a counted trace
artifact, every planned stage finished and its targets have the planned number of
samples, the i2s rate was restored, the fixture finished and the UART log matches. 1: a sanity
check failed. 3 INCOMPLETE: anything else; the rows are still printed, with the counts of every
exclusion category on the REPORT line.

Usage: analyse.py RUN_DIR --uart UART0_LOG
"""

import argparse
import json
import math
import re
import sys
from pathlib import Path

# Header words, as in src/main.rs.
(MAGIC, VERSION, HEADER_WORDS, CAPACITY, RECORD_WORDS, STATE, MODE, BATCH, LIMIT, POLLS, NONCE, GAPS,
 REQUESTS_FIRST, REQUESTS_LAST, REQUESTS_BEFORE, REQUESTS_AFTER, SPURIOUS_BEFORE, SPURIOUS_AFTER,
 DUPLICATES_BEFORE, DUPLICATES_AFTER, WRAP_ENTRIES, ENTRIES53, STAMP_MIN, STAMP_MAX, MS_CYCLES, LENGTH_US,
 POLL_PASSES, CLASSES, BINS, BIN_SHIFT) = range(30)
LAYOUT = (int.from_bytes(b"SPRE", "little"), 3)
# Record words.
OVERFLOW, LONGEST = 32, 36
(GAP, END, INFO, START_BEFORE, START_AFTER, END_BEFORE, END_AFTER, EVIDENCE, HEADER, STATUS, SPAN,
 WRAP_HEADER, WRAP_ARG0, WRAP_ARG1) = range(14)
AFTER_RECORD, AFTER_POLL, STABLE, EDGE = 1, 2, 4, 8
CLASS_NAMES = {0: "steady", 1: "after-record", 2: "after-poll", 3: "after-record+poll"}
# Exclusion categories, in REPORT order.
CATEGORIES = ("merged", "ambiguous", "edge", "unattributed", "error", "no_baseline", "trace_unpaired",
              "rejected_batch", "outside_window", "irq53")

CYCLES_PER_US = 200
NS_PER_CYCLE = 1000 / CYCLES_PER_US
MS_TOLERANCE = 200  # cycles in 1 ms: 0.1 %
REQUESTS_SATURATED = 0xFFFF
MASK24 = 0xFF_FFFF
MODES = {0: "thread", 1: "handler", 2: "wrapped"}
CLOCK, BASE = 0x14, 0x10
MESSAGES = {
    (BASE, 0): "BASE_VERSION", (BASE, 1): "BASE_ATTRIBUTES", (BASE, 2): "BASE_MESSAGE_ATTRIBUTES",
    (BASE, 3): "BASE_DISCOVER_VENDOR", (BASE, 4): "BASE_DISCOVER_SUB_VENDOR",
    (BASE, 5): "BASE_DISCOVER_IMPL_VERSION", (BASE, 6): "BASE_DISCOVER_LIST_PROTOCOLS",
    (BASE, 7): "BASE_DISCOVER_AGENT",
    (CLOCK, 0): "VERSION", (CLOCK, 1): "ATTRIBUTES", (CLOCK, 2): "MESSAGE_ATTRIBUTES",
    (CLOCK, 3): "CLOCK_ATTRIBUTES", (CLOCK, 4): "RATE_DESCRIBE", (CLOCK, 5): "RATE_SET",
    (CLOCK, 6): "RATE_GET", (CLOCK, 7): "CONFIG_SET",
}
# SCMI clock IDs (rp1_hal::scmi::id).
CLOCK_NAMES = ["uart_apb", "uart", "sys", "slow_sys", "dma", "eth", "eth_tsu", "adc", "pwm0", "pwm1",
               "audio_out", "i2s"]
CLOCK_IDS = {name: i for i, name in enumerate(CLOCK_NAMES)}
# What one action of a stimulus makes Linux send, in order: (kind, clock, direction).
PATTERNS = {
    "config": [("CONFIG_SET", "uart", "on"), ("RATE_GET", "uart", "-"), ("CONFIG_SET", "uart", "off")],
    "rate-set": [("RATE_SET", "i2s", "-"), ("RATE_GET", "i2s", "-"), ("RATE_GET", "i2s", "-")],
}
# The rates RATE_GET answers for the clocks no stimulus sets (rp1_hal::scmi's board table).
CONSTANT_RATES = {"uart": 50_000_000, "sys": 200_000_000, "eth": 125_000_000}
U32 = 0xFFFF_FFFF
# Procedures copy this script alone, so it keeps its own UART helpers (as lab/labverify's).
ANSI = re.compile(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[ -/]*[0-~]")


def clean(data):
    """Bytes of a raw UART capture as text: ANSI sequences, CR and NUL removed."""
    return ANSI.sub(b"", data).replace(b"\r", b"").replace(b"\0", b"").decode(errors="replace")


def fields(text):
    """The `key=value` pairs of a marker line."""
    return dict(re.findall(r"(\w+)=(\S+)", text))


def count(word):
    """The request count of an entry word."""
    return word >> 16


def entries53(start, end):
    """IRQ53 entries between two entry words (the low half)."""
    return (end - start) & 0xFFFF


def decode(header):
    """(protocol, message id, token) of an SCMI message header."""
    return (header >> 10) & 0xFF, header & 0xFF, (header >> 18) & 0x3FF


def kind(protocol, message):
    return MESSAGES.get((protocol, message), f"pt{protocol:02x}_msg{message:02x}")


def payload_words(payload):
    return [int.from_bytes(bytes.fromhex(payload[i:i + 8]), "little") for i in range(0, len(payload) - 7, 8)]


def describe(t):
    """(kind, clock name or None, direction) of a traced transfer, from its request payload."""
    name = kind(t["pt"], t["msg"])
    words = payload_words(t["payload"]) if t.get("payload") else []
    clock_word = 1 if name == "RATE_SET" else 0
    clock = None
    if name in ("RATE_SET", "RATE_GET", "CONFIG_SET", "CLOCK_ATTRIBUTES", "RATE_DESCRIBE") and len(words) > clock_word:
        clock = CLOCK_NAMES[words[clock_word]] if words[clock_word] < len(CLOCK_NAMES) else f"id{words[clock_word]}"
    direction = "-"
    if name == "CONFIG_SET":
        direction = ("on" if words[1] & 1 else "off") if len(words) > 1 else "?"
    return name, clock, direction


def reply_in_request(linux, index, r, expected):
    """The known trace artifact: the traced request of a successful RATE_GET is one word that holds
    the low word of its reply, the rate, instead of the clock ID. The rate must be the one that
    `expected`'s clock has: for i2s that of the batch's last RATE_SET before it, otherwise the
    clock's constant rate. A clock whose rate is not known has no recognised artifact. The
    firmware's stable header and status in record `r` must be those of the same command."""
    t = linux[index]
    name, clock, _ = expected
    if name != "RATE_GET" or kind(t["pt"], t["msg"]) != name or t["status"] != 0:
        return False
    if decode(r[HEADER]) != (t["pt"], t["msg"], t["seq"] & 0x3FF) or r[STATUS] != 0:
        return False
    rate = CONSTANT_RATES.get(clock)
    if clock == "i2s":
        last = next((p for p in reversed(linux[:index]) if kind(p["pt"], p["msg"]) == "RATE_SET"), None)
        if last and last["status"] == 0 and describe(last) == ("RATE_SET", "i2s", "-"):
            rate = payload_words(last["payload"])[2]
    return rate is not None and t["payload"] == rate.to_bytes(4, "little").hex()


def percentile(values, q):
    """Nearest rank."""
    ordered = sorted(values)
    return ordered[max(0, math.ceil(q * len(ordered)) - 1)]


def summary(values):
    return min(values), percentile(values, 0.5), percentile(values, 0.99), max(values)


def hist_quantile(counts, q, width):
    """Lower edge, in cycles, of the bin holding quantile `q` of a histogram."""
    total = sum(counts)
    rank = max(1, math.ceil(q * total))
    seen = 0
    for i, n in enumerate(counts):
        seen += n
        if seen >= rank:
            return i * width
    raise ValueError("empty histogram")


class Baselines:
    """Quiet-pass histograms per mode and class, pooled over the batches of that mode, with the
    passes of LIMIT cycles or more (overflow) and the longest of them.

    A histogram bin is `width` cycles wide and gives only its lower edge. For the steady class
    the mean pass length is also derived from each mode's batches: their measured length
    (LENGTH_US at MS_CYCLES per ms), less the recorded intervals and the other classes' passes
    (at their bins' lower edges, or `width - 1` cycles above them for the lower bound), over the
    number of steady passes. A batch with lost records, LENGTH_US 0 or an overflowing pass leaves
    the mode without a derived mean."""

    def __init__(self):
        self.counts, self.overflow, self.longest = {}, {}, {}
        self.width, self.limit = 4, 1024
        # Per mode: [cycles, recorded cycles, other passes at lower edges, other passes,
        #            steady passes], or None once a batch cannot be accounted.
        self.accounts = {}

    def account(self, mode, header, histogram, records, lost):
        classes, bins, width = header[CLASSES], header[BINS], 1 << header[BIN_SHIFT]
        acc = self.accounts.setdefault(mode, [0, 0, 0, 0, 0])
        overflow = any(header[OVERFLOW + c] for c in range(classes))
        if acc is None or lost or not header[LENGTH_US] or overflow:
            self.accounts[mode] = None
            return
        counts = [histogram[c * bins:(c + 1) * bins] for c in range(classes)]
        acc[0] += header[LENGTH_US] * header[MS_CYCLES] / 1000
        acc[1] += sum(r[GAP] for r in records)
        acc[2] += sum(i * width * n for c in range(1, classes) for i, n in enumerate(counts[c]))
        acc[3] += sum(sum(counts[c]) for c in range(1, classes))
        acc[4] += sum(counts[0])

    def derived(self, mode):
        """(mean, lower bound) of the steady pass in cycles, or None."""
        acc = self.accounts.get(mode)
        if not acc or not acc[4]:
            return None
        cycles, recorded, others, n_others, steady = acc
        mean = (cycles - recorded - others) / steady
        return mean, mean - (self.width - 1) * n_others / steady

    def add(self, mode, header, histogram, records=(), lost=0):
        self.account(mode, header, histogram, records, lost)
        classes, bins = header[CLASSES], header[BINS]
        for c in range(classes):
            pooled = self.counts.setdefault((mode, c), [0] * bins)
            for i, n in enumerate(histogram[c * bins:(c + 1) * bins]):
                pooled[i] += n
            self.overflow[mode, c] = self.overflow.get((mode, c), 0) + header[OVERFLOW + c]
            self.longest[mode, c] = max(self.longest.get((mode, c), 0), header[LONGEST + c])
        self.width = 1 << header[BIN_SHIFT]
        self.limit = header[LIMIT]

    def get(self, mode, c):
        """The class's quiet-pass distribution, or None if it has no pass below LIMIT or its
        median is not below LIMIT."""
        counts = self.counts.get((mode, c))
        overflow = self.overflow.get((mode, c), 0)
        if not counts or not sum(counts) or sum(counts) <= overflow:
            return None
        q = lambda p: hist_quantile(counts + [overflow], p, self.width)
        longest = self.longest.get((mode, c), 0)
        out = {"n": sum(counts) + overflow, "min": q(0), "p50": q(0.5), "p99": q(0.99),
               "max": longest if overflow else q(1.0), "overflow": overflow}
        out["value"], out["derived"] = out["p50"], None
        if c == 0 and (derived := self.derived(mode)) is not None:
            mean, low = derived
            # Usable when every steady pass is in one bin and the derived range lies inside it.
            inside = out["min"] == out["max"] == out["p50"] and out["p50"] <= low <= mean < out["p50"] + self.width
            out["derived"] = (mean, low, inside)
            if inside:
                out["value"] = mean
        return out


class Tally:
    """Sanity problems, exclusion categories and missing items of the whole report."""

    def __init__(self):
        self.problems, self.missing = [], []
        self.categories = dict.fromkeys(CATEGORIES, 0)
        self.boot_errors = 0
        # Informational: the trace's request payload disagreed with the wrapper's capture.
        self.payload_mismatch = 0
        # Direct-mode commands left out of the rows for the known trace artifact (reply_in_request).
        self.trace_artifacts = 0
        # Batches rejected as a whole, counted apart from their entries: an empty one counts too.
        self.rejected_batches = 0

    def exclude(self, category, n=1):
        self.categories[category] += n

    def need(self, ok, text):
        if not ok:
            self.problems.append(text)
        return ok


def certified(r, end):
    return r[END_BEFORE] == r[END_AFTER] if end else r[START_BEFORE] == r[START_AFTER]


def evidence(r):
    """The firmware's header, status and wrapper data belong to the record's last IRQ57 entry."""
    return certified(r, True) and r[EVIDENCE] == r[END_AFTER]


def check_header(batch, nonce, tally):
    """Header checks; returns (in-window requests, rejected reason or None)."""
    h, name = batch["header"], batch["name"]
    need = lambda ok, text: tally.need(ok, f"{name}: {text}")
    need(tuple(h[:2]) == LAYOUT, "unexpected layout")
    need(h[NONCE] == nonce, f"nonce {h[NONCE]:08x}, run {nonce:08x}")
    boot = batch["mode"] == "boot"
    need(MODES.get(h[MODE]) == batch["mode"] or boot and h[MODE] == 0, f"header mode {h[MODE]}")
    need(h[GAPS] == len(batch["records"]) + batch["lost"], f"gaps={h[GAPS]} records={len(batch['records'])} lost={batch['lost']}")
    need(abs(h[MS_CYCLES] - 1000 * CYCLES_PER_US) <= MS_TOLERANCE, f"ms_cycles={h[MS_CYCLES]}")
    need(count(h[REQUESTS_LAST]) != REQUESTS_SATURATED, "the product's request count saturated")
    need(batch["lost"] == 0, f"lost={batch['lost']}")
    requests = (count(h[REQUESTS_LAST]) - count(h[REQUESTS_FIRST])) & 0xFFFF
    outside = ((count(h[REQUESTS_FIRST]) - h[REQUESTS_BEFORE]) + (h[REQUESTS_AFTER] - count(h[REQUESTS_LAST])))
    need(outside >= 0, f"request counts out of order: before {h[REQUESTS_BEFORE]}, window "
         f"{count(h[REQUESTS_FIRST])}..{count(h[REQUESTS_LAST])}, after {h[REQUESTS_AFTER]}")
    if batch["mode"] == "wrapped":
        need(h[WRAP_ENTRIES] == requests, f"wrapper_entries={h[WRAP_ENTRIES]} requests={requests}")
    duplicates = (h[DUPLICATES_AFTER] - h[DUPLICATES_BEFORE]) & U32
    spurious = (h[SPURIOUS_AFTER] - h[SPURIOUS_BEFORE]) & U32
    reason = None
    if h[ENTRIES53]:
        reason = f"{h[ENTRIES53]} IRQ53 entries"
    elif duplicates or spurious:
        reason = f"{duplicates} duplicate and {spurious} spurious IRQ57 entries"
    if not boot and outside > 0:
        tally.exclude("outside_window", outside)
        reason = reason or f"{outside} IRQ57 entries outside the window"
    return requests, outside, reason


def groups(batch, tally):
    """Records joined by uncertified boundaries: [(records, entries)], checked against the chain."""
    name, records, h = batch["name"], batch["records"], batch["header"]
    need = lambda ok, text: tally.need(ok, f"{name}: {text}")
    if not records:
        need(False, "no records (a batch has two edges)")
        return []
    need(records[0][INFO] & EDGE and records[-1][INFO] & EDGE and not any(r[INFO] & EDGE for r in records[1:-1]),
         "edges are not the first and the last record")
    need(records[0][START_BEFORE] == h[REQUESTS_FIRST] and records[-1][END_AFTER] == h[REQUESTS_LAST],
         "the edges do not hold the batch's first and last published word")
    out, current = [], [records[0]]
    for i in range(1, len(records)):
        r, q = records[i - 1], records[i]
        adjacent = (q[END] - q[GAP]) & MASK24 == r[END]
        if adjacent:
            need((q[START_BEFORE], q[START_AFTER]) == (r[END_BEFORE], r[END_AFTER]),
                 f"record {i}: start boundary differs from record {i - 1}'s end")
        else:
            need(r[END_BEFORE] == r[END_AFTER] == q[START_BEFORE] == q[START_AFTER],
                 f"record {i}: the published word moved between records {i - 1} and {i}")
        if adjacent and not certified(r, True):
            current.append(q)
        else:
            out.append(current)
            current = [q]
    out.append(current)
    result = []
    for g in out:
        entries = count(g[-1][END_BEFORE]) - count(g[0][START_AFTER])
        need(entries >= 0, "the request count went back in a record group")
        if not g[0][INFO] & EDGE and len(g) == 1 and g[0][START_BEFORE] == g[0][END_AFTER]:
            need(False, f"record {records.index(g[0])}: recorded although the entry word did not move "
                 "(the firmware records only intervals with entries)")
        if any(entries53(r[START_BEFORE], r[END_AFTER]) for r in g):
            tally.exclude("irq53", max(entries, 0))
            entries = -1  # rejected below
        result.append((g, entries))
    total = sum(count(g[-1][END_BEFORE]) - count(g[0][START_AFTER]) for g, _ in result)
    requests = (count(h[REQUESTS_LAST]) - count(h[REQUESTS_FIRST])) & 0xFFFF
    need(total == requests, f"record groups hold {total} requests, the window {requests}")
    return result


def spans(r):
    """(passes the interval spans, polls inside it after its first pass)."""
    return max(1, (r[INFO] >> 8) & 0xFF), (r[INFO] >> 16) & 0xFF


def baseline(baselines, mode, r):
    """The quiet time of the passes an interval spans: its first pass's class, then steady
    passes and the passes after a poll inside it. None if a class has no baseline."""
    k, polls = spans(r)
    parts = {}
    for c, n in ((r[INFO] & 3, 1), (0, k - 1 - polls), (AFTER_POLL, polls)):
        if n > 0:
            parts[c] = parts.get(c, 0) + n
    parts = list(parts.items())
    found = [(c, n, baselines.get(mode, c)) for c, n in parts]
    if any(b is None for _, _, b in found):
        return None
    return {"cycles": sum(n * b["value"] for _, n, b in found),
            "spread": sum(n * (b["max"] - b["min"]) for _, n, b in found),
            "text": "+".join(f"{CLASS_NAMES[c]}:{cycles_text(b['value'])}" + (f"x{n}" if n > 1 else "")
                             for c, n, b in found),
            "k": k}


def cycles_text(value):
    """A cycle count: an integer as is, a derived mean to three decimals."""
    return str(value) if isinstance(value, int) else f"{value:.3f}"


def checked_sample(tally, name, i, r, base, stamp=None):
    """Held off (and the wrapped span) of a sample; a negative value is a sanity failure."""
    held = r[GAP] - base["cycles"]
    ok = tally.need(held > 0, f"{name}: group {i}: held off {cycles_text(held)} cycles (raw {r[GAP]} - baseline "
                    f"{cycles_text(base['cycles'])})")
    if stamp is not None:
        span = r[SPAN] - stamp
        ok &= tally.need(0 < span <= held, f"{name}: group {i}: calibrated span {span} cycles (raw {r[SPAN]} - stamp "
                         f"{stamp}) outside 0..held off {held}")
    return ok


def interval(group, n):
    """('sample', record) or (category, None) of a record group with n IRQ57 entries."""
    if any(r[INFO] & EDGE for r in group):
        return "edge", None
    if len(group) > 1:
        return "ambiguous", None
    if n > 1:
        return "merged", None
    return "sample", group[0]


def clock_name(word):
    return CLOCK_NAMES[word] if word < len(CLOCK_NAMES) else f"id{word}"


def describe_args(name, arg0, arg1):
    """(kind, clock, direction) from the wrapper's capture of the first two request words."""
    if name in ("RATE_GET", "CLOCK_ATTRIBUTES", "RATE_DESCRIBE"):
        return name, clock_name(arg0), "-"
    if name == "CONFIG_SET":
        return name, clock_name(arg0), "on" if arg1 & 1 else "off"
    if name == "RATE_SET":
        return name, clock_name(arg1), "-"
    return name, None, "-"


def check_batch(batch, nonce, baselines, tally, samples, trace_id=None):
    """Pairs records with the trace and appends the samples. trace_id: the RP1 SCMI instance and
    command channel the collector identified."""
    name, mode, h = batch["name"], batch["mode"], batch["header"]
    need = lambda ok, text: tally.need(ok, f"{name}: {text}")
    requests, _, rejected = check_header(batch, nonce, tally)
    need(not batch["trace_loss"], f"trace incomplete: {batch['trace_loss']}")
    linux = batch["linux"]
    grouped = groups(batch, tally)
    if rejected:
        tally.exclude("rejected_batch", requests)
        tally.rejected_batches += 1
        print(f"SCMI_PREEMPT_REJECTED {name} {rejected}")
        return
    unpaired = batch.get("trace_problems") or [t["problem"] for t in linux if t.get("problem")]
    unpaired += [f"command on instance {t.get('instance')} channel {t.get('ch')}" for t in linux
                 if not t.get("problem") and (t.get("instance"), t.get("ch")) != trace_id]
    if unpaired:
        tally.rejected_batches += 1
        # Without a clean send order no command can be tied to an interval.
        tally.exclude("trace_unpaired", requests)
        print(f"SCMI_PREEMPT_REJECTED {name} trace events that do not pair: {unpaired[:3]}")
        return
    need(len(linux) == requests, f"Linux traced {len(linux)} commands, the window served {requests}")
    # The message kinds come from the begin events' headers; the clock and direction from the
    # request payload, which the trace can show wrongly (a179: one RATE_GET's dump held the
    # response), so they are checked per sample below.
    pattern = PATTERNS.get(batch["stimulus"]) or [("RATE_GET", batch["clock"], "-")]
    want = pattern * batch["actions"]
    got = [kind(t["pt"], t["msg"]) for t in linux]
    first = next((i for i, (a, b) in enumerate(zip(got, want)) if a != b[0]), None)
    need(got == [w[0] for w in want], f"Linux sent {len(got)} commands whose kinds are not {batch['actions']} x {pattern}"
         + (f" (first difference at {first})" if first is not None else ""))
    position = 0
    for i, (group, n) in enumerate(grouped):
        if n < 0:  # an IRQ53 in the group: excluded, its commands skipped
            position += count(group[-1][END_BEFORE]) - count(group[0][START_AFTER])
            continue
        paired = linux[position:position + n]
        expected = want[position] if position < len(want) else None
        position += n
        if len(paired) != n:
            break
        verdict, r = interval(group, n)
        if n == 0:
            continue
        if verdict != "sample":
            tally.exclude(verdict, n)
            continue
        t = paired[0]
        own = evidence(r)
        if own and r[INFO] & STABLE:
            pt, msg, token = decode(r[HEADER])
            need((pt, msg, token) == (t["pt"], t["msg"], t["seq"] & 0x3FF),
                 f"group {i}: header {kind(pt, msg)} token {token}, trace {kind(t['pt'], t['msg'])} seq {t['seq']}")
            need((r[STATUS] == 0) == (t["status"] == 0), f"group {i}: response status {r[STATUS]:#x}, Linux {t['status']}")
        traced = describe(t)
        artifact = False
        if mode == "wrapped":
            if not own:
                tally.exclude("unattributed")
                continue
            pt, msg, token = decode(r[WRAP_HEADER])
            need((pt, msg, token) == (t["pt"], t["msg"], t["seq"] & 0x3FF), f"group {i}: wrapper header differs from the trace")
            # The wrapper captured the request before the handler ran: that identity counts.
            identity = describe_args(kind(pt, msg), r[WRAP_ARG0], r[WRAP_ARG1])
            if not need(identity == expected, f"group {i}: the wrapper captured {identity}, the stimulus sends {expected}"):
                continue
            if traced != identity:
                tally.payload_mismatch += 1
        else:
            if not (own and r[INFO] & STABLE):
                # Only the trace would tie this interval to the command: not published.
                tally.exclude("unattributed")
                continue
            identity = traced
            artifact = reply_in_request(linux, position - 1, r, expected)
            if identity != expected and not artifact:
                # Only the trace names the clock here, and its payload is not this stimulus's
                # request: the sample cannot be attributed.
                tally.exclude("unattributed")
                continue
        if t["status"] != 0:
            tally.exclude("error")
            continue
        base = baseline(baselines, mode, r)
        if base is None:
            tally.exclude("no_baseline")
            continue
        if not checked_sample(tally, name, i, r, base, h[STAMP_MIN] if mode == "wrapped" else None):
            continue
        if artifact:
            # Every check passed, but the trace does not name its clock: not published.
            tally.trace_artifacts += 1
            continue
        message, clock, direction = identity
        samples.append({
            "mode": mode, "kind": message, "clock": clock, "dir": direction, "gap": r[GAP],
            "base": base, "span": r[SPAN] if mode == "wrapped" else None, "stamp": h[STAMP_MIN],
            "by": "firmware+trace" if own and r[INFO] & STABLE else "wrapper+trace", "status": "ok",
        })


def check_boot(batch, nonce, baselines, tally, samples):
    """The boot batch has no trace: a sample needs the firmware's own evidence."""
    h = batch["header"]
    requests, _, rejected = check_header(batch, nonce, tally)
    grouped = groups(batch, tally)
    print(f"SCMI_PREEMPT_BOOT coverage_from=first_stamp_after_ready requests_before={count(h[REQUESTS_FIRST])} "
          f"window={requests} after_window={h[REQUESTS_AFTER] - count(h[REQUESTS_LAST])}")
    if rejected:
        tally.exclude("rejected_batch", requests)
        tally.rejected_batches += 1
        print(f"SCMI_PREEMPT_REJECTED boot {rejected}")
        return
    for i, (group, n) in enumerate(grouped):
        verdict, r = interval(group, n)
        if n <= 0:
            continue
        if verdict != "sample":
            tally.exclude(verdict, n)
            continue
        if not (evidence(r) and r[INFO] & STABLE):
            tally.exclude("unattributed")
            continue
        base = baseline(baselines, "boot", r)
        if base is None:
            tally.exclude("no_baseline")
            continue
        if not checked_sample(tally, "boot", i, r, base):
            continue
        pt, msg, _ = decode(r[HEADER])
        # Linux probes optional messages at boot (HW 2026-12: two MESSAGE_ATTRIBUTES per boot
        # answer 0xffffffff, NOT_SUPPORTED): timed and attributed like any other, shown with
        # their status, not an exclusion.
        if r[STATUS] != 0:
            tally.boot_errors += 1
        samples.append({"mode": "boot", "kind": kind(pt, msg), "clock": "-", "dir": "-", "gap": r[GAP],
                        "base": base, "span": None, "stamp": 0, "by": "firmware",
                        "status": "ok" if r[STATUS] == 0 else f"{r[STATUS]:#x}"})


def trace_identity(meta, batches, tally):
    """(instance, channel) of the RP1 SCMI commands. Runs before the collector recorded the
    channel take the one channel their commands on the instance used."""
    instance, channel, source = meta.get("instance"), meta.get("channel"), "manifest"
    if channel is None:
        seen = {t.get("ch") for b in batches for t in (b.get("linux") or [])
                if t.get("instance") == instance and not t.get("problem")}
        channel, source = (seen.pop(), "inferred") if len(seen) == 1 else (None, "unknown")
    tally.need(instance is not None and channel is not None,
               f"the RP1 SCMI instance and channel are not known: {instance}, {channel}")
    print(f"SCMI_PREEMPT_TRACE instance={instance} channel={channel if channel is None else hex(channel)} source={source}")
    return instance, channel


def check_uart(text, meta, batches, tally):
    lines = text.splitlines()
    pick = lambda prefix: [fields(l) for l in lines if l.startswith(prefix)]
    ready, end, logged = pick("SCMI_PREEMPT_READY "), pick("SCMI_PREEMPT_END "), pick("SCMI_PREEMPT_BATCH ")
    nonce = f"{meta['nonce']:08x}"
    if len(ready) != 1 or ready[0].get("nonce") != nonce:
        tally.problems.append(f"uart: READY lines {[r.get('nonce') for r in ready]}, run nonce {nonce}")
    elif (ready[0].get("irq57_priority"), ready[0].get("handler_priority")) != ("6", "7"):
        tally.problems.append(f"uart: priorities {ready[0].get('irq57_priority')}/{ready[0].get('handler_priority')}")
    if len(end) != 1 or end[0].get("nonce") != nonce or end[0].get("batches") != str(len(batches)):
        (tally.problems if end else tally.missing).append(f"uart: END {end}, run nonce {nonce} and {len(batches)} batches")
    by_seq = {l.get("seq"): l for l in logged if l.get("nonce") == nonce}
    for batch in batches:
        h = batch["header"]
        line = by_seq.get(str(h[BATCH]))
        want = {"mode": str(h[MODE]), "gaps": str(h[GAPS]), "lost": str(batch["lost"]),
                "requests": str((count(h[REQUESTS_LAST]) - count(h[REQUESTS_FIRST])) & 0xFFFF), "irq53": str(h[ENTRIES53])}
        if line is None or any(line.get(k) != v for k, v in want.items()):
            tally.problems.append(f"uart: batch {h[BATCH]} logged {line}, saved {want}")
    if len(by_seq) != len(batches):
        tally.problems.append(f"uart: {len(by_seq)} BATCH lines of this nonce, saved {len(batches)}")
    if "panicked" in text or "PANIC" in text:
        tally.problems.append("uart: panic")


def check_manifest(meta, tally):
    """Stages, cleanup and completion as the collector recorded them; returns the planned targets."""
    targets = []
    if not meta.get("finished"):
        tally.missing.append("the campaign is not finished (no FINISH sent)")
    for i, run in enumerate(meta.get("runs", [])):
        if run.get("outcome") != "ok":
            tally.missing.append(f"run {i}: outcome {run.get('outcome')} {run.get('error', '')}".rstrip())
        for stage in run.get("stages", []):
            label = f"run {i} stage {stage['mode']}/{stage['stimulus']}/{stage['clock']}"
            if stage.get("state") != "done":
                tally.missing.append(f"{label}: {stage.get('state')} {stage.get('error', '')}".rstrip())
            targets += [dict(t, mode=stage["mode"]) for t in stage["targets"]]
        if run.get("needs_restore"):
            restore = run.get("restore")
            if not restore or not restore.get("ok"):
                tally.missing.append(f"run {i}: i2s rate not restored: {restore}")
            else:
                print(f"SCMI_PREEMPT_RESTORE run={i} initial={restore['initial']} restored={restore['restored']} "
                      f"cycles={restore['cycles']} "
                      + " ".join(f"{k}={v}" for k, v in sorted(restore.get("kernel", {}).items())))
    return targets


def ns(cycles):
    return round(cycles * NS_PER_CYCLE)


def report(batches, meta, uart=None):
    """Prints the report and returns the exit status."""
    tally, samples = Tally(), []
    nonce = meta["nonce"]
    sequences = [b["header"][BATCH] for b in batches]
    tally.need(sequences == list(range(len(batches))) and batches and batches[0]["mode"] == "boot",
               f"batch sequence {sequences[:8]}... is not 0, 1, 2, ... from the boot batch")
    targets = check_manifest(meta, tally)
    baselines = Baselines()
    for batch in batches:
        baselines.add(batch["mode"], batch["header"], batch["histogram"], batch["records"], batch["lost"])
    trace_id = trace_identity(meta, batches, tally)
    for batch in batches:
        if batch["mode"] == "boot":
            check_boot(batch, nonce, baselines, tally, samples)
        else:
            check_batch(batch, nonce, baselines, tally, samples, trace_id)
    if uart is None:
        tally.missing.append("no UART log")
    else:
        check_uart(clean(uart), meta, batches, tally)
    for mode in ("boot", *MODES.values()):
        shortest = min((s["gap"] for s in samples if s["mode"] == mode), default=None)
        for c, label in CLASS_NAMES.items():
            b = baselines.get(mode, c)
            if b is None:
                if baselines.counts.get((mode, c)) and sum(baselines.counts[mode, c]) + baselines.overflow.get((mode, c), 0):
                    print(f"SCMI_PREEMPT_BASELINE mode={mode} class={label} unusable overflow={baselines.overflow.get((mode, c), 0)}")
                continue
            if shortest is not None and b["max"] >= shortest:
                tally.missing.append(f"unexplained long pass: {mode}/{label} quiet pass of {b['max']} cycles without an "
                                     f"entry, the shortest IRQ57 interval {shortest}")
            print(f"SCMI_PREEMPT_BASELINE mode={mode} class={label} passes={b['n']} min_cyc={b['min']} "
                  f"p50_cyc={b['p50']} p99_cyc={b['p99']} max_cyc={b['max']} overflow={b['overflow']} "
                  f"bin_cyc={baselines.width} limit_cyc={baselines.limit} used_cyc={cycles_text(b['value'])}")
            if c == 0:
                derived = b["derived"]
                print(f"SCMI_PREEMPT_PASS_CHECK mode={mode} class={label} bin_cyc={b['p50']}..{b['p50'] + baselines.width - 1} "
                      + (f"derived_mean_cyc={derived[0]:.4f} derived_low_cyc={derived[1]:.4f} "
                         f"inside_bin={int(derived[2])} used={'derived' if derived[2] else 'bin_edge'}"
                         if derived else "derived=none used=bin_edge"))
    rows = {}
    for s in samples:
        rows.setdefault((s["mode"], s["kind"], s["clock"], s["dir"], s["status"], s["base"]["k"]), []).append(s)
    for (mode, message, clock, direction, status, k), group in sorted(rows.items()):
        raw = [s["gap"] for s in group]
        held = [s["gap"] - s["base"]["cycles"] for s in group]
        spread = sorted({s["base"]["spread"] for s in group})
        used = ",".join(sorted({s["base"]["text"] for s in group}))
        uses = ",".join(f"{sum(s['base']['text'] == t for s in group)}@{t}" for t in sorted({s["base"]["text"] for s in group}))
        lo, p50, p99, hi = summary(held)
        text = (f"SCMI_PREEMPT_ROW mode={mode} kind={message} clock={clock} dir={direction} status={status} spans={k} n={len(group)} "
                f"held_ns_min={ns(lo)} held_ns_p50={ns(p50)} held_ns_p99={ns(p99)} held_ns_max={ns(hi)} "
                f"raw_cyc_min={min(raw)} raw_cyc_p50={percentile(raw, 0.5)} raw_cyc_max={max(raw)} "
                f"baseline_cyc={used} baseline_n={uses} baseline_spread_cyc={spread[-1]} attributed={'+'.join(sorted({s['by'] for s in group}))}")
        text += " clock_source=" + {"boot": "none", "wrapped": "wrapper"}.get(mode, "trace-payload")
        if mode == "wrapped":
            span = [s["span"] for s in group]
            adjusted = [s["span"] - s["stamp"] for s in group]
            outside = [h - a for h, a in zip(held, adjusted)]
            a = summary(adjusted)
            text += (f" stamp_cyc={group[0]['stamp']} span_raw_ns_min={ns(min(span))} span_raw_ns_p50={ns(percentile(span, 0.5))} span_raw_ns_max={ns(max(span))}"
                     f" span_ns_min={ns(a[0])} span_ns_p50={ns(a[1])} span_ns_p99={ns(a[2])} span_ns_max={ns(a[3])}"
                     f" outside_span_ns_min={ns(min(outside))} outside_span_ns_p50={ns(percentile(outside, 0.5))}"
                     f" outside_span_ns_max={ns(max(outside))}")
        print(text)
    for target in targets:
        key = (target["mode"], target["kind"], target["clock"], target["dir"], "ok")
        n = sum(len(group) for row, group in rows.items() if row[:5] == key)
        if n < target["n"]:
            tally.missing.append(f"{'/'.join(key[:4])} n={n} want={target['n']}")
    if tally.rejected_batches:
        tally.missing.append(f"{tally.rejected_batches} rejected batches")
    excluded = sum(tally.categories.values())
    if excluded:
        tally.missing.append("excluded IRQ57 entries: " + " ".join(f"{k}={v}" for k, v in tally.categories.items() if v))
    for problem in tally.problems:
        print(f"SCMI_PREEMPT_SANITY_FAIL {problem}")
    for item in tally.missing:
        print(f"SCMI_PREEMPT_MISSING {item}")
    result, status = ("SANITY_FAIL", 1) if tally.problems else ("INCOMPLETE", 3) if tally.missing else ("OK", 0)
    print(f"SCMI_PREEMPT_REPORT result={result} batches={len(batches)} rows={len(rows)} samples={len(samples)} "
          + " ".join(f"{k}={v}" for k, v in tally.categories.items())
          + f" rejected_batches={tally.rejected_batches}"
          + f" boot_error_status={tally.boot_errors} trace_payload_mismatch={tally.payload_mismatch} trace_artifacts={tally.trace_artifacts} problems={len(tally.problems)} missing={len(tally.missing)} scope=diagnostic")
    return status


def load(directory):
    meta = json.loads((directory / "run.json").read_text())
    path = directory / "batches.jsonl"
    batches = [json.loads(line) for line in path.read_text().splitlines() if line] if path.exists() else []
    return meta, batches


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("run", type=Path, help="the directory collect.py wrote")
    parser.add_argument("--uart", type=Path, help="UART0 capture of the same boot (required for OK)")
    args = parser.parse_args()
    meta, batches = load(args.run)
    uart = args.uart.read_bytes() if args.uart else None
    sys.exit(report(batches, meta, uart))


if __name__ == "__main__":
    main()
