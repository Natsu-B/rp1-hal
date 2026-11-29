#!/usr/bin/env python3
"""Require every target row, its counts and the frozen latency bounds."""

import argparse
import itertools
import re
from pathlib import Path

COUNTS = (10_000, 10_000, 1_000, 100, 100, 100, 100)
KEYS = (
    "phase ctrl khz irq kind n stops nacks rx_n rx_max rd_n rd_max "
    "service_n service_max timeout_n timeout_max rx_thread_max rd_thread_max service_thread_max"
).split()
ROW = re.compile(r"TARGET_ROW " + " ".join(key + r"=(\d+)" for key in KEYS))
BOUNDARY = re.compile(
    r"TARGET_BOUNDARY phase=([01]) ctrl=([23]) gc=([01]) pair=([A-Za-z]+) "
    r"restart=([01]) n=(\d+) raw_n=(\d+) raw=(\d+) stops=(\d+) sequence=(\d+) service_us=(\d+)"
)
SEQUENCES = {
    "WriteWrite": (1251225, 124225),
    "WriteRead": (125135, 12435),
    "ReadWrite": (1351225, 134225),
    "ReadRead": (135135,),
    "Completed": (125125,),
    "MissingStop": (1251225,),
    "GeneralCall": (6251225,),
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def verify_boundaries(log):
    remaining = {
        (phase, ctrl, gc, pair, str(restart))
        for phase, ctrl, gc in itertools.product("01", "23", "01")
        for pair, sequences in SEQUENCES.items()
        for restart in range(len(sequences))
        if gc == "1" or pair != "GeneralCall"
    }
    for line in log.splitlines():
        require(not line.startswith("TARGET_BOUNDARY_FAILURE"), line)
        if not line.startswith("TARGET_BOUNDARY "):
            continue
        match = BOUNDARY.fullmatch(line)
        require(match, f"malformed boundary row {line!r}")
        phase, ctrl, gc, pair, restart, *values = match.groups()
        key = (phase, ctrl, gc, pair, restart)
        require(key in remaining, f"unexpected or duplicate boundary row {key}")
        remaining.remove(key)
        n, raw_n, raw, stops, sequence, service = map(int, values)
        repeated = restart == "1"
        require(n == raw_n == (1 if repeated else 100), line)
        boundary = 0 if pair == "MissingStop" else (0x1000 if repeated else 0x200)
        require(raw & 0x1200 == boundary, line)
        if pair == "GeneralCall":
            require(raw & 0x800, line)
        require(stops == (1 if repeated else 2 * n), line)
        require(sequence == SEQUENCES[pair][repeated], line)
        reading = pair in {"WriteRead", "ReadWrite", "ReadRead"}
        require(0 < service < 1_000 if reading else service == 0, line)
        print(line)
    require(not remaining, f"missing boundary rows {sorted(remaining)}")


def verify(log):
    expected = {
        (phase, controller, khz, irq, kind)
        for phase, controller, khz, irq, kind in itertools.product(
            range(2), (2, 3), (100, 400), range(2), range(len(COUNTS))
        )
    }
    observed = set()
    maxima = dict(rx=0, rd=0, service=0, timeout=0, rx_thread=0, rd_thread=0, service_thread=0)
    wide_thread = []
    for line in log.splitlines():
        if not line.startswith("TARGET_ROW"):
            continue
        match = ROW.fullmatch(line)
        require(match, f"malformed row {line!r}")
        row = dict(zip(KEYS, map(int, match.groups())))
        key = tuple(row[name] for name in KEYS[:5])
        require(key in expected - observed, f"unexpected or duplicate row {key}")
        observed.add(key)
        kind = row["kind"]
        rx = kind in (0, 2, 6)
        tx = kind in (1, 2, 5)
        quiet = kind in (3, 4)
        n = COUNTS[kind]
        require(row["n"] == n, line)
        require(row["stops"] == (0 if quiet else n), line)
        require(row["nacks"] == (n if kind == 3 else 0), line)
        require(row["timeout_n"] == (n if quiet else 0), line)
        require(row["timeout_max"] <= 50, line)
        require(row["service_n"] >= n if tx else row["service_n"] == 0, line)
        require(row["service_max"] < 1_000, line)
        for source, active in (("rx", rx), ("rd", tx)):
            if row["irq"] and active:
                require(row[source + "_n"] > 0 and 1 <= row[source + "_max"] <= 50, line)
            else:
                require(row[source + "_n"] == row[source + "_max"] == 0, line)
        for metric in ("rx", "rd", "service"):
            combined = row[metric + "_max"]
            thread = row[metric + "_thread_max"]
            require(combined <= thread and (combined == 0) == (thread == 0), line)
            require(row["ctrl"] == 2 or combined == thread, line)
            if metric in ("rx", "rd") and thread > 50:
                wide_thread.append((key, metric, thread, combined))
        for metric in maxima:
            maxima[metric] = max(maxima[metric], row[metric + "_max"])
    require(observed == expected, f"missing rows {sorted(expected - observed)}")

    ten_bit_rows = re.findall(
        r"^TARGET_TEN_BIT phase=(\d+) ctrl=(\d+) controller=([01]) target=([01]) wire=([01])$",
        log, re.M,
    )
    require(len(ten_bit_rows) == 4, f"ten-bit rows {ten_bit_rows}")
    ten_bit_seen = set()
    for phase, controller, controller_support, target_support, wire in (
        tuple(map(int, row)) for row in ten_bit_rows
    ):
        require((phase, controller) in {(0, 2), (0, 3), (1, 2), (1, 3)} - ten_bit_seen,
                f"unexpected ten-bit row {phase} {controller}")
        require(controller_support == target_support == wire == 1, "missing ten-bit wire result")
        ten_bit_seen.add((phase, controller))
        print(f"ten_bit phase={phase} controller={controller} "
              f"controller_support={controller_support} target_support={target_support} wire={wire}")

    registers = re.findall(
        r"^TARGET_REGS phase=([01]) target=([23]) gc=([01]) con=(\d+) "
        r"hold=(\d+) setup=(\d+)$", log, re.M
    )
    register_keys = set(itertools.product("01", "23", "01"))
    for phase, target, gc, con, hold, setup in registers:
        register_keys.remove((phase, target, gc))
        con, hold, setup = map(int, (con, hold, setup))
        require(con == (0x2a4 if gc == "0" else 0x224), f"CON readback {con:#x}")
        require(hold == 0x3c003c and setup == 51, f"SDA readback {hold:#x}/{setup}")
        print(f"registers phase={phase} target={target} gc={gc} con={con:#x} hold={hold:#x} setup={setup}")
    require(not register_keys, f"missing register rows {register_keys}")
    verify_boundaries(log)

    stretch = re.findall(
        r"^TARGET_STRETCH phase=1 ctrl=([23]) scl_low_us=(\d+) stops=(\d+) service_us=(\d+)$",
        log, re.M
    )
    require(sorted(controller for controller, *_ in stretch) == ["2", "3"],
            f"missing or duplicate loaded stretch rows {stretch}")
    for controller, low_us, stops, service_us in (map(int, row) for row in stretch):
        require(100 <= low_us <= service_us < 1_000 and stops == 1,
                f"stretch row {controller} {low_us} {stops} {service_us}")
        print(f"controller={controller} scl_sampled_low_us={low_us} stops={stops} service_us={service_us}")

    for phase in range(2):
        matches = []
        for marker in ("BEGIN", "DONE"):
            matches.append(re.findall(rf"^TARGET_{marker} phase={phase} requests=(\d+)$", log, re.M))
        require(all(len(values) == 1 for values in matches), f"phase markers {phase}: {matches}")
        before, after = (int(values[0]) for values in matches)
        require(after >= before and (phase == 0 or after > before), f"SCMI counters {before} {after}")
        print(f"phase={phase} scmi_requests={after - before}")
    print(f"rows={len(observed)} upper_us={maxima}")
    for key, metric, thread, combined in wide_thread:
        print(f"thread-only over 50 us {key} {metric}: thread={thread} combined={combined}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    args = parser.parse_args()
    try:
        verify(args.log.read_text(errors="replace"))
    except ValueError as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
