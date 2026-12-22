#!/usr/bin/env python3
"""Check one normalized UART0 capture from timer-parity --features periodic."""
import argparse
import re
from pathlib import Path

from labverify import load, require

P = 1000
TICKS = 2000
DELAYS = (400, 1010, 3300) * 10
# Thread return, including sampling (timer-parity/src/delay.rs MAX_OVERSHOOT_US).
RETURN_US = load(Path(__file__).with_name("verify-delay.py")).MAX_US[P] - P


def verify(output):
    rows = iter(line for line in output.splitlines() if line.startswith("PERIODIC_"))
    boot = re.fullmatch(r"PERIODIC_BOOT nonce=([0-9a-f]{8}) PLAT_INIT ok=1 .+", next(rows, ""))
    require(boot, "boot")
    nonce = boot[1]

    def read(kind, pattern):
        match = re.fullmatch(f"PERIODIC_{kind} nonce={nonce} " + pattern, next(rows, ""))
        require(match, kind.lower())
        return map(int, match.groups())

    total = 0
    for core in (0, 1):
        start = None
        n = 0
        # Both phases on proc0 share one construction sample and tick index.
        modes = ("irq", "poll") if core == 0 else ("irq",)
        for mode in modes:
            origin, low, high, last, skipped, expected, mismatches = read(
                "PHASE", rf"core={core} mode={mode} start=(\d+) period_us={P} ticks={TICKS} "
                r"min_us=(-?\d+) max_us=(-?\d+) last_us=(-?\d+) skipped=(\d+) "
                r"expected=(-?\d+) mismatches=(\d+)",
            )
            require(origin < 2**32 and start in (None, origin), "start")
            start = origin
            require(0 <= low <= last <= high < P, "phase_range")
            require(last <= RETURN_US, "drift")
            require(mode != "irq" or high <= RETURN_US, "irq_bound")
            require(mismatches == 0, "tick_count")
            require(skipped == expected, "phase_sum")
            n += TICKS + skipped
            total += skipped

        previous = n * P + last
        for i, delay in enumerate(DELAYS):
            entered, sample, count, expected, phase, recovery, recovered = read(
                "SKIP", rf"core={core} i={i} delay_us={delay} entered_us=(\d+) sample_us=(\d+) "
                r"skipped=(\d+) expected=(-?\d+) phase_us=(-?\d+) next_us=(\d+) next_skipped=(\d+)",
            )
            require(entered >= previous + delay, "injection")
            require(count == expected == sample // P - n - 1, "skip_count")
            n += 1 + count
            require(phase == sample - n * P and phase >= 0, "skip_phase")
            # A deliberate overrun (e.g. 3.3 P) already has phase error on
            # entry. Bound return from the later of entry and the due tick.
            require(0 <= sample - max(entered, n * P) <= RETURN_US, "skip_return")
            require(recovered == recovery // P - n - 1, "recovery_count")
            n += 1 + recovered
            require(0 <= recovery - n * P <= RETURN_US, "recovery_phase")
            previous = recovery
            total += count + recovered

    injections = 2 * len(DELAYS)
    ticks = 3 * TICKS + 2 * injections
    (reported,) = read("FW_END", rf"ticks={ticks} injections={injections} skipped=(\d+) result=PASS")
    require(reported == total, "sum")
    require(next(rows, None) is None, "extra")
    return f"nonce={nonce} ticks={ticks} injections={injections} skipped={total}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("uart0", type=Path)
    args = parser.parse_args()
    try:
        result = verify(args.uart0.read_text())
    except (OSError, UnicodeError):
        parser.exit(1, "VERIFY_PERIODIC_FAIL capture\n")
    except ValueError as error:
        parser.exit(1, f"VERIFY_PERIODIC_FAIL {error}\n")
    print(f"VERIFY_PERIODIC_PASS {result}")


if __name__ == "__main__":
    main()
