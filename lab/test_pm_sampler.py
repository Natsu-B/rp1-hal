#!/usr/bin/env python3
"""ELF checks for the P-M calibration sampler."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

CHECK = Path(__file__).with_name("pm-instrument") / "check-sampler.py"
ROUND2_ELF = os.environ.get("PM_ROUND2_ELF")


class SamplerPlacement(unittest.TestCase):
    def fixture(self, section=".isram", between="", thumb=1):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "sampler.s"
            obj = source.with_suffix(".o")
            elf = source.with_suffix(".elf")
            source.write_text(f"""
                .syntax unified
                .thumb
                .text
                .type "pm_instrument::clock::check", %function
                .thumb_func
            "pm_instrument::clock::check":
                push {{lr}}
                bl veneer
                bl veneer
                pop {{pc}}
                .size "pm_instrument::clock::check", .-"pm_instrument::clock::check"

                .thumb_func
            veneer:
                movw ip, #{thumb}
                movt ip, #0x1000
                bx ip

                .section {section}, "ax"
                .type "pm_instrument::clock::edge", %function
                .thumb_func
            "pm_instrument::clock::edge":
                ldr r0, [r3]
                {between}
                ldr r1, [r2]
                ldr r0, [r3]
                bx lr
                .size "pm_instrument::clock::edge", .-"pm_instrument::clock::edge"

                .thumb_func
            outside:
                bx lr
            """)
            subprocess.run(["arm-none-eabi-as", "-mcpu=cortex-m3", "-o", obj, source], check=True)
            subprocess.run(["arm-none-eabi-ld", "-Ttext=0x20000000", "--section-start=.isram=0x10000000",
                            "-e", "0x20000001", "-o", elf, obj], check=True)
            return self.check(elf)

    def check(self, elf):
        return subprocess.run([sys.executable, CHECK, elf], capture_output=True, text=True)

    def test_two_calls_resolve_through_the_thumb_veneer(self):
        result = self.fixture()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PM_SAMPLER PASS", result.stdout)

    def test_sampler_in_shared_sram_is_rejected(self):
        result = self.fixture(section=".text")
        self.assertEqual(result.returncode, 1)
        self.assertIn("outside ISRAM", result.stderr)

    def test_branch_between_stamps_cannot_escape_the_sampler(self):
        result = self.fixture(between="b outside")
        self.assertEqual(result.returncode, 1)
        self.assertIn("leaves clock::edge", result.stderr)

    def test_veneer_must_target_the_same_thumb_entry(self):
        result = self.fixture(thumb=3)
        self.assertEqual(result.returncode, 1)
        self.assertIn("found 0", result.stderr)

    @unittest.skipUnless(ROUND2_ELF, "set PM_ROUND2_ELF to the round-2 package ELF")
    def test_round2_elf_has_an_inlined_closing_sampler(self):
        result = self.check(ROUND2_ELF)
        self.assertEqual(result.returncode, 1)
        self.assertIn("expected 2 clock::check calls to the ISRAM sampler, found 1", result.stderr)


if __name__ == "__main__":
    unittest.main()
