#!/usr/bin/env python3
"""Build the one-boot excerpt that lab/verify-wire-witness.py reads, from the raw captures only.

usage: merge.py LOG_DIR OUT

LOG_DIR/continuous holds uart0.raw, uart10.raw and timestamps.jsonl (capture.py). The excerpt is, in host receive order:
the loader's `LAB before clear` line (UART10), every UART0 line from WITNESS_START to the end of the capture, and the client lines
between W_BEGIN and W_END (UART10). Nothing is dropped silently: the counts are printed. Prints W_RC lines with the client exit codes.
Exits 1 if the boot is not a single uninterrupted one or a report gap is above GAP_MS.
"""
import json
import re
import sys
from pathlib import Path

GAP_MS = 1000
ANSI = re.compile(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[ -/]*[0-~]")


def stamped(log, port, name, start=None):
    """With start: a line holding that marker is cut to begin there and stamped by the marker's own first byte. The power cut leaves
    NULs or a torn line of the previous image, received before the reset, in front of it.
    [(monotonic ns of the first byte, line)] and whether the last line is complete."""
    raw = (log / "continuous" / f"{name}.raw").read_bytes()
    chunks = [json.loads(s) for s in (log / "continuous/timestamps.jsonl").read_text().splitlines() if s.strip()]
    chunks = sorted((c["offset"], c["monotonic_ns"]) for c in chunks if c["port"] == port)
    out, k, at, pos = [], 0, 0, 0
    for part in raw.split(b"\n"):
        skip = max(part.find(start), 0) if start else 0
        end, part = pos + len(part) + 1, part[skip:]
        pos += skip
        while k < len(chunks) and chunks[k][0] <= pos:
            at = chunks[k][1]
            k += 1
        out.append((at, ANSI.sub("", part.decode(errors="replace")).replace("\r", "").replace("\0", "")))
        pos = end
    tail = out.pop()  # text after the last newline
    return out, tail[1]


def merge(log):
    uart0, partial = stamped(log, 0, "uart0", b"WITNESS_START ")
    uart10, _ = stamped(log, 1, "uart10")
    resets = [t for t, line in uart10 if "power-on-reset 1" in line]
    if len(resets) != 1:
        raise ValueError(f"{len(resets)} power-on resets")
    boot = resets[0]
    starts = [i for i, (t, line) in enumerate(uart0) if t > boot and line.startswith("WITNESS_START ")]
    if len(starts) != 1:
        raise ValueError(f"{len(starts)} WITNESS_START lines after the reset")
    rp1 = [(t, 1, n, line) for n, (t, line) in enumerate(uart0[starts[0]:])]
    loader = [(t, 0, 0, line) for t, line in uart10 if t > boot and "LAB before clear" in line]
    if len(loader) != 1 or loader[0][0] > rp1[0][0]:
        raise ValueError(f"{len(loader)} loader LAB lines before WITNESS_START")
    client, rcs, inside = [], [], None
    for n, (t, line) in enumerate(uart10):
        if t <= boot:
            continue
        if m := re.fullmatch(r"W_BEGIN (\w+)", line):
            if inside:
                raise ValueError("nested client step")
            inside = m[1]
        elif m := re.fullmatch(r"W_END (\w+) rc=(\d+)", line):
            if inside != m[1]:
                raise ValueError("client step end without its begin")
            rcs.append((m[1], int(m[2])))
            inside = None
        elif inside:
            client.append((t, 2, n, line))
    if inside or not rcs:
        raise ValueError("client steps incomplete")
    times = [t for t, _, _, line in rp1 if line.startswith("WITNESS ")]
    gap = max((b - a for a, b in zip(times, times[1:])), default=0) / 1e6
    lines = [line for *_, line in sorted(loader + rp1 + client)]
    return lines, rcs, len(times), gap, partial


def main():
    log, out = map(Path, sys.argv[1:])
    try:
        lines, rcs, reports, gap, partial = merge(log)
    except ValueError as error:
        sys.exit(f"MERGE_FAIL {error}")
    out.write_text("\n".join(lines) + "\n")
    for name, rc in rcs:
        print(f"W_RC {name} {rc}")
    print(f"MERGE reports={reports} max_gap_ms={gap:.0f} trailing_partial={partial!r}")
    if gap > GAP_MS:
        sys.exit("MERGE_FAIL report gap")


if __name__ == "__main__":
    main()
