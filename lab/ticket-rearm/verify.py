#!/usr/bin/env python3
"""Verify one cold boot of the ticket-rearm image: its UART0 and UART10 captures and the output
of `ping-client`'s `ticket-rearm` (and, if present, of the control reader).

usage: verify.py LOG --bundle ID

LOG holds `continuous/` (the runner's UART0 and UART10 captures with the force-boot events, as
for `v7/verify.py`), `rearm.txt` (the output of `ticket-rearm` with its default arguments) and
optionally `control.txt` (the output of `ticket-rearm-control`, built by
`lab/ticket-rearm/control`). ID is `rp1.bundle=` of the cmdline.txt staged to TFTP, read right
after the deploy.

The plan is fixed before any hardware run: ROUNDS 100, DELAY_MS 20, DEADLINE_MS 1000 (the
client's defaults); a run with other arguments fails. PASS (`TICKET_REARM_VERDICT result=PASS`)
needs all of:
- Image: UART10 after the force-boot names exactly one checked bundle, ID; UART0 after it holds
  the one line `PLAT_INIT ok=1 …`.
- Status before and after: PCIe Up, SCMI serving, both cores Running; shared memory Ready after.
- Every round 1..ROUNDS once, in order, then `TICKET_REARM_END`: no stale message before the
  round, the data message and proc1's report for that round.
- The scenario happened in every round: proc1's empty wake pulsed (`empty_pulsed=1`: the reader
  was waiting and its ticket was spent without data). A round without it is INCONCLUSIVE, not
  PASS.
- The re-arm worked in every round: the data's own wake pulsed (`data_pulsed=1`: the reader had
  armed a fresh ticket), the data came between DELAY_MS and DELAY_MS + SLACK_MS after the
  round's start, and the wait neither took a final scan at the deadline nor found data late
  (`deadline_checks=0`, `late=0`) and was woken at least twice (`woken>=2`).

`control.txt`, if present, is reported on its own line and never makes the verdict pass. Its
capture is checked like `rearm.txt` (status, plan, every round with data and report, the empty
wake pulsed in every round): `INVALID` otherwise. Then `REPRODUCED` if in every round the data's
wake did not pulse (`data_pulsed=0`) and the data came at the deadline or later (elapsed at
least DEADLINE_MS - EARLY_MS); `NOT_REPRODUCED` otherwise, with the count of each.
"""
import argparse
from pathlib import Path
import sys

LAB = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(LAB))
import labverify  # noqa: E402

v7 = labverify.load(LAB / "v7/verify.py", "v7_verify")

ROUNDS = 100
DELAY_MS = 20
DEADLINE_MS = 1000
# Scheduling and IRQ delivery after the data's pulse; far below DEADLINE_MS - DELAY_MS.
SLACK_MS = 50
# The pre-fix reader finds the data in its final scan at the deadline, measured from just after
# the `go` send; the round's clock started just before it.
EARLY_MS = 5
ROUND_KEYS = ("round", "stale", "elapsed_us", "attempts", "empty_pulsed", "data_pulsed", "sleeps", "woken",
              "rechecks", "late", "deadline_checks")


class Inconclusive(ValueError):
    pass


def lines(path, prefix):
    return [line for line in path.read_text(errors="replace").splitlines() if line.startswith(prefix)]


def marker(path, prefix):
    hits = lines(path, prefix)
    labverify.require(len(hits) == 1, f"{path.name}: expected one {prefix.strip()} line, found {len(hits)}")
    return labverify.fields(hits[0])


def check_status(f, phase):
    labverify.require(f["pcie"] == "Up" and f["scmi"].startswith("Serving"),
                      f"{phase}: PCIe {f['pcie']}, SCMI {f['scmi']}")
    labverify.require(f["proc0"] == "Running" and f["proc1"] == "Running",
                      f"{phase}: cores {f['proc0']} {f['proc1']}")


def rounds(path, name):
    """The rounds of one reader's output, after its status, plan and shape are checked."""
    check_status(marker(path, "TICKET_REARM_STATUS phase=before "), f"{path.name} before")
    start = marker(path, "TICKET_REARM_START ")
    labverify.require(start["reader"] == name, f"{path.name}: reader {start['reader']}, expected {name}")
    plan = (int(start["rounds"]), int(start["delay_ms"]), int(start["deadline_ms"]))
    labverify.require(plan == (ROUNDS, DELAY_MS, DEADLINE_MS),
                      f"{path.name}: plan rounds/delay/deadline {plan}, fixed {(ROUNDS, DELAY_MS, DEADLINE_MS)}")
    end = marker(path, "TICKET_REARM_END ")
    labverify.require(end["reader"] == name and int(end["rounds"]) == ROUNDS, f"{path.name}: end {end}")
    after = marker(path, "TICKET_REARM_STATUS phase=after ")
    check_status(after, f"{path.name} after")
    labverify.require(after["shm"] == "Ready", f"{path.name} after: shared memory {after['shm']}")
    rows = [labverify.fields(line) for line in lines(path, "TICKET_REARM_ROUND ")]
    labverify.require([int(r["round"]) for r in rows] == list(range(1, ROUNDS + 1)),
                      f"{path.name}: rounds {[r.get('round') for r in rows][:5]}…, want 1..{ROUNDS} once each")
    out = []
    for r in rows:
        labverify.require(r["data"] == "ok" and r["report"] == "ok",
                          f"{path.name} round {r['round']}: data {r['data']}, report {r['report']}")
        out.append({key: int(r[key]) for key in ROUND_KEYS})
    for r in out:
        labverify.require(r["stale"] == 0, f"{path.name} round {r['round']}: {r['stale']} stale messages")
    return out


def scenario(rows, name):
    missing = [r["round"] for r in rows if r["empty_pulsed"] != 1]
    labverify.require(not missing, f"{name}: the empty wake did not pulse in rounds {missing[:5]}", Inconclusive)


def rearmed(r):
    """Why round `r` does not show the re-arm, or None."""
    if r["data_pulsed"] != 1:
        return "the data's wake did not pulse"
    if not DELAY_MS * 1000 <= r["elapsed_us"] <= (DELAY_MS + SLACK_MS) * 1000:
        return f"elapsed {r['elapsed_us']} us"
    if r["deadline_checks"] != 0 or r["late"] != 0:
        return f"deadline_checks={r['deadline_checks']} late={r['late']}"
    if r["woken"] < 2:
        return f"woken={r['woken']}"
    return None


def summary(rows):
    elapsed = sorted(r["elapsed_us"] for r in rows)
    return (f"rounds={len(rows)} elapsed_us_min={elapsed[0]} elapsed_us_max={elapsed[-1]} "
            f"data_pulsed={sum(r['data_pulsed'] for r in rows)} "
            f"deadline_checks={sum(r['deadline_checks'] for r in rows)}")


def verify(log, bundle):
    labverify.check_bundle(log, bundle)
    text = [line for line in v7.booted_uart0(log) if line.strip()]
    labverify.require(len(text) == 1 and text[0].startswith("PLAT_INIT ok=1 "),
                      f"uart0: expected only the PLAT_INIT ok=1 line, got {text[:3]}")
    rows = rounds(log / "rearm.txt", "ticket-rearm")
    scenario(rows, "rearm.txt")
    for r in rows:
        reason = rearmed(r)
        labverify.require(reason is None, f"rearm.txt round {r['round']}: {reason}")
    return summary(rows)


def control(log):
    """The control line, or None without `control.txt`."""
    path = log / "control.txt"
    if not path.exists():
        return None
    try:
        rows = rounds(path, "ticket-rearm-control")
        scenario(rows, "control.txt")
    except (KeyError, OSError, ValueError) as error:
        return f"TICKET_REARM_CONTROL result=INVALID reason={error}"
    slept = [r for r in rows
             if r["data_pulsed"] == 0 and r["elapsed_us"] >= (DEADLINE_MS - EARLY_MS) * 1000]
    result = "REPRODUCED" if len(slept) == len(rows) else "NOT_REPRODUCED"
    return f"TICKET_REARM_CONTROL result={result} slept_to_deadline={len(slept)} {summary(rows)}"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("log", type=Path)
    parser.add_argument("--bundle", required=True, help="bundle ID of the deployed boot set")
    args = parser.parse_args()
    try:
        detail = verify(args.log, args.bundle)
        line, rc = f"TICKET_REARM_VERDICT result=PASS bundle={args.bundle} {detail}", 0
    except Inconclusive as error:
        line, rc = f"TICKET_REARM_VERDICT result=INCONCLUSIVE reason={error}", 2
    except (KeyError, OSError, ValueError) as error:
        line, rc = f"TICKET_REARM_VERDICT result=FAIL reason={error}", 1
    print(line)
    extra = control(args.log)
    if extra:
        print(extra)
    return rc


if __name__ == "__main__":
    sys.exit(main())
