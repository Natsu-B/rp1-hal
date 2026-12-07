#!/usr/bin/env python3
"""Host tests of lab/irq-priority/check-startup.py on invented disassembly (no ELF needed; CI runs
the check on the linked irq-priority image)."""

import contextlib
import io
from pathlib import Path
import unittest
from unittest import mock

import labverify

check = labverify.load(Path(__file__).parent / "irq-priority" / "check-startup.py")

SETUP = ["push {r7, lr}", "ldr r1, [pc, #8]", "movs r2, #32", "strb r2, [r1, #12]", "strb r2, [r1, #13]",
         "strb r2, [r1, #14]", "bl 20000100 <__rp1_initialize>", "cpsie i", "pop {r7, pc}"]
STOP = ["movw r0, #57360", "movt r0, #57344", "movs r1, #0", "str r1, [r0, #0]"]
UNPEND = ["movw r2, #60676", "movt r2, #57344", "mov.w r3, #33554432", "str r3, [r2]"]
PRIORITY = ["movw r2, #60707", "movt r2, #57344", "movs r3, #64", "strb r3, [r2]"]


def run(setup=SETUP, initialize=STOP + UNPEND + PRIORITY):
    listing = {"__rp1_setup_exceptions": setup, "__rp1_initialize": initialize}
    out = io.StringIO()
    with mock.patch.object(check, "disassemble", lambda elf, function: listing[function]), \
            contextlib.redirect_stdout(out):
        check.check("image.elf")
    return out.getvalue()


def without(lines, line):
    lines = list(lines)
    lines.remove(line)
    return lines


# Each mutation breaks one kind of check; the value is (setup, initialize, message it must cause).
MUTATIONS = {
    "interrupts enabled before initialize": (["cpsie i", *SETUP], STOP + UNPEND + PRIORITY, "must run before"),
    "interrupts never enabled": (without(SETUP, "cpsie i"), STOP + UNPEND + PRIORITY, "must run before"),
    "a fault left at its reset priority": ([*SETUP[:4], "nop", *SETUP[5:]], STOP + UNPEND + PRIORITY, "all three"),
    "faults at the wrong priority": ([*SETUP[:2], "movs r2, #64", *SETUP[3:]], STOP + UNPEND + PRIORITY, "priority 1"),
    "SysTick not stopped": (SETUP, UNPEND + PRIORITY, "stopped and unpended"),
    "SysTick stopped with a nonzero value": (SETUP, ["movs r1, #1" if x == "movs r1, #0" else x for x in STOP]
                                            + UNPEND + PRIORITY, "stopped and unpended"),
    "pending bit not cleared": (SETUP, STOP + PRIORITY, "stopped and unpended"),
    "priority before the stop": (SETUP, PRIORITY + STOP + UNPEND, "stopped and unpended"),
    "a call clobbers the address": (SETUP, STOP[:2] + ["bl 20000200 <other>"] + STOP[2:] + UNPEND + PRIORITY,
                                    "stopped and unpended"),
    "a register offset hides the address": (SETUP, STOP[:3] + ["str r1, [r0, r4]"] + UNPEND + PRIORITY,
                                            "stopped and unpended"),
}


class CheckStartup(unittest.TestCase):
    def test_accepts_the_fixture(self):
        self.assertEqual(run(), "STARTUP_FAULT_PRIORITY=PASS\nSTARTUP_SYSTICK=PASS\n")

    def test_the_register_model(self):
        self.assertEqual(check.stores(STOP + UNPEND + PRIORITY), [
            ("str", check.SYST_CSR, 0), ("str", check.ICSR, check.PENDSTCLR),
            ("strb", check.SHPR3_SYSTICK, check.SYSTICK_PRIORITY)])
        # Another write to a register forgets its value; a compare does not.
        self.assertEqual(check.stores(STOP[:3] + ["adds r0, #4", "cmp r0, #0", "str r1, [r0]"]), [])
        self.assertEqual(check.stores(STOP[:3] + ["cmp r0, #0", "str r1, [r0]"]), [("str", check.SYST_CSR, 0)])

    def test_rejects_each_kind_of_bad_startup(self):
        for name, (setup, initialize, message) in MUTATIONS.items():
            with self.subTest(name):
                with self.assertRaisesRegex(ValueError, message):
                    run(setup, initialize)


if __name__ == "__main__":
    unittest.main()
