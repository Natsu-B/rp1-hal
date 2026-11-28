#!/usr/bin/env python3
"""Score a single cold boot of the TX cancellation and output-disconnect fixture."""

import sys
from pathlib import Path

from verify import elapsed, without_printk

DISABLED = 1 << 30
DONE = 1 << 1
ABORTED = 1 << 31
FALL = 1 << 20
WORDS = (1, 7, 8, 9, 257)


def verify(output):
    ends, aborts, pulses = {}, {}, {}
    for line in without_printk(output).splitlines():
        if line.startswith(("PIO_TX_CANCEL_FAIL ", "PIO_S1_STOP_FAIL ")):
            raise ValueError(line)
        if not line.startswith(("PIO_TX_END ", "PIO_TX_ABORT ", "PIO_S1 ")):
            continue
        tag, *fields = line.split()
        row = dict(field.split("=", 1) for field in fields)
        if tag == "PIO_TX_END":
            assert row.pop("error") == "None", row
        kind = row.pop("kind", "")
        row = {name: int(value) for name, value in row.items()}
        run = row["run"]
        if tag == "PIO_TX_END":
            entries, key = ends, run
        elif tag == "PIO_TX_ABORT":
            entries, key = aborts, (run, row["sm"], row["words"], row["trial"])
        else:
            entries, key = pulses, (run, kind, row["up"], row["trial"])
        assert key not in entries, key
        entries[key] = row

    stop_max = 0
    for run in (1, 2):
        end = ends.pop(run)
        assert end["pass"] == 1 and elapsed(end["start"], end["end"]) < 30_000_000, end
        for sm in range(4):
            prefixes = []
            for words in WORDS:
                for trial in range(10):
                    row = aborts.pop((run, sm, words, trial))
                    stop = elapsed(row["start"], row["stop"]) + 1
                    stop_max = max(stop_max, stop)
                    assert stop <= 1000 and 0 <= row["prefix"] <= words, row
                    assert row["en"] & (1 << 7) and row["status"] == 0, row
                    assert 0 < row["sar"] - row["source"] <= words * 4, row
                    assert row["terminal"] & (DISABLED | DONE) and not row["terminal"] & ABORTED, row
                    assert row["marker"] == (0 if words == 257 else trial % 3), row
                    assert row["guard"] == row["fdebug"] == row["late"] == 0 and row["reuse"] == 1, row
                    if words == 257:
                        prefixes.append(row["prefix"])
            assert any(0 < prefix < 257 for prefix in prefixes), (run, sm, prefixes)
        reference = [
            elapsed(row["rise_hi"], row["od_hi"]) - 1
            for row in (pulses.pop((run, "ref", 0, i)) for i in range(8))
        ]
        assert min(reference) > 0, reference
        for up in (0, 1):
            measured = [check_pulse(pulses.pop((run, "cal", up, i)), up) for i in range(16)]
            limit = max(measured) + 2
            assert limit <= 20, (run, up, measured)
            widths, decay = [], []
            for i in range(8):
                row = pulses.pop((run, "tx", up, i))
                upper = check_pulse(row, up)
                assert upper <= limit, (limit, row)
                assert row["active"] == row["order"] == 1, row
                assert row["terminal"] & (DISABLED | DONE) and not row["terminal"] & ABORTED, row
                assert elapsed(row["cancel_lo"], row["cancel_hi"]) + 1 <= 1000, row
                decay.append(upper)
                if not up:
                    width = elapsed(row["rise_lo"], row["reached"]) + 1
                    assert width < min(reference), (min(reference), row)
                    widths.append(width)
            print(f"PIO_S1_VERIFY run={run} up={up} calibration_us={min(measured)}..{max(measured)} "
                  f"limit_us={limit} decay_upper_us={max(decay)} reference_lower_us={min(reference)} "
                  f"truncated_upper_us={max(widths, default=0)}")
    assert not (ends or aborts or pulses), (ends, aborts, pulses)
    print(f"PIO_TX_VERIFY aborts=400 reuse=400 stop_max_us={stop_max}")


def check_pulse(row, up):
    assert row["safe"] == 1 and row["level"] == up, row
    assert row["pad"] & 0x8c == (0x88 if up else 0x84), row
    assert row["oe"] & (3 << 14) == 2 << 14 and row["ctrl"] & 1 == 0, row
    assert row["edges"] == (0 if up else FALL), row
    assert elapsed(row["od_lo"], row["od_hi"]) <= elapsed(row["od_lo"], row["reached"]), row
    assert elapsed(row["reached"], row["observed"]) >= 1000, row
    return elapsed(row["od_lo"], row["reached"]) + 1


if __name__ == "__main__":
    verify(Path(sys.argv[1]).read_text(errors="replace"))
