#!/usr/bin/env python3
"""Verify one cold boot of an unobserved-hw image: its UART0 and UART10 captures and the output
of `ping-client`'s `unobserved-hw` for each scenario run in that boot.

usage: verify.py LOG --bundle ID [--control SCENARIO]

LOG holds `continuous/` (the runner's UART0 and UART10 captures with the force-boot events, as
for `v7/verify.py`) and `s1.txt`, `s2.txt`, `s3.txt`: the output of `unobserved-hw 1`, `2` and
`3` with their default arguments. ID is `rp1.bundle=` of the cmdline.txt staged to TFTP, read
right after the deploy.

Without `--control` the boot ran the image of this tree, and all three scenarios are judged.
With `--control N` it ran the control image for scenario N (`build-control.sh`), and only
`sN.txt` is judged; that judgement never counts as a PASS.

The plan is fixed before any hardware run: ROUNDS 100, DELAY_MS 20, DEADLINE_MS 1000 (the
client's defaults); a run with other arguments fails. Every capture must have:
- Image: UART10 after the force-boot names exactly one checked bundle, ID; UART0 after it holds
  the one line `PLAT_INIT ok=1 …`.
- Status before and after: PCIe Up, SCMI serving, both cores Running; shared memory Ready after.
- Every round 1..ROUNDS once, in order, then `UNOBSERVED_HW_END`, each with proc1's report for
  that scenario.

Each round is then one of:
- not spent: the lab hook never published to an armed ticket (`spent=0`), so the round did not
  set up the scenario;
- re-armed: `published_rang=1` (Linux's own publication found an armed ticket and rang),
  proc1's wait returned `ok`, `elapsed_us` between DELAY_MS and DELAY_MS + SLACK_MS (proc1's
  clock starts at READY; Linux waits 1 ms and a few 50 µs attempts before it spends), and, for
  scenario 3, `served=4` (the four requests filled the reply ring before the wait);
- slept: `published_rang=0` and `elapsed_us` at least DEADLINE_MS - EARLY_MS;
- other.

Scenario lines (`UNOBSERVED_HW_SCENARIO scenario=N result=…`): HOOK_NOT_SPENT if any round was
not spent; otherwise PASS if every round re-armed, else FAIL. The verdict
(`UNOBSERVED_HW_VERDICT result=…`) is PASS only if all three scenarios PASS, HOOK_NOT_SPENT if
any is HOOK_NOT_SPENT and none FAIL, else FAIL (a broken capture is FAIL).

Control line (`UNOBSERVED_HW_CONTROL scenario=N result=…`): INVALID for a broken capture,
HOOK_NOT_SPENT if any round was not spent, REPRODUCED if every round slept, else
NOT_REPRODUCED, with the count of each kind.
"""
import argparse
from pathlib import Path
import sys

LAB = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(LAB))
import labverify  # noqa: E402

v7 = labverify.load(LAB / "v7/verify.py", "v7_verify")

SCENARIOS = (1, 2, 3)
ROUNDS = 100
DELAY_MS = 20
DEADLINE_MS = 1000
# The 1 ms settle, the spend attempts, scheduling and IRQ delivery; far below the deadline.
SLACK_MS = 50
# A wait that slept ends at its deadline, measured from READY.
EARLY_MS = 5
FILLED = 4
ROUND_KEYS = ("round", "stale", "spent", "attempts", "published_rang", "scenario", "served", "elapsed_us")


class HookNotSpent(ValueError):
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


def rounds(path, scenario):
    """The rounds of one scenario's output, after its status, plan and shape are checked."""
    check_status(marker(path, "UNOBSERVED_HW_STATUS phase=before "), f"{path.name} before")
    start = marker(path, "UNOBSERVED_HW_START ")
    plan = (int(start["scenario"]), int(start["rounds"]), int(start["delay_ms"]), int(start["deadline_ms"]))
    want = (scenario, ROUNDS, DELAY_MS, DEADLINE_MS)
    labverify.require(plan == want, f"{path.name}: plan scenario/rounds/delay/deadline {plan}, fixed {want}")
    end = marker(path, "UNOBSERVED_HW_END ")
    labverify.require(int(end["scenario"]) == scenario and int(end["rounds"]) == ROUNDS, f"{path.name}: end {end}")
    after = marker(path, "UNOBSERVED_HW_STATUS phase=after ")
    check_status(after, f"{path.name} after")
    labverify.require(after["shm"] == "Ready", f"{path.name} after: shared memory {after['shm']}")
    rows = [labverify.fields(line) for line in lines(path, "UNOBSERVED_HW_ROUND ")]
    labverify.require([int(r["round"]) for r in rows] == list(range(1, ROUNDS + 1)),
                      f"{path.name}: rounds {[r.get('round') for r in rows][:5]}…, want 1..{ROUNDS} once each")
    out = []
    for r in rows:
        labverify.require(r["report"] == "ok", f"{path.name} round {r['round']}: report {r['report']}")
        row = {key: int(r[key]) for key in ROUND_KEYS}
        row["outcome"] = r["outcome"]
        labverify.require(row["scenario"] == scenario,
                          f"{path.name} round {r['round']}: proc1 ran scenario {row['scenario']}")
        out.append(row)
    return out


def kind(r):
    """The kind of round `r` (see the module docstring)."""
    if r["spent"] != 1:
        return "not_spent"
    if (r["published_rang"] == 1 and r["outcome"] == "ok"
            and DELAY_MS * 1000 <= r["elapsed_us"] <= (DELAY_MS + SLACK_MS) * 1000
            and (r["scenario"] != 3 or r["served"] == FILLED)):
        return "rearmed"
    if r["published_rang"] == 0 and r["elapsed_us"] >= (DEADLINE_MS - EARLY_MS) * 1000:
        return "slept"
    return "other"


def counts(rows):
    kinds = [kind(r) for r in rows]
    elapsed = sorted(r["elapsed_us"] for r in rows)
    outcomes = sorted({r["outcome"] for r in rows})
    return (kinds, f"rearmed={kinds.count('rearmed')} slept={kinds.count('slept')} "
            f"not_spent={kinds.count('not_spent')} other={kinds.count('other')} "
            f"published_rang={sum(r['published_rang'] for r in rows)} outcomes={','.join(outcomes)} "
            f"elapsed_us_min={elapsed[0]} elapsed_us_max={elapsed[-1]}")


def first(rows, kinds, wanted):
    """The first round whose kind is not `wanted`, for a reason."""
    for r, k in zip(rows, kinds):
        if k != wanted:
            return (f"round {r['round']} {k}: published_rang={r['published_rang']} outcome={r['outcome']} "
                    f"elapsed_us={r['elapsed_us']} served={r['served']}")
    return ""


def scenario_line(log, scenario):
    """One scenario's result and line of the image of this tree."""
    try:
        rows = rounds(log / f"s{scenario}.txt", scenario)
    except (KeyError, OSError, ValueError) as error:
        return "FAIL", f"UNOBSERVED_HW_SCENARIO scenario={scenario} result=FAIL reason={error}"
    kinds, detail = counts(rows)
    if "not_spent" in kinds:
        result = "HOOK_NOT_SPENT"
    elif all(k == "rearmed" for k in kinds):
        result = "PASS"
    else:
        result = "FAIL"
    reason = "" if result == "PASS" else f" first={first(rows, kinds, 'rearmed').replace(' ', '_')}"
    return result, f"UNOBSERVED_HW_SCENARIO scenario={scenario} result={result} {detail}{reason}"


def control_line(log, scenario):
    try:
        rows = rounds(log / f"s{scenario}.txt", scenario)
    except (KeyError, OSError, ValueError) as error:
        return f"UNOBSERVED_HW_CONTROL scenario={scenario} result=INVALID reason={error}"
    kinds, detail = counts(rows)
    if "not_spent" in kinds:
        result = "HOOK_NOT_SPENT"
    elif all(k == "slept" for k in kinds):
        result = "REPRODUCED"
    else:
        result = "NOT_REPRODUCED"
    return f"UNOBSERVED_HW_CONTROL scenario={scenario} result={result} {detail}"


def check_image(log, bundle):
    labverify.check_bundle(log, bundle)
    text = [line for line in v7.booted_uart0(log) if line.strip()]
    labverify.require(len(text) == 1 and text[0].startswith("PLAT_INIT ok=1 "),
                      f"uart0: expected only the PLAT_INIT ok=1 line, got {text[:3]}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("log", type=Path)
    parser.add_argument("--bundle", required=True, help="bundle ID of the deployed boot set")
    parser.add_argument("--control", type=int, choices=SCENARIOS, help="the boot ran this scenario's control")
    args = parser.parse_args()
    try:
        check_image(args.log, args.bundle)
    except (KeyError, OSError, ValueError) as error:
        if args.control:
            print(f"UNOBSERVED_HW_CONTROL scenario={args.control} result=INVALID reason={error}")
        else:
            print(f"UNOBSERVED_HW_VERDICT result=FAIL reason={error}")
        return 1
    if args.control:
        line = control_line(args.log, args.control)
        print(line)
        return 0 if " result=REPRODUCED " in line else 2
    results = []
    for scenario in SCENARIOS:
        result, line = scenario_line(args.log, scenario)
        results.append(result)
        print(line)
    if all(r == "PASS" for r in results):
        verdict, rc = "PASS", 0
    elif "FAIL" not in results:
        verdict, rc = "HOOK_NOT_SPENT", 2
    else:
        verdict, rc = "FAIL", 1
    print(f"UNOBSERVED_HW_VERDICT result={verdict} bundle={args.bundle} "
          + " ".join(f"s{s}={r}" for s, r in zip(SCENARIOS, results)))
    return rc


if __name__ == "__main__":
    sys.exit(main())
