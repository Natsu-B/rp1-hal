#!/usr/bin/env python3
"""Verify the V7 UART0 and Linux-client markers of one image."""

import argparse
import datetime
import json
import re
import time
from pathlib import Path


# One UART0 line per prefix, in this order, with exactly this value.
START = ("PLAT_INIT ", r"ok=1 .+")
PROBES = (
    ("proc0 ready ", "private=7 bss=0x0"),
    ("proc0 spi0 ", r"10000000 Hz id=\[[0-9a-f]{1,2}, [0-9a-f]{1,2}\]"),
    ("proc1 ready ", "private=7 bss=0x0"),
    ("proc1 temp_mc=", r"-?\d+"),
)
QUEUE = ("proc0 received ", "42")
HELLO = "hello from RP1 proc0"
BOOT_MARKERS = (HELLO, START[0])
# A reset can splice a named exception onto a cut line. A word followed by `=` is a key=value field
# (`stalled=0`, `fault=0`), not a marker.
FAULT = re.compile(
    r"(?:EXAMPLE_FAIL|STALL|HardFault|MemManage|BusFault|UsageFault|panic|\bfault\b)(?!\w*=)", re.I
)
# The first client starts at least this long after the capture received PLAT_INIT.
LATE_OPEN_S = 10
OPEN_MARGIN_S = 1


def ordered(path, patterns, lines=None):
    if lines is None:
        lines = path.read_text(errors="replace").splitlines()
    last = -1
    for pattern in patterns:
        matches = [i for i, line in enumerate(lines) if re.fullmatch(pattern, line)]
        if len(matches) != 1 or matches[0] <= last:
            raise ValueError(f"{path.name}: missing, repeated or unordered {pattern}")
        last = matches[0]
    if any(FAULT.search(line) for line in lines):
        raise ValueError(f"{path.name}: fault marker")


# As the runner's console_log.py prints uart0.clean.
ANSI = re.compile(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[ -/]*[0-~]")


def clean(data):
    return ANSI.sub(b"", data).replace(b"\r", b"").replace(b"\0", b"").decode(errors="replace")


def jsonl(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def booted_uart0(log):
    """Check ambiguous receive times and return the lines after force-boot returned."""
    run = log / "continuous"
    raw = (run / "uart0.raw").read_bytes()
    reboots = [event for event in jsonl(run / "events.jsonl")
               if event.get("command") == "force-boot"]
    ends = [event for event in reboots if event["kind"] == "esp_command_end"]
    if len(ends) != 1:
        raise ValueError(f"uart0.raw: expected one force-boot, found {len(ends)}")
    if ends[0]["rc"] != 0:
        raise ValueError(f"uart0.raw: force-boot returned {ends[0]['rc']}")
    starts = [event for event in reboots if event["kind"] == "esp_command_start"]
    if len(starts) != 1 or starts[0]["mono"] > ends[0]["mono"]:
        raise ValueError("uart0.raw: missing, repeated or unordered force-boot start")
    chunks = [chunk for chunk in jsonl(run / "timestamps.jsonl") if chunk["port"] == 0]
    # Every byte has one receive time, and the times do not go back.
    offset, time_ns = 0, 0
    for chunk in chunks:
        if chunk["offset"] != offset or chunk["bytes"] < 0 or chunk["monotonic_ns"] < time_ns:
            raise ValueError(f"uart0.raw: no receive time for byte {offset}")
        offset += chunk["bytes"]
        time_ns = chunk["monotonic_ns"]
    if offset != len(raw):
        raise ValueError(f"uart0.raw: no receive time for byte {offset}")
    begin_ns = round(starts[0]["mono"] * 1e9)
    end_ns = round(ends[0]["mono"] * 1e9)
    begin = next((c["offset"] for c in chunks if c["monotonic_ns"] >= begin_ns), len(raw))
    end = next((c["offset"] for c in chunks if c["monotonic_ns"] > end_ns), len(raw))
    ambiguous = clean(raw[begin:end])
    boot = clean(raw[end:])
    # Include the rest of a split marker, without attributing post-command starts to the interval.
    overlap = boot.partition("\n")[0] if ambiguous and not ambiguous.endswith("\n") else ""
    scan = ambiguous + overlap
    if FAULT.search(ambiguous) or any(
        match.start() < len(ambiguous) for match in FAULT.finditer(scan)
    ):
        raise ValueError("uart0.raw: ambiguous fault marker during force-boot")
    lines = boot.splitlines()
    for marker in BOOT_MARKERS:
        early = sum(match.start() < len(ambiguous) for match in re.finditer(re.escape(marker), scan))
        if early and early + sum(line.startswith(marker) for line in lines) > 1:
            raise ValueError("uart0.raw: ambiguous repeated start marker during force-boot")
    if any(FAULT.search(line) for line in lines):
        raise ValueError("uart0.raw: fault marker")
    return lines


def required_lines(lines, patterns):
    found = []
    last = -1
    for prefix, value in patterns:
        hits = [i for i, line in enumerate(lines) if line.startswith(prefix)]
        if len(hits) != 1 or hits[0] <= last:
            raise ValueError(f"uart0.raw: expected one ordered {prefix!r} line, found {len(hits)}")
        last = hits[0]
        if not re.fullmatch(re.escape(prefix) + value, lines[last]):
            raise ValueError(f"uart0.raw: wrong value in {lines[last]!r}")
        found.append(last)
    return found


def peer(path):
    text = path.read_text()
    pattern = r"^i2c_addr=0x2d rx=(\d+) bytes=(\d+) bad_frames=(\d+) reads=(\d+) preload_errors=(\d+)$"
    matches = re.findall(pattern, text, re.M)
    if len(matches) != 1:
        raise ValueError(f"{path.name}: expected one peer report")
    return tuple(map(int, matches[0]))


def verify_peripherals(log):
    def example(name):
        return (f"EXAMPLE_END name={name} ", "result=PASS")

    lines = booted_uart0(log)
    required_lines(lines, [
        (HELLO, ""),
        *(example(name) for name in ("log", "blinky", "interrupt", "spi")),
        ("adc raw=", r"\[\d+, \d+, \d+\] temperature_mc=-?\d+"),
        *(example(name) for name in ("adc", "pwm", "i2c")),
        ("UART1 READY", ""),
        example("uart"),
    ])
    ordered(log / "uart1-peer.log", ["UART_PEER_ARMED", "UART_PEER_END rc=0"])
    before, after = (peer(log / f"esp32-{sample}.txt") for sample in ("before", "after"))
    delta = tuple(new - old for old, new in zip(before, after))
    if delta != (1, 16, 0, 2, 0):
        raise ValueError(f"unexpected ESP32 delta {delta}")


def plat_init_ns(log):
    """When the capture received the whole marker of the one boot, or None."""
    run = log / "continuous"
    raw = (run / "uart0.raw").read_bytes()
    ends = [match.end() - 1 for match in re.finditer(rb"PLAT_INIT ok=1 ", raw)]
    if len(ends) != 1:
        return None
    for line in (run / "timestamps.jsonl").read_text().splitlines():
        chunk = json.loads(line)
        if chunk["port"] == 0 and 0 <= ends[0] - chunk["offset"] < chunk["bytes"]:
            return chunk["monotonic_ns"]
    return None


def wait_open(log):
    """Return when the first client may start, with the time it was released."""
    deadline = time.monotonic() + 30
    while (start := plat_init_ns(log)) is None:
        if time.monotonic() > deadline:
            raise ValueError("no single PLAT_INIT was captured")
        time.sleep(0.1)
    release = start / 1e9 + LATE_OPEN_S + OPEN_MARGIN_S
    time.sleep(max(0, release - time.monotonic()))
    utc = datetime.datetime.now(datetime.timezone.utc).isoformat()
    return f"OPEN_ALLOWED utc={utc} monotonic_ns={time.monotonic_ns()} plat_init_ns={start}"


def verify_late_open(log):
    """Compare the capture's own send record with the received marker."""
    start = plat_init_ns(log)
    if start is None:
        raise ValueError("no single PLAT_INIT was captured")
    events = map(json.loads, (log / "continuous/events.jsonl").read_text().splitlines())
    # Any command naming a client counts, except the hash check.
    sends = [event for event in events if event["kind"] == "console_sendraw"
             and re.search(r"linux-(?:ping|status)", event["text"]) and "sha256sum" not in event["text"]]
    if not sends:
        raise ValueError("no client start was recorded")
    delay = sends[0]["mono"] - start / 1e9
    if delay < LATE_OPEN_S:
        raise ValueError(f"the first client started {delay:.3f} s after PLAT_INIT")
    print(f"FIRST_CLIENT utc={sends[0]['utc']} mono={sends[0]['mono']} plat_init_ns={start} delay_s={delay:.3f}")


def verify_uart0(log, probes):
    def fail(message):
        raise ValueError(f"uart0.raw: {message}")

    lines = booted_uart0(log)
    *startup, queue = required_lines(lines, (START, *(PROBES if probes else ()), QUEUE))
    for index in startup:
        if any(line.startswith("proc0 tick ") for line in lines[:index]):
            fail(f"a tick came before {lines[index]!r}")
    if not probes and any(line.startswith(prefix) for line in lines for prefix, _ in PROBES):
        fail("the example prints no probe lines, so this is another image")
    ticks = [int(m[1]) for line in lines[startup[0]:queue]
             if (m := re.fullmatch(r"proc0 tick (\d+)", line))]
    if not ticks or ticks[0] < LATE_OPEN_S:
        fail(f"the main loop did not wait {LATE_OPEN_S} s for the link")
    if probes:
        temperature = int(lines[startup[-1]][len(PROBES[-1][0]):])
        if not -40_000 <= temperature <= 125_000:
            fail("temperature out of range")


def verify_dual_core(log, probes):
    verify_uart0(log, probes)
    verify_late_open(log)
    ordered(log / "rpc.txt", [
        r"PING_RTT n=1000 failed=0 p50_us=\d+ p99_us=\d+ max_us=\d+",
        "EXAMPLE_END name=rpc result=PASS",
    ])
    ordered(log / "channel.txt", [
        r"CHANNEL_ECHO nonce=0x[0-9a-f]{8}",
        "EXAMPLE_END name=channel result=PASS",
    ])
    ordered(log / "status.txt", [
        r"RP1_STATUS .* pcie=Up scmi=Serving\(requests=[1-9][0-9]*\)",
        r"RP1_CORE core=0 state=Running .*",
        r"RP1_CORE core=1 state=Running .*",
        "RP1_HEALTH Ok",
    ])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixture", choices=("peripherals", "dual-core", "startup-probes", "wait-open"))
    parser.add_argument("log", type=Path)
    args = parser.parse_args()
    try:
        if args.fixture == "wait-open":
            print(wait_open(args.log))
            return
        if args.fixture == "peripherals":
            verify_peripherals(args.log)
        else:
            verify_dual_core(args.log, probes=args.fixture != "dual-core")
    except (KeyError, OSError, ValueError) as error:
        parser.exit(1, f"{error}\n")
    print(f"V7 {args.fixture} PASS")


if __name__ == "__main__":
    main()
