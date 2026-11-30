#!/usr/bin/env python3
"""Classify one scmi-gate-probe run from its UART0 log. Prints GATE_PROBE outcome=<name>."""

import argparse
import re
import sys
from pathlib import Path

IRQ57 = 1 << 25
STEPS = 5
LOAD_REQUESTS = 240
# Accesses proc1 has finished after each step.
DONE = [0x00, 0x1F, 0x3F, 0x7F, 0xFF]
FIELDS = [
    "requests p0_gate p0_iser1 p0_ispr1 p0_events started done",
    "requests p1_iser0 p1_iser1 p1_ispr1_before p1_ispr1_cleared started done",
    "requests p1_gate p0_gate started done",
    "requests p1_ispr1 started done",
    "requests p1_ispr1 p0_gate started done",
]


class Bad(Exception):
    pass


def need(ok, text):
    if not ok:
        raise Bad(text)


def steps(text):
    """The fields of every completed step, after checking the order of the lines."""
    lines = [line for line in re.findall(r"GATE_[A-Z]+[^\r\n]*", text)]
    need(lines and lines[0].startswith("GATE_READY "), "no GATE_READY first")
    ready = re.fullmatch(r"GATE_READY nonce=([0-9a-f]{8}) steps=5", lines[0])
    need(ready, f"unexpected {lines[0]!r}")
    stalled = [line for line in lines if line.startswith("GATE_STALL ")]
    need(not stalled, f"proc1 stopped: {stalled[:1]}")
    end = re.fullmatch(r"GATE_END nonce=([0-9a-f]{8}) requests=(\d+) result=(\w+)", lines[-1])
    need(end, "no GATE_END last")
    need(end[1] == ready[1], "another nonce at the end")
    need(end[3] == "COMPLETE", f"result={end[3]}")
    need(len(lines) == 2 + 2 * STEPS, f"{len(lines)} lines")
    result = []
    for step in range(STEPS):
        begin, done = lines[1 + 2 * step : 3 + 2 * step]
        need(begin == f"GATE_BEGIN step=R{step}", f"unexpected {begin!r}")
        need(done.startswith(f"GATE_DONE step=R{step} "), f"unexpected {done!r}")
        fields = {key: int(value, 0) for key, value in re.findall(r"(\w+)=(0x[0-9a-f]+|\d+)(?= |$)", done)}
        need(list(fields) == FIELDS[step].split(), f"fields of R{step}: {list(fields)}")
        need(fields["started"] == fields["done"] == DONE[step], f"accesses of R{step}")
        result.append(fields)
    return result


def outcome(text):
    """One row of the decision table."""
    r = steps(text)
    need(r[0]["p0_gate"] & 1 and r[0]["p0_iser1"] & IRQ57, "proc0 does not serve IRQ57")
    need(not r[1]["p1_iser0"] | r[1]["p1_iser1"], "proc1 has enabled lines")
    need(all(x["p0_gate"] & 1 for x in (r[2], r[4])), "proc0's gate changed")
    served = r[4]["requests"] - r[3]["requests"]
    need(served >= LOAD_REQUESTS, f"{served} of {LOAD_REQUESTS} requests under load")
    need(r[4]["requests"] < 0xFFFF, "the request count is saturated")
    need(not r[1]["p1_ispr1_cleared"] & IRQ57, "IRQ57 stays pending on proc1 after the clear")
    gate = r[2]["p1_gate"] & 1
    pending = bool((r[3]["p1_ispr1"] | r[4]["p1_ispr1"]) & IRQ57)
    return {
        (1, False): "SHARED_READ_NO_LINE",
        (1, True): "SHARED_READ_LINE",
        (0, False): "CLOSED_READ_NO_LINE",
        (0, True): "CLOSED_READ_LINE",
    }[gate, pending]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("uart", type=Path)
    args = parser.parse_args()
    try:
        name = outcome(args.uart.read_text(errors="replace"))
    except Bad as error:
        print(f"GATE_PROBE outcome=NONE reason={error}")
        return 1
    print(f"GATE_PROBE outcome={name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
