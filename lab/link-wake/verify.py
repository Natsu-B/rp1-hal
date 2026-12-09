#!/usr/bin/env python3
"""Verify one cold boot of `link-wake-fixture` from its captures and `link-wake-probe`.

usage: verify.py LOG --bundle ID [--plan PLAN]

LOG holds `continuous/` (the runner's UART0 and UART10 captures with the force-boot events, as
for `v7/verify.py`), `probe.txt` (`link-wake-probe 1:4 CORE:COMMAND`: proc1's test pulse, then
the plan's terminal command) and `status-end.txt` (`linux-status` after the probe).

PLAN is one cold boot's terminal command, fixed before any hardware run (a core reaches one
terminal state per boot):

| PLAN | probe | expected terminal |
|---|---|---|
| `proc1-stop` (default) | `1:4 1:1` | proc1 Stopped, reason 1 |
| `proc0-stop` | `1:4 0:1` | proc0 Stopped, reason 1 |
| `proc0-panic` | `1:4 0:2` | proc0 Panicked, reason 0 |
| `proc0-fault` | `1:4 0:3` | proc0 Fault, reason 6 (UsageFault) |

A parked proc0 keeps serving SCMI, so the proc0 plans do not stop the clock provider.
ID is `rp1.bundle=` of the cmdline.txt staged to TFTP, read right after the deploy (the
runner keeps it as `expected-bundle.txt` in the row directory and passes
`--bundle "$(cat expected-bundle.txt)"`).

Each check prints `LINK_WAKE_CHECK name=<check> result=PASS|FAIL|INCONCLUSIVE`; all are
required:

- `bundle`: UART10 after the force-boot names exactly one checked bundle, ID.
- `uart0_silent`: the image has no log sink, so UART0 carries nothing after the force-boot.
- `transcript`: the probe printed exactly `LINK_WAKE_OPEN`, `LINK_WAKE_CMD seq=1 core=1
  command=4`, `LINK_WAKE_CMD seq=2 core=1 command=1`, `LINK_WAKE_END`, in that order, and each
  command word was read back as sent.
- `vector_ready`: at open the vector state is 1 and both cores run.
- `test_pulse`: command 4's own row: one interrupt read through UIO and one counted by the
  kernel, and proc1's completion word for sequence 1 says the test pulse was sent; vector state
  1 and proc1 running after it.
- `stop_state` (`proc1-stop`): command 1 leaves proc1 Stopped with reason 1, proc0 running and
  the vector state 1; `status-end.txt` shows the same with SCMI served.
- `stop_pulse` (`proc1-stop`): command 1's own row: one interrupt read through UIO and one
  counted by the kernel, and proc1's completion word for sequence 2 says `pulse_terminals`
  returned `Ok(true)`. Totals over the run never stand in for a row's own counts.
- `terminal_state` (proc0 plans): the command leaves proc0 in the plan's state and reason,
  proc1 running and the vector state 1; `status-end.txt` shows the same with SCMI served.
- `terminal_pulse` (proc0 plans): the command's own row: one interrupt read through UIO and
  one counted by the kernel. Proc1 delivers proc0's terminal from its scan, not from a command,
  so its completion word must still be sequence 1's test pulse (outcome 2).
- `irq_accounting`: the kernel's rp1:irq delta over the run equals every interrupt the probe
  read.

A pulse check is INCONCLUSIVE, not FAIL, when its row cannot answer: activity in the quiet
window before the command (`stale`), a count left ready at the deadline (`late`), or no
completion word for the command's sequence. The result is FAIL if any check fails, else
INCONCLUSIVE if any is inconclusive, else PASS; exit status 1 and 2 for those two.
"""
import argparse
import re
from pathlib import Path
import sys

LAB = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(LAB))
import labverify  # noqa: E402

v7 = labverify.load(LAB / "v7/verify.py", "v7_verify")

# PLAN: (core, command, expected state, expected reason) of the terminal command.
PLANS = {
    "proc1-stop": ("1", "1", "Stopped", "1"),
    "proc0-stop": ("0", "1", "Stopped", "1"),
    "proc0-panic": ("0", "2", "Panicked", "0"),
    "proc0-fault": ("0", "3", "Fault", "6"),
}
# proc1's completion outcomes (lab/link-wake/README.md).
TERMINAL_PULSED, TEST_PULSED = "1", "2"


class Inconclusive(Exception):
    pass


def sequence(plan):
    core, command, _, _ = PLANS[plan]
    return [("OPEN", None), ("CMD", ("1", "1", "4")), ("CMD", ("2", core, command)), ("END", None)]


def transcript(log, plan):
    """The probe's marker lines as [(kind, fields)], required to follow the plan exactly."""
    rows = []
    for line in (log / "probe.txt").read_text(errors="replace").splitlines():
        if line.startswith("LINK_WAKE_"):
            kind = line.split()[0][len("LINK_WAKE_"):]
            rows.append((kind, labverify.fields(line)))
    shape = [(kind, (f["seq"], f["core"], f["command"]) if kind == "CMD" else None) for kind, f in rows]
    want = sequence(plan)
    labverify.require(shape == want, f"probe.txt: transcript {shape}, want {want}")
    for kind, f in rows:
        if kind == "CMD":
            labverify.require(f["readback"] == f["word"], f"seq {f['seq']}: readback {f['readback']} of {f['word']}")
    return [f for _, f in rows]


def check_uart0(log):
    text = [line for line in v7.booted_uart0(log) if line.strip()]
    labverify.require(not text, f"UART0 printed {text[:2]}")


def check_open(log, plan):
    f = transcript(log, plan)[0]
    labverify.require(f["vector"] == "1", f"vector state {f['vector']}")
    labverify.require(f["proc0"] == "Running" and f["proc1"] == "Running", f"cores {f['proc0']} {f['proc1']}")


def settled(f):
    """INCONCLUSIVE if the row cannot answer: activity before the command or a count in flight."""
    if f["stale"] != "0" or f["stale_late"] != "0":
        raise Inconclusive(f"stale activity before seq {f['seq']} (stale={f['stale']} stale_late={f['stale_late']})")
    if f["late"] != "0":
        raise Inconclusive(f"a count was in flight at the deadline of seq {f['seq']}")


def one_interrupt(f):
    labverify.require((f["irq"], f["kernel"]) == ("1", "1"),
                      f"{f['irq']} interrupts read and {f['kernel']} counted by the kernel, want 1 and 1")


def pulse(f, outcome, what):
    """One command row's own evidence of exactly one pulse, with proc1's completion for it."""
    if f["completion_seq"] != f["seq"]:
        raise Inconclusive(f"no completion for seq {f['seq']} (completion_seq={f['completion_seq']})")
    settled(f)
    labverify.require(f["outcome"] == outcome, f"firmware outcome {f['outcome']}, want {outcome} ({what})")
    one_interrupt(f)


def check_test_pulse(log, plan):
    f = transcript(log, plan)[1]
    pulse(f, TEST_PULSED, "test pulse sent")
    labverify.require(f["vector"] == "1" and f["proc1"] == "Running", f"vector {f['vector']}, proc1 {f['proc1']}")


def check_terminal_state(log, plan):
    core, _, state, reason = PLANS[plan]
    other = "1" if core == "0" else "0"
    f = transcript(log, plan)[2]
    labverify.require((f[f"proc{core}"], f[f"proc{core}_reason"]) == (state, reason),
                      f"proc{core} {f[f'proc{core}']} reason {f[f'proc{core}_reason']}, want {state} reason {reason}")
    labverify.require(f[f"proc{other}"] == "Running" and f["vector"] == "1",
                      f"proc{other} {f[f'proc{other}']}, vector {f['vector']}")
    lines = {core: rf"RP1_CORE core={core} state={state} reason={reason} .*",
             other: rf"RP1_CORE core={other} state=Running .*"}
    patterns = [r"RP1_STATUS .*pcie=Up scmi=Serving\(requests=[1-9]\d*\)", lines["0"], lines["1"]]
    if core == "1":
        v7.ordered(log / "status-end.txt", patterns)
        return
    # proc0's terminal is itself a fault marker for `ordered`: the file must be exactly these lines.
    text = [line for line in (log / "status-end.txt").read_text(errors="replace").splitlines() if line.strip()]
    labverify.require(len(text) == len(patterns) and all(re.fullmatch(p, t) for p, t in zip(patterns, text)),
                      f"status-end.txt: {text}, want lines matching {patterns}")


def check_terminal_pulse(log, plan):
    f = transcript(log, plan)[2]
    if PLANS[plan][0] == "1":
        pulse(f, TERMINAL_PULSED, "pulse_terminals returned Ok(true)")
        return
    # Proc1 delivers proc0's terminal from its scan and writes no completion for it.
    labverify.require((f["completion_seq"], f["outcome"]) == ("1", TEST_PULSED),
                      f"completion_seq={f['completion_seq']} outcome={f['outcome']}, want sequence 1's test pulse")
    settled(f)
    one_interrupt(f)


def check_accounting(log, plan):
    opened, *commands, end = transcript(log, plan)
    read = int(opened["irq"]) + sum(int(f["stale"]) + int(f["irq"]) for f in commands)
    labverify.require(int(end["irq"]) == read, f"end irq={end['irq']}, rows add to {read}")
    kernel = int(end["proc_interrupts_after"]) - int(end["proc_interrupts_before"])
    labverify.require(kernel == read, f"the kernel counted {kernel}, the probe read {read}")


def run_checks(log, bundle, plan="proc1-stop"):
    state, pulsed = ("stop_state", "stop_pulse") if plan == "proc1-stop" else ("terminal_state", "terminal_pulse")
    checks = (
        ("bundle", lambda: labverify.check_bundle(log, bundle)),
        ("uart0_silent", lambda: check_uart0(log)),
        ("transcript", lambda: transcript(log, plan)),
        ("vector_ready", lambda: check_open(log, plan)),
        ("test_pulse", lambda: check_test_pulse(log, plan)),
        (state, lambda: check_terminal_state(log, plan)),
        (pulsed, lambda: check_terminal_pulse(log, plan)),
        ("irq_accounting", lambda: check_accounting(log, plan)),
    )
    results = []
    for name, check in checks:
        try:
            check()
            results.append((name, "PASS", None))
        except Inconclusive as error:
            results.append((name, "INCONCLUSIVE", str(error)))
        except (KeyError, OSError, ValueError) as error:
            results.append((name, "FAIL", str(error)))
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("log", type=Path)
    parser.add_argument("--bundle", required=True, help="bundle ID of the deployed boot set")
    parser.add_argument("--plan", choices=sorted(PLANS), default="proc1-stop",
                        help="the boot's terminal command (default proc1-stop)")
    args = parser.parse_args()
    results = run_checks(args.log, args.bundle, args.plan)
    for name, result, reason in results:
        print(f"LINK_WAKE_CHECK name={name} result={result}" + (f" reason={reason}" if reason else ""))
    verdicts = {result for _, result, _ in results}
    overall = next(v for v in ("FAIL", "INCONCLUSIVE", "PASS") if v in verdicts)
    print(f"LINK_WAKE_RESULT={overall}")
    return {"PASS": 0, "FAIL": 1, "INCONCLUSIVE": 2}[overall]


if __name__ == "__main__":
    sys.exit(main())
