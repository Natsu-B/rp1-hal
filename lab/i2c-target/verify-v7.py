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
# The first client starts at least this long after the capture received PLAT_INIT.
LATE_OPEN_S = 10
OPEN_MARGIN_S = 1


def ordered(path, patterns):
    lines = path.read_text(errors="replace").splitlines()
    last = -1
    for pattern in patterns:
        matches = [i for i, line in enumerate(lines) if re.fullmatch(pattern, line)]
        if len(matches) != 1 or matches[0] <= last:
            raise ValueError(f"{path.name}: missing, repeated or unordered {pattern}")
        last = matches[0]
    if any(re.search(r"EXAMPLE_FAIL|panic|STALL", line) for line in lines):
        raise ValueError(f"{path.name}: fault marker")


def peer(path):
    text = path.read_text()
    pattern = r"^i2c_addr=0x2d rx=(\d+) bytes=(\d+) bad_frames=(\d+) reads=(\d+) preload_errors=(\d+)$"
    matches = re.findall(pattern, text, re.M)
    if len(matches) != 1:
        raise ValueError(f"{path.name}: expected one peer report")
    return tuple(map(int, matches[0]))


def verify_peripherals(log):
    ordered(log / "uart0.clean", [
        "hello from RP1 proc0",
        "EXAMPLE_END name=log result=PASS",
        *(f"EXAMPLE_END name={name} result=PASS" for name in ("blinky", "interrupt", "spi")),
        r"adc raw=\[\d+, \d+, \d+\] temperature_mc=-?\d+",
        *(f"EXAMPLE_END name={name} result=PASS" for name in ("adc", "pwm", "i2c")),
        "UART1 READY",
        "EXAMPLE_END name=uart result=PASS",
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


def verify_uart0(path, probes):
    def fail(message):
        raise ValueError(f"{path.name}: {message}")

    lines = path.read_text(errors="replace").splitlines()
    starts = [i for i, line in enumerate(lines) if line.startswith(START[0])]
    if len(starts) != 1:
        fail(f"expected one boot, found {len(starts)}")
    # Earlier lines belong to the previous image.
    boot = lines[starts[0]:]
    last = -1
    for prefix, value in (START, *(PROBES if probes else ()), QUEUE):
        hits = [i for i, line in enumerate(boot) if line.startswith(prefix)]
        if len(hits) != 1 or hits[0] <= last:
            fail(f"expected one ordered {prefix!r} line, found {len(hits)}")
        last = hits[0]
        if not re.fullmatch(re.escape(prefix) + value, boot[last]):
            fail(f"wrong value in {boot[last]!r}")
        # The main loop prints ticks, so every start-up line comes before the first one.
        if prefix != QUEUE[0] and any(line.startswith("proc0 tick ") for line in boot[:last]):
            fail(f"a tick came before {boot[last]!r}")
    if not probes and any(line.startswith(prefix) for line in boot for prefix, _ in PROBES):
        fail("the example prints no probe lines, so this is another image")
    if any(re.search(r"EXAMPLE_FAIL|STALL|\b(?:panic|fault)\b", line, re.I) for line in boot):
        fail("fault marker")
    ticks = [int(m[1]) for line in boot[:last] if (m := re.fullmatch(r"proc0 tick (\d+)", line))]
    if not ticks or ticks[0] < LATE_OPEN_S:
        fail(f"the main loop did not wait {LATE_OPEN_S} s for the link")
    if probes:
        temperature = int(next(line for line in boot if line.startswith("proc1 temp_mc="))[14:])
        if not -40_000 <= temperature <= 125_000:
            fail("temperature out of range")


def verify_dual_core(log, probes):
    verify_uart0(log / "uart0.clean", probes)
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
    parser.add_argument("fixture", choices=("peripherals", "dual-core", "startup-probes", "legacy", "wait-open"))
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
