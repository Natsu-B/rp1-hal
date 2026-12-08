#!/usr/bin/env python3
"""Fixture logs for the servo-skeleton, ping-custom-link and link-wake-fixture verifiers.

The UART0 lines and client outputs are cut from the first hardware run of these images
(HW 2026-12-08, rp1-hal a84e610), with the runner's shell echo lines kept as they came. That run
used scratch clients: their values are written here in the format of `servo-samples` and
`link-wake-probe`.
"""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

LAB = Path(__file__).parent
SERVO = LAB / "servo-skeleton/verify.py"
CUSTOM = LAB / "ping-firmware/ping-custom-link/verify.py"
LINK_WAKE = LAB / "link-wake/verify.py"

# The RealOS image's ticks before the force-boot.
PREVIOUS = "proc0 tick 1448\nproc0 tick 1449\n"
PLAT = ("PLAT_INIT ok=1 warm=0 ltssm_off=1 link_before_scmi=0 perstn_wait_us=3163845 link_wait_us=8047 "
        "monitor2=0x1b0000 clocks_programmed=1 inte=0x2 intf=0x0 intr_at_arm_bit1=0 nvic53=1 vec53_ok=1 "
        "intr_at_arm=0x6d\n")


def capture(log, before, after):
    """UART0 as the runner records it: `before` received before force-boot started, `after`
    once it returned (one chunk per line)."""
    run = log / "continuous"
    run.mkdir(parents=True)
    chunks = [(10_000_000_000, line) for line in before.splitlines(keepends=True)]
    chunks += [(40_000_000_000 + i, line) for i, line in enumerate(after.splitlines(keepends=True))]
    raw = "".join(line for _, line in chunks).encode()
    (run / "uart0.raw").write_bytes(raw)
    stamps, offset = [], 0
    for at, line in chunks:
        stamps.append({"port": 0, "offset": offset, "bytes": len(line.encode()), "monotonic_ns": at})
        offset += len(line.encode())
    (run / "timestamps.jsonl").write_text("".join(json.dumps(s) + "\n" for s in stamps))
    events = [{"utc": "u", "mono": 15, "kind": "esp_command_start", "command": "force-boot"},
              {"utc": "u", "mono": 27, "kind": "esp_command_end", "command": "force-boot", "rc": 0}]
    (run / "events.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events))


def run(verifier, *args):
    result = subprocess.run([sys.executable, str(verifier), *map(str, args)],
                            capture_output=True, text=True, timeout=60)
    return result.returncode, result.stdout + result.stderr


STATUS_BEFORE = "SERVO_STATUS phase=before shm=NotEnabled pcie=Up scmi=Serving(requests=56) proc0=Running proc1=Running\n"
STATUS_AFTER = "SERVO_STATUS phase=after shm=Ready pcie=Up scmi=Serving(requests=56) proc0=Running proc1=Running\n"


def samples(dt_min=996, dt_max=1000, span=998_996, positions="0", duties="0", lost=0, overruns=0, n=1000):
    """servo-base (HW 2026-12-08): 1000 samples, steps 996 then 1000 ticks."""
    result = "PASS" if lost == 0 else "FAIL"
    return ("timeout 25s '/guest/servo-samples'; echo samples exit=$?\n" + STATUS_BEFORE
            + "SERVO_READY generation=2\n"
            f"SERVO_SAMPLES n={n} wanted=1000 lost={lost} errors=0 dt_min={dt_min} dt_max={dt_max} span={span} "
            f"positions={positions} positions_distinct={len(positions.split(','))} duties={duties} "
            f"duties_distinct={len(duties.split(','))} overruns_first=0 overruns_last={overruns} result={result}\n"
            + STATUS_AFTER + "samples exit=0\n")


class Servo(unittest.TestCase):
    def verdict(self, variant, text, uart0=PLAT):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)
            capture(log, PREVIOUS, uart0)
            (log / "samples.txt").write_text(text)
            return run(SERVO, variant, log)

    def passes(self, variant, text, **kw):
        code, out = self.verdict(variant, text, **kw)
        self.assertEqual(code, 0, out)
        self.assertIn(f"SERVO_VERDICT variant={variant} result=PASS", out)

    def fails(self, variant, text, reason, **kw):
        code, out = self.verdict(variant, text, **kw)
        self.assertEqual(code, 1, out)
        self.assertIn(reason, out)

    def test_a186_rows(self):
        self.passes("base", samples())
        self.passes("outputs", samples(dt_min=995, span=998_995))
        self.passes("safety", samples(dt_min=995, span=998_995, positions="-1", duties="1"))

    def test_variant_values(self):
        self.fails("base", samples(positions="-1", duties="1"), "want 0 and 0")
        self.fails("safety", samples(positions="-1", duties="0"), "positions [-1] duties [0]")
        self.fails("safety", samples(positions="2", duties="2"), "positions [2]")

    def test_rate(self):
        self.fails("base", samples(dt_min=900), "bound 1000±50")
        self.fails("base", samples(dt_max=1100), "bound 1000±50")
        self.fails("base", samples(span=1_002_000), "mean step")
        self.fails("base", samples(overruns=1), "overruns 0..1")

    def test_loss_and_count(self):
        self.fails("base", samples(lost=3), "lost=3")
        self.fails("base", samples(n=999), "999 of 1000")

    def test_uart0(self):
        self.fails("base", samples(), "fault marker", uart0=PLAT + "panicked at link open failed\n")
        self.fails("base", samples(), "only the PLAT_INIT", uart0=PLAT + "proc0 tick 1\n")
        self.fails("base", samples(), "only the PLAT_INIT", uart0="PLAT_INIT ok=0\n")

    def test_status(self):
        self.fails("base", samples().replace("proc1=Running\nsamples", "proc1=Panicked\nsamples"), "after: cores")
        self.fails("base", samples().replace("phase=after shm=Ready", "phase=after shm=NotEnabled"), "shared memory")


CUSTOM_UART0 = PLAT + (
    "proc0 ready private=7 bss=0x0\nproc0 spi0 10000000 Hz id=[0, 0]\nproc1 ready private=7 bss=0x0\n"
    "proc1 temp_mc=69998\nproc0 tick 21\nproc0 received 42\nproc0 tick 22\nproc0 tick 23\n")
IRQ = "127:          {}          0          0          0  rp1_irq_chip  29 Edge      rp1:irq\n"
CUSTOM_FILES = {
    "ready.txt": "PING_STARTUP elapsed_ns=13445204 result=Ok(2)\nPING_READY mode=irq generation=2\nping-client exit=0\n",
    "rtt.txt": "PING_RTT mode=irq n=5000 failed=0 p50_us=12 p99_us=13 max_us=38\nping-client exit=0\n",
    "linux-ping.txt": "PING_RTT n=10 failed=0 p50_us=13 p99_us=13 max_us=13\nEXAMPLE_END name=rpc result=PASS\n",
    "channel.txt": "CHANNEL_ECHO nonce=0xff3ed0de\nEXAMPLE_END name=channel result=PASS\n",
    "irq-before.txt": "grep -E '[[:space:]]rp1:irq$' /proc/interrupts\n" + IRQ.format(0),
    "irq-end.txt": "grep -E '[[:space:]]rp1:irq$' /proc/interrupts\n" + IRQ.format(1),
    "status-after.txt": ("RP1_STATUS epoch=2 shm=Ready shm_generation=2 pcie=Up scmi=Serving(requests=60)\n"
                         'RP1_CORE core=0 state=Running reason=0 line=0 aux=0x0 beat=0 file=""\n'
                         'RP1_CORE core=1 state=Running reason=0 line=0 aux=0x0 beat=0 file=""\n'
                         "linux-status exit=0\n"),
}


class CustomLink(unittest.TestCase):
    def verdict(self, uart0=CUSTOM_UART0, **changes):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)
            capture(log, PREVIOUS, uart0)
            for name, text in {**CUSTOM_FILES, **changes}.items():
                (log / name).write_text(text)
            return run(CUSTOM, log)

    def test_a186_passes(self):
        code, out = self.verdict()
        self.assertEqual(code, 0, out)
        self.assertIn("PING_CUSTOM_LINK_VERDICT result=PASS rtt_p50_us=12 rtt_p99_us=13 rp1_irq=0->1", out)

    def test_failures(self):
        cases = {
            "terminal IRQ failed": {"uart0": CUSTOM_UART0 + "terminal IRQ failed\n"},
            "wrong value": {"uart0": CUSTOM_UART0.replace("proc1 ready private=7", "proc1 ready private=0")},
            "did not increase": {"irq-end.txt": IRQ.format(0)},
            "rtt.txt": {"rtt.txt": "PING_RTT mode=irq n=5000 failed=1 p50_us=12 p99_us=13 max_us=38\n"},
            "channel.txt": {"channel.txt": "EXAMPLE_END name=channel result=FAIL\n"},
            "status-after.txt": {"status-after.txt": CUSTOM_FILES["status-after.txt"].replace(
                "core=1 state=Running", "core=1 state=Panicked")},
        }
        for reason, change in cases.items():
            with self.subTest(reason):
                code, out = self.verdict(**change)
                self.assertEqual(code, 1, out)
                self.assertIn(reason, out)


def probe(stop_irq=1, open_irq=0, kernel_after=None):
    """link-wake-fixture (HW 2026-12-08): vector 1, the test pulse counted, proc1 stopped with
    reason 1. a186 saw no stop pulse; `stop_irq=0` is that run."""
    total = open_irq + 1 + stop_irq
    after = total if kernel_after is None else kernel_after
    return ("timeout 20s '/guest/link-wake-probe' 1:4 1:1; echo probe exit=$?\n"
            f"LINK_WAKE_OPEN cmd0=0 cmd1=0 vector=1 irq={open_irq} proc0=Running proc0_reason=0 "
            "proc1=Running proc1_reason=0\n"
            "LINK_WAKE_CMD core=1 command=4 readback=4 irq=1 vector=1 proc0=Running proc0_reason=0 "
            "proc1=Running proc1_reason=0\n"
            f"LINK_WAKE_CMD core=1 command=1 readback=1 irq={stop_irq} vector=1 proc0=Running "
            "proc0_reason=0 proc1=Stopped proc1_reason=1\n"
            f"LINK_WAKE_END irq={total} proc_interrupts_before=0 proc_interrupts_after={after}\n"
            "probe exit=0\n")


STATUS_END = ("RP1_STATUS epoch=2 shm=NotEnabled shm_generation=0 pcie=Up scmi=Serving(requests=60)\n"
              'RP1_CORE core=0 state=Running reason=0 line=0 aux=0x0 beat=0 file=""\n'
              'RP1_CORE core=1 state=Stopped reason=1 line=0 aux=0x0 beat=0 file=""\n')


class LinkWake(unittest.TestCase):
    def verdict(self, text, uart0="", status=STATUS_END):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)
            capture(log, "proc0 tick 39\nproc0 tick 40\n", uart0)
            (log / "probe.txt").write_text(text)
            (log / "status-end.txt").write_text(status)
            return run(LINK_WAKE, log)

    def check(self, out, name):
        return next(line for line in out.splitlines() if line.startswith(f"LINK_WAKE_CHECK name={name} "))

    def test_every_check_passes(self):
        code, out = self.verdict(probe())
        self.assertEqual(code, 0, out)
        self.assertIn("LINK_WAKE_RESULT=PASS", out)
        self.assertEqual(out.count("result=PASS"), 6, out)

    def test_a186_shape_fails_only_the_stop_pulse(self):
        code, out = self.verdict(probe(stop_irq=0))
        self.assertEqual(code, 1, out)
        self.assertIn("LINK_WAKE_RESULT=FAIL", out)
        self.assertIn("FAIL reason=0 interrupts after the stop", self.check(out, "stop_pulse"))
        for name in ("uart0_silent", "vector_ready", "test_pulse", "stop_state", "irq_accounting"):
            self.assertIn("result=PASS", self.check(out, name), name)

    def test_a_pending_interrupt_at_open_is_counted_apart(self):
        code, out = self.verdict(probe(open_irq=1))
        self.assertEqual(code, 0, out)

    def test_failures(self):
        cases = {
            "uart0_silent": dict(uart0="panicked\n"),
            "vector_ready": dict(text=probe().replace("cmd1=0 vector=1", "cmd1=0 vector=2")),
            "test_pulse": dict(text=probe().replace("readback=4 irq=1", "readback=4 irq=0")),
            "stop_state": dict(status=STATUS_END.replace("scmi=Serving(requests=60)", "scmi=Quarantined")),
            "irq_accounting": dict(text=probe(kernel_after=1)),
        }
        for name, change in cases.items():
            with self.subTest(name):
                code, out = self.verdict(**{"text": probe(), **change})
                self.assertEqual(code, 1, out)
                self.assertIn("result=FAIL", self.check(out, name))


if __name__ == "__main__":
    unittest.main()
