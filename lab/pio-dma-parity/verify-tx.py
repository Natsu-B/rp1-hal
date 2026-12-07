#!/usr/bin/env python3
"""Score the TX cancellation matrix and output-disconnect boots together.

The firmware checks each stop's retained data, the reuse transfer, the guards and the FIFO debug
flags itself and stops the run at the first failure, so a row exists only for a trial that
passed them. The rows carry what the firmware read or measured.
"""

import sys
from pathlib import Path

from verify import elapsed, without_printk

DISABLED = 1 << 30
DONE = 1 << 1
ABORTED = 1 << 31
FALL = 1 << 20
WORDS = (1, 7, 8, 9, 257)
MATRIX_RECORDS = 600
# A disconnected pulse's decay: from the open-drain release until the pad reads its pull's level
# (µs). Each run calibrates it with 16 pulses per pull and allows the calibration's maximum +
# DECAY_MARGIN_US; an allowance above CALIBRATION_MAX_US fails the run.
DECAY_MARGIN_US = 2
CALIBRATION_MAX_US = 20
# The allowance is capped per pull (index `up`: pull-down, pull-up). Observed + margin, not
# derived from the pad: at most 13 µs with pull-down and 4 µs with pull-up on this fixture (HW,
# 2026-11-29, 64 full split-FIFO stops during a high GPIO12 pulse; docs/evidence/dma.md, "PIO TX
# deep-channel cancels, output disconnect and restart"), + 2 µs.
DECAY_LIMITS = (13 + DECAY_MARGIN_US, 4 + DECAY_MARGIN_US)


def matrix_checksum(payload):
    checksum = 0x811C9DC5
    for byte in payload.encode("ascii"):
        checksum = ((checksum ^ byte) * 0x01000193) & 0xFFFFFFFF
    return str(checksum)


def read_rows(output, matrix_profile, sequence, aborts, full, restarts, pulses):
    ends = {}
    for line in without_printk(output).splitlines():
        if line.startswith(("PIO_TX_CANCEL_FAIL ", "PIO_TX_PATH_FAIL ", "PIO_TX_ECHO_FAIL ", "PIO_S1_STOP_FAIL ")):
            raise ValueError(line)
        if not line.startswith(("PIO_TX_END ", "PIO_TX_ABORT ", "PIO_TX_FULL ", "PIO_TX_RESTART ", "PIO_S1 ")):
            continue
        matrix = line.startswith(("PIO_TX_ABORT ", "PIO_TX_FULL "))
        if not line.startswith("PIO_TX_END "):
            assert matrix == matrix_profile, line
        if matrix:
            line, _, checksum = line.rpartition(" sum=")
            assert matrix_checksum(line) == checksum, (line, checksum)
        tag, *fields = line.split()
        row = dict(field.split("=", 1) for field in fields)
        if tag == "PIO_TX_END":
            assert row.pop("error") == "None", row
        kind = row.pop("kind", "")
        row = {name: int(value) for name, value in row.items()}
        run = row["run"]
        if matrix:
            assert run == len(ends) + 1 and row.pop("seq") == sequence[run], (sequence, row)
            sequence[run] += 1
        if tag == "PIO_TX_END":
            assert run == len(ends) + 1, row
            entries, key = ends, run
        elif tag == "PIO_TX_ABORT":
            entries, key = aborts, (run, row["sm"], row["words"], row["trial"])
        elif tag == "PIO_TX_FULL":
            entries, key = full, (run, row["sm"], row["capacity"], row["trial"])
        elif tag == "PIO_TX_RESTART":
            entries, key = restarts, (run, row["autopull"])
        else:
            entries, key = pulses, (run, kind, row["up"], row["trial"])
        assert key not in entries, key
        entries[key] = row

    assert set(ends) == {1, 2}, ends
    return ends


def verify(disconnect, matrix):
    aborts, full, restarts, pulses = {}, {}, {}, {}
    sequence = {1: 0, 2: 0}
    disconnect_ends = read_rows(disconnect, False, sequence, aborts, full, restarts, pulses)
    matrix_ends = read_rows(matrix, True, sequence, aborts, full, restarts, pulses)
    assert sequence == {1: MATRIX_RECORDS, 2: MATRIX_RECORDS}, sequence
    print(f"PIO_TX_MATRIX_VERIFY run1={sequence[1]} run2={sequence[2]} checksum=fnv1a32")
    stop_max = aborted = 0
    full_max = {8: 0, 16: 0}
    full_pulls = {8: [], 16: []}
    for run in (1, 2):
        ends = (disconnect_ends[run], matrix_ends[run])
        assert all(end["pass"] == 1 for end in ends), ends
        assert sum(elapsed(end["start"], end["end"]) for end in ends) < 30_000_000, ends
        for sm in range(4):
            prefixes = []
            for words in WORDS:
                for trial in range(10):
                    row = aborts.pop((run, sm, words, trial))
                    stop = check_stop(row)
                    stop_max = max(stop_max, stop)
                    assert 0 <= row["prefix"] <= words, row
                    assert row["en"] & (1 << 7) and row["status"] == 0, row
                    assert 0 < row["sar"] - row["source"] <= words * 4, row
                    assert row["marker"] == (0 if words == 257 else trial % 3), row
                    assert row["entry"] == row["marker"] and row["queued"] == row["marker"] + row["prefix"], row
                    assert row["reopens"] > 0 and row["pulls"] == 0, row
                    assert row["channel"] == 7 and row["capacity"] == 16 and row["reuse_words"] == 1, row
                    assert row["quiet"] >= 100, row
                    aborted += 1
                    if words == 257:
                        prefixes.append(row["prefix"])
            assert any(0 < prefix < 257 for prefix in prefixes), (run, sm, prefixes)
            for capacity in (8, 16):
                for trial in range(50):
                    row = full.pop((run, sm, capacity, trial))
                    full_max[capacity] = max(full_max[capacity], check_stop(row))
                    assert row["channel"] == 0 and row["words"] == 257 and row["en"] & 1 and row["status"] == 0, row
                    assert 0 < row["sar"] - row["source"] <= 257 * 4, row
                    assert row["entry"] == row["marker"] == capacity and row["pulls"] > 0, row
                    assert 0 <= row["queued"] <= capacity and row["reclaim_quiet"] >= 100, row
                    assert row["reuse_words"] == 7 and row["quiet"] >= 100, row
                    full_pulls[capacity].append(row["pulls"])
        for autopull in (0, 1):
            row = restarts.pop((run, autopull))
            restart_stop = check_stop(row)
            assert row["pulls"] > 0 and 0 <= row["entry"] == row["pc"] < row["stale"] <= 31, row
            assert row["observed"] >= 1000 and row["echo"] == row["expected"], row
            print(f"PIO_TX_RESTART_VERIFY run={run} autopull={autopull} stop_us={restart_stop} "
                  f"pulls={row['pulls']} observed_us={row['observed']}")
        reference = [
            elapsed(row["rise_hi"], row["od_lo"]) - 1
            for row in (pulses.pop((run, "ref", 0, i)) for i in range(8))
        ]
        assert min(reference) > 0, reference
        for up in (0, 1):
            calibration = [pulses.pop((run, "cal", up, i)) for i in range(16)]
            measured = [check_pulse(row, up) for row in calibration]
            calibration_limit = max(measured) + DECAY_MARGIN_US
            assert calibration_limit <= CALIBRATION_MAX_US, (run, up, measured)
            limit = min(calibration_limit, DECAY_LIMITS[up])
            brackets = [elapsed(row["od_lo"], row["od_hi"]) for row in calibration]
            widths, decay, pulls = [], [], []
            for i in range(8):
                row = pulses.pop((run, "tx", up, i))
                brackets.append(elapsed(row["od_lo"], row["od_hi"]))
                upper = check_pulse(row, up)
                assert upper <= limit, (limit, row)
                assert row["active"] == row["order"] == 1, row
                assert row["pulls"] > 0, row
                pulls.append(row["pulls"])
                assert row["terminal"] & (DISABLED | DONE) and not row["terminal"] & ABORTED, row
                assert elapsed(row["cancel_lo"], row["cancel_hi"]) + 1 <= 1000, row
                decay.append(upper)
                if not up:
                    width = elapsed(row["rise_lo"], row["reached"]) + 1
                    assert width < min(reference), (min(reference), row)
                    widths.append(width)
            print(f"PIO_S1_VERIFY run={run} up={up} calibration_us={min(measured)}..{max(measured)} "
                  f"calibration_limit_us={calibration_limit} limit_us={limit} "
                  f"od_bracket_max_us={max(brackets)} decay_upper_us={max(decay)} reference_lower_us={min(reference)} "
                  f"truncated_upper_us={max(widths, default=0)} pulls={min(pulls)}..{max(pulls)}")
    assert not (aborts or full or restarts or pulses), (aborts, full, restarts, pulses)
    print(f"PIO_TX_VERIFY aborts={aborted} stop_max_us={stop_max}")
    for capacity, maximum in full_max.items():
        pulls = full_pulls[capacity]
        print(f"PIO_TX_FULL_VERIFY capacity={capacity} aborts={len(pulls)} "
              f"stop_max_us={maximum} pulls={min(pulls)}..{max(pulls)}")


def check_stop(row):
    stop = elapsed(row["start"], row["stop"]) + 1
    assert stop <= 1000, row
    assert row["terminal"] & (DISABLED | DONE) and not row["terminal"] & ABORTED, row
    return stop


def check_pulse(row, up):
    assert row["safe"] == 1 and row["level"] == up, row
    assert row["pad"] & 0x8c == (0x88 if up else 0x84), row
    assert row["oe"] & (3 << 14) == 2 << 14 and row["ctrl"] & 1 == 0, row
    assert row["edges"] == (0 if up else FALL), row
    assert elapsed(row["od_lo"], row["od_hi"]) <= elapsed(row["od_lo"], row["reached"]), row
    assert elapsed(row["reached"], row["observed"]) >= 1000, row
    return elapsed(row["od_lo"], row["reached"]) + 1


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit("usage: verify-tx.py DISCONNECT_UART0 MATRIX_UART0")
    verify(*(Path(name).read_text(errors="replace") for name in sys.argv[1:]))
