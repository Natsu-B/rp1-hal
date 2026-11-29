#!/usr/bin/env python3
"""Decode the passive ESP32 capture of one target read in each direction."""

import json
import re
import sys
from pathlib import Path

SCL, SDA = 34, 4
HZ = 80_000_000


def require(condition, message):
    if not condition:
        raise ValueError(message)


def output(path):
    result = json.loads(path.read_text())
    require(result["rc"] == 0, path)
    return result["output"]


def verify(log, controller):
    nonce = 1200 + controller
    prefix = log / f"hold-{controller}"
    status = output(prefix.with_name(prefix.name + "-stop.json"))
    match = re.fullmatch(
        rf"obs nonce={nonce} active=0 expired=0 count=(\d+) dropped=0 saturated=0 "
        r"pcnt=(\d+),(\d+),0\nOK\n", status
    )
    require(match is not None, status)
    count, scl_count, sda_count = map(int, match.groups())
    raw = output(prefix.with_name(prefix.name + "-edges.json"))
    header, *lines, end = raw.splitlines()
    require(header == f"obs_data nonce={nonce} offset=0 count={count}" and end == "OK", raw)
    edges = []
    for line in lines:
        match = re.fullmatch(r"edge (\d+) (34|4) ([01])", line)
        require(match is not None, line)
        edges.append(tuple(map(int, match.groups())))
    require(
        len(edges) == count == scl_count + sda_count
        and sum(pin == SCL for _, pin, _ in edges) == scl_count,
        "capture and independent PCNT counts differ",
    )
    edges.sort()
    levels = {SDA: 1, SCL: 1}
    rises, falls, data, conditions, bits = [], [], [], [], []
    for tick, pin, high in edges:
        require(levels[pin] != high, f"missing edge at {tick} on GPIO{pin}")
        levels[pin] = high
        if pin == SDA:
            data.append((tick, high))
            if levels[SCL]:
                conditions.append(high)
        elif high:
            rises.append(tick)
            bits.append(levels[SDA])
        else:
            falls.append(tick)
    expected = [int(bit) for bit in f"{0x5b:08b}0{0xaa:08b}1"]
    require(conditions == [0, 1] and bits == expected + [0], f"unexpected I2C trace {bits}")
    require(len(falls) == 19, f"unexpected falling-edge count {len(falls)}")
    stretch_ns = (rises[9] - falls[9] - 1) * 1_000_000_000 // HZ
    require(stretch_ns >= 100_000, f"missing RD_REQ clock stretch: {stretch_ns} ns")
    hold_ns = []
    for bit in (10, 12, 14, 16):
        target_falls = [tick for tick, high in data if not high and falls[bit] < tick < rises[bit]]
        require(len(target_falls) == 1, f"missing target SDA fall for bit {bit}")
        hold_ns.append((target_falls[0] - falls[bit] - 1) * 1_000_000_000 // HZ)
    print(f"controller={controller} observed_hold_lower_ns={hold_ns} stretch_lower_ns={stretch_ns}")
    require(min(hold_ns) >= 300, f"SDA hold below 300 ns: {hold_ns}")


def main():
    log = Path(sys.argv[1])
    caps = output(log / "hold-caps.json")
    require(f"hz={HZ} " in caps, caps)
    for controller in (2, 3):
        verify(log, controller)


if __name__ == "__main__":
    main()
