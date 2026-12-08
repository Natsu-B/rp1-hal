#!/usr/bin/env python3
"""Verify one cold boot of `link-wake-fixture` from its captures and `link-wake-probe`.

usage: verify.py LOG --bundle ID

LOG holds `continuous/` (the runner's UART0 and UART10 captures with the force-boot events, as
for `v7/verify.py`), `probe.txt` (`link-wake-probe 1:4 1:1`: proc1's test pulse, then proc1's
stop) and `status-end.txt` (`linux-status` after the probe).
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
- `stop_state`: command 1 leaves proc1 Stopped with reason 1, proc0 running and the vector state
  1; `status-end.txt` shows the same with SCMI served.
- `stop_pulse`: command 1's own row: one interrupt read through UIO and one counted by the
  kernel, and proc1's completion word for sequence 2 says `pulse_terminals` returned `Ok(true)`.
  This is the terminal pulse, not yet observed on hardware. Totals over the run never stand in
  for a row's own counts.
- `irq_accounting`: the kernel's rp1:irq delta over the run equals every interrupt the probe
  read.

A pulse check is INCONCLUSIVE, not FAIL, when its row cannot answer: activity in the quiet
window before the command (`stale`), a count left ready at the deadline (`late`), or no
completion word for the command's sequence. The result is FAIL if any check fails, else
INCONCLUSIVE if any is inconclusive, else PASS; exit status 1 and 2 for those two.
"""
import argparse
from pathlib import Path
import sys

LAB = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(LAB))
import labverify  # noqa: E402

v7 = labverify.load(LAB / "v7/verify.py", "v7_verify")

SEQUENCE = (("OPEN", None), ("CMD", ("1", "1", "4")), ("CMD", ("2", "1", "1")), ("END", None))
# proc1's completion outcomes (lab/link-wake/README.md).
TERMINAL_PULSED, TEST_PULSED = "1", "2"


class Inconclusive(Exception):
    pass


def transcript(log):
    """The probe's marker lines as [(kind, fields)], required to follow SEQUENCE exactly."""
    rows = []
    for line in (log / "probe.txt").read_text(errors="replace").splitlines():
        if line.startswith("LINK_WAKE_"):
            kind = line.split()[0][len("LINK_WAKE_"):]
            rows.append((kind, labverify.fields(line)))
    shape = [(kind, (f["seq"], f["core"], f["command"]) if kind == "CMD" else None) for kind, f in rows]
    labverify.require(shape == list(SEQUENCE), f"probe.txt: transcript {shape}, want {list(SEQUENCE)}")
    for kind, f in rows:
        if kind == "CMD":
            labverify.require(f["readback"] == f["word"], f"seq {f['seq']}: readback {f['readback']} of {f['word']}")
    return [f for _, f in rows]


def check_uart0(log):
    text = [line for line in v7.booted_uart0(log) if line.strip()]
    labverify.require(not text, f"UART0 printed {text[:2]}")


def check_open(log):
    f = transcript(log)[0]
    labverify.require(f["vector"] == "1", f"vector state {f['vector']}")
    labverify.require(f["proc0"] == "Running" and f["proc1"] == "Running", f"cores {f['proc0']} {f['proc1']}")


def pulse(f, outcome, what):
    """One command row's own evidence of exactly one pulse."""
    if f["completion_seq"] != f["seq"]:
        raise Inconclusive(f"no completion for seq {f['seq']} (completion_seq={f['completion_seq']})")
    if f["stale"] != "0" or f["stale_late"] != "0":
        raise Inconclusive(f"stale activity before seq {f['seq']} (stale={f['stale']} stale_late={f['stale_late']})")
    if f["late"] != "0":
        raise Inconclusive(f"a count was in flight at the deadline of seq {f['seq']}")
    labverify.require(f["outcome"] == outcome, f"firmware outcome {f['outcome']}, want {outcome} ({what})")
    labverify.require((f["irq"], f["kernel"]) == ("1", "1"),
                      f"{f['irq']} interrupts read and {f['kernel']} counted by the kernel, want 1 and 1")


def check_test_pulse(log):
    f = transcript(log)[1]
    pulse(f, TEST_PULSED, "test pulse sent")
    labverify.require(f["vector"] == "1" and f["proc1"] == "Running", f"vector {f['vector']}, proc1 {f['proc1']}")


def check_stop_state(log):
    f = transcript(log)[2]
    labverify.require((f["proc1"], f["proc1_reason"]) == ("Stopped", "1"),
                      f"proc1 {f['proc1']} reason {f['proc1_reason']}")
    labverify.require(f["proc0"] == "Running" and f["vector"] == "1", f"proc0 {f['proc0']}, vector {f['vector']}")
    v7.ordered(log / "status-end.txt", [
        r"RP1_STATUS .*pcie=Up scmi=Serving\(requests=[1-9]\d*\)",
        r"RP1_CORE core=0 state=Running .*",
        r"RP1_CORE core=1 state=Stopped reason=1 .*",
    ])


def check_stop_pulse(log):
    pulse(transcript(log)[2], TERMINAL_PULSED, "pulse_terminals returned Ok(true)")


def check_accounting(log):
    opened, *commands, end = transcript(log)
    read = int(opened["irq"]) + sum(int(f["stale"]) + int(f["irq"]) for f in commands)
    labverify.require(int(end["irq"]) == read, f"end irq={end['irq']}, rows add to {read}")
    kernel = int(end["proc_interrupts_after"]) - int(end["proc_interrupts_before"])
    labverify.require(kernel == read, f"the kernel counted {kernel}, the probe read {read}")


def run_checks(log, bundle):
    checks = (
        ("bundle", lambda: labverify.check_bundle(log, bundle)),
        ("uart0_silent", lambda: check_uart0(log)),
        ("transcript", lambda: transcript(log)),
        ("vector_ready", lambda: check_open(log)),
        ("test_pulse", lambda: check_test_pulse(log)),
        ("stop_state", lambda: check_stop_state(log)),
        ("stop_pulse", lambda: check_stop_pulse(log)),
        ("irq_accounting", lambda: check_accounting(log)),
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
    args = parser.parse_args()
    results = run_checks(args.log, args.bundle)
    for name, result, reason in results:
        print(f"LINK_WAKE_CHECK name={name} result={result}" + (f" reason={reason}" if reason else ""))
    verdicts = {result for _, result, _ in results}
    overall = next(v for v in ("FAIL", "INCONCLUSIVE", "PASS") if v in verdicts)
    print(f"LINK_WAKE_RESULT={overall}")
    return {"PASS": 0, "FAIL": 1, "INCONCLUSIVE": 2}[overall]


if __name__ == "__main__":
    sys.exit(main())
