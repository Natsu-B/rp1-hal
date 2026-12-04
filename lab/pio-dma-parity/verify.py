#!/usr/bin/env python3
"""Verify the two Gate D phases and the separate quarantine boot."""

import re
import sys
from pathlib import Path


def without_printk(output):
    # UART printk can interrupt a marker mid-field.
    parts = []
    for line in output.replace("\r", "").splitlines(keepends=True):
        stamp = re.search(r"\[ *\d+\.\d+\][ \t]", line)
        if stamp:
            prefix = line[:stamp.start()]
            if prefix.strip():
                parts.append(prefix)
        else:
            parts.append(line)
    return "".join(parts)


def elapsed(start, stop):
    return (stop - start) & 0xFFFF_FFFF


def measured_range(row, low, high, low_prefix, high_prefix):
    lower, upper = int(row[low]), int(row[high])
    early = elapsed(int(row[low_prefix + "start"]), int(row[low_prefix + "stop"]))
    late = elapsed(int(row[high_prefix + "start"]), int(row[high_prefix + "stop"]))
    assert lower == max(early - 1, 0) and upper == late + 1, row
    return lower, upper


def read_records(output, markers):
    records = {}
    for marker, body in re.findall(r"\bPIO_D_(\w+) ([^\n]*)", without_printk(output)):
        if marker == "PLAT":
            continue
        assert marker in markers, (marker, body)
        row = dict(re.findall(r"(\w+)=([^\s]+)", body))
        key = (marker,)
        if marker in ("FIFO", "ABORT", "END"):
            key += (int(row["run"]),)
        if marker in ("FIFO", "ABORT"):
            key += (int(row["sm"]),)
        if marker == "FIFO":
            key += (int(row["rx"]), int(row["words"]))
        assert key not in records, key
        records[key] = row

    return records


def verify(transfer, quarantine):
    records = read_records(transfer, {"INIT", "READY", "FIFO", "ABORT", "END"})
    quarantine_records = read_records(quarantine, {"QUARANTINE_READY", "QUARANTINE", "QUARANTINE_END"})

    def take(key, **expected):
        row = records.pop(key)
        for field, value in expected.items():
            assert row[field] == str(value), (key, field, row[field], value)
        return row

    take(("INIT",), clocks=1, pio=1, dma=1, echo=1)
    take(("READY",), core=1, clk_hz=200000000, divider="200:0", quantization_us=1, irq40="masked")
    min_us = 10_000
    max_us = stop_max = 0
    for run in (1, 2):
        end = take(("END", run), **{"pass": 1}, error="None")
        assert elapsed(int(end["start"]), int(end["end"])) < 30_000_000, end
        assert int(end["stack_free"]) > 0, end
        partials = 0
        for sm in range(4):
            abort = take(("ABORT", run, sm), count=25, words=257, reuse=25, guard=0, fdebug=0)
            assert 0 <= int(abort["min"]) <= int(abort["max"]) <= 257, abort
            assert 0 <= int(abort["partials"]) <= 25, abort
            partials += int(abort["partials"])
            earliest, stop = measured_range(abort, "min_us", "max_us", "min_", "")
            assert 0 <= earliest <= stop <= 1_000, abort
            stop_max = max(stop_max, stop)
            for rx in (0, 1):
                for words in (1, 7, 8, 9, 257):
                    fifo = take(("FIFO", run, sm, rx, words), count=100, total_words=100 * words,
                                progress=0, content=0, guard=0, fdebug=0)
                    for key, prefix in (("blocked", "b"), ("masked", "m")):
                        low, high = measured_range(fifo, f"{key}_min", f"{key}_max",
                                                   f"{prefix}_", f"{prefix}_max_")
                        assert 1_000 <= low <= high, fifo
                    lower, upper = measured_range(fifo, "min", "max", "min_", "")
                    assert 0 <= lower <= upper <= 10_000, fifo
                    min_us = min(min_us, lower)
                    max_us = max(max_us, upper)
        assert partials > 0, ("no transfers stopped after a proper prefix", run)
    assert not records, records
    records = quarantine_records
    take(("QUARANTINE_READY",), core=1, clk_hz=200000000)
    lost = take(("QUARANTINE",), sm=3, active=1, disabled=1, masked=1, terminal=1 << 31,
                level=8, fdebug=0, decision="Err(Quarantined(2147483648))", retry="Err(Recovering)",
                held=1, claimed=1, fifo=1)
    assert elapsed(int(lost["start"]), int(lost["stop"])) + 1 <= 1_000, lost
    assert elapsed(int(lost["start"]), int(lost["observed"])) - 1 >= 1_000, lost
    take(("QUARANTINE_END",), **{"pass": 1}, error="None")
    assert not records, records
    print(f"PIO_D_VERIFY runs=2 transfers=8000 blocked=8000 masked=8000 aborts=200 "
          f"reuse=200 quarantine=1 completion_us={min_us}..{max_us} stop_max_us={stop_max}")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: verify.py TRANSFER_UART0 QUARANTINE_UART0")
    verify(*(Path(name).read_text(errors="replace") for name in sys.argv[1:]))
