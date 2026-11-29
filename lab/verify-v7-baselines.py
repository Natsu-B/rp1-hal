#!/usr/bin/env python3
"""Reduce the raw V7 alarm and link baseline samples against the frozen gates."""

import argparse
import json
from pathlib import Path
import re
import statistics
import struct

U32 = 1 << 32


def require(ok, message):
    if not ok:
        raise ValueError(message)


def one(text, tag, body):
    lines = [line for line in text.splitlines() if line.startswith(f"{tag} ")]
    require(len(lines) == 1, f"{tag}: expected one line, got {len(lines)}")
    match = re.fullmatch(rf"{tag} {body}", lines[0])
    require(match is not None, f"{tag}: unexpected fields or failure")
    return match.groups()


def rank(samples, percentile):
    return sorted(samples)[(len(samples) * percentile + 99) // 100 - 1]


def delta(new, old):
    return (new - old) % U32


def alarm(uart, raw, core, alarm_no, observer):
    run, first = one(uart, "MOTOR_IRQ_START",
                     rf"run=([0-9a-f]{{8}}) core={core} alarm={alarm_no} priority=2 first=(\d+) period_us=1000")
    one(uart, "MOTOR_IRQ_BOOT", rf"run={run} PLAT_INIT ok=1 .+")
    max_late, max_mask, elapsed, stack, free = map(int, one(
        uart, "MOTOR_IRQ_BASELINE_END",
        rf"run={run} core={core} alarm={alarm_no} ticks=100000 missed=0 duplicate=0 "
        r"late_max_us=(\d+) mask_max_us=(\d+) elapsed_us=(\d+) expired=100 cancelled=100 "
        r"stack_bytes=(\d+) stack_free=(\d+) result=PASS"))
    first = int(first)
    header = struct.pack("<8I", 0x4D305452, int(run, 16), core, alarm_no, first, 100_000, 100, 100)
    require(raw.startswith(header) and len(raw) == len(header) + 100_000 * 24, "trace header or size")
    require(0 < free <= stack, "stack sentinel")
    require(99_999_000 <= elapsed <= 120_000_000, "run length")
    latencies, masks, markers, marker_overhead = [], [], [], []
    for i, (enter, opening, pin, closing, leave, state) in enumerate(
            struct.iter_unpack("<6I", memoryview(raw)[len(header):])):
        latch = (first + i * 1000) % U32
        late = delta(enter, latch)
        before, wrote, after, end = (delta(t, enter) for t in (opening, pin, closing, leave))
        require(late <= 50 and before <= wrote <= after <= end < 100,
                f"deadline {i}: late={late}, timestamps={before, wrote, after, end}")
        entry_state, slot_state, restored = state & 0x1ff, (state >> 9) & 0x1ff, state >> 18
        require((entry_state == 0 or 0x40 < entry_state <= 0xe0)
                and slot_state == 0x40 and restored == entry_state,
                f"deadline {i}: mask state {state:#x}")
        latencies.append(late)
        masks.append(end + 1)
        markers.append(pin)
        marker_overhead.append(wrote)
    require(max(latencies) == max_late and max(masks) == max_mask, "marker and raw trace differ")
    require(delta(markers[-1], first) <= elapsed <= 100_000_000, "last marker and elapsed differ")

    external = observer_edges(observer, 34)
    require(200 <= len(external) <= 1_900 and external[0][1] == 1, "M0 first GPIO observation incomplete")
    ticks = [delta(t, external[0][0]) for t, _ in external]
    points = [delta(t, markers[0]) for t in markers[:len(ticks)]]
    scale, offset = statistics.linear_regression(ticks, points)
    require(abs(scale * 80 - 1) < 0.001, "GPIO observer timebase")
    residual = max(abs(t * scale + offset - p) for t, p in zip(ticks, points))
    require(residual <= 3, f"GPIO timestamp residual {residual:.3f} us")
    return dict(result="PASS", run=run, core=core, alarm=alarm_no, ticks=len(latencies),
                min_us=min(latencies), p99_us=rank(latencies, 99), max_us=max_late,
                jitter_us=max_late - min(latencies), mask_max_us=max_mask,
                stack_used_bytes=stack - free, wire_edges=len(external),
                max_instrumented_marker_delay_us=max(marker_overhead),
                max_marker_residual_us=round(residual, 3))


def observer_edges(capture, pin):
    state = capture["state"]
    edges = [(tick, high) for tick, channel, high in capture["edges"] if channel == pin]
    require([len(edges), 0, 0] == capture["pcnt"] and len(edges) == len(capture["edges"]),
            f"GPIO{pin}: MCPWM and PCNT edge counts differ")
    require(all(state[key] == 0 for key in ("active", "expired", "dropped", "saturated")),
            f"GPIO{pin}: bad observer state")
    require(len(edges) == state["count"], f"GPIO{pin}: observer records missing")
    require(all(high in (0, 1) for _, high in edges) and all(
        high != next_high and 0 < delta(next_tick, tick) < U32 // 2
        for (tick, high), (next_tick, next_high) in zip(edges, edges[1:])
    ), f"GPIO{pin}: inconsistent edge order or level")
    return edges


def pwm_wire(captures):
    require(set(captures) == {"0", "25", "50", "75", "100"}, "missing PWM plateau")
    result = {}
    for label, entry in captures.items():
        duty = int(label)
        edges = observer_edges(entry["capture"], 4)
        if duty in (0, 100):
            samples = entry["levels"]
            require(not edges and samples == [duty // 100] * 3, f"incorrect constant {duty}%")
            result[label] = dict(edges=0, level=samples[0])
            continue
        cycles = [
            (delta(stop, start), delta(fall, start))
            for (start, high), (fall, _), (stop, _) in zip(edges, edges[1:], edges[2:])
            if high
        ]
        require(len(cycles) >= 100, f"too few {duty}% cycles")
        require(all(79_200 <= period <= 80_800 and abs(100 * high - duty * period) <= period
                    for period, high in cycles), f"{duty}% PWM period or duty exceeded bound")
        result[label] = dict(cycles=len(cycles),
                             min_duty=round(min(100 * high / period for period, high in cycles), 4),
                             max_duty=round(max(100 * high / period for period, high in cycles), 4))
    return result


def link(console, samples, mode, uart):
    run, = one(samples, "MOTOR_LINK_START", rf"run=([0-9a-f]{{8}}) mode={mode}")
    generation, = one(samples, "MOTOR_LINK_READY", r"generation=([1-9]\d*)")
    metrics = list(map(int, one(
        console, "MOTOR_LINK_BASELINE_END",
        rf"run={run} mode={mode} rpc=5000 channel=2 idle=2 failed=0 "
        r"min_ns=(\d+) p50_ns=(\d+) p99_ns=(\d+) max_ns=(\d+) elapsed_ms=(\d+) result=PASS")))
    lines = iter(samples.splitlines()[2:])

    def sample(endpoint, seq, nonce):
        match = re.fullmatch(
            rf"MOTOR_LINK_SAMPLE endpoint={endpoint} seq={seq} tx={nonce:08x} rx={nonce:08x} ns=([1-9]\d*) woken=(\d+)",
            next(lines, ""))
        require(match is not None, f"{endpoint} {seq}: invalid sample or nonce mismatch")
        return tuple(map(int, match.groups()))

    value = int(run, 16) & 0xffffff
    rtt = [sample("rpc", seq, value + seq) for seq in range(5000)]
    channel = [sample("channel", seq, (value ^ (1 << 31)) + seq) for seq in range(2)]
    probes = {}
    rp1_idle = iter(line for line in uart.splitlines() if line.startswith("MOTOR_LINK_RP1_IDLE "))
    for endpoint, control in (("rpc", value), ("channel", value ^ (1 << 23))):
        prepare_ns, prepare_wakes = sample(endpoint, 0, 0xe1000000 | control)
        match = re.fullmatch(rf"MOTOR_LINK_IDLE endpoint={endpoint} us=(\d+)", next(lines, ""))
        require(match is not None and int(match[1]) >= 1_000_000, f"{endpoint}: missing idle gap")
        nonce = 0xe2000000 | control
        wake_ns, waits = sample(endpoint, 1, nonce)
        idle = re.fullmatch(
            rf"MOTOR_LINK_RP1_IDLE endpoint={endpoint} nonce={nonce:08x} wfe_us=(\d+)",
            next(rp1_idle, ""))
        require(idle is not None, f"{endpoint}: missing RP1 idle evidence")
        wfe_us = int(idle[1])
        if mode == "irq":
            require(waits > 0 and wfe_us >= 900_000, f"{endpoint}: IRQ idle-to-wake missing")
        else:
            require(prepare_wakes == waits == wfe_us == 0, f"{endpoint}: polling reported IRQ or WFE")
        require(wake_ns >= 2_000_000, f"{endpoint}: timed delay control missing")
        probes[endpoint] = dict(wfe_us=wfe_us, irq_wakes=waits, wake_ns=wake_ns)

    require(next(rp1_idle, None) is None, "unexpected RP1 idle report")
    require(next(lines, "") == f"MOTOR_LINK_TIME elapsed_ms={metrics[-1]} extra=0"
            and next(lines, None) is None, "malformed raw end")
    require(2000 <= metrics[-1] < 60_000, "run length")
    times = [ns for ns, _ in rtt]
    require(metrics[:4] == [min(times), rank(times, 50), rank(times, 99), max(times)],
            "RTT summary disagrees with raw samples")
    if mode == "irq":
        require(metrics[2] <= 100_000 and metrics[3] <= 1_000_000, "IRQ RTT bounds")
    else:
        require(all(wakes == 0 for _, wakes in rtt + channel), "polling samples reported IRQ wake")
    return dict(result="PASS", run=run, mode=mode, generation=int(generation),
                p50_ns=metrics[1], p99_ns=metrics[2], max_ns=metrics[3], idle=probes)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    modes = cli.add_subparsers(dest="mode", required=True)
    m0 = modes.add_parser("alarm")
    m0.add_argument("uart", type=Path)
    m0.add_argument("raw", type=Path)
    m0.add_argument("core", type=int, choices=(0, 1))
    m0.add_argument("alarm", type=int, choices=(0, 1, 2))
    m0.add_argument("observer", type=Path)
    m5 = modes.add_parser("link")
    m5.add_argument("console", type=Path)
    m5.add_argument("samples", type=Path)
    m5.add_argument("wait", choices=("irq", "poll"))
    m5.add_argument("uart", type=Path)
    m6 = modes.add_parser("pwm-wire")
    m6.add_argument("observer", type=Path)
    args = cli.parse_args()
    try:
        if args.mode == "alarm":
            result = alarm(args.uart.read_text(), args.raw.read_bytes(), args.core,
                           args.alarm, json.loads(args.observer.read_text()))
        elif args.mode == "link":
            result = link(args.console.read_text(), args.samples.read_text(), args.wait, args.uart.read_text())
        else:
            result = pwm_wire(json.loads(args.observer.read_text()))
    except (ValueError, OSError, KeyError, TypeError, struct.error, statistics.StatisticsError) as error:
        cli.exit(1, f"FAIL: {error}\n")
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
