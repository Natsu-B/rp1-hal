#!/usr/bin/env python3
"""Verify the telemetry of one cold boot of a servo-skeleton image: its UART0 and UART10
captures and `servo-samples`.

usage: verify.py {base,outputs,safety} LOG --bundle ID

The verdict covers the booted image and its sample telemetry only. Pin observations (the EN
level, PWM edges) belong to the run record, not to this verdict.

LOG holds `continuous/` (the runner's UART0 and UART10 captures with the force-boot events, as
for `v7/verify.py`) and `samples.txt` (the output of `ping-client`'s `servo-samples` bin).
ID is `rp1.bundle=` of the cmdline.txt staged to TFTP, read right after the deploy (the
runner keeps it as `expected-bundle.txt` in the row directory and passes
`--bundle "$(cat expected-bundle.txt)"`).

- Image: UART10 after the force-boot names exactly one checked bundle, ID. This is what tells
  the three variants apart; their telemetry can be identical.

- UART0 after the force-boot: the one line `PLAT_INIT ok=1 …` (the image logs nothing else).
- Samples: as many as asked, no loss or error, no overrun, every step of the sample time within
  STEP_BOUND of the 1 ms period and the mean step within MEAN_BOUND of it. The image states the
  1 kHz schedule (`tick += 1.millis()`, 1 MHz timer) and counts overruns; it states no jitter
  bound, so STEP_BOUND is this verifier's (HW 2026-12-08: steps 995-1000 ticks).
- Position and duty for the variant: `base` and `outputs` 0 and 0 (no setpoint, no encoder
  edge); `safety` a position in -1..=1 from the EN edge on the encoder's B input and, on every
  sample, duty = |position| (`duty_mismatches=0`).
- Status before and after the reader: PCIe Up, SCMI serving, both cores Running; shared memory
  Ready after.
"""
import argparse
from pathlib import Path
import sys

LAB = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(LAB))
import labverify  # noqa: E402

v7 = labverify.load(LAB / "v7/verify.py", "v7_verify")

PERIOD = 1000  # timer ticks (1 MHz) per control tick
STEP_BOUND = 50
MEAN_BOUND = 1
WANTED = 1000
VARIANTS = ("base", "outputs", "safety")


def marker(path, prefix):
    """The `key=value` fields of the one line of `path` that starts with `prefix`."""
    hits = [line for line in path.read_text(errors="replace").splitlines() if line.startswith(prefix)]
    labverify.require(len(hits) == 1, f"{path.name}: expected one {prefix.strip()} line, found {len(hits)}")
    return labverify.fields(hits[0])


def values(text):
    labverify.require(text != "-" and "..." not in text, f"value list {text} is empty or cut")
    return {int(v) for v in text.split(",")}


def check_status(f, phase):
    labverify.require(f["pcie"] == "Up" and f["scmi"].startswith("Serving"),
                      f"{phase}: PCIe {f['pcie']}, SCMI {f['scmi']}")
    labverify.require(f["proc0"] == "Running" and f["proc1"] == "Running",
                      f"{phase}: cores {f['proc0']} {f['proc1']}")


def verify(variant, log, bundle):
    labverify.check_bundle(log, bundle)
    lines = [line for line in v7.booted_uart0(log) if line.strip()]
    labverify.require(len(lines) == 1 and lines[0].startswith("PLAT_INIT ok=1 "),
                      f"uart0: expected only the PLAT_INIT ok=1 line, got {lines[:3]}")
    path = log / "samples.txt"
    before = marker(path, "SERVO_STATUS phase=before ")
    check_status(before, "before")
    marker(path, "SERVO_READY ")
    s = marker(path, "SERVO_SAMPLES ")
    n = int(s["n"])
    labverify.require(int(s["wanted"]) >= WANTED and n == int(s["wanted"]),
                      f"samples: {n} of {s['wanted']}, want at least {WANTED}")
    labverify.require(s["lost"] == "0" and s["errors"] == "0" and s["result"] == "PASS",
                      f"samples: lost={s['lost']} errors={s['errors']} result={s['result']}")
    labverify.require(s["overruns_first"] == "0" and s["overruns_last"] == "0",
                      f"samples: overruns {s['overruns_first']}..{s['overruns_last']}")
    low, high = int(s["dt_min"]), int(s["dt_max"])
    labverify.require(PERIOD - STEP_BOUND <= low <= high <= PERIOD + STEP_BOUND,
                      f"samples: steps {low}..{high} ticks, bound {PERIOD}±{STEP_BOUND}")
    mean = int(s["span"]) / (n - 1)
    labverify.require(abs(mean - PERIOD) <= MEAN_BOUND, f"samples: mean step {mean:.3f} ticks")
    positions, duties = values(s["positions"]), values(s["duties"])
    if variant == "safety":
        labverify.require(positions <= {-1, 0, 1} and duties <= {0, 1},
                          f"samples: positions {sorted(positions)} duties {sorted(duties)}")
        labverify.require(s["duty_mismatches"] == "0",
                          f"samples: {s['duty_mismatches']} samples with duty != |position|, "
                          f"first {s['first_mismatch']}")
    else:
        labverify.require(positions == {0} and duties == {0},
                          f"samples: positions {sorted(positions)} duties {sorted(duties)}, want 0 and 0")
    after = marker(path, "SERVO_STATUS phase=after ")
    check_status(after, "after")
    labverify.require(after["shm"] == "Ready", f"after: shared memory {after['shm']}")
    return (f"bundle={bundle} n={n} dt_min={low} dt_max={high} mean_step={mean:.3f} "
            f"positions={s['positions']} duties={s['duties']}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("variant", choices=VARIANTS)
    parser.add_argument("log", type=Path)
    parser.add_argument("--bundle", required=True, help="bundle ID of the deployed boot set")
    args = parser.parse_args()
    try:
        detail = verify(args.variant, args.log, args.bundle)
    except (KeyError, OSError, ValueError) as error:
        print(f"SERVO_TELEMETRY_VERDICT variant={args.variant} result=FAIL reason={error}")
        return 1
    print(f"SERVO_TELEMETRY_VERDICT variant={args.variant} result=PASS {detail}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
