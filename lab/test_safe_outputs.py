#!/usr/bin/env python3
"""lab/safe-outputs: static_check.py and verify.py on synthetic and firmware-format text."""
import importlib.util
import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

LAB = Path(__file__).parent / "safe-outputs"


def load(name):
    spec = importlib.util.spec_from_file_location(name, LAB / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


sc = load("static_check")
verify = load("verify")

NM = """10000000 T __rp1_resident_isram
10000000 00000100 T __rp1_p0_SysTick
10000100 00000040 T __rp1_p1_SysTick
10000140 00000020 t count_access
10000160 T __rp1_resident_isram_end
20001000 T __rp1_resident_text
20001000 00000010 t resident_helper
20001100 T __rp1_resident_text_end
20002000 00000010 t app::not_resident
20005000 00000004 r app::CONST
20006000 0000001c d app::rp1::safety::TABLE
20006020 00000018 d app::rp1::safety::OUTPUTS
20006040 00000040 d rp1_hal::safety::io::WORDS
20006080 00000004 d app::OTHER
10002000 00000008 b rp1_hal::safety::io::MONITOR
10002008 00000004 b rp1_hal::safety::io::MONITOR
2000c000 T __rp1_fixed_scratch_floor
"""
SECTIONS = [(".isram", 0x10000000, 0x10000200), (".text.cold", 0x20001000, 0x20001200),
            (".text", 0x20002000, 0x20005000), (".rodata", 0x20005000, 0x20005100),
            (".shared", 0x20006000, 0x20006100), (".bss", 0x10002000, 0x10002100)]


def dis(*lines):
    return "\n".join(f"{a:08x}:\t0000 \t{insn}" for a, insn in lines)


def whole(text, nm=NM):
    """`text` with every function of `nm` complete: a `nop` at its start and a loop at its end."""
    lines = {int(line.split(":")[0], 16) for line in text.splitlines()}
    more = []
    for name, address, size in sc.symbols(nm):
        if size and address < 0x10002000 or 0x20001000 <= address < 0x20005000 and size:
            inside = [a for a in lines if address <= a < address + size]
            if address not in lines:
                more.append((address, "nop"))
            if "Thunk" not in name:
                last = max(inside, default=address) + 4
                more.append((last, f"b.n\t{last:08x} <end>"))
    return "\n".join(filter(None, (text, dis(*more))))


def table_words(*words):
    """`read` of an image whose TABLE holds `words`, then zeros."""
    data = b"".join(w.to_bytes(4, "little") for w in words).ljust(0x1c, b"\0")
    return lambda address, size: data[address - 0x20006000:][:size]


GOOD_TABLE = table_words(0x56050d00, 0x20006020, 3)


class StaticCheck(unittest.TestCase):
    def check(self, text, nm=NM, read=GOOD_TABLE, lab=False, fill=True):
        errors, _, _ = sc.check(nm, whole(text, nm) if fill else text, SECTIONS, read, lab)
        return errors

    def test_branches_inside_or_into_the_resident_part_pass(self):
        text = dis((0x10000010, "bl\t10000140 <count_access>"), (0x10000020, "beq.n\t10000022 <x>"), (0x10000022, "nop"),
                   (0x10000104, "b.w\t20001000 <resident_helper>"), (0x10000110, "bx\tlr"))
        self.assertEqual(self.check(text), [])
        _, roots, reached = sc.check(NM, whole(text), SECTIONS, GOOD_TABLE)
        self.assertEqual(roots["__rp1_p0_SysTick"], (0x10000000, 0x10000100))
        self.assertEqual(reached, 4)

    def test_a_call_out_of_the_resident_part_fails(self):
        for insn in ("bl\t20002000 <app::not_resident>", "b.w\t20002000 <tail>", "bne.w\t20002000 <x>"):
            errors = self.check(dis((0x10000010, insn)))
            self.assertTrue(any("leaves the resident part" in e for e in errors), insn)
            self.assertTrue(any("app::not_resident at 0x20002000 is reached" in e for e in errors), insn)

    def test_a_call_out_of_a_resident_helper_fails(self):
        text = dis((0x10000010, "bl\t20001000 <resident_helper>"), (0x20001004, "bl\t20002000 <app::not_resident>"))
        errors = self.check(text)
        self.assertTrue(any("0x20001004: bl leaves the resident part" in e for e in errors), errors)

    def test_an_indirect_branch_fails(self):
        for insn in ("blx\tr3", "bx\tr2", "ldr.w\tpc, [r0]", "mov\tpc, r1"):
            errors = self.check(dis((0x10000010, insn)))
            self.assertTrue(any("indirect branch" in e for e in errors), insn)
        # Also in a helper the handler calls.
        errors = self.check(dis((0x10000010, "bl\t10000140 <count_access>"), (0x10000144, "blx\tr0")))
        self.assertTrue(any("0x10000144: indirect branch" in e for e in errors), errors)

    def test_a_conditional_call_counts_as_the_call(self):
        # In an IT block: the call leaves the resident part, and its callee is reached.
        for insn in ("blne\t20002000 <app::not_resident>", "blls\t20002000 <app::not_resident>",
                     "blxeq\t20002000 <app::not_resident>", "blt\t20002000 <app::not_resident>"):
            errors = self.check(dis((0x1000000e, "it\tne"), (0x10000010, insn)))
            self.assertTrue(any(f"0x10000010: {insn.split()[0]} leaves the resident part" in e for e in errors),
                            (insn, errors))
            self.assertTrue(any("app::not_resident at 0x20002000 is reached" in e for e in errors), insn)
        for insn in ("blxne\tr3", "bxhi\tr2", "ldrne.w\tpc, [r0]", "movlt\tpc, r1"):
            errors = self.check(dis((0x1000000e, "it\tne"), (0x10000010, insn)))
            self.assertTrue(any("0x10000010: indirect branch" in e for e in errors), (insn, errors))
        # A conditional call into the resident part is followed: the helper's own call is checked.
        text = dis((0x1000000e, "it\tne"), (0x10000010, "blne\t20001000 <resident_helper>"),
                   (0x20001004, "bl\t20002000 <app::not_resident>"))
        self.assertTrue(any("0x20001004: bl leaves the resident part" in e for e in self.check(text)))
        _, _, reached = sc.check(NM, whole(dis((0x10000010, "blne\t10000140 <count_access>"))), SECTIONS, GOOD_TABLE)
        self.assertEqual(reached, 3)  # both SysTick handlers and count_access
        # Neither a conditional return nor a compare-and-branch is an indirect branch.
        text = dis((0x10000010, "it\teq"), (0x10000012, "bxeq\tlr"), (0x10000014, "cbz\tr0, 10000016 <x>"), (0x10000016, "nop"))
        self.assertEqual(self.check(text), [])

    def test_a_computed_write_of_pc_fails(self):
        for body in (
            [(0x10000010, "tbb\t[pc, r0]")],
            [(0x10000010, "it\tne"), (0x10000012, "tbhne\t[pc, r0, lsl #1]")],
            [(0x10000010, "it\tne"), (0x10000012, "addne\tpc, r0")],
            [(0x10000010, "it\tne"), (0x10000012, "ldmiane.w\tr0!, {r1, pc}")],
            [(0x10000010, "ldmdb\tr4, {r4, pc}")],
            # A pop of pc that no push of lr saved: a jump to the address pushed from r0.
            [(0x10000010, "push\t{r0}"), (0x10000012, "it\tne"), (0x10000014, "popne\t{pc}")],
            [(0x10000010, "push\t{r4, lr}"), (0x10000012, "pop\t{r4, r5, pc}")],
            [(0x10000010, "ldr.w\tpc, [sp], #4")],
            # A direct branch whose target cannot be read.
            [(0x10000010, "bl\t<app::f>")],
        ):
            errors = self.check(dis(*body))
            self.assertTrue(any(f"{body[-1][0]:#x}:" in e for e in errors), (body, errors))
        # A table branch lands on instructions of its function, from the table after it.
        table = [(0x10000010, "tbh\t[pc, r3, lsl #1]"), (0x10000014, ".word\t0x00040002"),
                 (0x10000018, "nop"), (0x1000001c, "bx\tlr")]
        self.assertEqual(self.check(dis(*table)), [])
        outside = table[:1] + [(0x10000014, ".word\t0x01000002")] + table[2:]
        errors = self.check(dis(*outside))
        self.assertTrue(any("table branch tbh to 0x10000214" in e for e in errors), errors)
        between = table[:1] + [(0x10000014, ".word\t0x00030002")] + table[2:]
        errors = self.check(dis(*between))
        self.assertTrue(any("to 0x1000001a, not an instruction" in e for e in errors), errors)
        # A last zero byte of a tbb table may be alignment or an entry: refused.
        odd = [(0x10000010, "tbb\t[pc, r3]"), (0x10000014, ".word\t0x00040302"), (0x10000018, "nop"),
               (0x1000001a, "nop"), (0x1000001c, "bx\tlr")]
        errors = self.check(dis(*odd))
        self.assertTrue(any("table branch tbb to 0x10000014" in e for e in errors), errors)

    def test_a_return_through_the_stack_passes(self):
        for body in (
            [(0x10000010, "push\t{r4, r5, r7, lr}"), (0x10000012, "it\tne"), (0x10000014, "popne\t{r4, r5, r7, pc}"),
             (0x10000016, "pop\t{r4, r5, r7, pc}")],
            [(0x10000010, "stmdb\tsp!, {r4, r5, r6, r7, r8, r9, sl, fp, lr}"),
             (0x10000014, "ldmia.w\tsp!, {r4-r9, sl, fp, pc}")],
            [(0x10000010, "str.w\tlr, [sp, #-4]!"), (0x10000014, "it\teq"), (0x10000016, "ldreq.w\tpc, [sp], #4")],
        ):
            self.assertEqual(self.check(dis(*body)), [], body)

    def test_a_function_returns_with_the_lr_it_was_entered_with(self):
        prologue, leaves = "lowers sp outside a prologue", "leaves without restoring"
        overwrites, unknown = "may overwrite the saved lr or the caller's stack", "changes sp in an unknown way"
        for want, *body in (
            # A push of lr on another path, or under another word.
            (prologue, "cbz\tr0, 10000006 <x>", "push\t{lr}", "pop\t{pc}", "push\t{r1}", "pop\t{pc}"),
            (leaves, "push\t{lr}", "push\t{r1}", "pop\t{pc}"),
            # lr replaced, before a return and before its save; a branch into the epilogue.
            (leaves, "mov\tlr, r3", "bx\tlr"),
            (prologue, "mov\tlr, r3", "push\t{lr}", "pop\t{pc}"),
            (prologue, "push\t{r4}", "push\t{lr}", "pop\t{r4, pc}"),
            (leaves, "push\t{r4, lr}", "sub\tsp, #8", "cbz\tr0, 10000008 <x>", "add\tsp, #8", "pop\t{r4, pc}"),
            # The saved word overwritten, also between two parts of the prologue, and the caller's.
            (overwrites, "push\t{r4, lr}", "sub\tsp, #8", "str\tr0, [sp, #12]", "add\tsp, #8", "pop\t{r4, pc}"),
            (prologue, "push\t{r4, lr}", "stmia.w\tsp, {r0, r1}", "sub\tsp, #8", "add\tsp, #8", "pop\t{r4, pc}"),
            (overwrites, "push\t{r4, lr}", "str\tr0, [sp, #12]", "pop\t{r4, pc}"),
            (overwrites, "str\tr0, [sp, #24]", "bx\tlr"),
            # A conditional instruction between two parts of the prologue.
            (prologue, "push\t{lr}", "it\tne", "movne\tr1, #0", "sub\tsp, #8", "add\tsp, #8", "pop\t{pc}"),
            # sp raised between two parts of the prologue: the saved lr lies below it for a while.
            (prologue, "push\t{lr}", "add\tsp, #8", "sub\tsp, #8", "pop\t{pc}"),
            (prologue, "push\t{lr}", "pop\t{r1}", "push\t{r2}", "pop\t{pc}"),
            (prologue, "push\t{lr}", "ldr.w\tr1, [sp], #4", "push\t{r2}", "pop\t{pc}"),
            # sp changed on another way than out, or in a way the check does not read.
            ("raises sp away from an exit", "push\t{r4, lr}", "add\tsp, #8", "b.n\t10000004 <x>"),
            (unknown, "mov\tsp, r7", "bx\tlr"),
            (unknown, "msr\tCONTROL, r0", "bx\tlr"),
        ):
            errors = self.check(dis(*((0x10000000 + 2 * n, insn) for n, insn in enumerate(body))), fill=False)
            self.assertTrue(any(want in e for e in errors), (want, body, errors))
        # `movs` between two parts of the prologue is not a conditional `mov`.
        split = ["push\t{r4, lr}", "movs\tr4, #0", "sub\tsp, #8", "str\tr0, [sp, #4]", "add\tsp, #8", "pop\t{r4, pc}"]
        self.assertEqual(self.check(dis(*((0x10000000 + 2 * n, insn) for n, insn in enumerate(split)))), [])
        # A scratch word may go to another register.
        self.assertEqual(self.check(dis((0x10000000, "push\t{r3, lr}"), (0x10000002, "pop\t{r2, pc}"))), [])

    def test_an_address_is_built_in_one_way(self):
        movt = "movt\tr1, #8192"
        for body in (
            [(0, "movw\tr1, #20480"), (4, "cbz\tr0, 1000000a <x>"), (6, "movw\tr1, #24640"), (10, movt)],
            [(0, "ite\teq"), (2, "movweq\tr1, #20480"), (6, "movwne\tr1, #24640"), (10, movt)],
            [(0, "movw\tr1, #24640"), (4, "bl\t10000140 <count_access>"), (10, movt)],
        ):
            errors = self.check(dis(*((0x10000000 + at, insn) for at, insn in body)))
            self.assertTrue(any(e.startswith("0x1000000a: movt of an image address without") for e in errors), (body, errors))
        # A pair in one IT block does not mix with the low half before it.
        body = [(0, "movw\tr1, #20480"), (4, "itt\tne"), (6, "movwne\tr1, #24640"), (10, "movtne\tr1, #8192")]
        self.assertEqual(self.check(dis(*((0x10000000 + at, insn) for at, insn in body))), [])
        # `movs` sets a low half too.
        self.assertEqual(self.check(dis((0x10000000, "movs\tr1, #64"), (0x10000002, "movt\tr1, #4096"))), [])
        # A literal is a word of the function that no branch table holds.
        for offset, ok in ((4, True), (320, False)):
            text = dis((0x10000000, f"ldr\tr0, [pc, #{offset}]"), (0x10000002, "b.n\t10000002 <x>"), (0x10000008, ".word\t0x20006040"))
            errors = self.check(text, fill=False)
            self.assertEqual(any("reads pc other than" in e for e in errors), not ok, errors)

    def test_control_runs_into_instructions_and_extents_are_unambiguous(self):
        errors = self.check(dis((0x10000000, "b.n\t10000004 <x>"), (0x10000004, ".short\t0x4718")), fill=False)
        self.assertTrue(any("b.n to 0x10000004, not an instruction" in e for e in errors), errors)
        for body, want in (
            ([(0x10000000, "nop"), (0x10000002, ".short\t0x4718")], "nop  runs into 0x10000002, not an instruction"),
            ([(0x10000000, "nop")], "nop  runs into 0x10000100, not an instruction"),
            ([(0x10000002, "bx\tlr")], "__rp1_p0_SysTick has no instruction at its start"),
            ([(0x10000000, "bl\t20001004 <x>"), (0x20001004, "bx\tlr")], "bl to 0x20001004, inside resident_helper"),
        ):
            errors = self.check(dis(*body), fill=False)
            self.assertTrue(any(want in e for e in errors), (body, errors))
        call = dis((0x10000010, "bl\t20001000 <resident_helper>"))
        errors = self.check(call, nm=NM + "20001000 00000002 t short_alias\n")
        self.assertTrue(any("shares bytes with" in e for e in errors), errors)

    def test_an_unknown_or_exception_instruction_is_refused(self):
        for insn, want in (
            ("mcr\t15, 0, r0, cr7, cr5, 0", "cannot be read"),
            ("ldmia.w\tr4!, {r0, unknown}", "cannot be read"),
            ("mov.w\tr0, #0x20005000", "cannot be read"),
            ("blx\tr3 ; comment", "cannot be read"),
            ("svc\t0", "raises an exception"),
            ("bkpt\t0x0000", "raises an exception"),
            ("udf\t#254", "raises an exception"),
        ):
            errors = self.check(dis((0x10000000, insn), (0x10000004, "bx\tlr")))
            self.assertTrue(any(e.startswith("0x10000000: ") and want in e for e in errors), (insn, errors))
        errors = self.check(dis((0x10000000, "blx\tr3"), (0x10000000, "nop")))
        self.assertIn("0x10000000: two instructions in the listing", errors)

    def test_a_branch_into_no_sized_function_fails(self):
        # A resident landing point without a symbol, whose next edge leaves the resident part.
        landing = (0x20001020, "bl\t20002000 <app::not_resident>")
        errors = self.check(dis((0x10000010, "bne.w\t20001020 <resident_target>"), landing))
        self.assertTrue(any("0x10000010: bne.w to 0x20001020, which is in no sized function" in e for e in errors),
                        errors)
        nm = NM.replace("10000160 T __rp1_resident_isram_end", "10000190 T __rp1_resident_isram_end")
        nm += "10000180 0000000a t __Thumbv7ABSLongThunk_resident_target\n"
        thunk = dis((0x10000010, "bl\t10000180 <__Thumbv7ABSLongThunk_resident_target>"),
                    (0x10000180, "movw\tip, #4129"), (0x10000184, "movt\tip, #8192"), (0x10000188, "bx\tip"), landing)
        errors = self.check(thunk, nm=nm)
        self.assertTrue(any("jumps to 0x20001020, which is in no sized function" in e for e in errors), errors)

    def test_a_long_branch_thunk_is_a_call_to_its_target(self):
        nm = NM.replace("10000160 T __rp1_resident_isram_end", "10000190 T __rp1_resident_isram_end")
        nm += "10000180 0000000a t __Thumbv7ABSLongThunk_resident_helper\n"
        body = lambda low, high, last="bx\tip": dis(
            (0x10000010, "bl\t10000180 <__Thumbv7ABSLongThunk_resident_helper>"),
            (0x10000180, f"movw\tip, #{low}"), (0x10000184, f"movt\tip, #{high}"), (0x10000188, last))
        # To resident text: followed into the helper, whose own calls are checked.
        self.assertEqual(self.check(body(0x1001, 0x2000), nm=nm), [])
        _, _, reached = sc.check(nm, whole(body(0x1001, 0x2000), nm), SECTIONS, GOOD_TABLE)
        self.assertEqual(reached, 4)
        errors = self.check(body(0x1001, 0x2000) + "\n" + dis((0x20001004, "blx\tr0")), nm=nm)
        self.assertTrue(any("0x20001004: indirect branch" in e for e in errors), errors)
        # Into the middle of a function, or to an even address.
        errors = self.check(body(0x1005, 0x2000), nm=nm)
        self.assertTrue(any("jumps to 0x20001004, inside resident_helper" in e for e in errors), errors)
        errors = self.check(body(0x1000, 0x2000), nm=nm)
        self.assertTrue(any("is not a movw/movt/bx ip thunk" in e for e in errors), errors)
        # Out of the resident part, or not the three instructions of a thunk.
        errors = self.check(body(0x2001, 0x2000), nm=nm)
        self.assertTrue(any("leaves the resident part for 0x20002000" in e for e in errors), errors)
        errors = self.check(body(0x1001, 0x2000, "bx\tr3"), nm=nm)
        self.assertTrue(any("is not a movw/movt/bx ip thunk" in e for e in errors), errors)

    def test_data_outside_the_resident_statics_fails(self):
        for low, high, place in ((0x5000, 0x2000, ".rodata"), (0x6080, 0x2000, ".shared")):
            text = dis((0x10000010, f"movw\tr4, #{low}"), (0x10000014, "ldr\tr0, [r1]"),
                       (0x10000018, f"movt\tr4, #{high}"))
            errors = self.check(text)
            self.assertTrue(any(f"in {place}, not a resident static" in e for e in errors), (place, errors))
        # A literal word, after the end of the code.
        word = lambda value: dis((0x10000040, "bx\tlr"), (0x10000044, f".word\t{value:#x}"))
        self.assertFalse(any("addresses" in e for e in self.check(word(0x20006040), fill=False)))
        errors = self.check(word(0x20005000), fill=False)
        self.assertIn("0x10000044: addresses 0x20005000 in .rodata, not a resident static", errors)

    def test_memory_in_no_section_fails(self):
        for address, ok in ((0x10003000, False), (0x2000a000, False), (0x2000bffc, False),
                            (0x0ffffffe, True), (0x10004000, True), (0x20010000, True)):
            text = dis((0x10000010, f"movw\tr4, #{address & 0xffff}"), (0x10000014, f"movt\tr4, #{address >> 16}"))
            want = [] if ok else [f"0x10000014: addresses {address:#x} in no section, not a resident static"]
            self.assertEqual(self.check(text), want)

    def test_an_access_at_an_offset_stays_in_the_resident_statics(self):
        # WORDS is 0x20006040..0x20006080, OUTPUTS ends at 0x20006038, app::OTHER follows WORDS.
        words = ["movw\tr0, #24640", "movt\tr0, #8192"]
        literal = {0x40: ".word\t0x20006040"}
        handler = ["mov.w\tr0, #268435456"]
        for body, bad, *more in (
            (words + ["ldr\tr1, [r0, #60]"], None),
            (words + ["ldr\tr1, [r0, #64]"], 0x20006080),
            (words + ["ldr\tr1, [r0, #61]"], 0x20006080),
            (words + ["strb.w\tr1, [r0, #63]"], None),
            (words + ["strh.w\tr1, [r0, #63]"], 0x20006080),
            (words + ["ldrd\tr2, r3, [r0, #56]"], None),
            (words + ["strd\tr2, r3, [r0, #60]"], 0x20006080),
            (words + ["ldr.w\tr1, [r0, #-4]"], 0x2000603C),
            (words + ["ldr.w\tr1, [r0, #-32]"], None),
            (["movw\tr0, #24648", "movt\tr0, #8192", "ldmdb\tr0, {r1, r2}"], None),
            (["movw\tr0, #24608", "movt\tr0, #8192", "ldmdb\tr0, {r1, r2}"], 0x2000601C),
            (words + ["stmia\tr0!, {r1, r2}", "ldr\tr1, [r0, #64]"], None),
            (handler + ["str.w\tr1, [r0, #352]"], 0x10000160),
            (["movw\tr0, #49152", "movt\tr0, #8192", "ldr.w\tr1, [r0, #4092]"], None),
            # In no section: the end of .isram, and below the link page.
            (handler + ["str.w\tr1, [r0, #512]"], 0x10000200),
            (["movw\tr0, #49152", "movt\tr0, #8192", "ldr.w\tr1, [r0, #-4]"], 0x2000BFFC),
            # From 0x0ffff800, below the image, into it.
            (["movw\tr0, #63488", "movt\tr0, #4095", "ldr.w\tr1, [r0, #2396]"], None),
            (["movw\tr0, #63488", "movt\tr0, #4095", "ldr.w\tr1, [r0, #2448]"], 0x10000190),
            # The address stays through reads, a conditional write, and in a register a call keeps.
            (words + ["cmp\tr0, #0", "movne\tr0, #0", "ldr\tr1, [r0, #64]"], 0x20006080),
            (words + ["ldr\tr0, [r0, #0]", "ldr\tr1, [r0, #64]"], None),
            (words + ["bl\t10000140 <count_access>", "ldr\tr1, [r0, #64]"], None),
            (["movw\tr4, #24640", "movt\tr4, #8192", "bl\t10000140 <count_access>", "ldr\tr1, [r4, #64]"],
             0x20006080),
            # Along a taken branch, over a write on the other way.
            (words + ["cbz\tr1, 10000014 <x>", "movs\tr0, #0", "nop", "ldr\tr1, [r0, #64]"], 0x20006080),
            # From a literal, and not through an index register.
            (["ldr\tr0, [pc, #60]", "ldr\tr1, [r0, #64]"], 0x20006080, literal),
            (words + ["ldr\tr1, [r2, r0]"], None),
        ):
            lines = {4 * n: insn for n, insn in enumerate(body)} | (more[0] if more else {})
            lines.setdefault(4 * len(body), "bx\tlr")
            errors = self.check(dis(*((0x10000000 + at, insn) for at, insn in sorted(lines.items()))), fill=False)
            errors = [e for e in errors if "addresses" in e]
            if bad is None:
                self.assertEqual(errors, [], body)
            else:
                self.assertTrue(len(errors) == 1 and f"addresses {bad:#x} in " in errors[0], (body, errors))

    def test_resident_statics_the_link_page_and_registers_pass(self):
        lines = []
        for n, address in enumerate((0x20006040, 0x20006000, 0x10002008, 0x2000c050, 0x400d0064, 0xe000e018)):
            lines += [(0x10000010 + 8 * n, f"movw\tr{n}, #{address & 0xffff}"),
                      (0x10000014 + 8 * n, f"movt\tr{n}, #{address >> 16}")]
        self.assertEqual(self.check(dis(*lines)), [])

    def test_the_table_points_into_its_named_rows(self):
        self.assertEqual(self.check(""), [])
        errors = self.check("", read=table_words(0x56050d00, 0x2000500d, 1))
        self.assertTrue(any("not into OUTPUTS" in e for e in errors), errors)
        errors = self.check("", nm=NM.replace("app::rp1::safety::OUTPUTS", "app::anon"))
        self.assertTrue(any("expected one rp1::safety::OUTPUTS" in e for e in errors), errors)
        errors = self.check("", nm=NM.replace("20006000 0000001c d app::rp1::safety::TABLE", "20005000 0000001c r app::rp1::safety::TABLE"))
        self.assertTrue(any("TABLE at 0x20005000 is not in .shared" in e for e in errors), errors)

        errors = self.check("", read=table_words(0x56050d00, 0, 1))
        self.assertIn("no word of TABLE points into OUTPUTS", errors)
        for old, new, want in (
            ("20006020 00000018 d app::", "20006020 00000018 d other::", "not two statics of one module"),
            ("20006020 00000018", "200060fc 00000018", "OUTPUTS at 0x200060fc is not in .shared"),
        ):
            errors = self.check("", nm=NM.replace(old, new))
            self.assertTrue(any(want in e for e in errors), errors)
        # An absolute symbol is in no section.
        errors = self.check("", nm=NM.replace("20006020 00000018 d", "20006020 00000018 A"))
        self.assertTrue(any("expected one rp1::safety::OUTPUTS" in e for e in errors), errors)
        # A second static with a trusted name, outside its section.
        nm = NM.replace("20005000 00000004 r app::CONST", "20005000 00000004 r rp1_hal::safety::io::WORDS")
        errors = self.check(dis((0x10000000, "mov.w\tr0, #536891392")), nm=nm)
        self.assertIn("0x10000000: addresses 0x20005000 in .rodata, not a resident static", errors)

    def test_a_handler_outside_the_resident_isram_fails(self):
        errors = self.check("", nm=NM.replace("10000100 00000040 T __rp1_p1_SysTick", "20002000 00000040 T __rp1_p1_SysTick"))
        self.assertTrue(any("__rp1_p1_SysTick at 0x20002000 is not in the resident ISRAM" in e for e in errors))

    def test_missing_pieces_are_named(self):
        errors, _, _ = sc.check("", "", SECTIONS)
        self.assertIn("__rp1_p0_SysTick is missing", errors)
        self.assertNotIn("__rp1_safety_end is missing", errors)
        self.assertTrue(any("TABLE" in e for e in errors))

    def test_the_lab_places_its_force_measurements(self):
        nm = NM + ("10000180 00000010 t app::force_in_isram\n20002010 00000010 t app::force_in_shared_sram\n"
                   "10000190 00000010 t app::owner::time_force\n100001a0 00000010 t safe_outputs::probe::stamp_pair_cost\n")
        self.assertEqual(self.check("", nm=nm, lab=True), [])
        swapped = nm.replace("10000180 00000010 t app::force_in_isram", "20002020 00000010 t app::force_in_isram")
        errors = self.check("", nm=swapped, lab=True)
        self.assertIn("lab: force_in_isram is not one function in .isram", errors)

    def test_objdump_without_raw_bytes_is_read(self):
        text = sc.raw_insn("10000010:\tbl\t20002000 <out>")
        self.assertEqual(list(sc.instructions(text)), [(0x10000010, "bl", "20002000 <out>")])


def firmware_formats():
    """{kind: format string} of every SAFE_ line the firmware prints (from its source)."""
    formats = {}
    for source in (LAB / "src").glob("*.rs"):
        for fmt in re.findall(r'"(SAFE_[A-Z0-9_]+[^"]*)\\n"', source.read_text()):
            kind = fmt.split()[0][len("SAFE_"):]
            formats.setdefault(kind, fmt)
    return formats


FORMATS = firmware_formats()
# A boot that passes: M = 2 µs, M' = 3 µs, W = 1 µs (200 cycles), W_r = 0.5 µs (100 cycles).
M2 = dict(window="normal", req=2, counter="systick_cvr", wr_stamp_min=12, wr_stamp_max=19, w_stamp_min=12,
          w_stamp_max=19, window_id=1, m_window=1, monitor_ticks=4000, monitor_missed=0, m_max_us=2,
          m_early_us=0, b_window=1, backstop_ticks=4000, backstop_missed=0, m_prime_max_us=3, m_prime_early_us=1,
          r_window=1, releases=41, wr_min=80, wr_max=100, forced_m2=0, m2_max=0, forced_m4=0, m4_max=0,
          m4_enable_max=0, w_sram_n=1000, w_sram_min=150,
          w_sram_max=200, w_isram_n=1000, w_isram_min=100, w_isram_max=120)
GOOD = {
    "START": dict(clk_hz=200000000, s_us=5000, p_us=20000, en_run_access=5),
    "CLOCK": dict(before_ticks=6, before_n=4, before_min_us=19999, before_max_us=20001, before_en_high=0,
                  before_offered=0, after_ticks=12, after_n=10, after_min_us=4999, after_max_us=5001),
    "PRE": dict(samples=90000, en_high=0, out_high=0, state=1, arm=1),
    "ARM": dict(req=1, armed="true", arm=1, to_armed_us=10000, samples=60000, en_low=0, out_with_en=30000,
                trip_at=1000, blocked="true", fell=1002, reason=3, code=0x5A),
    "M2": M2,
    "M2_FAULT": {**M2, "window": "fault", "req": 0, "window_id": 2, "m_window": 2, "b_window": 2, "r_window": 2,
                 "monitor_missed": 80, "m_max_us": 200000, "forced_m2": 6, "m2_max": 150, "forced_m4": 12,
                 "m4_max": 260, "m4_enable_max": 250},
    "OLD_DUTY": dict(first=2, present_samples=2000, present_en_high=2000, present_out=1800, present_gap_us=20,
                     blocked="true", second=3, rose=1, samples=2000, out_with_en=0, gap_us=40, rise_at=5000),
    "OWNER_STALL": dict(arm=4, done=1, began=1000, ended=201000, fell=30000, en_high_now=0, state=5, state_arm=4,
                        reason=4),
    "MONITOR_STALL": dict(arm=5, began=1000, ended=201000, fell=29000, state_at_resume=5, next_state=5, next_arm=5),
    # The timing of a collision row is collide_values'.
    "COLLIDE": dict(arm=6, asked_at=1000, samples=3000, max_gap_us=8, high_samples=10, release_ran=1, forced_m2=0,
                    forced_m4=0, state=5, arm_after=6),
    # The capture's gap limit: a 5 µs turn + a 3 µs backstop tick + W (1 µs) + 2 µs = 11 µs.
    "SCHEDULE": dict(m_latency_max_cycles=400, m_span_max_cycles=900, m_anchor_over_us=1, m_anchor_under_us=0,
                     b_latency_max_cycles=600, b_span_max_cycles=600, b_anchor_over_us=0, b_anchor_under_us=1),
    "LOOP": dict(n=1000, min_cycles=400, max_cycles=1000),
    "GAPS": dict(le1=10, le3=2000, le7=900, le15=20, le31=0, le63=0, le127=0, le255=0, more=0, max_us=9),
    "UNACKED": dict(arm=7, over_at=1500, fell=6000, en_high_now=0, began=1000, ended=21000, state=5,
                    state_arm=7, reason=3),
    "LINUX_WAIT": {},
    "LINUX_READY": dict(waited_us=60_000_000, ready=1, word=0x55584E4C),
    "SCMI_HOLD_BEGIN": dict(stall_us=200_000),
    "SCMI_HOLD_END": {},
    "END": {},
}


# Releases 10,000..10,004 µs after the ask (median 10,002), windows of 20 µs; the sweep runs
# from -5 µs (one loop turn, SAFE_LOOP's 1,000 cycles) to 20 µs (the reach) around it. The
# first ten swept trips hit at m4.
SEED = 0x0000_9a37
RELEASE_AFTER_ASK = (10_000, 10_004, 10_001, 10_003, 10_002)
REACH_US = 20
M4_HITS = 10


def sweep_of(turn_us):
    """The sweep a boot's calibration rows and loop turn give."""
    return verify.Sweep([{"asked_at": "1000", "trip_at": str(1000 + verify.AIM_DELAY_US), "release_ran": "1",
                          "release_entry": str(1000 + after), "release_end": str(1000 + after + REACH_US)}
                         for after in RELEASE_AFTER_ASK], turn_us, SEED)


SWEEP = sweep_of(5)


def collide_values(n, sweep=SWEEP):
    """A collision row that passes: calibration rows trip after their release, swept rows at
    the sweep's delays."""
    v = dict(GOOD["COLLIDE"], n=n)
    asked = v["asked_at"]
    if n < verify.AIMS:
        entry = asked + RELEASE_AFTER_ASK[n]
        v.update(delay_us=verify.AIM_DELAY_US, aim_us=0, lo_us=0, hi_us=0, seed=0, offset_us=0)
    else:
        i = n - verify.AIMS
        entry = asked + sweep.aim
        v.update(delay_us=sweep.delay(i), aim_us=sweep.aim, lo_us=sweep.lo, hi_us=sweep.hi, seed=SEED,
                 offset_us=sweep.offset(i), forced_m4=int(i < M4_HITS))
    trip = asked + v["delay_us"]
    v.update(trip_at=trip, before_trip_at=trip - 5, observed_from=asked - 10, observed_until=trip + 30_010,
             last_high_at=trip + 19,
             release_entry=entry, release_end=entry + REACH_US)
    return v


def render(kind, values):
    """The firmware's line for `kind` with `values` in place of its arguments."""
    fmt = FORMATS[kind]
    line = re.sub(r"([a-z_0-9]+)=\{[A-Za-z_0-9]*\}", lambda m: f"{m.group(1)}={values[m.group(1)]}", fmt)
    return re.sub(r"\{\}", lambda m: str(values[re.search(r"([a-z_0-9]+)=$", line[: m.start()]).group(1)]), line)


# The release stores EN's RUN word at this access (latches 2, the output's store and readback).
EN_RUN_AT = 5


def release_stop(access, rep, **over):
    v = dict(access=access, rep=rep, settled="true", stopped_at=access, en_run=0, began=1000, ended=201000,
             en_rose="false", rose=0, fell=0, en_high_now=0, state=5, arm=7, forced_m2=int(access == 1),
             forced_m4=int(2 <= access <= EN_RUN_AT + 3))
    if access > verify.RELEASE_ACCESSES:
        v.update(stopped_at=0, state=3, en_high_now=1, en_rose="true", rose=500, fell=0)
    elif access >= EN_RUN_AT:
        # As on HW 2026-12-04: the rise is stamped at the stall's start, the backstop ends it.
        v.update(en_run=1, en_rose="true", rose=1000, fell=22965)
    v.update(over)
    return render("RELEASE_STOP", v)


def boot_lines(image="full", changes=None, **named):
    """[(kind, key, line)] of a boot that passes, with `changes[kind]` applied to every row of
    a kind (or `changes[(kind, key)]` to one)."""
    changes = {**(changes or {}), **named}
    out, req = [], [10]
    turn = {**GOOD["LOOP"], **changes.get("LOOP", {}), **changes.get(("LOOP", None), {})}["max_cycles"]
    sweep = sweep_of(-(-turn // verify.CYCLES_PER_US))

    def values(kind, key, base):
        v = {**base, **changes.get(kind, {}), **changes.get((kind, key), {})}
        for field in ("req", "present_req", "capture_req"):
            if field in FORMATS[kind] and field not in changes.get((kind, key), {}) and v.get(field, 1) != 0:
                req[0] += 1
                v[field] = req[0]
        return v

    for kind, key in verify.expected_rows(image):
        if kind == "M2":
            base = GOOD["M2" if key == "normal" else "M2_FAULT"]
            line = render(kind, values(kind, key, base))
        elif kind in ("SCHEDULE", "GAPS"):
            text_field = "window" if kind == "SCHEDULE" else "capture"
            line = render(kind, values(kind, key, {**GOOD[kind], text_field: key}))
        elif kind == "RELEASE_STOP":
            line = release_stop(*key, **changes.get(kind, {}), **changes.get((kind, key), {}))
        elif kind in ("END_BEGIN", "END_RESULT"):
            name, core, state = verify.TERMINAL[image]
            base = {"kind": name, "arm": 2} if kind == "END_BEGIN" else dict(
                kind=name, ended_core=core, core_state=verify.CORE_STATE[state], began=1000, fell=1004,
                en_high_now=0, state=5)
            line = render(kind, values(kind, key, base))
        else:
            base = dict(GOOD[kind])
            if kind == "COLLIDE":
                base = collide_values(key, sweep)
            elif key is not None:
                base["rep"] = key
            line = render(kind, values(kind, key, base))
        out.append((kind, key, line))
    return out


def boot(image="full", changes=None, **named):
    return "noise from the platform\n" + "\n".join(line for _, _, line in boot_lines(image, changes, **named)) + "\n"


EARLY_SOURCE = LAB.parent / "safe-outputs-early" / "src" / "main.rs"
# As on HW 2026-12-04: Off until the monitor's first tick, Blocked(None) after it; Armed 3 ticks
# after start.
EARLY_GOOD = dict(clk_hz=200000000, before_us=200000, turns=13000, offered=0, active=0, off=1900, off_after=0,
                  off_us=29000, other=0, blocked_at_end=1, driven=0, en_high=0, armed_after=1, to_armed_us=14400,
                  blocked_after_trip=1, trip_us=5000, en_low=1, state=5)


def early_line(**over):
    fmt = re.search(r'"(SAFE_EARLY [^"]*)\\n"', EARLY_SOURCE.read_text()).group(1)
    values = {**EARLY_GOOD, **over}
    line = re.sub(r"([a-z_0-9]+)=\{[A-Za-z_0-9]*\}", lambda m: f"{m.group(1)}={values[m.group(1)]}", fmt)
    return re.sub(r"\{\}", lambda m: str(values[re.search(r"([a-z_0-9]+)=$", line[: m.start()]).group(1)]), line)


class Early(unittest.TestCase):
    def test_the_firmware_line_has_the_verifiers_fields(self):
        fmt = re.search(r'"(SAFE_EARLY [^"]*)\\n"', EARLY_SOURCE.read_text()).group(1)
        self.assertEqual(re.findall(r" ([a-z_0-9]+)=", fmt), verify.EARLY_FIELDS)

    def test_an_owner_refused_before_prepare_and_armed_after_passes(self):
        lines, result = verify.verify("boot noise\n" + early_line() + "\n", "early")
        self.assertEqual(result, "PASS", lines)
        self.assertIn("SAFE_VERIFY unproven=none", lines)

    def test_anything_offered_or_driven_before_prepare_fails(self):
        for name in ("offered", "active", "other", "off_after", "driven", "en_high"):
            lines, result = verify.verify(early_line(**{name: 1}), "early")
            self.assertEqual(result, "FAIL", name)
            self.assertIn(f"before prepare: {name}=1", "\n".join(lines))
        # A monitor that never ticked leaves Off to the end.
        lines, result = verify.verify(early_line(off=13000, off_us=199990, blocked_at_end=0), "early")
        self.assertEqual(result, "FAIL")
        self.assertIn("the monitor never blocked", "\n".join(lines))
        # Without an arm after prepare the refusal could be anything's.
        self.assertEqual(verify.verify(early_line(armed_after=0), "early")[1], "FAIL")
        self.assertEqual(verify.verify(early_line(en_low=0), "early")[1], "FAIL")
        self.assertEqual(verify.verify(early_line(before_us=100000), "early")[1], "FAIL")
        self.assertEqual(verify.verify(early_line() + "\n" + early_line(), "early")[1], "FAIL")
        self.assertEqual(verify.verify(early_line().replace(" en_low=1", ""), "early")[1], "FAIL")


# TIMER fields of the rows the ESP32's record is checked against.
STAMPS = {"RELEASE_STOP": ("began", "ended", "rose", "fell"),
          "COLLIDE": ("asked_at", "trip_at", "before_trip_at", "observed_from", "observed_until", "last_high_at",
                      "release_entry", "release_end")}


def spread_boot():
    """A good boot whose RELEASE_STOP and COLLIDE rows are 2 s apart on TIMER."""
    out = []
    for i, (kind, _, line) in enumerate(boot_lines()):
        if kind in STAMPS:
            line = re.sub(rf"\b({'|'.join(STAMPS[kind])})=(\d+)",
                          lambda m: f"{m.group(1)}={(int(m.group(2)) + 2_000_000 * i) % (1 << 32) if int(m.group(2)) else 0}", line)
        out.append(line)
    return "\n".join(out) + "\n"


def predicted_pulses(text, m4_ns=1_000, late_ns=0):
    """[(rise µs on TIMER, width ns)] of the EN pulses a boot's rows predict (pulse_events): a
    collision's release pulse ends at its trip, `late_ns` after it if given."""
    rows = [(k, f) for k, f in verify.parse(text) if k in STAMPS]
    pulses = []
    for at, kind, f in verify.pulse_events(rows):
        if kind == "anchor" and "rose" in f:
            pulses.append((at, (int(f["fell"]) - at) * 1000))
        elif kind == "m4":
            pulses.append((at + 1, m4_ns))
        elif kind in ("anchor", "release") and int(f["trip_at"]) > at + 5:
            # GOOD's swept rows that trip before their release force nowhere: no pulse.
            pulses.append((at + 5, (int(f["trip_at"]) - at - 5) * 1000 + (late_ns if kind == "release" else 0)))
    return pulses


def esp_record(text, m4_ns=1_000, extra=(), drop=None, ppm=20, late_ns=0):
    """The ESP32's record of a boot's predicted EN pulses: the ESP32 clock runs `ppm` fast and
    starts 7 s before the first pulse; its capture counter wraps."""
    pulses = predicted_pulses(text, m4_ns, late_ns) + list(extra)
    base = min(at for at, _ in pulses)
    edges = []
    for at, width in sorted(pulses):
        rise = ((at - base) * 1000 + 7e9) * (1 + ppm * 1e-6)
        for ns, high in ((rise, 1), (rise + width, 0)):
            tick = round(ns / verify.ESP_TICK_NS)
            edges.append(f"edge {tick % (1 << 32)} 34 {high} {(round(ns / 1000) + 4_000_000_000) % (1 << 32)}")
    if drop is not None:
        del edges[drop]
    n, counted = len(edges), len(edges) + (drop is not None)
    return (f"obs nonce=7 active=0 expired=0 count={n} dropped=0 saturated=0 pcnt={counted},{counted},0\nOK\n"
            + "\n".join(edges) + "\n")


class Pulses(unittest.TestCase):
    def setUp(self):
        self.text = spread_boot()

    def judge(self, record, text=None):
        lines, result = verify.verify(text or self.text, "full", record)
        return "\n".join(lines), result

    def test_m4_pulses_within_wr_plus_w_prove_the_bound(self):
        self.assertEqual(verify.verify(self.text)[1], "PASS")
        report, result = self.judge(esp_record(self.text))
        self.assertEqual(result, "PASS", report)
        # GOOD: 10 swept m4 hits and six RELEASE_STOP stops at accesses 2..4... 2..8 force at m4.
        self.assertRegex(report, r"esp32 pulses=\d+ events=\d+ matched=\d+ m4_seen=(\d+) m4_unseen=0")
        self.assertIn("bound=m4_pulse exercised=", report)
        self.assertNotIn("m4_pulse exercised=0", report)
        # Every stop before EN's RUN store (accesses 2..4) and every swept m4 hit.
        self.assertIn(f"bound=release_stop_m4 exercised={3 * verify.STOP_REPEATS} min=5 ok", report)
        self.assertIn(f"bound=collide_m4 exercised={M4_HITS} min=5 ok", report)
        self.assertIn("SAFE_VERIFY unproven=none", report)

    def test_a_wide_m4_pulse_fails(self):
        # W_r + W = 300 cycles = 1,500 ns, plus 25 ns for the ESP32's edges.
        self.assertEqual(self.judge(esp_record(self.text, m4_ns=1_520))[1], "PASS")
        report, result = self.judge(esp_record(self.text, m4_ns=1_600))
        self.assertEqual(result, "FAIL")
        self.assertIn("m4 pulse 1600 ns > W_r + W 1525 ns", report)

    def test_a_collision_s_en_must_fall_within_wr_plus_w_plus_slack_of_its_trip(self):
        report, _ = self.judge(esp_record(self.text))
        self.assertRegex(report, r"collide_high_at_trip=[1-9]")
        self.assertNotIn("collide_pulse exercised=0", report)
        # The release pulse rises 5 µs into a 20 µs window: its fall is at most 15 µs + late
        # after the trip; the limit is W_r + W + SLACK = 51.5 µs (+ 25 ns).
        self.assertEqual(self.judge(esp_record(self.text, late_ns=36_000))[1], "PASS")
        report, result = self.judge(esp_record(self.text, late_ns=37_000))
        self.assertEqual(result, "FAIL")
        self.assertIn("EN fell up to 52000 ns after the trip > W_r + W + SLACK", report)

    def test_a_collision_s_pulse_that_ends_before_its_trip_fails(self):
        rows = [(k, f) for k, f in verify.parse(self.text) if k in STAMPS]
        m4 = next(f for _, kind, f in verify.pulse_events(rows) if kind == "m4" and "trip_at" in f)
        # The window ends 30 µs before the trip: a 1 µs pulse rising in it cannot reach the trip.
        end = int(m4["trip_at"]) - 30
        early = re.sub(rf"(SAFE_COLLIDE n={m4['n']} .*?release_entry=)\d+ release_end=\d+",
                       lambda m: f"{m.group(1)}{end - REACH_US} release_end={end}", self.text)
        report, result = self.judge(esp_record(self.text), early)
        self.assertEqual(result, "FAIL", report)
        self.assertRegex(report, r"EN fell \d+ ns before the trip at collide n=" + m4["n"])

    def test_a_pulse_where_the_window_forced_before_en_or_no_row_explains_fails(self):
        rows = [(k, f) for k, f in verify.parse(self.text) if k in STAMPS]
        none = [at for at, kind, _ in verify.pulse_events(rows) if kind == "none"]
        self.assertTrue(none)
        report, result = self.judge(esp_record(self.text, extra=[(none[0] + 1, 800)]))
        self.assertEqual(result, "FAIL")
        self.assertIn("forced before EN's RUN store", report)
        report, result = self.judge(esp_record(self.text, extra=[(none[0] + 700_000, 800)]))
        self.assertEqual(result, "FAIL")
        self.assertIn("EN pulse of 800 ns that no row explains", report)

    def test_an_incomplete_record_leaves_the_bound_unproven(self):
        for record, why in ((esp_record(self.text, drop=3), "a latch was lost"),
                            (esp_record(self.text).replace("dropped=0", "dropped=2"), "dropped=2"),
                            ("OK\n", "0 obs status lines")):
            report, result = self.judge(record)
            self.assertEqual(result, "PASS", why)
            self.assertRegex(report, f"esp32 unusable: .*{why}")
            self.assertIn("m4_pulse exercised=0 min=5 UNPROVEN", report)
        # No record at all: the same.
        self.assertIn("m4_pulse exercised=0 min=5 UNPROVEN", "\n".join(verify.verify(self.text)[0]))


class Verify(unittest.TestCase):
    def result(self, text, image="full"):
        return verify.verify(text, image)[1]

    def test_every_firmware_line_has_a_format(self):
        for kind in ["START", "CLOCK", "PRE", "ARM", "M2", "SCHEDULE", "LOOP", "LINUX_WAIT", "LINUX_READY", "OLD_DUTY",
                     "GAPS", "OWNER_STALL", "SCMI_HOLD_BEGIN", "MONITOR_STALL", "RELEASE_STOP", "SCMI_HOLD_END",
                     "COLLIDE", "UNACKED", "END", "END_BEGIN", "END_RESULT"]:
            self.assertIn(kind, FORMATS)

    def test_the_verifiers_fields_are_the_firmwares(self):
        self.assertEqual(set(verify.FIELDS), set(FORMATS))
        for kind, fmt in FORMATS.items():
            self.assertEqual(verify.FIELDS[kind], tuple(re.findall(r" ([a-z_0-9]+)=", fmt)), kind)

    def test_a_good_boot_passes(self):
        lines, result = verify.verify(boot())
        self.assertEqual(result, "PASS", "\n".join(lines))
        self.assertEqual(lines[-1], "result=PASS")

    def test_the_clock_row_shows_4s_before_prepare_and_s_after(self):
        for change, why in [({"before_max_us": 20003}, "before prepare: intervals"),
                            ({"before_min_us": 4999, "before_max_us": 5001}, "before prepare: intervals"),
                            ({"after_min_us": 19999, "after_max_us": 20001}, "after prepare: intervals"),
                            ({"before_n": 2}, "before prepare: fewer than 3"),
                            ({"after_n": 8}, "after prepare: fewer than 9"),
                            ({"before_en_high": 1}, "EN high before prepare"),
                            ({"before_offered": 1}, "an arm offered before prepare")]:
            lines, result = verify.verify(boot(CLOCK=change))
            self.assertEqual(result, "FAIL", change)
            self.assertIn(why, "\n".join(lines), change)

    def test_the_normal_window_needs_forty_unforced_releases(self):
        lines, result = verify.verify(boot(M2=dict(releases=39)))
        self.assertEqual(result, "FAIL")
        self.assertIn("fewer than 40 unforced releases", "\n".join(lines))

    def test_an_m4_window_holds_en_no_longer_than_wr_plus_w(self):
        # W_r + W = 100 + 200 cycles in GOOD; no SLACK on top.
        self.assertEqual(self.result(boot(changes={("M2", "fault"): {"m4_enable_max": 300}})), "PASS")
        lines, result = verify.verify(boot(changes={("M2", "fault"): {"m4_enable_max": 301}}))
        self.assertEqual(result, "FAIL")
        self.assertIn("EN's SAFE store 301 cycles > W_r + W 300", "\n".join(lines))

    def test_bounds_with_too_few_exercising_rows_are_unproven_not_failed(self):
        lines, result = verify.verify(boot())
        report = "\n".join(lines)
        self.assertEqual(result, "PASS")
        # GOOD's collisions all saw EN high at their last sample before the trip.
        self.assertIn(f"bound=collide exercised={verify.AIMS + verify.SWEPT} min=5 ok", report)
        self.assertIn("bound=m4_window exercised=12 min=5 ok", report)
        # Without the ESP32's record its four bounds stay unproven.
        self.assertIn("SAFE_VERIFY unproven=m4_pulse,release_stop_m4,collide_m4,collide_pulse\n", report + "\n")
        # Captures that never saw EN high exercise nothing.
        unseen = boot(COLLIDE=dict(high_samples=0))
        lines, result = verify.verify(unseen)
        self.assertEqual(result, "PASS")
        self.assertIn("bound=collide exercised=0 min=5 UNPROVEN", "\n".join(lines))
        # EN high at an earlier sample but low at the last one before the trip: not exercised.
        trip = collide_values(7)["trip_at"]
        fell_before = boot(changes={("COLLIDE", 7): {"last_high_at": trip - 15}})
        self.assertIn(f"bound=collide exercised={verify.AIMS + verify.SWEPT - 1} ",
                      "\n".join(verify.verify(fell_before)[0]))
        # proc1's samples seeing an m4 stop's EN rise no longer count: only the ESP32 sees each.
        m4 = boot()
        for rep in range(verify.STOP_REPEATS):
            for access in (2, 3):
                m4 = m4.replace(release_stop(access, rep), release_stop(access, rep, en_rose="true", rose=201001, fell=201040))
        self.assertIn("bound=release_stop_m4 exercised=0 min=5 UNPROVEN", "\n".join(verify.verify(m4)[0]))

    def test_the_last_sample_before_a_trip_lies_in_the_capture_before_the_trip(self):
        trip = collide_values(7)["trip_at"]
        for stamp in (trip + 1, collide_values(7)["observed_from"] - 1):
            lines, result = verify.verify(boot(changes={("COLLIDE", 7): {"before_trip_at": stamp}}))
            self.assertEqual(result, "FAIL", stamp)
            self.assertIn("the last sample before the trip outside the capture", "\n".join(lines))

    def test_each_broken_row_fails(self):
        for change, row in [
            ({"PRE": {"en_high": 1}}, "PRE"),
            ({"ARM": {"fell": 1052}}, "ARM"),
            ({"ARM": {"code": 1}}, "ARM"),
            ({"OLD_DUTY": {"out_with_en": 1}}, "OLD_DUTY"),
            ({"OLD_DUTY": {"present_out": 0}}, "OLD_DUTY"),
            ({"OWNER_STALL": {"fell": 31056}}, "OWNER_STALL"),
            ({"OWNER_STALL": {"reason": 3}}, "OWNER_STALL"),
            ({"OWNER_STALL": {"ended": 101000}}, "OWNER_STALL"),
            ({"MONITOR_STALL": {"next_state": 3}}, "MONITOR_STALL"),
            ({"MONITOR_STALL": {"fell": 31100}}, "MONITOR_STALL"),
            ({"RELEASE_STOP": {"state": 3}}, "RELEASE_STOP"),
            ({("COLLIDE", 7): {"last_high_at": collide_values(7)["trip_at"] + 52}}, "COLLIDE"),
            ({("COLLIDE", 7): {"trip_at": 1000}}, "COLLIDE"),
            ({"UNACKED": {"fell": 6600}}, "UNACKED"),
            ({"UNACKED": {"over_at": 300000}}, "UNACKED"),
            ({"UNACKED": {"reason": 4}}, "UNACKED"),
        ]:
            lines, result = verify.verify(boot(changes=change))
            self.assertEqual(result, "FAIL", change)
            self.assertIn(f"SAFE_VERIFY row={row} ", "\n".join(l for l in lines if "pass=0" in l), change)

    def test_the_rows_that_stop_proc0_wait_for_linux_and_unacked_stays_below_the_scmi_timeout(self):
        self.assertEqual(verify.LINUX_READY_MAGIC, 0x55584E4C)
        for change in ({"LINUX_READY": {"ready": 0}}, {"LINUX_READY": {"word": 0}},
                       {"SCMI_HOLD_BEGIN": {"stall_us": 20_000}},
                       {"UNACKED": {"ended": 20_999}}, {"UNACKED": {"ended": 31_000}}):
            self.assertEqual(self.result(boot(changes=change)), "FAIL", change)
        for image in ("full", "owner-panic", "monitor-fault"):
            rows = verify.expected_rows(image)
            ready = rows.index(("LINUX_READY", None))
            self.assertEqual(rows[ready - 1:ready + 2][:2], [("LINUX_WAIT", None), ("LINUX_READY", None)])
            # Nothing that stops proc0 or ends a core comes before Linux is ready.
            self.assertFalse({k for k, _ in rows[:ready]} & {"MONITOR_STALL", "RELEASE_STOP", "UNACKED", "END_BEGIN"})
        rows = [k for k, _ in verify.expected_rows("full")]
        hold = rows[rows.index("SCMI_HOLD_BEGIN"):rows.index("SCMI_HOLD_END")]
        self.assertEqual(set(hold) - {"SCMI_HOLD_BEGIN"}, {"MONITOR_STALL", "RELEASE_STOP"})
        self.assertEqual({k for k in rows if k in ("MONITOR_STALL", "RELEASE_STOP")} - set(hold), set())

    def test_negative_intervals_fail(self):
        # EN fell before the stimulus began (a fall of an earlier row): never within the bound.
        for change in ({"OWNER_STALL": {"fell": 900}}, {"MONITOR_STALL": {"fell": 900}},
                       {"UNACKED": {"fell": 1400}}, {"ARM": {"fell": 999}}):
            lines, result = verify.verify(boot(**change))
            self.assertEqual(result, "FAIL", change)
            self.assertIn("negative interval", "\n".join(lines), change)

    def test_the_bounds_use_this_boots_normal_window(self):
        # 20 + 10 ms + 2 × 2 µs + 1 µs + 50 µs = 30,055 µs after `began` = 1000.
        self.assertEqual(self.result(boot(OWNER_STALL={"fell": 31055})), "PASS")
        self.assertEqual(self.result(boot(OWNER_STALL={"fell": 31056})), "FAIL")
        # S + M' + W + slack = 5,054 µs after the overwrite at 1500.
        self.assertEqual(self.result(boot(UNACKED={"fell": 6554})), "PASS")
        self.assertEqual(self.result(boot(UNACKED={"fell": 6555})), "FAIL")
        # The fault window's huge delays are reported, not used.
        self.assertIn("m_us=2 ", verify.verify(boot())[0][0])
        self.assertIn("counter=systick_cvr", verify.verify(boot())[0][0])

    def test_the_normal_window_is_checked(self):
        for change in ({"monitor_missed": 1}, {"m_max_us": 1001}, {"wr_min": 0}, {"wr_min": 120},
                       {"w_sram_n": 999}, {"w_isram_min": 0}, {"w_isram_min": 130}, {"releases": 2},
                       {"m_window": 2}, {"window_id": 2}, {"w_stamp_min": 0},
                       {"wr_stamp_min": 20}, {"wr_min": 19}, {"w_isram_min": 19}, {"w_sram_min": 19},
                       {"w_sram_min": 0, "w_sram_max": 0}):
            self.assertEqual(self.result(boot(changes={("M2", "normal"): change})), "FAIL", change)
        self.assertEqual(self.result(boot(changes={("M2", "normal"): {"m_early_us": 5}})), "UNDECIDED")
        # The firmware names its counter; another one is refused.
        self.assertEqual(self.result(boot().replace("counter=systick_cvr", "counter=dwt", 1)), "FAIL")
        self.assertEqual(self.result(boot(changes={("M2", "fault"): {"r_window": 1}})), "FAIL")

    def test_collide_judges_the_capture_with_this_boots_release_window(self):
        # W_r + W + slack = 0.5 + 1 + 50 µs after the trip.
        trip = collide_values(7)["trip_at"]
        self.assertEqual(self.result(boot(changes={("COLLIDE", 7): {"last_high_at": trip + 51}})), "PASS")
        lines, result = verify.verify(boot(changes={("COLLIDE", 7): {"last_high_at": trip + 52}}))
        self.assertEqual(result, "FAIL")
        self.assertIn("EN high 52 us after the trip > 52 us", "\n".join(lines))
        # A high sample after the trip is judged even with gaps; no high sample has no time.
        late_with_gap = {("COLLIDE", 7): {"last_high_at": trip + 4000, "max_gap_us": 4000}}
        self.assertEqual(self.result(boot(changes=late_with_gap)), "FAIL")
        self.assertEqual(self.result(boot(changes={("COLLIDE", 7): {"high_samples": 0, "last_high_at": 9}})), "PASS")
        # The last high outside the capture: the capture is not one.
        self.assertEqual(self.result(boot(changes={("COLLIDE", 7): {"last_high_at": 900}})), "FAIL")

    def test_the_sweep_is_the_one_its_calibration_gives(self):
        lines, result = verify.verify(boot())
        self.assertEqual(result, "PASS", lines)
        line = next(l for l in lines if l.startswith("SAFE_VERIFY row=COLLIDE "))
        self.assertIn(f"hits_m2=0 hits_m4={M4_HITS} min_m4=5 aim_us=10002 offsets_us=-5..20 seed={SEED}", line)
        # Every point once, in the seed's order, within the stated span.
        offsets = [SWEEP.offset(i) for i in range(verify.SWEPT)]
        self.assertEqual(min(offsets), -5)
        self.assertLessEqual(max(offsets), 20)
        steps = sorted(set(offsets))
        self.assertLessEqual(max(b - a for a, b in zip(steps, steps[1:])), 1)
        self.assertEqual(len({(SEED % verify.SWEPT + 17 * i) % verify.SWEPT for i in range(verify.SWEPT)}),
                         verify.SWEPT)
        # Another seed's phase moves the points.
        other = verify.Sweep([], 0, SEED + 0x100)
        other.lo, other.hi = SWEEP.lo, SWEEP.hi
        self.assertNotEqual([other.offset(i) for i in range(verify.SWEPT)], offsets)
        # A longer turn of the loop starts the sweep earlier.
        loop = next(l for l in boot().splitlines() if l.startswith("SAFE_LOOP "))
        longer = boot().replace(loop, loop.replace("max_cycles=1000", "max_cycles=1201"))
        self.assertEqual(self.result(longer), "FAIL")
        self.assertIn("sweep (10002, -5, 20) is not the calibration's (10002, -7, 20)", "\n".join(verify.verify(longer)[0]))
        # A swept row whose delay or plan is not the calibration's fails.
        for change in ({"delay_us": collide_values(9)["delay_us"] + 1}, {"aim_us": 10_001}, {"lo_us": -9},
                       {"seed": SEED + 1}, {"offset_us": 3}):
            lines, result = verify.verify(boot(changes={("COLLIDE", 9): change}))
            self.assertEqual(result, "FAIL", change)
            self.assertTrue(any("SAFE_VERIFY_FAIL row=COLLIDE sweep:" in l for l in lines), (change, lines))
        # A calibration row with another delay fails.
        self.assertEqual(self.result(boot(changes={("COLLIDE", 1): {"delay_us": 14_000}})), "FAIL")

    def test_fewer_than_five_hits_after_the_run_words_is_undecided(self):
        few = {("COLLIDE", n): {"forced_m4": 0} for n in range(verify.AIMS + 4, verify.AIMS + M4_HITS)}
        lines, result = verify.verify(boot(changes=few))
        self.assertEqual(result, "UNDECIDED", lines)
        self.assertIn("4 trips landed in a release window after its RUN words (m4); at least 5", "\n".join(lines))
        # Hits at m2 (EN never rose) do not count toward the five.
        m2 = {**few, **{("COLLIDE", n): {"forced_m2": 1} for n in range(20, 40)}}
        self.assertEqual(self.result(boot(changes=m2)), "UNDECIDED")
        five = {("COLLIDE", n): {"forced_m4": 0} for n in range(verify.AIMS + 5, verify.AIMS + M4_HITS)}
        self.assertEqual(self.result(boot(changes=five)), "PASS")

    def test_calibration_without_releases_leaves_no_sweep(self):
        # Three calibration trips before their release: no aim, the sweep is undecided.
        early = {("COLLIDE", n): {"release_end": collide_values(n)["trip_at"] + 5} for n in range(3)}
        lines, result = verify.verify(boot(changes=early))
        self.assertIn(result, ("UNDECIDED", "FAIL"))
        self.assertIn("no sweep", "\n".join(lines))

    def test_the_capture_gap_limit_is_this_boots_loop_tick_and_force(self):
        # 1,000 cycles (5 µs) + 600 cycles (3 µs) + W 1 µs + 2 µs = 11 µs.
        self.assertIn("capture_gap_us=11.0 ", verify.verify(boot())[0][0])
        self.assertEqual(self.result(boot(changes={("COLLIDE", 12): {"max_gap_us": 11}})), "PASS")
        self.assertEqual(self.result(boot(changes={("COLLIDE", 12): {"max_gap_us": 12}})), "UNDECIDED")
        longer_turn = {("LOOP", None): {"max_cycles": 1200}, ("COLLIDE", 12): {"max_gap_us": 12}}
        self.assertEqual(self.result(boot(changes=longer_turn)), "PASS")
        longer_tick = {("SCHEDULE", "normal"): {"b_span_max_cycles": 800}, ("COLLIDE", 12): {"max_gap_us": 12}}
        self.assertEqual(self.result(boot(changes=longer_tick)), "PASS")
        # The fault window's span is reported, not used.
        fault_tick = {("SCHEDULE", "fault"): {"b_span_max_cycles": 9000}, ("COLLIDE", 12): {"max_gap_us": 12}}
        self.assertEqual(self.result(boot(changes=fault_tick)), "UNDECIDED")

    def test_a_schedule_that_strayed_from_systick_leaves_m_undecided(self):
        strayed = {("SCHEDULE", "normal"): {"m_anchor_over_us": 300}}
        lines, result = verify.verify(boot(changes=strayed))
        self.assertEqual(result, "UNDECIDED", lines)
        self.assertIn("TIMER schedule 300 us off SysTick", "\n".join(lines))
        # An M over the budget is then no verdict either; without the drift it fails.
        over = {("M2", "normal"): {"m_max_us": 1300}}
        self.assertEqual(self.result(boot(changes={**strayed, **over})), "UNDECIDED")
        self.assertEqual(self.result(boot(changes=over)), "FAIL")
        self.assertEqual(self.result(boot(changes={("SCHEDULE", "normal"): {"b_anchor_under_us": 3}})), "UNDECIDED")
        self.assertEqual(self.result(boot(changes={("SCHEDULE", "fault"): {"b_anchor_under_us": 300}})), "PASS")

    def test_gap_rows_and_loop_rows_are_checked(self):
        for change in ({("GAPS", "collide"): {"max_us": 20}}, {("GAPS", "old_duty"): {"le3": 0, "le7": 0, "le15": 0,
                                                                                         "le1": 0}},
                       {("LOOP", None): {"n": 999}}, {("LOOP", None): {"min_cycles": 0}},
                       {("SCHEDULE", "normal"): {"b_span_max_cycles": 0}}):
            self.assertEqual(self.result(boot(changes=change)), "FAIL", change)
        gaps = next(l for l in boot().splitlines() if l.startswith("SAFE_GAPS capture=collide"))
        self.assertEqual(self.result(boot().replace(gaps, gaps.replace("capture=collide", "capture=other"))), "FAIL")

    def test_a_collision_capture_that_cannot_show_the_trip_is_undecided(self):
        trip = collide_values(7)["trip_at"]
        for change in ({"observed_from": trip}, {"observed_from": trip + 500, "high_samples": 0},
                       {"observed_until": trip + 29_999}, {"max_gap_us": 12}, {"samples": 1}):
            lines, result = verify.verify(boot(changes={("COLLIDE", 7): change}))
            self.assertEqual(result, "UNDECIDED", (change, lines))
            self.assertTrue(any(l.startswith("SAFE_VERIFY_UNDECIDED row=COLLIDE") for l in lines), change)

    def test_a_line_without_a_field_or_with_a_text_number_fails(self):
        text = boot()
        stall = next(l for l in text.splitlines() if l.startswith("SAFE_OWNER_STALL rep=0 "))
        for name, line in (("missing req", re.sub(r" req=\d+", "", stall)),
                           ("text req", re.sub(r" req=\d+", " req=x", stall)),
                           ("missing fell", re.sub(r" fell=\d+", "", stall)),
                           ("text state", stall.replace(" state=5", " state=five"))):
            lines, result = verify.verify(text.replace(stall, line))
            self.assertEqual(result, "FAIL", name)
            self.assertIn("SAFE_VERIFY_FAIL row=OWNER_STALL malformed", "\n".join(lines), name)
        # Each kind's request fields are mandatory, the old duty's two included.
        duty = next(l for l in text.splitlines() if l.startswith("SAFE_OLD_DUTY rep=2 "))
        self.assertEqual(self.result(text.replace(duty, re.sub(r" capture_req=\d+", "", duty))), "FAIL")
        # A text field with a word the line does not allow fails like a missing one.
        for name, old, new in (("window", "SAFE_M2 window=fault", "SAFE_M2 window=later"),
                               ("counter", "counter=systick_cvr", "counter=dwt")):
            lines, result = verify.verify(text.replace(old, new, 1))
            self.assertEqual(result, "FAIL", name)
            self.assertIn(f"SAFE_VERIFY_FAIL row=M2 malformed ({name}=", "\n".join(lines), name)
        end = boot("owner-panic")
        lines, result = verify.verify(end.replace("kind=owner_panic", "kind=owner_stop", 1), "owner-panic")
        self.assertEqual(result, "FAIL")
        self.assertIn("SAFE_VERIFY_FAIL row=END_BEGIN malformed (kind=owner_stop", "\n".join(lines))
        # The normal window without a number: no bounds.
        m2 = next(l for l in text.splitlines() if l.startswith("SAFE_M2 window=normal"))
        lines, result = verify.verify(text.replace(m2, m2.replace(" wr_max=100", " wr_max=")))
        self.assertEqual(result, "FAIL")
        self.assertIn("no bounds", "\n".join(lines))

    def test_release_stop_judges_the_backstop_and_m4_cases(self):
        good = boot()
        # EN rose after the stall and fell later than W_r + slack.
        late_m4 = good.replace(release_stop(2, 0), release_stop(2, 0, en_rose="true", rose=201001, fell=201051))
        self.assertEqual(self.result(late_m4), "FAIL")
        in_time = good.replace(release_stop(2, 0), release_stop(2, 0, en_rose="true", rose=201001, fell=201050))
        self.assertEqual(self.result(in_time), "PASS")
        # EN released before the stall and the backstop forced it too late; TIMER wraps between.
        wrap = good.replace(release_stop(5, 1), release_stop(5, 1, began=0xFFFF_FF00, ended=0x0003_0D40 - 0x100,
                                                             rose=0xFFFF_FE00, fell=30000))
        self.assertEqual(self.result(wrap), "FAIL")
        # m4: EN fell before the stall ended.
        early = good.replace(release_stop(2, 0), release_stop(2, 0, en_rose="true", rose=201001, fell=200000))
        self.assertIn("negative interval", "\n".join(verify.verify(early)[0]))

    def test_release_stop_takes_the_bound_from_what_was_stored_before_the_stall(self):
        good = boot()
        bound = 4 * verify.S_US + 2 * verify.S_US
        # RUN stored before the stall, its rise stamped up to a sample after the stall's start
        # (HW 2026-12-04): the backstop's bound, whatever the stamps' order.
        for rose in (999, 1000, 1007):
            stamped = good.replace(release_stop(6, 1), release_stop(6, 1, rose=rose))
            self.assertEqual(self.result(stamped), "PASS", rose)
        late = good.replace(release_stop(6, 1), release_stop(6, 1, fell=1000 + bound + 100))
        self.assertIn("EN low (backstop)", "\n".join(verify.verify(late)[0]))
        unseen = good.replace(release_stop(6, 1), release_stop(6, 1, en_rose="false"))
        self.assertIn("never rose", "\n".join(verify.verify(unseen)[0]))
        # Not stored before the stall: a rise inside the stall is a FAIL even if m4 ends it in time.
        during = good.replace(release_stop(3, 1), release_stop(3, 1, en_rose="true", rose=200998, fell=201008))
        self.assertIn("EN rose during the stall", "\n".join(verify.verify(during)[0]))
        edge = good.replace(release_stop(3, 1), release_stop(3, 1, en_rose="true", rose=200999, fell=201008))
        self.assertEqual(self.result(edge), "PASS")
        # The old rule's FAIL on HW: a stop after the RUN word whose rise is stamped after `began`.
        self.assertEqual(self.result(good.replace(release_stop(5, 0), release_stop(5, 0, rose=1000, fell=22957))), "PASS")
        # A report that contradicts the firmware's declared RUN access (access 5): an EN-first
        # release would store RUN at access 3 and pass every row's timing.
        released = dict(en_rose="true", rose=1000, fell=22965)
        for name, (access, rep), over, why in (
                ("before the RUN access", (3, 0), dict(en_run=1, **released), "EN's RUN word stored before a stop at access 3"),
                ("not reported", (7, 2), dict(en_run=0, en_rose="false"), "EN's RUN word not stored before a stop at access 7")):
            text = good.replace(release_stop(access, rep), release_stop(access, rep, **over))
            self.assertIn(why, "\n".join(verify.verify(text)[0]), name)
        # Every row moved one access earlier, as an EN-first gate would report: each fails.
        shifted = good
        for access in range(3, verify.RELEASE_ACCESSES + 1):
            for rep in range(verify.STOP_REPEATS):
                over = dict(en_run=int(access >= EN_RUN_AT - 2), **(released if access >= EN_RUN_AT - 2 else {}))
                shifted = shifted.replace(release_stop(access, rep), release_stop(access, rep, **over))
        self.assertEqual(self.result(shifted), "FAIL")
        # The firmware must declare access 5, and the window must force where the stop says.
        self.assertIn("EN's RUN access is not 5", "\n".join(verify.verify(good.replace("en_run_access=5", "en_run_access=3"))[0]))
        moved = good.replace(release_stop(1, 0), release_stop(1, 0, forced_m2=0, forced_m4=1))
        self.assertIn("a stop at access 1 forced m2=0 m4=1, not at m2", "\n".join(verify.verify(moved)[0]))

    def test_every_row_number_comes_once_and_in_order(self):
        lines = boot_lines()
        text = lambda rows: "\n".join(l for _, _, l in rows) + "\n"
        index = {(k, key): i for i, (k, key, _) in enumerate(lines)}
        missing = [r for r in lines if (r[0], r[1]) != ("RELEASE_STOP", (7, 2))]
        twice = lines[: index[("COLLIDE", 4)]] + [lines[index[("COLLIDE", 3)]]] + lines[index[("COLLIDE", 4)] + 1:]
        a, b = index[("OLD_DUTY", 3)], index[("OLD_DUTY", 4)]
        swapped = list(lines)
        swapped[a], swapped[b] = swapped[b], swapped[a]
        other_access = [(k, key, l.replace("access=3 rep=1", "access=13 rep=1")) for k, key, l in lines]
        for name, rows in (("missing", missing), ("twice", twice), ("swapped", swapped), ("access", other_access)):
            out, result = verify.verify(text(rows))
            self.assertEqual(result, "FAIL", name)
            self.assertTrue(any(l.startswith("SAFE_VERIFY sequence") for l in out), name)

    def test_request_numbers_increase(self):
        lines = boot_lines()
        text = "\n".join(l for _, _, l in lines) + "\n"
        reqs = re.findall(r" req=(\d+)", text)
        repeated = text.replace(f" req={reqs[5]} ", f" req={reqs[4]} ", 1)
        out, result = verify.verify(repeated)
        self.assertEqual(result, "FAIL")
        self.assertTrue(any("requests not increasing" in l for l in out))

    def test_what_a_row_cannot_show_is_undecided(self):
        for change in ({("OLD_DUTY", 3): {"gap_us": 90}}, {("OLD_DUTY", 0): {"rose": 0}},
                       {"COLLIDE": {"forced_m2": 0, "forced_m4": 0}}):
            lines, result = verify.verify(boot(changes=change))
            self.assertEqual(result, "UNDECIDED", (change, lines))
            self.assertTrue(any(l.startswith("SAFE_VERIFY_UNDECIDED") for l in lines))
        # A failure wins over undecided rows.
        both = {("OLD_DUTY", 3): {"gap_us": 90}, ("OLD_DUTY", 4): {"out_with_en": 2}}
        self.assertEqual(self.result(boot(changes=both)), "FAIL")

    def test_missing_m2_failure_lines_and_malformed_rows_fail(self):
        text = boot()
        self.assertEqual(self.result(text.replace("SAFE_M2 window=normal", "SAFE_X2 window=normal")), "FAIL")
        self.assertEqual(self.result(text + "panicked at boom\n"), "FAIL")
        self.assertEqual(self.result(text.replace("blocked=true", "blocked=maybe", 1)), "FAIL")

    def test_terminal_images(self):
        for image in verify.TERMINAL:
            good = boot(image)
            self.assertEqual(self.result(good + "panicked\n", image), "PASS", image)
            self.assertEqual(self.result(boot(image, END_RESULT={"fell": 7000}), image), "FAIL", image)
            name, core, state = verify.TERMINAL[image]
            self.assertEqual(self.result(boot(image, END_RESULT={"ended_core": 1 - core}), image), "FAIL", image)
            other = verify.CORE_STATE["Fault" if state == "Panicked" else "Panicked"]
            self.assertEqual(self.result(boot(image, END_RESULT={"core_state": other}), image), "FAIL", image)
            self.assertEqual(self.result(good, "full"), "FAIL", image)


class BootUart(unittest.TestCase):
    def capture(self, chunks, end_mono, rc=0, uart10=()):
        d = Path(tempfile.mkdtemp())
        c = d / "continuous"
        c.mkdir()
        stamps = []
        for port, port_chunks in ((0, chunks), (1, uart10)):
            raw, offset = b"", 0
            for ns, text in port_chunks:
                stamps.append({"port": port, "offset": offset, "bytes": len(text), "monotonic_ns": ns})
                raw += text
                offset += len(text)
            (c / f"uart{port * 10}.raw").write_bytes(raw)
        stamps.sort(key=lambda s: s["monotonic_ns"])
        (c / "timestamps.jsonl").write_text("\n".join(json.dumps(s) for s in stamps) + "\n")
        (c / "events.jsonl").write_text(json.dumps({"kind": "esp_command_end", "command": "force-boot", "rc": rc, "mono": end_mono}) + "\n")
        return d

    def test_only_bytes_after_the_force_boot_count(self):
        boot = self.capture([(1_000_000_000, b"SAFE_END\n"), (3_000_000_000, b"SAFE_START x\n")], 2.0)
        text, note = verify.boot_uart(boot)
        self.assertEqual(text, "SAFE_START x\n")
        self.assertEqual(note, "ignored_bytes_before_boot=9")

    def test_a_failed_force_boot_or_a_gap_is_unusable(self):
        self.assertIsNone(verify.boot_uart(self.capture([(1, b"x")], 0.0, rc=1))[0])
        boot = self.capture([(1, b"ab")], 0.0)
        (boot / "continuous" / "uart0.raw").write_bytes(b"abc")
        self.assertIsNone(verify.boot_uart(boot)[0])

    def test_the_runner_waits_for_the_last_line_of_its_image(self):
        boot = self.capture([(3_000_000_000, globals()["boot"]().encode())], 2.0)
        for image, done in (("full", 0), ("owner-panic", 1)):
            rc = subprocess.run([sys.executable, str(LAB / "verify.py"), "--boot", str(boot), "--image", image, "--done"]).returncode
            self.assertEqual(rc, done, image)
        out = subprocess.run([sys.executable, str(LAB / "verify.py"), "--boot", str(boot)], capture_output=True, text=True)
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertTrue(out.stdout.endswith("result=PASS\n"))


class Scmi(BootUart):
    """SCMI failures on UART10 against the image's allowed window (UART0 markers, receive
    times), the runner's console commands and its final dmesg."""

    FAILURE = b"[  99.000000] arm-scmi arm-scmi.1.auto: timed out in resp(caller: scmi_clock_rate_get+0x5c/0xa0)\n"
    MS = 1_000_000

    STEP_MS = 20

    AFTER_END = "S1A_SCMI_AFTER_END reads=20 errors=0 over_30ms=0 max_ms=2\n"

    def bench(self, image, failures_ms, commands=(), dmesg=None, scmi_after_end=AFTER_END):
        """A boot of `image` whose UART0 lines arrive STEP_MS apart from 3 s on; UART10 prints
        FAILURE at each of `failures_ms` (ms from 3 s) and the console `commands` [(ms, text)].
        (verify result, report lines)."""
        lines = globals()["boot"](image.removeprefix("full") or "full").splitlines(keepends=True)
        u0 = [(3_000 * self.MS + i * self.STEP_MS * self.MS, line.encode()) for i, line in enumerate(lines)]
        events = sorted([(ms, self.FAILURE, None) for ms in failures_ms] + [(ms, text, True) for ms, text in commands],
                        key=lambda e: e[0])
        u10, offset, records = [], 0, []
        for ms, text, command in events:
            u10.append((3_000 * self.MS + ms * self.MS, text))
            if command:
                records.append({"raw_start": offset, "raw_end": offset + len(text)})
            offset += len(text)
        d = self.capture(u0, 2.0, uart10=u10)
        for i, record in enumerate(records):
            (d / f"END_{i:08x}.json").write_text(json.dumps(record))
        if scmi_after_end is not None:
            (d / "scmi-after-end.txt").write_text(scmi_after_end)
        args = [sys.executable, str(LAB / "verify.py"), "--boot", str(d), "--image", image]
        if dmesg is not None:
            (d / "dmesg.txt").write_text(dmesg)
            args += ["--dmesg", str(d / "dmesg.txt")]
        out = subprocess.run(args, capture_output=True, text=True)
        return out.stdout.strip().splitlines()[-1], out.stdout

    def at(self, image, marker):
        """ms (from 3 s) of the UART0 line that starts with `marker`."""
        lines = globals()["boot"](image).splitlines()
        return self.STEP_MS * next(i for i, line in enumerate(lines) if line.startswith(marker))

    def test_full_image_allows_failures_only_inside_the_hold(self):
        begin, end = self.at("full", "SAFE_SCMI_HOLD_BEGIN"), self.at("full", "SAFE_SCMI_HOLD_END")
        result, out = self.bench("full", [begin + 1, end + 999])
        self.assertEqual(result, "result=PASS", out)
        self.assertIn("SAFE_VERIFY scmi failures=2 outside_allowed=0 windows=1", out)
        unacked = self.at("full", "SAFE_UNACKED rep=19")
        self.assertGreater(unacked, end + 1001)
        for ms in (begin - 1, end + 1001, unacked):
            result, out = self.bench("full", [ms])
            self.assertEqual(result, "result=FAIL", (ms, out))
            self.assertIn("SAFE_VERIFY_FAIL scmi outside the allowed window", out)

    def test_scmi_keeps_serving_after_a_core_ends(self):
        # The core that serves SCMI keeps serving from its park: no failure is allowed after
        # SAFE_END_BEGIN, and the runner's reads after the end must all be answered.
        begin = self.at("monitor-panic", "SAFE_END_BEGIN")
        for image in ("monitor-panic", "owner-panic"):
            result, out = self.bench(image, [])
            self.assertEqual(result, "result=PASS", out)
            self.assertIn("SAFE_VERIFY scmi after_end=ok reads=20 errors=0", out)
        self.assertEqual(self.bench("monitor-panic", [begin + 5])[0], "result=FAIL")
        for record, why in (("S1A_SCMI_AFTER_END reads=19 errors=0 over_30ms=0 max_ms=2\n", "reads=19"),
                            ("S1A_SCMI_AFTER_END reads=20 errors=1 over_30ms=0 max_ms=2\n", "reads=20 errors=1"),
                            ("S1A_SCMI_AFTER_END reads=20 errors=0 over_30ms=1 max_ms=31\n", "reads=20 errors=0 over_30ms=1"),
                            (None, "no record")):
            result, out = self.bench("monitor-panic", [], scmi_after_end=record)
            self.assertEqual(result, "result=FAIL", record)
            self.assertIn(f"after_end=FAIL {why}", out)

    def test_console_output_is_not_linux_s_own_line_and_dmesg_must_agree(self):
        begin = self.at("full", "SAFE_SCMI_HOLD_BEGIN")
        dmesg_out = b"dmesg; echo END_''x rc=$?\n" + self.FAILURE + b"END_x rc=0\n"
        end_ms = self.STEP_MS * len(globals()["boot"]().splitlines()) + 10
        result, out = self.bench("full", [begin + 3], commands=[(end_ms, dmesg_out)], dmesg=self.FAILURE.decode())
        self.assertEqual(result, "result=PASS", out)
        # The kernel logged one more than UART10 showed, or none of it.
        for dmesg in (self.FAILURE.decode() * 2, "quiet\n"):
            result, out = self.bench("full", [begin + 3], commands=[(end_ms, dmesg_out)], dmesg=dmesg)
            self.assertEqual(result, "result=FAIL", out)
            self.assertIn("SAFE_VERIFY_FAIL scmi dmesg has", out)


if __name__ == "__main__":
    unittest.main()
