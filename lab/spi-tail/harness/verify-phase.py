"""Score measured phase coverage and report the counted cycle distributions."""
from pathlib import Path
import sys

PHASES = range(0, 200, 20)
BINS = 33
TRIALS = 900

def ints(record, key):
    return [int(n) for n in record[key].split(",")]

ok = True
for boot in map(Path, sys.argv[1:]):
    records = [
        dict(item.split("=", 1) for item in line.split()[1:])
        for line in (boot / "deferred.payload").read_text().splitlines()
        if line.startswith("PHASE_SWEEP ")
    ]
    for instance in (2, 5):
        rows = [row for row in records if int(row["instance"]) == instance]
        offsets = sorted(int(row["offset"]) for row in rows)
        assert offsets == list(PHASES), f"{boot.name} SPI{instance}: launch offsets {offsets}"
        for row in rows:
            assert int(row["n"]) == TRIALS, f"{boot.name} SPI{instance}: trials {row}"
            assert len(ints(row, "cycles")) == BINS and sum(ints(row, "cycles")) == TRIALS, \
                f"{boot.name} SPI{instance}: cycle bins {row}"
            assert len(ints(row, "phase")) == len(PHASES) and sum(ints(row, "phase")) == TRIALS, \
                f"{boot.name} SPI{instance}: BUSY phase bins {row}"
            assert 0 <= int(row["late"]) <= int(row["compared"]) <= TRIALS, \
                f"{boot.name} SPI{instance}: late or compared count {row}"
        launch = [sum(bucket) for bucket in zip(*(ints(row, "launch") for row in rows), strict=True)]
        assert len(launch) == len(PHASES) and sum(launch) == TRIALS * len(PHASES), \
            f"{boot.name} SPI{instance}: launch phase bins {launch}"
        phase = [sum(bucket) for bucket in zip(*(ints(row, "phase") for row in rows), strict=True)]
        cycles = [sum(bucket) for bucket in zip(*(ints(row, "cycles") for row in rows), strict=True)]
        earliest = min(int(row["min"]) for row in rows)
        latest = max(int(row["max"]) for row in rows)
        mean = sum(int(row["sum"]) for row in rows) / sum(cycles)
        late = sum(int(row["late"]) for row in rows)
        compared = [row for row in rows if int(row["compared"])]
        lo = min((int(row["compare_min"]) for row in compared), default=0)
        hi = max((int(row["compare_max"]) for row in compared), default=0)
        uncertainty = max(int(row["uncertainty"]) for row in rows)
        passed = min(launch) > 0 and min(phase) > 0 and late > 0
        ok = ok and passed
        print(f"{boot.name} SPI{instance} phase={'PASS' if passed else 'FAIL'} "
              f"n={sum(cycles)} cycles_min_mean_max={earliest}/{mean:.1f}/{latest} "
              f"combined_edge_bracket_width_max={uncertainty} "
              f"legacy_compare_min_max={lo}/{hi} late={late}")
        print(f"  cycle bins, <=24; 25–49; …; >=800: {cycles}")
        print(f"  launch phase bins, 0–19; 20–39; …; 180–199: {launch}")
        print(f"  BUSY phase bins, 0–19; 20–39; …; 180–199: {phase}")
        print(f"  late samples per launch offset: {[int(row['late']) for row in rows]}")
sys.exit(not ok)
