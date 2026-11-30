#!/usr/bin/env python3
"""Host tests of scmi-gate-probe/classify.py with invented logs, and of the image's writes."""
import re
import sys
import unittest
from pathlib import Path

LAB = Path(__file__).parent / "scmi-gate-probe"
sys.path.insert(0, str(LAB))
import classify as c  # noqa: E402

PENDING = 0x200_0000


def log(gate=1, idle=0x10, loaded=0x10, before=0x10, cleared=0x10, requests=(60, 60, 61, 61, 421), iser1=0):
    n = requests
    return "\r\n".join(
        [
            "PLAT_INIT ok=1 warm=0",
            "GATE_READY nonce=1a2b3c4d steps=5",
            "GATE_BEGIN step=R0",
            f"GATE_DONE step=R0 requests={n[0]} p0_gate=0x1 p0_iser1=0x2200000 p0_ispr1=0x0 p0_events=0x0 "
            "started=0x0 done=0x0",
            "GATE_BEGIN step=R1",
            f"GATE_DONE step=R1 requests={n[1]} p1_iser0=0x0 p1_iser1={iser1:#x} p1_ispr1_before={before:#x} "
            f"p1_ispr1_cleared={cleared:#x} started=0x1f done=0x1f",
            "GATE_BEGIN step=R2",
            f"GATE_DONE step=R2 requests={n[2]} p1_gate={gate:#x} p0_gate=0x1 started=0x3f done=0x3f",
            "GATE_BEGIN step=R3",
            f"GATE_DONE step=R3 requests={n[3]} p1_ispr1={idle:#x} started=0x7f done=0x7f",
            "GATE_BEGIN step=R4",
            f"GATE_DONE step=R4 requests={n[4]} p1_ispr1={loaded:#x} p0_gate=0x1 started=0xff done=0xff",
            f"GATE_END nonce=1a2b3c4d requests={n[4]} result=COMPLETE",
            "",
        ]
    )


class Classify(unittest.TestCase):
    def test_the_four_outcomes(self):
        for gate, loaded, want in (
            (1, 0x10, "SHARED_READ_NO_LINE"),
            (1, 0x10 | PENDING, "SHARED_READ_LINE"),
            (0, 0x10, "CLOSED_READ_NO_LINE"),
            (0, 0x10 | PENDING, "CLOSED_READ_LINE"),
        ):
            self.assertEqual(c.outcome(log(gate=gate, loaded=loaded)), want)
        # A request before the load already shows the line. A stale pending bit does not.
        self.assertEqual(c.outcome(log(idle=PENDING)), "SHARED_READ_LINE")
        self.assertEqual(c.outcome(log(before=PENDING)), "SHARED_READ_NO_LINE")

    def refuse(self, text, reason):
        with self.assertRaisesRegex(c.Bad, reason):
            c.outcome(text)

    def test_a_stall_shows_the_access_that_did_not_return(self):
        text = log().split("GATE_DONE step=R2")[0]
        text += "GATE_STALL step=R2 requests=61 started=0x3f done=0x1f\r\n"
        text += "GATE_END nonce=1a2b3c4d requests=61 result=ABORTED\r\n"
        self.refuse(text, "proc1 stopped: .*started=0x3f done=0x1f")

    def test_incomplete_runs(self):
        good = log()
        self.refuse("", "no GATE_READY")
        for step in range(5):
            self.refuse(good.replace(f"GATE_BEGIN step=R{step}\r\n", ""), "lines|unexpected")
        self.refuse(good.split("GATE_END")[0], "no GATE_END")
        self.refuse(good.replace("result=COMPLETE", "result=ABORTED"), "result=ABORTED")
        self.refuse(good.replace("GATE_END nonce=1a2b3c4d", "GATE_END nonce=00000001"), "another nonce")
        self.refuse(good + good, "lines")
        self.refuse(good.replace("started=0x3f done=0x3f", "started=0x3f done=0x1f"), "accesses of R2")
        self.refuse(good.replace(" p1_gate=0x1", ""), "fields of R2")

    def test_conditions_that_make_the_reads_meaningless(self):
        self.refuse(log(requests=(60, 60, 61, 61, 300)), "239 of 240")
        self.refuse(log(requests=(60, 60, 61, 61, 0xFFFF)), "saturated")
        self.refuse(log(iser1=1), "enabled lines")
        self.refuse(log(cleared=PENDING), "stays pending")
        self.refuse(log().replace("p0_gate=0x1", "p0_gate=0x0", 1), "does not serve")
        self.refuse(log().replace("p0_gate=0x1 started=0xff", "p0_gate=0x0 started=0xff"), "gate changed")

    def test_the_image_writes_only_its_own_pending_bit(self):
        source = (LAB / "src/main.rs").read_text()
        writes = re.findall(r"(\w+)\.write(?:_volatile)?\(([^)]*)\)", source)
        self.assertEqual(sorted(writes), [("COMMAND", "0"), ("ICPR1", "IRQ57")])
        self.assertEqual(source.count("0xf800_0008"), 1)
        self.assertIn("const GATE: *const u32 = 0xf800_0008 as *const u32;", source)
        self.assertNotRegex(source, r"ptr::write|as \*mut u32\)|asm!|\.enable\(|set_priority")
        # The mark precedes the access and the value precedes the second mark.
        order = [source.index(text) for text in ("STARTED.store(", "let value = run();", "DONE.store(")]
        self.assertEqual(order, sorted(order))

    def test_the_document_has_the_commands_and_the_outcomes(self):
        text = (LAB / "README.md").read_text()
        for step in range(c.STEPS):
            self.assertIn(f"`{0x4750_5200 | step:#x}`", text)
            self.assertIn(f"started={c.DONE[step]:#x} done={c.DONE[step]:#x}", text)
            for field in c.FIELDS[step].split():
                self.assertIn(field, text)
        for name in ("SHARED_READ_NO_LINE", "SHARED_READ_LINE", "CLOSED_READ_NO_LINE", "CLOSED_READ_LINE"):
            self.assertIn(f"`{name}`", text)


if __name__ == "__main__":
    unittest.main()
