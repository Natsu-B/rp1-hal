#!/usr/bin/env python3
"""Verify one cold boot of `ping-custom-link` from its UART0 capture and the client outputs.

usage: verify.py LOG

LOG holds `continuous/` (the runner's UART0 capture with the force-boot events, as for
`v7/verify.py`) and these client outputs:

| File | Command |
|---|---|
| `ready.txt` | `ping-client --test irq ready` |
| `rtt.txt` | `ping-client --test irq rtt` |
| `linux-ping.txt` | `linux-ping 10` |
| `channel.txt` | `linux-ping --channel` |
| `irq-before.txt`, `irq-end.txt` | the `rp1:irq` line of `/proc/interrupts` before the first client and at the end |
| `status-after.txt` | `linux-status` after the clients |

UART0 must hold the startup lines of the shared ping firmware in order (`v7/verify.py`'s
startup-probes check: PLAT_INIT, both cores ready with `private=7`, the SPI0 and temperature
probes, `proc0 received 42`, the first tick no earlier than 10 s), and no `terminal IRQ failed`.
This image has no stop command, so its TerminalRelay and the custom GPIO24 hook are not
exercised here.
"""
import argparse
from pathlib import Path
import re
import sys

LAB = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(LAB))
import labverify  # noqa: E402

v7 = labverify.load(LAB / "v7/verify.py", "v7_verify")

CLIENTS = (
    ("ready.txt", [r"PING_READY mode=irq generation=[1-9]\d*"]),
    ("rtt.txt", [r"PING_RTT mode=irq n=5000 failed=0 p50_us=\d+ p99_us=\d+ max_us=\d+"]),
    ("linux-ping.txt", [r"PING_RTT n=10 failed=0 p50_us=\d+ p99_us=\d+ max_us=\d+",
                        "EXAMPLE_END name=rpc result=PASS"]),
    ("channel.txt", [r"CHANNEL_ECHO nonce=0x[0-9a-f]{8}", "EXAMPLE_END name=channel result=PASS"]),
    ("status-after.txt", [r"RP1_STATUS .*shm=Ready .*pcie=Up scmi=Serving\(requests=[1-9]\d*\)",
                          r"RP1_CORE core=0 state=Running .*", r"RP1_CORE core=1 state=Running .*"]),
)


def irq_count(path):
    """Sum of the per-CPU columns of the `rp1:irq` line (four CPUs on CM5)."""
    hits = [line.split() for line in path.read_text(errors="replace").splitlines()
            if re.search(r"\srp1:irq$", line) and re.match(r"\s*\d+:", line)]
    labverify.require(len(hits) == 1, f"{path.name}: expected one rp1:irq line")
    return sum(int(field) for field in hits[0][1:5])


def verify(log):
    v7.verify_uart0(log, probes=True)
    labverify.require(not any("terminal IRQ failed" in line for line in v7.booted_uart0(log)),
                      "uart0: terminal IRQ failed")
    for name, patterns in CLIENTS:
        v7.ordered(log / name, patterns)
    before, after = irq_count(log / "irq-before.txt"), irq_count(log / "irq-end.txt")
    labverify.require(after > before, f"rp1:irq did not increase ({before} -> {after})")
    rtt = labverify.fields(next(line for line in (log / "rtt.txt").read_text().splitlines()
                                if line.startswith("PING_RTT ")))
    return f"rtt_p50_us={rtt['p50_us']} rtt_p99_us={rtt['p99_us']} rp1_irq={before}->{after}"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("log", type=Path)
    args = parser.parse_args()
    try:
        detail = verify(args.log)
    except (KeyError, OSError, StopIteration, ValueError) as error:
        print(f"PING_CUSTOM_LINK_VERDICT result=FAIL reason={error}")
        return 1
    print(f"PING_CUSTOM_LINK_VERDICT result=PASS {detail}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
