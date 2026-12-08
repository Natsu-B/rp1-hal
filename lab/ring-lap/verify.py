#!/usr/bin/env python3
"""Verify one cold boot of the ring-lap image: its UART0 and UART10 captures and the output of
`ping-client`'s `ring-lap` (and, if present, of the control reader).

usage: verify.py LOG --bundle ID

LOG holds `continuous/` (the runner's UART0 and UART10 captures with the force-boot events, as
for `v7/verify.py`), `lap.txt` (the output of `ring-lap`) and optionally `control.txt` (the
output of `ring-lap-control`, built by `lab/ring-lap/control`). ID is `rp1.bundle=` of the
cmdline.txt staged to TFTP, read right after the deploy.

PASS (`RING_LAP_VERDICT result=PASS`) needs all of:
- Image: UART10 after the force-boot names exactly one checked bundle, ID; UART0 after it holds
  the one line `PLAT_INIT ok=1 …` (the image logs nothing else).
- Status before and after the reader: PCIe Up, SCMI serving, both cores Running; shared memory
  Ready after.
- Correctness, from `lap.txt` (`reader=ring-lap`): no corrupt message (words naming two sequence
  numbers), none out of order, no gap that the reported losses do not explain, no other error,
  and whole messages plus the losses reported between them equal to the writer's span.
- Lapping and sample size: a run of at least MIN_SECONDS with at least MIN_MESSAGES whole
  messages, at least MIN_LOST_EVENTS `Lost` results of which at least MIN_LOST1 are `Lost(1)`,
  and at least MIN_LAPPED of the writer's span lost (accounted minus whole messages, over the
  span). These minima are set before any hardware run of the bursty writer; the README gives
  the reasoning. A `Lost(n)` is either the writer taking the reader's slot between the reader's
  check of the head and its last read of the slot, or a catch-up when the head is more than
  depth (2) ahead, which skips the oldest messages (on entry without copying a payload). The
  reader gets the same `Lost(n)` for both and cannot count them apart. So the minima do not show
  that any copy was interrupted, nor that a taking fell between the final two loads, the window
  the re-read fix closes.

`control.txt`, if present, is reported on its own line and never makes the verdict pass. Its
capture is checked first (status, ready line, `reader=ring-lap-control`, every count a number):
`INVALID` otherwise. Then `REPRODUCED` (the pre-fix reader returned a corrupt message); for a
control without one, its order and accounting must hold as for `lap.txt` (`INVALID` otherwise),
then `NOT_EXERCISED` when the minima above are not met, else `NOT_REPRODUCED`: the race was not
reproduced on this hardware, which proves nothing about the fix.

Both lines carry each reader's `max_pause_us` (its pause setting). The minima are the same for
every setting.
"""
import argparse
from pathlib import Path
import sys

LAB = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(LAB))
import labverify  # noqa: E402

v7 = labverify.load(LAB / "v7/verify.py", "v7_verify")

MIN_SECONDS = 60
MIN_MESSAGES = 60_000
MIN_LOST_EVENTS = 60_000
MIN_LOST1 = 100
MIN_LAPPED = 0.25
COUNTS = ("pops", "messages", "empty", "lost_events", "lost1", "lost", "corrupt", "backwards", "unaccounted",
          "errors", "writer_span", "accounted", "seconds", "max_pause_us")


def marker(path, prefix):
    """The `key=value` fields of the one line of `path` that starts with `prefix`."""
    hits = [line for line in path.read_text(errors="replace").splitlines() if line.startswith(prefix)]
    labverify.require(len(hits) == 1, f"{path.name}: expected one {prefix.strip()} line, found {len(hits)}")
    return labverify.fields(hits[0])


def check_status(f, phase):
    labverify.require(f["pcie"] == "Up" and f["scmi"].startswith("Serving"),
                      f"{phase}: PCIe {f['pcie']}, SCMI {f['scmi']}")
    labverify.require(f["proc0"] == "Running" and f["proc1"] == "Running",
                      f"{phase}: cores {f['proc0']} {f['proc1']}")


def reader(path, name):
    """The counts of one reader's output, after its status and ready lines are checked."""
    check_status(marker(path, "RING_LAP_STATUS phase=before "), f"{path.name} before")
    marker(path, "RING_LAP_READY ")
    s = marker(path, "RING_LAP ")
    labverify.require(s["reader"] == name, f"{path.name}: reader {s['reader']}, expected {name}")
    counts = {key: int(s[key]) for key in COUNTS}
    after = marker(path, "RING_LAP_STATUS phase=after ")
    check_status(after, f"{path.name} after")
    labverify.require(after["shm"] == "Ready", f"{path.name} after: shared memory {after['shm']}")
    return counts, s["result"]


class Short(ValueError):
    """A run that held but did not reach the lapping and sample minima."""


def exercised(c, name):
    labverify.require(c["seconds"] >= MIN_SECONDS, f"{name}: ran {c['seconds']} s, want at least {MIN_SECONDS}",
                      Short)
    labverify.require(c["messages"] >= MIN_MESSAGES,
                      f"{name}: {c['messages']} whole messages, want at least {MIN_MESSAGES}", Short)
    labverify.require(c["lost_events"] >= MIN_LOST_EVENTS,
                      f"{name}: {c['lost_events']} Lost results, want at least {MIN_LOST_EVENTS}", Short)
    labverify.require(c["lost1"] >= MIN_LOST1, f"{name}: {c['lost1']} Lost(1) results, want at least {MIN_LOST1}",
                      Short)
    lapped = (c["accounted"] - c["messages"]) / max(c["writer_span"], 1)
    labverify.require(lapped >= MIN_LAPPED,
                      f"{name}: {lapped:.3f} of the writer span lost, want at least {MIN_LAPPED}", Short)


def in_order(c, name):
    """No message out of order or unaccounted for, no error, and the accounting closes."""
    for key in ("backwards", "unaccounted", "errors"):
        labverify.require(c[key] == 0, f"{name}: {key}={c[key]}")
    labverify.require(c["accounted"] == c["writer_span"],
                      f"{name}: {c['accounted']} messages and losses for a writer span of {c['writer_span']}")


def verify(log, bundle):
    labverify.check_bundle(log, bundle)
    lines = [line for line in v7.booted_uart0(log) if line.strip()]
    labverify.require(len(lines) == 1 and lines[0].startswith("PLAT_INIT ok=1 "),
                      f"uart0: expected only the PLAT_INIT ok=1 line, got {lines[:3]}")
    c, result = reader(log / "lap.txt", "ring-lap")
    labverify.require(c["corrupt"] == 0, f"lap.txt: corrupt={c['corrupt']}")
    in_order(c, "lap.txt")
    labverify.require(result == "PASS", f"lap.txt: the reader reported {result}")
    exercised(c, "lap.txt")
    return " ".join(f"{key}={c[key]}" for key in COUNTS)


def control(log):
    """The control line, or None without `control.txt`."""
    path = log / "control.txt"
    if not path.exists():
        return None
    try:
        c, _ = reader(path, "ring-lap-control")
        detail = " ".join(f"{key}={c[key]}" for key in COUNTS)
        if c["corrupt"] > 0:
            return f"RING_LAP_CONTROL result=REPRODUCED {detail}"
        in_order(c, "control.txt")
        exercised(c, "control.txt")
    except Short as error:
        return f"RING_LAP_CONTROL result=NOT_EXERCISED reason={error}"
    except (KeyError, OSError, ValueError) as error:
        return f"RING_LAP_CONTROL result=INVALID reason={error}"
    return f"RING_LAP_CONTROL result=NOT_REPRODUCED {detail}"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("log", type=Path)
    parser.add_argument("--bundle", required=True, help="bundle ID of the deployed boot set")
    args = parser.parse_args()
    try:
        detail = verify(args.log, args.bundle)
        line, rc = f"RING_LAP_VERDICT result=PASS bundle={args.bundle} {detail}", 0
    except (KeyError, OSError, ValueError) as error:
        line, rc = f"RING_LAP_VERDICT result=FAIL reason={error}", 1
    print(line)
    extra = control(args.log)
    if extra:
        print(extra)
    return rc


if __name__ == "__main__":
    sys.exit(main())
