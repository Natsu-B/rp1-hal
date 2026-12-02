#!/usr/bin/env python3
"""Verify one P-M diagnostic and report observations in cycles and nanoseconds."""

import argparse
import json
from pathlib import Path
import re
import sys


ANSI = re.compile(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[ -/]*[0-~]")
FAULT = re.compile(r"\b(?:panic(?:ked)?|hardfault|busfault|memmanage|usagefault|FAuLT|Oops|SError)\b", re.I)
KEY_VALUE = re.compile(r"[a-z][a-z0-9_]*=[^\s]+", re.ASCII)
ROUNDS = 5000
TRIALS = 32


class Invalid(ValueError):
    pass


def require(condition, message):
    if not condition:
        raise Invalid(message)


def clean(data):
    return ANSI.sub(b"", data).replace(b"\r", b"").replace(b"\0", b"").decode(errors="replace")


def markers(content, name, fields):
    keys = fields.split()
    for line in content.splitlines():
        if line == name or line.startswith(name + " "):
            parts = line.split(" ")[1:]
            require(len(parts) == len(keys) and all(KEY_VALUE.fullmatch(p) for p in parts),
                    f"malformed {name} row")
            row = dict(part.split("=", 1) for part in parts)
            require(list(row) == keys, f"unexpected fields in {name}")
            yield row


def one(content, name, fields):
    rows = list(markers(content, name, fields))
    require(len(rows) == 1, f"expected one {name}, found {len(rows)}")
    return rows[0]


def count(row, key):
    value = row[key]
    require(re.fullmatch(r"[0-9]+", value, re.ASCII), f"invalid {key}")
    return int(value)


def hex_value(row, key, pattern=r"0x[0-9a-f]{1,8}"):
    require(re.fullmatch(pattern, row[key], re.ASCII), f"invalid {key}")
    return int(row[key], 16)


def keyed(content, name, fields, keys, expected):
    result = {}
    for row in markers(content, name, fields):
        key = tuple(row[field] for field in keys)
        require(key in expected and key not in result, f"unexpected or duplicate {name} {key}")
        result[key] = row
    require(result.keys() == set(expected), f"missing {name} rows: {set(expected) - result.keys()}")
    return result


def console(content):
    # sh.py appends the closing tag as a separate line. Its echoed command contains END_''.
    ends = re.findall(r"^END_[0-9a-f]{8} rc=([0-9]+)$", content, re.M)
    require(ends == ["0"] and "SH_TIMEOUT" not in content, "console command failed or is incomplete")
    require(not FAULT.search(content), "console reports a fault")
    return content


def capture(events):
    events = [json.loads(line) for line in events.splitlines()]
    require(events and events[-1].get("kind") == "capture_stop" and events[-1].get("errors") == [],
            "observer did not stop cleanly")
    require(sum(event.get("kind") == "capture_stop" for event in events) == 1,
            "observer stopped more than once")


def percentiles(values):
    order = sorted(values)
    n = len(order)
    return [order[0], order[(n * 50 + 99) // 100 - 1], order[(n * 99 + 99) // 100 - 1], order[-1]]


def counters(uart):
    for (core,), row in keyed(
        uart, "PM_COUNTER", "core hz syst_calib dwt_ctrl ticks lo hi edge0 edge1 stamps stamp_min stamp_max",
        ["core"], [("0",), ("1",)],
    ).items():
        require(count(row, "hz") == 200_000_000 and hex_value(row, "syst_calib") == 0x1387
                and hex_value(row, "dwt_ctrl") & (1 << 25), f"counter inventory on proc{core}")
        require(count(row, "ticks") == 1000 and
                199_000 <= count(row, "lo") <= count(row, "hi") <= 201_000, f"counter rate on proc{core}")
        require(all(0 < count(row, k) <= 200 for k in ("edge0", "edge1"))
                and count(row, "stamps") == 256 and
                0 < count(row, "stamp_min") <= count(row, "stamp_max") <= 200,
                f"stamp calibration on proc{core}")
        print(f"PM_REPORT counter core={core} rate_cyc=[{row['lo']},{row['hi']}] "
              f"stamp_cyc=[{row['stamp_min']},{row['stamp_max']}] dwt_ctrl={row['dwt_ctrl']}")


def m0(uart):
    for (core,), row in keyed(uart, "PM_ALARM_CHECK", "core alarm past cancelled",
                             ["core"], [("0",), ("1",)]).items():
        require(row["alarm"] == core and count(row, "past") == count(row, "cancelled") == 100,
                f"M0 alarm checks on proc{core}")
    print("PM_REPORT m0_v7 n=500000 assignments=0:0,0:1,1:0,1:1,1:2 late_max_us=0 exclusion_max_us=2")
    for (core, load), row in keyed(
        uart, "PM_M0",
        "core alarm row n entries elapsed_us missed bad invalid old_max old_span span edge lo_min lo_max hi_min hi_max",
        ["core", "row"], [(core, load) for core in ("0", "1") for load in ("idle", "loaded")],
    ).items():
        d = {key: count(row, key) for key in row if key != "row"}
        require(row["alarm"] == core and d["n"] == d["entries"] == 100_000 and
                100_000_000 <= d["elapsed_us"] <= 120_000_000 and
                d["missed"] == d["bad"] == d["invalid"] == 0, f"M0 integrity on proc{core} {load}")
        require(0 <= d["old_max"] <= 50 and d["old_span"] + 1 <= 100 and
                0 < d["span"] <= 20_000 and 0 < d["edge"] <= 200 and
                d["lo_min"] <= d["hi_min"] <= d["hi_max"] <= 10_000 and
                d["lo_min"] <= d["lo_max"] <= d["hi_max"], f"M0 limits on proc{core} {load}")
        print(f"PM_REPORT m0 core={core} row={load} n={d['n']} old_late_max_us={d['old_max']} "
              f"old_span_upper_us={d['old_span'] + 1} span_max_cyc={d['span']} edge_max_cyc={d['edge']} "
              f"entry_min_cyc=[{d['lo_min']},{d['hi_min']}] entry_max_cyc=[{d['lo_max']},{d['hi_max']}]")


def monitor(uart):
    maxima = {"0": 0, "1": 0}
    priorities = {"idle": 2, "prio0": 0, "prio1": 1, "prio2": 2, "primask": 2}
    for (core, case), row in keyed(
        uart, "PM_TICK", "core row n held reload shpr ipr expected min max int_min int_max irq53 irq57 active57 pending57",
        ["core", "row"], [(core, case) for core in maxima for case in priorities],
    ).items():
        lo, hi = count(row, "min"), count(row, "max")
        require(count(row, "n") == TRIALS and count(row, "held") == (0 if case == "idle" else TRIALS)
                and count(row, "reload") == 3_999_999 and hex_value(row, "shpr") == 0x40
                and hex_value(row, "ipr") == hex_value(row, "expected") == priorities[case] << 5
                and 0 <= lo <= hi <= 3_999_999
                and 18_000 <= count(row, "int_min") <= count(row, "int_max") <= 22_000,
                f"SysTick integrity on proc{core} {case}")
        if case != "idle":
            require(lo >= 1800, f"SysTick holdoff evidence on proc{core} {case}")
        require(count(row, "active57") <= TRIALS and count(row, "pending57") <= TRIALS,
                f"SysTick SCMI counters on proc{core} {case}")
        count(row, "irq53")
        count(row, "irq57")
        maxima[core] = max(maxima[core], hi)
        print(f"PM_REPORT tick core={core} row={case} n={TRIALS} min_cyc={lo} max_cyc={hi} "
              f"irq53={row['irq53']} irq57={row['irq57']} active57={row['active57']} pending57={row['pending57']}")
    print(f"PM_REPORT observed_m_cyc={maxima['0']} observed_m_prime_cyc={maxima['1']} "
          "hypothesis_cyc=200000 scope=fixture")


def irq57(uart):
    pairs = list(markers(uart, "PM_IRQ57", "seq ipr off on pend_off pend_on taken_off taken_on tick_off tick_on live"))
    require(len(pairs) == TRIALS, "wrong number of IRQ57 pairs")
    differences = []
    for i, row in enumerate(pairs):
        off, on = count(row, "off"), count(row, "on")
        require(count(row, "seq") == i and hex_value(row, "ipr") == 0xc0
                and all(count(row, k) == 0 for k in ("pend_off", "tick_off", "live"))
                and all(count(row, k) == 1 for k in ("pend_on", "taken_off", "taken_on", "tick_on"))
                and 0 < off < 4_000_000 and 0 < on < 4_000_000, f"invalid IRQ57 pair {i}")
        differences.append(on - off)
    lo, p50, p99, hi = percentiles(differences)
    print(f"PM_REPORT irq57 n={TRIALS} extra_min_cyc={lo} extra_p50_cyc={p50} extra_p99_cyc={p99} extra_max_cyc={hi}")


def rtt(samples, start, measure):
    start = one(console(start), "PM_START", "generation")
    measure = console(measure)
    finish = one(measure, "PM_RTT_END", "generation")
    header = one(samples, "PM_RTT_START", "generation run")
    generation = count(header, "generation")
    require(generation > 0 and generation == count(start, "generation") == count(finish, "generation"),
            "RTT link generation changed")
    run = hex_value(header, "run", r"[0-9a-f]{8}")
    require(run & ~0x3fffc000 == 0, "invalid run nonce")
    require([row for row in markers(measure, "PM_RTT_CONSOLE", "row exact_wakes")] ==
            [{"row": "idle", "exact_wakes": "1"}, {"row": "loaded", "exact_wakes": "1"}],
            "client did not complete both RTT rows")
    records = iter(samples.splitlines())
    require(next(records, "") == f"PM_RTT_START generation={generation} run={run:08x}", "RTT header order")
    for index, load in enumerate(("idle", "loaded")):
        durations = []
        for seq in range(ROUNDS):
            row = one(next(records, ""), "PM_RTT", "row seq tx rx ns woken")
            value = run + index * ROUNDS + seq
            ns = count(row, "ns")
            require(row["row"] == load and count(row, "seq") == seq
                    and row["tx"] == row["rx"] == f"{value:08x}" and count(row, "woken") == 1
                    and 0 < ns <= 1_000_000_000, f"RTT {load} sample {seq}")
            durations.append(ns)
        row = one(next(records, ""), "PM_RTT_ROW", "row elapsed_ms load missed")
        load_count = count(row, "load")
        elapsed = count(row, "elapsed_ms")
        require(row["row"] == load and count(row, "missed") == 0 and
                sum(durations) // 1_000_000 <= elapsed < 60_000 and
                (load_count == 0 if index == 0 else load_count >= ROUNDS), f"RTT {load} load or duration")
        lo, p50, p99, hi = percentiles(durations)
        print(f"PM_REPORT rtt row={load} n={ROUNDS} load_irq={load_count} min_ns={lo} p50_ns={p50} p99_ns={p99} max_ns={hi}")
    require(next(records, None) is None, "unexpected data after RTT rows")


def verify(path):
    capture((path / "continuous/events.jsonl").read_text())
    uart = clean((path / "continuous/uart0.raw").read_bytes())
    require(not FAULT.search(uart), "RP1 UART reports a fault")
    ready = one(uart, "PM_READY", "core")
    end = one(uart, "PM_END", "core pulse_errors")
    require(ready["core"] == end["core"] == "1" and count(end, "pulse_errors") == 0
            and uart.index("PM_READY ") < uart.index("PM_END "), "firmware end evidence")
    counters(uart)
    m0(uart)
    monitor(uart)
    irq57(uart)
    rtt((path / "rtt.txt").read_text(), clean((path / "start.raw").read_bytes()),
        clean((path / "measure.raw").read_bytes()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("diagnostic", type=Path)
    args = parser.parse_args()
    try:
        verify(args.diagnostic)
    except (OSError, ValueError) as error:
        print(f"PM_VERIFY result=FAIL detail={error}")
        return 1
    print("PM_VERIFY result=PASS m0=4 tick=10 irq57=32 rtt=10000 scope=diagnostic")
    return 0


if __name__ == "__main__":
    sys.exit(main())
