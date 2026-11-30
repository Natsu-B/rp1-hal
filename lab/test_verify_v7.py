#!/usr/bin/env python3
"""Fixture logs for the V7 image verifier."""
from pathlib import Path
import subprocess
import sys
import tempfile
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


class V7Fixtures(unittest.TestCase):
    def run_verifier(self, fixture, uart0, **console):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory)
            for name, text in {**CONSOLE, **console}.items():
                (log / name).write_text(text)
            if uart0 is not None:
                (log / "uart0.clean").write_text(uart0)
            return subprocess.run([sys.executable, VERIFIER, fixture, log],
                                  capture_output=True, text=True)

    def passes(self, fixture, uart0):
        result = self.run_verifier(fixture, uart0)
        self.assertEqual((result.returncode, result.stdout), (0, f"V7 {fixture} PASS\n"), result.stderr)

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
            self.rejects(fixture, uart0.replace("tick 18", "tick 9"), "late")
            self.rejects(fixture, uart0.replace("proc0 tick 18\n", ""), "late")
            self.rejects(fixture, uart0 + "proc1 panic\n", "fault marker")
            self.rejects(fixture, "", "found 0")
            self.rejects(fixture, None, "uart0.clean")

    def test_client_markers_are_still_required(self):
        for name, text in CONSOLE.items():
            for line in text.splitlines(keepends=True):
                self.rejects("dual-core", EXAMPLE, name, **{name: text.replace(line, "")})


if __name__ == "__main__":
    unittest.main()
