#!/usr/bin/env python3
"""Verify Gate B summaries and recompute timer bounds from raw endpoints."""

from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))  # lab/, for labverify
from labverify import elapsed32, require  # noqa: E402


# From OE deassertion until GPIO22's weak pull-down discharges the loopback below the input
# threshold: the firmware's PINDIRS_DECAY_NS (src/wave.rs, which gives its source: observed +
# margin). lab/test_verify_pio_sm.py keeps the two equal.
PINDIRS_DECAY_NS = (7_000, 12_000)

# (pulse count, divider INT:FRAC, cycles, drive ns, nominal period ns,
#  bounds for 1,000 rising intervals in us)
# A period in ns has the same numeric value as 1,000 periods in us.
# At 10 MHz the same 1,000-period span contains period_ns * 10 samples.
CASES = {
    "1khz": (10000, "10000:0", 20, 500000, 1000000, 990000, 1010000),
    "10khz": (10000, "1000:0", 20, 50000, 100000, 99000, 101000),
    "int": (1001, "800:0", 20, 40000, 80000, 79965, 80035),
    "frac": (1001, "800:128", 20, 40025, 80050, 80015, 80085),
    "side": (1000, "1000:0", 20, 50000, 100000, 99000, 101000),
    "opt_side": (1000, "2000:0", 10, 50000, 100000, 99000, 101000),
    "pindirs": (1000, "1000:0", 20, 40000, 100000, 99000, 101000),
    "phase": (10001, "1000:0", 20, 50000, 100000, 99000, 101000),
}
# The phase case drives two channels; every other case one.
CHANNELS = {name: 2 if name == "phase" else 1 for name in CASES}
# A WINDOW row covers 1,000 rising intervals; a case of N pulses has N - 1 intervals.
WINDOWS = {name: (CASES[name][0] - 1) // 1000 for name in CASES}
# Each of the four SMs runs 100 FIFO lifecycles, cycling through the split, TX-only (joined, 16
# deep) and RX-only (joined) configurations in that order (src/fifo.rs `lifecycle`).
SMS = 4
LIFECYCLES = 100
MODES = tuple(len(range(mode, LIFECYCLES, 3)) for mode in range(3))
# The two SM groups (src/wave.rs `group`): three SMs, then all four.
GROUPS = (3, 4)
SM0_DEBUG, SM1_DEBUG, SM1_RXUNDER = 0x01010101, 0x02020202, 0x200


def verify(path):
    runs = []
    for line_no, line in enumerate(path.read_text(errors="replace").splitlines(), 1):
        marker = re.search(r"\bPIO_B_(\w+) (.*)", line)
        if marker is None:
            continue
        kind, data = marker.groups()
        fields = dict(re.findall(r"(\w+)=([^ ]+)", data))
        if kind == "READY":
            require(int(fields["safety"], 0) == 15 and int(fields["clk_hz"]) == 200_000_000,
                    f"line {line_no}: READY needs safety=0xf and clk_hz=200000000")
        if kind == "BEGIN":
            runs.append({})
        if kind not in ("READY", "BOOT"):
            runs[-1].setdefault(kind, []).append((line_no, fields))
    require(len(runs) == 2, f"expected idle and loaded runs, found {len(runs)} BEGIN rows")

    for i, rows in enumerate(runs, 1):
        def lines(kind):
            require(kind in rows, f"run {i}: no {kind} row: {kind!r}")
            return rows[kind]

        def entries(kind):
            return [f for _, f in lines(kind)]

        def value(row, key):
            return int(row[key], 0)

        def check(condition, what, row=None, probe=None):
            # `probe` is the tuple the verifier printed before its checks were named; procedures that
            # replay mutations against this verifier match its repr in stderr.
            require(condition, f"run {i}: {what}" + (f": {row}" if row is not None else "")
                    + (f" {probe!r}" if probe is not None else ""))

        check(len(entries("BEGIN")) == len(entries("END")) == len(entries("STACK")) == 1,
              "one BEGIN, END and STACK row each")
        end, = entries("END")
        check(end["result"] == "Ok(())" and value(end, "run") == i, "END result and run", end)
        check(0 < elapsed32(value(end, "start"), value(end, "end")) < 30_000_000, "END duration", end)
        check(value(end, "safety") == 15 and value(end, "dma") == 0, "END safety or DMA state", end)
        check(value(end, "stack_free") > 0 and value(entries("STACK")[0], "free") > 0, "stack headroom", end)
        stale, fresh = entries("FDEBUG")
        initial_clear, stale_clear = entries("FDEBUG_CLEAR")
        cleared = value(initial_clear, "value")
        check(value(stale_clear, "value") == cleared, "both FDEBUG clears read the same value", stale_clear)
        check(cleared & (SM0_DEBUG | SM1_DEBUG) == SM1_RXUNDER, "cleared FDEBUG holds only SM1 RXUNDER",
              initial_clear)
        for row in (stale, fresh):
            check(value(row, "latched") == value(row, "retired") == cleared | SM0_DEBUG,
                  "FDEBUG latched/retired", row)
        order = [kind for _, kind in sorted(
            (line, kind) for kind in ("FDEBUG_CLEAR", "FDEBUG", "FDEBUG_END")
            for line, _ in lines(kind)
        )]
        check(order == ["FDEBUG_CLEAR", "FDEBUG", "FDEBUG_CLEAR", "FDEBUG", "FDEBUG_END"],
              f"FDEBUG row order {order}")
        debug_end, = entries("FDEBUG_END")
        check(value(debug_end, "target_reset") == cleared, "FDEBUG_END target_reset", debug_end)
        check(value(debug_end, "neighbor_reset") == cleared & ~SM1_RXUNDER, "FDEBUG_END neighbor_reset",
              debug_end)
        echo, = entries("ECHO")
        check(value(echo, "word") == 21, "ECHO word", echo)
        check(len(entries("FIFO")) == SMS, f"{SMS} FIFO rows")
        for n, row in enumerate(entries("FIFO")):
            check(value(row, "sm") == n, "FIFO rows in SM order", row)
            check(tuple(value(row, key) for key in ("split", "tx", "rx", "tx_16", "rx_16"))
                  == (*MODES, MODES[1], MODES[2]), "FIFO lifecycle counts", row)
            check(value(row, "dreq") == 0, "FIFO DREQ enabled", row)
            check(elapsed32(value(row, "start"), value(row, "end")) < 30_000_000, "FIFO duration", row)
        check(len(entries("WAVE")) == sum(CHANNELS.values()), f"{sum(CHANNELS.values())} WAVE rows")
        check(len(entries("WAVE_END")) == len(CASES) - 1, f"{len(CASES) - 1} WAVE_END rows")
        windows_expected = sum(WINDOWS[name] * CHANNELS[name] for name in CASES)
        check(len(entries("WINDOW")) == windows_expected, f"{windows_expected} WINDOW rows")
        for name, (pulses, divider, cycles, drive, period, lower, upper) in CASES.items():
            for ch in range(CHANNELS[name]):
                wave, = [r for r in entries("WAVE") if r["case"] == name and value(r, "channel") == ch]
                check(value(wave, "edges") == 2 * pulses, f"{name} channel {ch} edges", wave, (name, ch, wave))
                check(wave["clkdiv"] == divider and value(wave, "cycles") == cycles,
                      f"{name} divider or cycles", wave)
                check(value(wave, "quantum_ns") == 100, f"{name} quantum", wave)
                check(value(wave, "drive_ns") == drive, f"{name} drive time", wave)
                decay_lo, decay_hi = PINDIRS_DECAY_NS if name == "pindirs" else (-1000, 1000)
                high_min, high_max = value(wave, "high_min_ns"), value(wave, "high_max_ns")
                check(drive + decay_lo <= high_min <= high_max <= drive + decay_hi,
                      f"{name} high time {high_min}..{high_max} ns", wave, (name, high_min, high_max))
                period_min, period_max = value(wave, "period_min_ns"), value(wave, "period_max_ns")
                check(period - 1000 <= period_min <= period_max <= period + 1000,
                      f"{name} period {period_min}..{period_max} ns", wave, (name, period_min, period_max))
                windows = [r for r in entries("WINDOW") if r["case"] == name and value(r, "channel") == ch]
                check(len(windows) == WINDOWS[name], f"{name} channel {ch}: {WINDOWS[name]} WINDOW rows",
                      probe=(name, ch, windows))
                for j, row in enumerate(windows):
                    check(value(row, "i") == j and value(row, "intervals") == 1000,
                          f"{name} window index or interval count", row)
                    lo = elapsed32(value(row, "first_hi"), value(row, "last_lo")) - 1
                    hi = elapsed32(value(row, "first_lo"), value(row, "last_hi")) + 1
                    check(lower <= lo <= hi <= upper, f"{name} window {lo}..{hi} us", row, (name, ch, row))
                    check((lo, hi) == (value(row, "sum_lo"), value(row, "sum_hi")),
                          f"{name} window summary differs from its endpoints", row)
                    if name in ("int", "frac"):
                        check(lo <= period <= hi, f"{name} window {lo}..{hi} excludes {period}", row, (name, lo, hi))
                        samples = elapsed32(value(wave, "first"), value(wave, "last"))
                        check(abs(samples - period * 10) <= 1, f"{name} span {samples} samples", wave,
                              (name, samples))
            if name != "phase":
                finish, = [r for r in entries("WAVE_END") if r["case"] == name]
                check(value(finish, "pass") == 1 and value(finish, "elapsed") < 30_000_000,
                      f"{name} WAVE_END pass or duration", finish)
                check(value(finish, "safety") == 15 and value(finish, "dma") == 0,
                      f"{name} WAVE_END safety or DMA state", finish)

        phase, = entries("PHASE")
        check(value(phase, "pulses") == CASES["phase"][0] and value(phase, "uncertainty_ns") == 100,
              "PHASE pulses or uncertainty", phase)
        check(value(phase, "pass") == 1 and value(phase, "elapsed") < 30_000_000, "PHASE pass or duration", phase)
        check(value(phase, "safety") == 15 and value(phase, "dma") == 0, "PHASE safety or DMA state", phase)
        for field in ("first", "last"):
            a, b = [r for r in entries("WAVE") if r["case"] == "phase"]
            difference = (elapsed32(value(a, field), value(b, field)) + (1 << 31)) % (1 << 32) - (1 << 31)
            check(difference * 100 == value(phase, f"{field}_ns"), f"PHASE {field}_ns differs from the WAVE rows",
                  phase)
            check(abs(difference * 100) + 100 <= 2000, f"PHASE {field} skew {difference * 100} ns", phase)
        check(len(entries("GROUP")) == len(GROUPS), f"{len(GROUPS)} GROUP rows")
        for count, row in zip(GROUPS, entries("GROUP")):
            check(value(row, "sms") == value(row, "completions") == count, f"GROUP of {count} SMs", row)
            check(value(row, "flags") == (1 << count) - 1, f"GROUP of {count} flags", row)
            check(value(row, "remaining") == value(row, "dma") == 0, f"GROUP of {count} leftovers", row)
            check(value(row, "elapsed") <= 1_000, f"GROUP of {count} duration", row)

        print(f"PASS run={i} fifo={SMS * LIFECYCLES} waves={len(CASES) - 1} phase={CHANNELS['phase']} "
              f"groups={len(GROUPS)} begin_line={rows['BEGIN'][0][0]} end_line={rows['END'][0][0]}")


if __name__ == "__main__":
    verify(Path(sys.argv[1]))
