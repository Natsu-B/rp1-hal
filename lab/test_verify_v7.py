#!/usr/bin/env python3
"""Fixture logs for the V7 image verifier."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

VERIFIER = Path(__file__).parent / "i2c-target/verify-v7.py"
PREVIOUS = "proc0 tick 30\nproc0 tick 31\n"
PROBES = ("proc0 ready private=7 bss=0x0\nproc0 spi0 10000000 Hz id=[0, 0]\n"
          "proc1 ready private=7 bss=0x0\nproc1 temp_mc=67674\n")
PLAT = "PLAT_INIT ok=1 warm=0 ltssm_off=1\n"
LINK = "proc0 tick 18\nproc0 received 42\nproc0 tick 19\n"
EXAMPLE = PREVIOUS + PLAT + LINK
PROBED = PREVIOUS + PLAT + PROBES + LINK
CONSOLE = {
    "rpc.txt": "PING_RTT n=1000 failed=0 p50_us=13 p99_us=14 max_us=40\n"
               "EXAMPLE_END name=rpc result=PASS\n",
    "channel.txt": "CHANNEL_ECHO nonce=0x12345678\nEXAMPLE_END name=channel result=PASS\n",
    "status.txt": "RP1_STATUS epoch=2 shm=Ready pcie=Up scmi=Serving(requests=55)\n"
                  "RP1_CORE core=0 state=Running reason=0\nRP1_CORE core=1 state=Running reason=0\n"
                  "RP1_HEALTH Ok\n",
}


CLIENT = "timeout 30s '/guest/linux-ping' 1000"
HASHES = "cd '/guest' && sha256sum linux-ping linux-status"


def write_capture(log, uart0, sends, plat_init=100.0):
    """One timestamp per UART0 line. The PLAT_INIT line is received at plat_init."""
    run = log / "continuous"
    run.mkdir()
    (run / "uart0.raw").write_text(uart0)
    stamps, offset = [], 0
    for line in uart0.splitlines(keepends=True):
        at = plat_init if line.startswith("PLAT_INIT") else plat_init - 5 if not stamps else plat_init + 20
        stamps.append({"port": 0, "offset": offset, "bytes": len(line), "monotonic_ns": int(at * 1e9)})
        offset += len(line)
    stamps.append({"port": 1, "offset": 0, "bytes": offset, "monotonic_ns": 1})
    (run / "timestamps.jsonl").write_text("".join(json.dumps(stamp) + "\n" for stamp in stamps))
    events = [{"utc": "u", "mono": plat_init + delay, "kind": "console_sendraw", "text": text}
              for delay, text in sends]
    events.insert(0, {"utc": "u", "mono": 1, "kind": "capture_start"})
    (run / "events.jsonl").write_text("".join(json.dumps(event) + "\n" for event in events))


class V7Fixtures(unittest.TestCase):
    def run_verifier(self, fixture, uart0, sends=((3, HASHES), (15, CLIENT)), **console):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory)
            for name, text in {**CONSOLE, **console}.items():
                (log / name).write_text(text)
            if uart0 is not None:
                (log / "uart0.clean").write_text(uart0)
                write_capture(log, uart0, sends)
            return subprocess.run([sys.executable, VERIFIER, fixture, log],
                                  capture_output=True, text=True)

    def passes(self, fixture, uart0):
        result = self.run_verifier(fixture, uart0)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(result.stdout.endswith(f"V7 {fixture} PASS\n"), result.stdout)

    def rejects(self, fixture, uart0, reason, **console):
        result = self.run_verifier(fixture, uart0, **console)
        self.assertEqual(result.returncode, 1, (uart0, result.stdout))
        self.assertNotIn("PASS", result.stdout)
        self.assertIn(reason, result.stderr)

    def test_each_image_passes_only_its_own_row(self):
        self.passes("dual-core", EXAMPLE)
        self.passes("startup-probes", PROBED)
        self.passes("legacy", PROBED)
        self.rejects("dual-core", PROBED, "another image")
        for fixture in ("startup-probes", "legacy"):
            self.rejects(fixture, EXAMPLE, "found 0")

    def test_every_probe_is_required_once_and_in_order(self):
        for line in PROBES.splitlines(keepends=True):
            with self.subTest(line=line):
                self.rejects("startup-probes", PROBED.replace(line, ""), "found 0")
                self.rejects("startup-probes", PROBED.replace(line, line + line), "found 2")
        first, second, *_ = PROBES.splitlines(keepends=True)
        self.rejects("startup-probes", PROBED.replace(first + second, second + first), "ordered")

    def test_wrong_probe_values_fail(self):
        for old, new in (("proc0 ready private=7", "proc0 ready private=8"),
                         ("proc1 ready private=7", "proc1 ready private=0"),
                         ("proc1 ready private=7 bss=0x0", "proc1 ready private=7 bss=0xb551007"),
                         ("10000000 Hz", "5000000 Hz"), ("id=[0, 0]", "id=[0]"),
                         ("temp_mc=67674", "temp_mc=none"), ("temp_mc=67674", "temp_mc=125001"),
                         ("received 42", "received 41"), ("ok=1", "ok=0")):
            with self.subTest(new=new):
                self.rejects("startup-probes", PROBED.replace(old, new), "uart0.clean")

    def test_a_conflicting_second_value_fails(self):
        self.rejects("startup-probes", PROBED + "proc0 ready private=8 bss=0x0\n", "found 2")
        for fixture, uart0 in (("dual-core", EXAMPLE), ("startup-probes", PROBED)):
            self.rejects(fixture, uart0 + "proc0 received 43\n", "found 2")
            self.rejects(fixture, uart0 + PLAT, "found 2")

    def test_link_start_and_faults(self):
        for fixture, uart0 in (("dual-core", EXAMPLE), ("startup-probes", PROBED)):
            self.rejects(fixture, uart0.replace("proc0 received 42\n", ""), "found 0")
            self.rejects(fixture, uart0.replace("tick 18", "tick 9"), "did not wait")
            self.rejects(fixture, uart0.replace("proc0 tick 18\n", ""), "did not wait")
            self.rejects(fixture, uart0 + "proc1 panic\n", "fault marker")
            self.rejects(fixture, "", "found 0")
            self.rejects(fixture, None, "uart0.clean")

    def test_start_up_lines_precede_the_first_tick(self):
        tick = "proc0 tick 18\n"
        early = PREVIOUS + PLAT + tick + PROBES + LINK.replace(tick, "")
        for fixture in ("startup-probes", "legacy"):
            self.rejects(fixture, early, "a tick came before 'proc0 ready")
        *probes, last = PROBES.splitlines(keepends=True)
        self.rejects("startup-probes", PREVIOUS + PLAT + "".join(probes) + tick + last + LINK,
                     "a tick came before 'proc1 temp_mc")

    def test_the_first_client_starts_late(self):
        for fixture, uart0 in (("dual-core", EXAMPLE), ("startup-probes", PROBED)):
            self.assertIn("delay_s=15.000", self.run_verifier(fixture, uart0).stdout)
            for sends, reason in ((((9.9, CLIENT),), "9.900 s after"),
                                  (((3, "linux-status --health 1"), (15, CLIENT)), "3.000 s after"),
                                  (((3, HASHES),), "no client start")):
                self.rejects(fixture, uart0, reason, sends=sends)

    def test_wait_open_blocks_until_the_client_may_start(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory)
            write_capture(log, EXAMPLE, (), plat_init=time.monotonic() - 9)
            begin = time.monotonic()
            result = subprocess.run([sys.executable, VERIFIER, "wait-open", log],
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertRegex(result.stdout, r"^OPEN_ALLOWED utc=\S+ monotonic_ns=\d+ plat_init_ns=\d+\n$")
            self.assertGreaterEqual(time.monotonic() - begin, 1.9)

    def test_client_markers_are_still_required(self):
        for name, text in CONSOLE.items():
            for line in text.splitlines(keepends=True):
                self.rejects("dual-core", EXAMPLE, name, **{name: text.replace(line, "")})


if __name__ == "__main__":
    unittest.main()
