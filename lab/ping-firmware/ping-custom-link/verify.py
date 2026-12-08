#!/usr/bin/env python3
"""Verify one cold boot of `ping-custom-link` from its UART0 capture and the client outputs.

usage: verify.py LOG --bundle ID

LOG holds `continuous/` (the runner's UART0 and UART10 captures with the force-boot and console
events, as for `v7/verify.py`) and these client outputs.
ID is `rp1.bundle=` of the cmdline.txt staged to TFTP, read right after the deploy (the
runner keeps it as `expected-bundle.txt` in the row directory and passes
`--bundle "$(cat expected-bundle.txt)"`). UART10 after the force-boot must name exactly that one checked bundle, since
`ping-baseline-irq` prints the same lines and serves the same clients.

| File | Command |
|---|---|
| `ready.txt` | `ping-client --test irq ready` |
| `rtt.txt` | `ping-client --test irq rtt` |
| `linux-ping.txt` | `linux-ping 10` |
| `channel.txt` | `linux-ping --channel` |
| `irq-before.txt` | the `rp1:irq` line of `/proc/interrupts` before the first client |
| `irq-end.txt` | the same line captured right after the last client (`channel.txt`), before `status-after.txt` |
| `status-after.txt` | `linux-status` after the clients |

UART0 must hold the startup lines of the shared ping firmware in order (`v7/verify.py`'s
startup-probes check: PLAT_INIT, both cores ready with `private=7`, the SPI0 and temperature
probes, `proc0 received 42`, the first tick no earlier than 10 s), and no `terminal IRQ failed`.
After the first client command was sent (the first `console_sendraw` event whose command runs
`ping-client`, optionally under `timeout`; a command that only names it, such as a
`sha256sum`, does not count), UART0 must show the 1 Hz heartbeat: at least HEARTBEATS one-second steps
(1 s ± 0.1 s by receive time, tick numbers consecutive), counted from the second tick after
the send; the first one follows the link opening at once.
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


HEARTBEATS = 5
STEP_S = (0.9, 1.1)


# A console command that runs ping-client: its first word, or the first after `timeout DURATION`.
RUNS_CLIENT = re.compile(r"\s*(?:timeout\s+(?:-\S+\s+)*\S+\s+)?'?(?:\S*/)?ping-client'?(?:\s|;|$)")


def client_start(events):
    """Monotonic seconds of the first console command that runs ping-client."""
    sent = [e["mono"] for e in events
            if e.get("kind") == "console_sendraw" and RUNS_CLIENT.match(e.get("text", ""))]
    labverify.require(sent, "events.jsonl: no ping-client command sent")
    return min(sent)


def heartbeat(log):
    opened = round(client_start(labverify.jsonl(log / "continuous/events.jsonl")) * 1e9)
    ticks = [(at, int(m[1])) for at, line in labverify.timed_lines(log, "uart0", 0)
             if at > opened for m in [re.fullmatch(r"proc0 tick (\d+)", line)] if m]
    beats = ticks[1:]
    steps = [(b[0] - a[0]) / 1e9 for a, b in zip(beats, beats[1:])]
    labverify.require(len(steps) >= HEARTBEATS, f"uart0: {len(steps)} heartbeat steps after the client opened, want {HEARTBEATS}")
    labverify.require(all(b[1] == a[1] + 1 for a, b in zip(beats, beats[1:])), "uart0: tick numbers not consecutive")
    labverify.require(all(STEP_S[0] <= step <= STEP_S[1] for step in steps),
                      f"uart0: heartbeat steps {min(steps):.3f}..{max(steps):.3f} s")
    return len(steps)


def irq_count(path):
    """Sum of the per-CPU columns of the `rp1:irq` line (four CPUs on CM5)."""
    hits = [line.split() for line in path.read_text(errors="replace").splitlines()
            if re.search(r"\srp1:irq$", line) and re.match(r"\s*\d+:", line)]
    labverify.require(len(hits) == 1, f"{path.name}: expected one rp1:irq line")
    return sum(int(field) for field in hits[0][1:5])


def verify(log, bundle):
    labverify.check_bundle(log, bundle)
    v7.verify_uart0(log, probes=True)
    beats = heartbeat(log)
    labverify.require(not any("terminal IRQ failed" in line for line in v7.booted_uart0(log)),
                      "uart0: terminal IRQ failed")
    for name, patterns in CLIENTS:
        v7.ordered(log / name, patterns)
    before, after = irq_count(log / "irq-before.txt"), irq_count(log / "irq-end.txt")
    labverify.require(after > before, f"rp1:irq did not increase ({before} -> {after})")
    rtt = labverify.fields(next(line for line in (log / "rtt.txt").read_text().splitlines()
                                if line.startswith("PING_RTT ")))
    return f"bundle={bundle} heartbeat_steps={beats} rtt_p50_us={rtt['p50_us']} rtt_p99_us={rtt['p99_us']} rp1_irq={before}->{after}"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("log", type=Path)
    parser.add_argument("--bundle", required=True, help="bundle ID of the deployed boot set")
    args = parser.parse_args()
    try:
        detail = verify(args.log, args.bundle)
    except (KeyError, OSError, StopIteration, ValueError) as error:
        print(f"PING_CUSTOM_LINK_VERDICT result=FAIL reason={error}")
        return 1
    print(f"PING_CUSTOM_LINK_VERDICT result=PASS {detail}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
