#!/usr/bin/env python3
"""Verify one cold boot of `link-wake-fixture` from its UART0 capture and `link-wake-probe`.

usage: verify.py LOG

LOG holds `continuous/` (the runner's UART0 capture with the force-boot events, as for
`v7/verify.py`), `probe.txt` (`link-wake-probe 1:4 1:1`: proc1's test pulse, then proc1's stop)
and `status-end.txt` (`linux-status` after the probe).

Each check prints `LINK_WAKE_CHECK name=<check> result=PASS|FAIL`; every check is required:

- `uart0_silent`: the image has no log sink, so UART0 carries nothing after the force-boot.
- `vector_ready`: at open the vector state is 1 and both cores run.
- `test_pulse`: command 4 on proc1 is read back, raises exactly one `rp1:irq` interrupt, and
  leaves the vector state 1 and proc1 running.
- `stop_state`: command 1 on proc1 is read back and leaves proc1 Stopped with reason 1, proc0
  running and the vector state 1; `status-end.txt` shows proc0 running and SCMI served.
- `stop_pulse`: the stop raises exactly one `rp1:irq` interrupt (the terminal pulse; not yet
  observed on hardware).
- `irq_accounting`: the kernel's `rp1:irq` count rose by the interrupts the probe counted.
"""
import argparse
from pathlib import Path
import sys

LAB = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(LAB))
import labverify  # noqa: E402

v7 = labverify.load(LAB / "v7/verify.py", "v7_verify")


def lines(path):
    return path.read_text(errors="replace").splitlines()


def markers(path, prefix):
    return [labverify.fields(line) for line in lines(path) if line.startswith(prefix)]


def command(probe, core, number):
    hits = [f for f in markers(probe, "LINK_WAKE_CMD ") if f["core"] == str(core) and f["command"] == str(number)]
    labverify.require(len(hits) == 1, f"expected one command {number} on core {core}, found {len(hits)}")
    return hits[0]


def check_uart0(log):
    text = [line for line in v7.booted_uart0(log) if line.strip()]
    labverify.require(not text, f"UART0 printed {text[:2]}")


def check_open(log):
    opened = markers(log / "probe.txt", "LINK_WAKE_OPEN ")
    labverify.require(len(opened) == 1, "expected one LINK_WAKE_OPEN")
    f = opened[0]
    labverify.require(f["vector"] == "1", f"vector state {f['vector']}")
    labverify.require(f["proc0"] == "Running" and f["proc1"] == "Running", f"cores {f['proc0']} {f['proc1']}")


def check_test_pulse(log):
    f = command(log / "probe.txt", 1, 4)
    labverify.require(f["readback"] == "4", f"readback {f['readback']}")
    labverify.require(f["irq"] == "1", f"{f['irq']} interrupts")
    labverify.require(f["vector"] == "1" and f["proc1"] == "Running", f"vector {f['vector']}, proc1 {f['proc1']}")


def check_stop_state(log):
    f = command(log / "probe.txt", 1, 1)
    labverify.require(f["readback"] == "1", f"readback {f['readback']}")
    labverify.require((f["proc1"], f["proc1_reason"]) == ("Stopped", "1"),
                      f"proc1 {f['proc1']} reason {f['proc1_reason']}")
    labverify.require(f["proc0"] == "Running" and f["vector"] == "1", f"proc0 {f['proc0']}, vector {f['vector']}")
    v7.ordered(log / "status-end.txt", [
        r"RP1_STATUS .*pcie=Up scmi=Serving\(requests=[1-9]\d*\)",
        r"RP1_CORE core=0 state=Running .*",
        r"RP1_CORE core=1 state=Stopped reason=1 .*",
    ])


def check_stop_pulse(log):
    f = command(log / "probe.txt", 1, 1)
    labverify.require(f["irq"] == "1", f"{f['irq']} interrupts after the stop")


def check_accounting(log):
    probe = log / "probe.txt"
    end = markers(probe, "LINK_WAKE_END ")
    labverify.require(len(end) == 1, "expected one LINK_WAKE_END")
    counted = sum(int(f["irq"]) for f in markers(probe, "LINK_WAKE_OPEN ") + markers(probe, "LINK_WAKE_CMD "))
    f = end[0]
    labverify.require(int(f["irq"]) == counted, f"end irq={f['irq']}, lines add to {counted}")
    kernel = int(f["proc_interrupts_after"]) - int(f["proc_interrupts_before"])
    labverify.require(kernel == counted, f"the kernel counted {kernel}, the probe {counted}")


CHECKS = (
    ("uart0_silent", check_uart0),
    ("vector_ready", check_open),
    ("test_pulse", check_test_pulse),
    ("stop_state", check_stop_state),
    ("stop_pulse", check_stop_pulse),
    ("irq_accounting", check_accounting),
)


def verify(log):
    """[(name, None or the reason it failed)]."""
    results = []
    for name, check in CHECKS:
        try:
            check(log)
            results.append((name, None))
        except (KeyError, OSError, ValueError) as error:
            results.append((name, str(error)))
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("log", type=Path)
    args = parser.parse_args()
    results = verify(args.log)
    for name, reason in results:
        print(f"LINK_WAKE_CHECK name={name} result={'PASS' if reason is None else 'FAIL reason=' + reason}")
    ok = all(reason is None for _, reason in results)
    print(f"LINK_WAKE_RESULT={'PASS' if ok else 'FAIL'}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
