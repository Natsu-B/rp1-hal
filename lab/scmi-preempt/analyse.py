#!/usr/bin/env python3
"""Report how long IRQ57 held off proc0's sampler, per mode and SCMI message.

A diagnostic: it prints numbers and applies sanity checks only. A sample is one interval of the
sampler that held exactly one IRQ57 entry (the product's request count rose by one) and no IRQ53,
paired one-to-one, in order, with one of Linux's traced transfers; the trace gives its message,
clock and direction (from the request payload) and its result. An interval with more entries is
reported as merged and is not a sample. Held off = the interval minus the median quiet pass of
its own class (what else lay between the two stamps: nothing, a record push, a command poll).

Exit status: 0 OK (every check holds and every requested target has its requested number of
successful samples); 1 a sanity check failed; 3 INCOMPLETE (a target is short, or the boot
batch is partial).

Usage: analyse.py RUN_DIR [--uart UART0_LOG]
"""

import argparse
import json
import math
import re
import sys
from pathlib import Path

# Header words, as in src/main.rs.
(MAGIC, VERSION, HEADER_WORDS, CAPACITY, RECORD_WORDS, STATE, MODE, BATCH, THRESHOLD, POLLS, NONCE, GAPS,
 REQUESTS_FIRST, REQUESTS_LAST, REQUESTS_BEFORE, REQUESTS_AFTER, SPURIOUS_BEFORE, SPURIOUS_AFTER,
 DUPLICATES_BEFORE, DUPLICATES_AFTER, WRAP_ENTRIES, ENTRIES53, STAMP_MIN, STAMP_MAX, MS_CYCLES, LENGTH_US,
 POLL_PASSES, CLASSES, BINS, BIN_SHIFT) = range(30)
LAYOUT = (int.from_bytes(b"SPRE", "little"), 2)
# Record words.
GAP, END, INFO, HEADER, STATUS, SPAN, WRAPS, WRAP_HEADER, WRAP_ARG0, WRAP_ARG1 = range(10)
AFTER_RECORD, AFTER_POLL = 1, 2
CLASS_NAMES = {0: "steady", 1: "after-record", 2: "after-poll", 3: "after-record+poll"}

CYCLES_PER_US = 200
NS_PER_CYCLE = 1000 / CYCLES_PER_US
MS_TOLERANCE = 200  # cycles in 1 ms: 0.1 %
REQUESTS_SATURATED = 0xFFFF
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
U32 = 0xFFFF_FFFF
# Procedures copy this script alone, so it keeps its own UART helpers (as lab/labverify's).
ANSI = re.compile(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[ -/]*[0-~]")


def clean(data):
    """Bytes of a raw UART capture as text: ANSI sequences, CR and NUL removed."""
    return ANSI.sub(b"", data).replace(b"\r", b"").replace(b"\0", b"").decode(errors="replace")


def fields(text):
    """The `key=value` pairs of a marker line."""
    return dict(re.findall(r"(\w+)=(\S+)", text))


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
    """Quiet-pass histograms per mode and class, pooled over the batches of that mode."""

    def __init__(self):
        self.counts = {}
        self.width, self.threshold = 2, 256

    def add(self, mode, header, histogram):
        classes, bins = header[CLASSES], header[BINS]
        for c in range(classes):
            pooled = self.counts.setdefault((mode, c), [0] * bins)
            for i, n in enumerate(histogram[c * bins:(c + 1) * bins]):
                pooled[i] += n
        self.width = 1 << header[BIN_SHIFT]
        self.threshold = header[THRESHOLD]

    def get(self, mode, c):
        counts = self.counts.get((mode, c))
        if not counts or not sum(counts):
            return None
        q = lambda p: hist_quantile(counts, p, self.width)
        return {"n": sum(counts), "min": q(0), "p50": q(0.5), "p99": q(0.99), "max": q(1.0)}


def check_header(batch, nonce, problems):
    h, name = batch["header"], batch["name"]

    def need(ok, text):
        if not ok:
            problems.append(f"{name}: {text}")

    need(tuple(h[:2]) == LAYOUT, "unexpected layout")
    need(h[NONCE] == nonce, f"nonce {h[NONCE]:08x}, run {nonce:08x}")
    boot = batch["mode"] == "boot"
    need(MODES.get(h[MODE]) == batch["mode"] or boot and h[MODE] == 0, f"header mode {h[MODE]}")
    need(h[GAPS] == len(batch["records"]) + batch["lost"], f"gaps={h[GAPS]} records={len(batch['records'])} lost={batch['lost']}")
    need(abs(h[MS_CYCLES] - 1000 * CYCLES_PER_US) <= MS_TOLERANCE, f"ms_cycles={h[MS_CYCLES]}")
    need(h[REQUESTS_LAST] != REQUESTS_SATURATED, "the product's request count saturated")
    need(h[ENTRIES53] == 0, f"{h[ENTRIES53]} IRQ53 entries")
    duplicates = (h[DUPLICATES_AFTER] - h[DUPLICATES_BEFORE]) & U32
    spurious = (h[SPURIOUS_AFTER] - h[SPURIOUS_BEFORE]) & U32
    need(duplicates == 0 and spurious == 0, f"{duplicates} duplicate and {spurious} spurious IRQ57 entries")
    requests = (h[REQUESTS_LAST] - h[REQUESTS_FIRST]) & 0xFFFF
    if not boot:
        need((h[REQUESTS_AFTER] - h[REQUESTS_BEFORE]) & U32 == requests,
             f"requests {(h[REQUESTS_AFTER] - h[REQUESTS_BEFORE]) & U32} around the batch, {requests} sampled")
    if batch["mode"] == "wrapped":
        need(h[WRAP_ENTRIES] == requests, f"wrapper_entries={h[WRAP_ENTRIES]} requests={requests}")
    return requests


def intervals(batch, problems):
    """(record, requests in its interval, 'sample'|'merged') for each record; checks the sum."""
    name, out, total = batch["name"], [], 0
    previous = None
    for i, r in enumerate(batch["records"]):
        info = r[INFO]
        n, irq53 = (info >> 8) & 0xFF, (info >> 16) & 0xFF
        if irq53:
            problems.append(f"{name}: record {i}: {irq53} IRQ53 entries")
        if n == 0:
            # The count of an IRQ57 that came right after the previous record's stamp, before its
            # count was read, went to that record: both intervals hold two entries together.
            if previous is not None and previous[1] >= 2 and info & AFTER_RECORD:
                out[-1] = (previous[0], previous[1], "merged")
                out.append((r, 0, "merged"))
            else:
                problems.append(f"{name}: record {i}: a gap without an IRQ57 entry")
                out.append((r, 0, "unexplained"))
        else:
            out.append((r, n, "sample" if n == 1 else "merged"))
        if batch["mode"] == "wrapped" and r[WRAPS] != n:
            problems.append(f"{name}: record {i}: {r[WRAPS]} wrapper entries, {n} requests")
        elif batch["mode"] != "wrapped" and r[WRAPS]:
            problems.append(f"{name}: record {i}: wrapper entries in mode {batch['mode']}")
        total += n
        previous = out[-1]
    return out, total


def check_batch(batch, nonce, baselines, problems, samples, merged):
    """Pairs records with the trace and appends the samples."""
    name, mode, h = batch["name"], batch["mode"], batch["header"]
    requests = check_header(batch, nonce, problems)
    need = lambda ok, text: ok or problems.append(f"{name}: {text}")
    need(batch["lost"] == 0, f"lost={batch['lost']}")
    need(not batch["trace_loss"], f"trace incomplete: {batch['trace_loss']}")
    rows, total = intervals(batch, problems)
    need(total == requests, f"records hold {total} requests, the batch {requests}")
    linux = batch["linux"]
    need(len(linux) == requests, f"Linux traced {len(linux)} transfers, the batch served {requests}")
    need(all(t["status"] is not None for t in linux), "a traced transfer has no end")
    pattern = PATTERNS.get(batch["stimulus"]) or [("RATE_GET", batch["clock"], "-")]
    got = [describe(t) for t in linux]
    want = pattern * batch["actions"]
    need(got == want, f"Linux sent {len(got)} transfers that are not {batch['actions']} x {pattern}"
         + (f" (first difference at {next(i for i, (a, b) in enumerate(zip(got, want)) if a != b)})"
            if any(a != b for a, b in zip(got, want)) else ""))
    position = 0
    for i, (r, n, verdict) in enumerate(rows):
        paired = linux[position:position + n]
        position += n
        if len(paired) != n:
            break
        info = r[INFO]
        stable = bool(info & 4)
        if n == 1:
            t = paired[0]
            if stable:
                pt, msg, token = decode(r[HEADER])
                need((pt, msg, token) == (t["pt"], t["msg"], t["seq"] & 0x3FF),
                     f"record {i}: header {kind(pt, msg)} token {token}, trace {kind(t['pt'], t['msg'])} seq {t['seq']}")
                need((r[STATUS] == 0) == (t["status"] == 0),
                     f"record {i}: response status {r[STATUS]:#x}, Linux {t['status']}")
            if mode == "wrapped":
                pt, msg, token = decode(r[WRAP_HEADER])
                need((pt, msg, token) == (t["pt"], t["msg"], t["seq"] & 0x3FF), f"record {i}: wrapper header differs from the trace")
                expected = payload_words(t["payload"] or "")[:2]
                need([r[WRAP_ARG0], r[WRAP_ARG1]][:len(expected)] == expected,
                     f"record {i}: wrapper arguments {r[WRAP_ARG0]:#x} {r[WRAP_ARG1]:#x}, trace payload {expected}")
        if verdict != "sample":
            merged[mode] = merged.get(mode, 0) + 1
            continue
        message, clock, direction = describe(paired[0])
        base = baselines.get(mode, info & 3)
        samples.append({
            "mode": mode, "kind": message, "clock": clock or "?", "dir": direction, "gap": r[GAP],
            "class": info & 3, "base": base, "span": r[SPAN] if mode == "wrapped" else None,
            "stamp": h[STAMP_MIN], "ok": paired[0]["status"] == 0, "by": "firmware+trace" if stable else "trace",
        })


def check_boot(batch, nonce, baselines, problems, samples, partial):
    """The boot batch has no trace: a sample needs a stable firmware header."""
    requests = check_header(batch, nonce, problems)
    rows, total = intervals(batch, problems)
    if batch["lost"]:
        partial.append(f"boot lost={batch['lost']}")
    elif total != requests:
        problems.append(f"boot: records hold {total} requests, the batch {requests}")
    unattributed = 0
    for r, n, verdict in rows:
        if verdict != "sample":
            continue
        if not r[INFO] & 4:
            unattributed += 1
            continue
        pt, msg, _ = decode(r[HEADER])
        samples.append({"mode": "boot", "kind": kind(pt, msg), "clock": "-", "dir": "-", "gap": r[GAP],
                        "class": r[INFO] & 3, "base": baselines.get("boot", r[INFO] & 3), "span": None, "stamp": 0,
                        "ok": r[STATUS] == 0, "by": "firmware"})
    merged = sum(1 for _, _, v in rows if v == "merged")
    if unattributed or merged:
        partial.append(f"boot unattributed={unattributed} merged={merged}")


def check_uart(text, meta, batches, problems):
    lines = text.splitlines()
    pick = lambda prefix: [fields(l) for l in lines if l.startswith(prefix)]
    ready, end, logged = pick("SCMI_PREEMPT_READY "), pick("SCMI_PREEMPT_END "), pick("SCMI_PREEMPT_BATCH ")
    nonce = f"{meta['nonce']:08x}"
    if len(ready) != 1 or ready[0].get("nonce") != nonce:
        problems.append(f"uart: READY lines {[r.get('nonce') for r in ready]}, run nonce {nonce}")
    elif (ready[0].get("irq57_priority"), ready[0].get("handler_priority")) != ("6", "7"):
        problems.append(f"uart: priorities {ready[0].get('irq57_priority')}/{ready[0].get('handler_priority')}")
    if meta.get("finished"):
        if len(end) != 1 or end[0].get("nonce") != nonce or end[0].get("batches") != str(len(batches)):
            problems.append(f"uart: END {end}, run nonce {nonce} and {len(batches)} batches")
    by_seq = {l.get("seq"): l for l in logged if l.get("nonce") == nonce}
    for batch in batches:
        h = batch["header"]
        line = by_seq.get(str(h[BATCH]))
        want = {"mode": str(h[MODE]), "gaps": str(h[GAPS]), "lost": str(batch["lost"]),
                "requests": str((h[REQUESTS_LAST] - h[REQUESTS_FIRST]) & 0xFFFF), "irq53": str(h[ENTRIES53])}
        if line is None or any(line.get(k) != v for k, v in want.items()):
            problems.append(f"uart: batch {h[BATCH]} logged {line}, saved {want}")
    if len(by_seq) != len(batches):
        problems.append(f"uart: {len(by_seq)} BATCH lines of this nonce, saved {len(batches)}")
    if "panicked" in text or "PANIC" in text:
        problems.append("uart: panic")


def ns(cycles):
    return round(cycles * NS_PER_CYCLE)


def report(batches, meta, uart=None):
    """Prints the report and returns the exit status."""
    problems, partial, samples, merged = [], [], [], {}
    nonce = meta["nonce"]
    sequences = [b["header"][BATCH] for b in batches]
    if sequences != sorted(set(sequences)) or not batches or batches[0]["mode"] != "boot":
        problems.append(f"batch sequence {sequences[:5]}... not increasing from the boot batch")
    baselines = Baselines()
    for batch in batches:
        baselines.add(batch["mode"], batch["header"], batch["histogram"])
    for batch in batches:
        if batch["mode"] == "boot":
            check_boot(batch, nonce, baselines, problems, samples, partial)
        else:
            check_batch(batch, nonce, baselines, problems, samples, merged)
    if uart is not None:
        check_uart(clean(uart), meta, batches, problems)
    for run in meta["runs"]:
        rate = run.get("rate_set")
        if rate is not None:
            if rate["restored"] != rate["initial"]:
                problems.append(f"i2s rate {rate['restored']} after the run, {rate['initial']} before")
            print(f"SCMI_PREEMPT_KERNEL_LOG cycles={rate['cycles']} "
                  + " ".join(f"{k}={v}" for k, v in sorted(rate["kernel"].items())))
    for mode in ("boot", *MODES.values()):
        for c, label in CLASS_NAMES.items():
            b = baselines.get(mode, c)
            if b is None:
                continue
            if b["max"] >= baselines.threshold * 3 // 4:
                problems.append(f"baseline {mode}/{label}: quiet passes up to {b['max']} cycles, threshold {baselines.threshold}")
            print(f"SCMI_PREEMPT_BASELINE mode={mode} class={label} passes={b['n']} min_cyc={b['min']} "
                  f"p50_cyc={b['p50']} p99_cyc={b['p99']} max_cyc={b['max']} bin_cyc={baselines.width}")
    groups, excluded = {}, {"error": 0, "no_baseline": 0}
    for s in samples:
        if not s["ok"]:
            excluded["error"] += 1
            continue
        if s["base"] is None:
            excluded["no_baseline"] += 1
            continue
        groups.setdefault((s["mode"], s["kind"], s["clock"], s["dir"]), []).append(s)
    for (mode, message, clock, direction), rows in sorted(groups.items()):
        raw = [s["gap"] for s in rows]
        held = [s["gap"] - s["base"]["p50"] for s in rows]
        lo, p50, p99, hi = summary(held)
        text = (f"SCMI_PREEMPT_ROW mode={mode} kind={message} clock={clock} dir={direction} n={len(rows)} "
                f"held_ns_min={ns(lo)} held_ns_p50={ns(p50)} held_ns_p99={ns(p99)} held_ns_max={ns(hi)} "
                f"raw_cyc_min={min(raw)} raw_cyc_p50={percentile(raw, 0.5)} raw_cyc_max={max(raw)} "
                f"attributed={'+'.join(sorted({s['by'] for s in rows}))}")
        if mode == "boot":
            text += " clock_source=none" + (f" validity=partial({'; '.join(partial)})" if partial else "")
        else:
            text += f" clock_source={'trace-payload' if clock != '?' else 'none'}"
        if mode == "wrapped":
            span = [s["span"] for s in rows]
            adjusted = [s["span"] - s["stamp"] for s in rows]
            outside = [h - a for h, a in zip(held, adjusted)]
            a = summary(adjusted)
            text += (f" span_raw_ns_min={ns(min(span))} span_raw_ns_p50={ns(percentile(span, 0.5))} span_raw_ns_max={ns(max(span))}"
                     f" span_ns_min={ns(a[0])} span_ns_p50={ns(a[1])} span_ns_p99={ns(a[2])} span_ns_max={ns(a[3])}"
                     f" outside_span_ns_min={ns(min(outside))} outside_span_ns_p50={ns(percentile(outside, 0.5))}"
                     f" outside_span_ns_max={ns(max(outside))}")
        print(text)
    missing = []
    for target in meta["targets"]:
        key = (target["mode"], target["kind"], target["clock"], target["dir"])
        n = len(groups.get(key, []))
        if n < target["n"]:
            missing.append(f"{'/'.join(key)} n={n} want={target['n']}")
    missing += partial
    for problem in problems:
        print(f"SCMI_PREEMPT_SANITY_FAIL {problem}")
    for item in missing:
        print(f"SCMI_PREEMPT_MISSING {item}")
    result, status = ("SANITY_FAIL", 1) if problems else ("INCOMPLETE", 3) if missing else ("OK", 0)
    print(f"SCMI_PREEMPT_REPORT result={result} batches={len(batches)} rows={len(groups)} samples={sum(map(len, groups.values()))} "
          f"merged={sum(merged.values())} error_responses={excluded['error']} no_baseline={excluded['no_baseline']} "
          f"problems={len(problems)} missing={len(missing)} scope=diagnostic")
    return status


def load(directory):
    meta = json.loads((directory / "run.json").read_text())
    batches = [json.loads(line) for line in (directory / "batches.jsonl").read_text().splitlines() if line]
    return meta, batches


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("run", type=Path, help="the directory collect.py wrote")
    parser.add_argument("--uart", type=Path, help="UART0 capture of the same boot")
    args = parser.parse_args()
    meta, batches = load(args.run)
    uart = args.uart.read_bytes() if args.uart else None
    sys.exit(report(batches, meta, uart))


if __name__ == "__main__":
    main()
