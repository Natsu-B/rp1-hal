#!/usr/bin/env python3
"""The s1a-premises role check (lab/s1a-premises/check-roles.py) on synthetic disassembly."""
import importlib.util
from pathlib import Path
import unittest

HERE = Path(__file__).parent
SPEC = importlib.util.spec_from_file_location("check_roles", HERE / "s1a-premises/check-roles.py")
C = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(C)

# As objdump prints the shared prologue (up to stamp 0) and epilogue of the built roles.
# Every line is 4 bytes in this synthetic listing, so every address is word-aligned.
PROLOGUE = ["stmdb\tsp!, {r4, r5, r6, r7, r8, r9, sl, fp, lr}", "ldr\tr1, [r0, #0]", "ldr.w\tr8, [r0, #4]",
            "subs.w\tsl, sl, #1", "bne.n\t10000106 <x+0x22>", "tbb\t[pc, fp]", ".word\t0x05040302",
            "mov.w\tip, ip", "mov.w\tip, ip", "mov.w\tip, ip", "ldr.w\tip, [r7]"]
EPILOGUE = ["ldr.w\tsl, [r7]", "str.w\tip, [r0, #40]\t@ 0x28", "str.w\tsl, [r0, #44]\t@ 0x2c",
            "ldmia.w\tsp!, {r4, r5, r6, r7, r8, r9, sl, fp, pc}"]


def objdump(text_of=None, bodies=None, base=0x1000_0000):
    """Disassembly of every role; `text_of` overrides the instruction lines of one role."""
    bodies = bodies or C.BODIES
    out, address = [], base
    for name, body in bodies.items():
        lines = PROLOGUE + [denormalize(i) for i in body] + EPILOGUE
        if text_of and name in text_of:
            lines = text_of[name]
        out.append(f"{address:08x} <{name}>:")
        out += [f"{address + 4 * i:8x}:\t{line}" for i, line in enumerate(lines)]
        out.append("")
        address += 0x80
    return "\n".join(out)


def denormalize(insn):
    """An instruction of the table as objdump would print it."""
    if insn in ("b", "beq", "bne", "bcc", "bcs"):
        return f"{insn}.n\t10000040 <x+0x40>"
    if " " not in insn:
        return insn
    mnemonic, operands = insn.split(" ", 1)
    for alias, reg in C.ALIASES.items():
        operands = operands.replace(reg, alias)
    return f"{mnemonic}\t{operands.replace(',', ', ')}"


class Roles(unittest.TestCase):
    def test_the_table_passes(self):
        self.assertIsNone(C.check(objdump()))

    def test_an_instruction_between_two_stores_fails(self):
        body = PROLOGUE + ["str\tr5, [r2, #0]", "mov\tr0, r0", "str\tr4, [r1, #0]"] + EPILOGUE
        self.assertRegex(C.check(objdump(text_of={"s1p_x_mp_sa_swap": body})), "s1p_x_mp_sa_swap: body")

    def test_swapped_stores_fail(self):
        body = PROLOGUE + ["str\tr4, [r1, #0]", "str\tr5, [r2, #0]"] + EPILOGUE
        self.assertRegex(C.check(objdump(text_of={"s1p_x_mp_sa_swap": body})), "body")

    def test_a_different_prologue_fails(self):
        body = PROLOGUE[:-2] + ["ldr.w\tip, [r7]"] + EPILOGUE
        self.assertRegex(C.check(objdump(text_of={"s1p_y_r": body})), "prologue")

    def test_an_unaligned_stamp_fails(self):
        text = objdump()
        lines = text.splitlines()
        # Shift every instruction of s1p_x_r after the sled by one halfword.
        start = lines.index(next(line for line in lines if line.endswith("<s1p_x_r>:")))
        for i in range(start + 1, len(lines)):
            if not lines[i].strip():
                break
            address, rest = lines[i].split(":", 1)
            if int(address, 16) - int(lines[start][:8], 16) >= 4 * (len(PROLOGUE) - 1):
                lines[i] = f"{int(address, 16) + 2:8x}:{rest}"
        self.assertRegex(C.check("\n".join(lines)), "s1p_x_r: ldr r12,\\[r7\\] at .* not word-aligned")

    def test_a_role_outside_isram_or_missing_fails(self):
        self.assertRegex(C.check(objdump(base=0x2000_0000)), "not in ISRAM")
        bodies = dict(C.BODIES)
        del bodies["s1p_y_ev"]
        self.assertRegex(C.check(objdump(bodies=bodies)), "missing roles")


if __name__ == "__main__":
    unittest.main()
