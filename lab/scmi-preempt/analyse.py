#!/usr/bin/env python3
"""Report how long IRQ57 held off proc0's sampler, per mode and SCMI message kind.

A diagnostic: it prints numbers and applies sanity checks only (records = IRQ57 entries = Linux's
traced transfers, no lost record, no stale header, the wrapper's entries, the clock rate). Exit
status: 0 OK, 1 a sanity check failed, 3 a requested stimulus has fewer records than requested.

Usage: analyse.py RUN_DIR [--uart UART0_LOG]
"""

import argparse
import json
import math
import re
import sys
from pathlib import Path

# Header words, as in src/main.rs.
(MAGIC, VERSION, HEADER_WORDS, CAPACITY, RECORD_WORDS, STATE, MODE, BATCH, THRESHOLD, POLLS, PASS_MIN,
 PASS_MAX, GAPS, REQUESTS_BEFORE, REQUESTS_AFTER, SPURIOUS_BEFORE, SPURIOUS_AFTER, DUPLICATES_BEFORE,
 DUPLICATES_AFTER, WRAP_ENTRIES, STAMP_MIN, STAMP_MAX, MS_CYCLES, LENGTH_US, POLL_PASSES) = range(25)
LAYOUT = (int.from_bytes(b"SPRE", "little"), 1)
# Record words.
GAP, END, HEADER_AFTER, STATUS_AFTER, BODY, WRAPS, WRAP_HEADER, WRAP_ARG = range(8)

CYCLES_PER_US = 200
NS_PER_CYCLE = 1000 / CYCLES_PER_US
MS_TOLERANCE = 200  # cycles in 1 ms: 0.1 %
MIN_RECORDS = 1000
MODES = {0: "thread", 1: "handler", 2: "wrapped"}
CLOCK, BASE = 0x14, 0x10
MESSAGES = {
    (BASE, 0): "BASE_VERSION", (BASE, 1): "BASE_ATTRIBUTES", (BASE, 2): "BASE_MESSAGE_ATTRIBUTES",
    (BASE, 3): "BASE_DISCOVER_VENDOR", (BASE, 4): "BASE_DISCOVER_SUB_VENDOR",
    (BASE, 5): "BASE_DISCOVER_IMPL_VERSION", (BASE, 6): "BASE_DISCOVER_LIST_PROTOCOLS",
    (CLOCK, 0): "VERSION", (CLOCK, 1): "ATTRIBUTES", (CLOCK, 2): "MESSAGE_ATTRIBUTES",
    (CLOCK, 3): "CLOCK_ATTRIBUTES", (CLOCK, 4): "RATE_DESCRIBE", (CLOCK, 5): "RATE_SET",
    (CLOCK, 6): "RATE_GET", (CLOCK, 7): "CONFIG_SET",
}
TARGET = {"rate-get": "RATE_GET", "config": "CONFIG_SET", "rate-set": "RATE_SET"}
# SCMI clock IDs (rp1_hal::scmi::id).
CLOCK_IDS = {name: i for i, name in enumerate(
    ["uart_apb", "uart", "sys", "slow_sys", "dma", "eth", "eth_tsu", "adc", "pwm0", "pwm1", "audio_out", "i2s"])}
# Messages whose first argument is the clock ID.
CLOCK_ARG = ("RATE_GET", "CONFIG_SET", "CLOCK_ATTRIBUTES", "RATE_DESCRIBE")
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


def kind(header):
    protocol, message, _ = decode(header)
    return MESSAGES.get((protocol, message), f"pt{protocol:02x}_msg{message:02x}")


def percentile(values, q):
    """Nearest rank."""
    ordered = sorted(values)
    return ordered[max(0, math.ceil(q * len(ordered)) - 1)]


def summary(values):
    return min(values), percentile(values, 0.5), percentile(values, 0.99), max(values)


def batch_clock(batch, name):
    """The clock a record of message `name` is for, from the batch's stimulus."""
    stimulus = batch["stimulus"]
    if stimulus == "rate-get" and name == "RATE_GET":
        return batch["clock"]
    if stimulus == "config" and name in ("CONFIG_SET", "RATE_GET"):
        return "uart"
    if stimulus == "rate-set" and name in ("RATE_SET", "RATE_GET"):
        return "i2s"
    return "-"


def check_batch(batch, problems):
    """Sanity checks of one batch. Appends to `problems`."""
    h, records, name = batch["header"], batch["records"], batch["name"]
    boot = batch["mode"] == "boot"

    def need(ok, text):
        if not ok:
            problems.append(f"{name}: {text}")

    need(tuple(h[:2]) == LAYOUT, "unexpected layout")
    need(MODES.get(h[MODE]) == batch["mode"] or boot and h[MODE] == 0, f"header mode {h[MODE]}")
    irq57 = ((h[REQUESTS_AFTER] - h[REQUESTS_BEFORE]) + (h[SPURIOUS_AFTER] - h[SPURIOUS_BEFORE])) & U32
    requests = (h[REQUESTS_AFTER] - h[REQUESTS_BEFORE]) & U32
    need(h[GAPS] == len(records) + batch["lost"], f"gaps={h[GAPS]} records={len(records)} lost={batch['lost']}")
    need(h[GAPS] == irq57, f"gaps={h[GAPS]} irq57_entries={irq57}")
    need(abs(h[MS_CYCLES] - 1000 * CYCLES_PER_US) <= MS_TOLERANCE, f"ms_cycles={h[MS_CYCLES]}")
    need(h[PASS_MAX] <= h[THRESHOLD], f"pass_max={h[PASS_MAX]} above the threshold")
    if boot:
        return
    need(batch["lost"] == 0, f"lost={batch['lost']}")
    need(not batch["trace_lost"], "the Linux trace lost events")
    traced = sum(batch["linux"].values())
    need(traced == requests, f"linux_transfers={traced} requests={requests}")
    previous = None
    for i, r in enumerate(records):
        protocol, _, token = decode(r[HEADER_AFTER])
        need(protocol == CLOCK, f"record {i}: protocol {protocol:#x}")
        need(token != previous, f"record {i}: stale header (token {token} again)")
        previous = token
        if batch["mode"] == "wrapped":
            need(r[WRAPS] == 1, f"record {i}: {r[WRAPS]} wrapper entries in one gap")
            need(r[WRAP_HEADER] == r[HEADER_AFTER], f"record {i}: wrapper header differs")
            message = kind(r[HEADER_AFTER])
            clock = batch_clock(batch, message)
            if message in CLOCK_ARG and clock in CLOCK_IDS:
                need(r[WRAP_ARG] == CLOCK_IDS[clock], f"record {i}: {message} for clock {r[WRAP_ARG]}, not {clock}")
        else:
            need(r[WRAPS] == 0, f"record {i}: wrapper entries in mode {batch['mode']}")
    if batch["mode"] == "wrapped":
        need(h[WRAP_ENTRIES] == irq57, f"wrapper_entries={h[WRAP_ENTRIES]} irq57_entries={irq57}")


def rows(batches):
    """{(mode, kind, clock): {"held": [...], "gap": [...], "body": [...], "overhead": [...]}}"""
    out = {}
    for batch in batches:
        h = batch["header"]
        for r in batch["records"]:
            message = kind(r[HEADER_AFTER])
            row = out.setdefault((batch["mode"], message, batch_clock(batch, message)),
                                 {"held": [], "gap": [], "body": [], "overhead": []})
            held = r[GAP] - h[PASS_MIN]
            row["gap"].append(r[GAP])
            row["held"].append(held)
            if batch["mode"] == "wrapped":
                body = r[BODY] - h[STAMP_MIN]
                row["body"].append(body)
                row["overhead"].append(held - body)
    return out


def ns(cycles):
    return round(cycles * NS_PER_CYCLE)


def report(batches, run, uart=None):
    """Prints the report and returns the exit status."""
    problems = []
    for batch in batches:
        check_batch(batch, problems)
    if uart is not None:
        text = clean(uart)
        ready = [l for l in text.splitlines() if l.startswith("SCMI_PREEMPT_READY ")]
        end = [l for l in text.splitlines() if l.startswith("SCMI_PREEMPT_END ")]
        lines = [l for l in text.splitlines() if l.startswith("SCMI_PREEMPT_BATCH ")]
        if len(ready) != 1 or len(end) != 1:
            problems.append(f"uart: {len(ready)} READY and {len(end)} END lines")
        else:
            f = fields(ready[0])
            if (f.get("irq57_priority"), f.get("handler_priority")) != ("6", "7"):
                problems.append(f"uart: priorities {f.get('irq57_priority')}/{f.get('handler_priority')}")
            if fields(end[0]).get("batches") != str(len(batches)):
                problems.append(f"uart: END batches={fields(end[0]).get('batches')}, saved {len(batches)}")
        if len(lines) != len(batches):
            problems.append(f"uart: {len(lines)} BATCH lines, saved {len(batches)}")
        if "panicked" in text or "PANIC" in text:
            problems.append("uart: panic")
    for batch in batches:
        h = batch["header"]
        print(f"SCMI_PREEMPT_BATCH name={batch['name']} mode={batch['mode']} stimulus={batch['stimulus']} "
              f"clock={batch['clock']} records={len(batch['records'])} lost={batch['lost']} "
              f"pass_min={h[PASS_MIN]} pass_max={h[PASS_MAX]} ms_cycles={h[MS_CYCLES]} "
              f"linux={','.join(f'{k}={v}' for k, v in sorted((batch['linux'] or {}).items())) or '-'}")
    table = rows(batches)
    for (mode, message, clock), row in sorted(table.items()):
        lo, p50, p99, hi = summary(row["held"])
        text = (f"SCMI_PREEMPT_ROW mode={mode} kind={message} clock={clock} n={len(row['held'])} "
                f"held_ns_min={ns(lo)} held_ns_p50={ns(p50)} held_ns_p99={ns(p99)} held_ns_max={ns(hi)} "
                f"gap_cyc_max={max(row['gap'])}")
        if row["body"]:
            b = summary(row["body"])
            o = summary(row["overhead"])
            text += (f" body_ns_min={ns(b[0])} body_ns_p50={ns(b[1])} body_ns_p99={ns(b[2])} body_ns_max={ns(b[3])}"
                     f" outside_body_ns_min={ns(o[0])} outside_body_ns_p50={ns(o[1])} outside_body_ns_max={ns(o[3])}")
        print(text)
    missing = []
    for mode in run["modes"]:
        for stimulus in run["stimuli"]:
            clocks = run["clocks"] if stimulus == "rate-get" else [batch_clock({"stimulus": stimulus, "clock": "-"},
                                                                               TARGET[stimulus])]
            for clock in clocks:
                n = len(table.get((mode, TARGET[stimulus], clock), {"held": []})["held"])
                if n < min(MIN_RECORDS, run["per_kind"]):
                    missing.append(f"{mode}/{TARGET[stimulus]}/{clock} n={n}")
    for problem in problems:
        print(f"SCMI_PREEMPT_SANITY_FAIL {problem}")
    for item in missing:
        print(f"SCMI_PREEMPT_MISSING {item}")
    result, status = ("SANITY_FAIL", 1) if problems else ("INCOMPLETE", 3) if missing else ("OK", 0)
    print(f"SCMI_PREEMPT_REPORT result={result} batches={len(batches)} rows={len(table)} "
          f"problems={len(problems)} missing={len(missing)} scope=diagnostic")
    return status


def load(directory):
    run = json.loads((directory / "run.json").read_text())
    batches = [json.loads(line) for line in (directory / "batches.jsonl").read_text().splitlines() if line]
    return run, batches


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("run", type=Path, help="the directory collect.py wrote")
    parser.add_argument("--uart", type=Path, help="UART0 capture of the same boot")
    args = parser.parse_args()
    run, batches = load(args.run)
    uart = args.uart.read_bytes() if args.uart else None
    sys.exit(report(batches, run, uart))


if __name__ == "__main__":
    main()
