#!/usr/bin/env python3
"""Verify the V7 UART0 and Linux-client markers of one image."""

import argparse
import re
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
# The firmware prints its first tick after the link opens. The link must accept a late open.
LATE_OPEN_S = 10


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
    if not probes and any(line.startswith(prefix) for line in boot for prefix, _ in PROBES):
        fail("the example prints no probe lines, so this is another image")
    if any(re.search(r"EXAMPLE_FAIL|STALL|\b(?:panic|fault)\b", line, re.I) for line in boot):
        fail("fault marker")
    ticks = [int(m[1]) for line in boot[:last] if (m := re.fullmatch(r"proc0 tick (\d+)", line))]
    if not ticks or ticks[0] < LATE_OPEN_S:
        fail(f"the first open was not {LATE_OPEN_S} s late")
    if probes:
        temperature = int(next(line for line in boot if line.startswith("proc1 temp_mc="))[14:])
        if not -40_000 <= temperature <= 125_000:
            fail("temperature out of range")


def verify_dual_core(log, probes):
    verify_uart0(log / "uart0.clean", probes)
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
    parser.add_argument("fixture", choices=("peripherals", "dual-core", "startup-probes", "legacy"))
    parser.add_argument("log", type=Path)
    args = parser.parse_args()
    try:
        if args.fixture == "peripherals":
            verify_peripherals(args.log)
        else:
            verify_dual_core(args.log, probes=args.fixture != "dual-core")
    except (OSError, ValueError) as error:
        parser.exit(1, f"{error}\n")
    print(f"V7 {args.fixture} PASS")


if __name__ == "__main__":
    main()
