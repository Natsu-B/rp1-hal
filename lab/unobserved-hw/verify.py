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
client's defaults). A capture is read once, strictly: it must end with a newline, hold no
`UNOBSERVED_HW_ERROR` line, and its `UNOBSERVED_HW_` records must be exactly, in this order,
the before status, START, rounds 1..ROUNDS, END and the after status, each with exactly its
fields, none twice, numbers where numbers belong and 0 or 1 in the flags. The image check: UART10
after the force-boot names exactly one checked bundle, ID; UART0 after it holds the one line
`PLAT_INIT ok=1 …`. Status before and after: PCIe Up, SCMI serving, both cores Running; shared
memory Ready after. Any of this failing makes the scenario INVALID.

Each round is then one of (times in µs; the driver's are from just before `go`, so they bound
the same moment on proc1's clock, which starts after `go`, from above):
- not spent: the hook never published to an armed ticket before its cutoff (`spent=0`), and
  nothing was published (`published=0 published_rang=0 spend_us=0 publish_us=0`);
- re-armed: spent and published in time (`spend_us` <= SPEND_BY, `publish_us` <= PUBLISH_BY),
  the setup as planned (scenario 1 `setup=timeout`, otherwise `setup=ok`; `served` 4 in
  scenario 3, else 0), `published_rang=1`, `outcome=ok`, and `elapsed_us` from DELAY_MS to
  `publish_us` + SLACK (woken by the publication, not at the deadline);
- slept: spent, published in time and set up as planned, `published_rang=0`, the deadline
  result of the pre-fix code (SLEPT_OUTCOME: the final scan found the work with no doorbell
  since the spend) and `elapsed_us` within DEADLINE_MS - EARLY .. DEADLINE_MS + LATE;
- invalid: anything else, with its reason.

Scenario lines (`UNOBSERVED_HW_SCENARIO scenario=N result=…`): FAIL if any round slept; else
INVALID if a round or the capture is invalid; else HOOK_NOT_SPENT if any round was not spent;
else PASS. Control lines (`UNOBSERVED_HW_CONTROL scenario=N result=…`): NOT_REPRODUCED if any
round re-armed; else INVALID, HOOK_NOT_SPENT as above; else REPRODUCED. The verdict
(`UNOBSERVED_HW_VERDICT result=…`) is PASS only if all three scenarios PASS; otherwise FAIL,
INVALID, HOOK_NOT_SPENT, the first that any scenario has.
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
# The driver spends within a quarter of the deadline; the attempt that crosses it may finish late.
SPEND_BY = DEADLINE_MS * 1000 // 4 + 5_000
PUBLISH_BY = DEADLINE_MS * 1000 // 2
# From the publication to proc1's report of the wake: IRQ delivery and scheduling.
SLACK = 50_000
# A wait that slept ends at its deadline, measured from just before READY.
EARLY = 1_000
LATE = 10_000
# The result a wait of the pre-fix code returns once the spend left it asleep: at the deadline its
# final probe finds the work and no doorbell event since the spend's.
# 1: 8b50c957 `probe` (rp1-link/src/wait.rs) on its final probe: ready, `doorbell_events() ==
#    checked_events`, so `Err(NotifyLost)`.
# 2: 57f54acc `wait_any_with`: the service is ready on the final probe, `lost` holds (no event
#    since the last scan), so `Err(NotifyLost)`.
# 3: 383dbdfe `wait_any_with`: as 2; `service_ready` sees the freed slot with credit armed.
SLEPT_OUTCOME = {1: "notify_lost", 2: "notify_lost", 3: "notify_lost"}
SETUP = {1: "timeout", 2: "ok", 3: "ok"}
SERVED = {1: 0, 2: 0, 3: 4}
OUTCOMES = {"ok", "timeout", "notify_lost", "error", "bad_scenario", "setup_failed", "unknown"}

STATUS = ("phase", "shm", "pcie", "scmi", "proc0", "proc1")
START = ("scenario", "generation", "rounds", "delay_ms", "deadline_ms")
END = ("scenario", "rounds")
ROUND = ("round", "stale", "ready_us", "spent", "attempts", "spend_us", "published", "published_rang",
         "publish_us", "scenario", "setup", "served", "outcome", "elapsed_us", "report_wait_us")
FLAGS = ("spent", "published", "published_rang")
TEXT = ("setup", "outcome")


class Invalid(ValueError):
    pass


def require(ok, reason):
    if not ok:
        raise Invalid(reason)


def record(line, tag, keys):
    """The fields of one record: exactly `keys`, each once."""
    require(line.startswith(tag + " "), f"expected {tag}, got {line[:60]!r}")
    fields = {}
    for token in line[len(tag) + 1:].split():
        key, sep, value = token.partition("=")
        require(sep and key and value, f"{tag}: malformed field {token!r}")
        require(key not in fields, f"{tag}: field {key} twice")
        fields[key] = value
    require(set(fields) == set(keys), f"{tag}: fields {sorted(fields)}, want {sorted(keys)}")
    return fields


def numbers(fields, tag, keys):
    out = dict(fields)
    for key in keys:
        require(fields[key].isdigit(), f"{tag}: {key}={fields[key]} is not a number")
        out[key] = int(fields[key])
    return out


def check_status(f, phase):
    require(f["phase"] == phase, f"status phase {f['phase']}, want {phase}")
    require(f["pcie"] == "Up" and f["scmi"].startswith("Serving"), f"{phase}: PCIe {f['pcie']}, SCMI {f['scmi']}")
    require(f["proc0"] == "Running" and f["proc1"] == "Running", f"{phase}: cores {f['proc0']} {f['proc1']}")


def capture(path, scenario):
    """The rounds of one scenario's capture, read once, strictly (see the module docstring)."""
    text = path.read_text(errors="replace")
    require(text.endswith("\n"), f"{path.name}: the last record is cut off")
    lines = text.splitlines()
    errors = [line for line in lines if line.startswith("UNOBSERVED_HW_ERROR")]
    require(not errors, f"{path.name}: driver error {errors[0][:80]!r}" if errors else "")
    lab = [line for line in lines if line.startswith("UNOBSERVED_HW_")]
    require(len(lab) == ROUNDS + 4, f"{path.name}: {len(lab)} records, want {ROUNDS + 4}")
    name = path.name
    check_status(record(lab[0], "UNOBSERVED_HW_STATUS", STATUS), "before")
    start = numbers(record(lab[1], "UNOBSERVED_HW_START", START), f"{name} START", START)
    plan = (start["scenario"], start["rounds"], start["delay_ms"], start["deadline_ms"])
    want = (scenario, ROUNDS, DELAY_MS, DEADLINE_MS)
    require(plan == want, f"{name}: plan scenario/rounds/delay/deadline {plan}, fixed {want}")
    rows = []
    for n, line in enumerate(lab[2:2 + ROUNDS], start=1):
        tag = f"{name} round {n}"
        fields = record(line, "UNOBSERVED_HW_ROUND", ROUND)
        row = numbers(fields, tag, [k for k in ROUND if k not in TEXT])
        require(row["round"] == n, f"{name}: round {row['round']} where round {n} belongs")
        for key in FLAGS:
            require(row[key] in (0, 1), f"{tag}: {key}={row[key]}")
        require(row["scenario"] == scenario, f"{tag}: proc1 ran scenario {row['scenario']}")
        require(row["setup"] in OUTCOMES and row["outcome"] in OUTCOMES,
                f"{tag}: setup {row['setup']}, outcome {row['outcome']}")
        rows.append(row)
    end = numbers(record(lab[2 + ROUNDS], "UNOBSERVED_HW_END", END), f"{name} END", END)
    require((end["scenario"], end["rounds"]) == (scenario, ROUNDS), f"{name}: end {end}")
    after = record(lab[3 + ROUNDS], "UNOBSERVED_HW_STATUS", STATUS)
    check_status(after, "after")
    require(after["shm"] == "Ready", f"{name} after: shared memory {after['shm']}")
    return rows


def kind(r):
    """`(kind, reason)` of round `r` (see the module docstring)."""
    s = r["scenario"]
    if r["spent"] == 0:
        quiet = (r["published"], r["published_rang"], r["spend_us"], r["publish_us"]) == (0, 0, 0, 0)
        return ("not_spent", "") if quiet else ("invalid", "published without a spend")
    if r["published"] != 1:
        return "invalid", "spent but not published"
    if r["spend_us"] > SPEND_BY or r["publish_us"] > PUBLISH_BY:
        return "invalid", f"late: spend_us={r['spend_us']} publish_us={r['publish_us']}"
    if r["setup"] != SETUP[s] or r["served"] != SERVED[s]:
        return "invalid", f"setup={r['setup']} served={r['served']}"
    if r["published_rang"] == 1:
        if r["outcome"] == "ok" and DELAY_MS * 1000 <= r["elapsed_us"] <= r["publish_us"] + SLACK:
            return "rearmed", ""
        return "invalid", f"rang, outcome={r['outcome']} elapsed_us={r['elapsed_us']}"
    if (r["outcome"] == SLEPT_OUTCOME[s]
            and DEADLINE_MS * 1000 - EARLY <= r["elapsed_us"] <= DEADLINE_MS * 1000 + LATE):
        return "slept", ""
    return "invalid", f"not rung, outcome={r['outcome']} elapsed_us={r['elapsed_us']}"


def judge(rows, control):
    kinds = [kind(r) for r in rows]
    names = [k for k, _ in kinds]
    elapsed = sorted(r["elapsed_us"] for r in rows)
    detail = (f"rearmed={names.count('rearmed')} slept={names.count('slept')} "
              f"not_spent={names.count('not_spent')} invalid={names.count('invalid')} "
              f"published_rang={sum(r['published_rang'] for r in rows)} "
              f"outcomes={','.join(sorted({r['outcome'] for r in rows}))} "
              f"elapsed_us_min={elapsed[0]} elapsed_us_max={elapsed[-1]}")
    wrong, right = ("rearmed", "slept") if control else ("slept", "rearmed")
    if wrong in names:
        result = "NOT_REPRODUCED" if control else "FAIL"
        culprit = wrong
    elif "invalid" in names:
        result, culprit = "INVALID", "invalid"
    elif "not_spent" in names:
        result, culprit = "HOOK_NOT_SPENT", "not_spent"
    else:
        return ("REPRODUCED" if control else "PASS"), detail
    r, reason = next((r, why) for r, (k, why) in zip(rows, kinds) if k == culprit)
    note = f"round {r['round']} {culprit}" + (f": {reason}" if reason else "")
    return result, f"{detail} first={note.replace(' ', '_')}"


def scenario_line(log, scenario, control):
    tag = "UNOBSERVED_HW_CONTROL" if control else "UNOBSERVED_HW_SCENARIO"
    try:
        result, detail = judge(capture(log / f"s{scenario}.txt", scenario), control)
    except (KeyError, OSError, ValueError) as error:
        result, detail = "INVALID", f"reason={str(error).replace(' ', '_')}"
    return result, f"{tag} scenario={scenario} result={result} {detail}"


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
        tag = f"UNOBSERVED_HW_CONTROL scenario={args.control}" if args.control else "UNOBSERVED_HW_VERDICT"
        print(f"{tag} result=INVALID reason={error}")
        return 2
    if args.control:
        result, line = scenario_line(args.log, args.control, True)
        print(line)
        return {"REPRODUCED": 0, "NOT_REPRODUCED": 1}.get(result, 2)
    results = []
    for scenario in SCENARIOS:
        result, line = scenario_line(args.log, scenario, False)
        results.append(result)
        print(line)
    verdict = next((r for r in ("FAIL", "INVALID", "HOOK_NOT_SPENT") if r in results), "PASS")
    print(f"UNOBSERVED_HW_VERDICT result={verdict} bundle={args.bundle} "
          + " ".join(f"s{s}={r}" for s, r in zip(SCENARIOS, results)))
    return {"PASS": 0, "FAIL": 1}.get(verdict, 2)


if __name__ == "__main__":
    sys.exit(main())
