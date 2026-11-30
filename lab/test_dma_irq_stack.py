#!/usr/bin/env python3
"""The stack bound follows every kind of call that a linked image holds."""
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).parent / "dma-irq-parity"))
import stack_bound
from stack_bound import Program, Unbounded

LEAF = """
20002000 <_RINv4leaf4{name}NtB2_4CoreKj1_E>:
20002000:\tpush\t{{r4, r5, r6, r7, lr}}
20002002:\tsub\tsp, #12
20002004:\tadd\tsp, #12
20002006:\tpop\t{{r4, r5, r6, r7, pc}}
"""
CALLER = """
20001000 <caller>:
20001000:\tpush\t{{r7, lr}}
20001002:\t{call}
20001006:\tpop\t{{r7, pc}}
"""
SYMBOLS = {0x20001000: ("caller", 8), 0x20002000: ("leaf", 8)}


def program(*parts, symbols=SYMBOLS):
    return Program("\n".join(parts), symbols)


def leaf(name="plain"):
    return LEAF.format(name=name)


def caller(call):
    return CALLER.format(call=call)


class StackBoundTests(unittest.TestCase):
    def test_every_kind_of_call_is_followed(self):
        for call in (
            "bl\t20002000 <leaf>",
            "b.w\t20002000 <leaf>",
            "beq.w\t20002000 <leaf>",
            "cbz\tr0, 20002000 <leaf>",
            "bl\t20002002 <leaf+0x2>",
        ):
            with self.subTest(call):
                self.assertEqual(program(leaf(), caller(call)).depth(0x20001000)[0], 8 + 32)

    def test_a_call_through_a_linker_thunk_is_followed(self):
        thunk = """
10000100 <__Thumbv7ABSLongThunk_leaf>:
10000100:\tmovw\tip, #8193\t@ 0x2001
10000104:\tmovt\tip, #8192\t@ 0x2000
10000108:\tbx\tip
"""
        calls = program(leaf(), caller("bl\t10000100 <__Thumbv7ABSLongThunk_leaf>"), thunk)
        self.assertEqual(calls.depth(0x20001000)[0], 8 + 32)

    def test_what_cannot_be_followed_is_an_error(self):
        for call, reason in (
            ("blx\tr3", "through a register"),
            ("bl\t20002000 <leaf::<u8, u16>>", "without target"),
            ("ldr.w\tpc, [r0, #4]", "computed jump"),
            ("sub.w\tsp, sp, r4", "dynamic stack"),
            ("mov\tsp, r7", "SP written"),
            ("bl\t20001000 <caller>", "recursion"),
        ):
            with self.subTest(call):
                with self.assertRaisesRegex(Unbounded, reason):
                    program(leaf(), caller(call)).depth(0x20001000)

    def test_a_loop_is_no_call(self):
        self.assertEqual(program(caller("b.n\t20001000 <caller>")).depth(0x20001000)[0], 8)

    def test_mutual_recursion_is_an_error(self):
        back = leaf().replace("add\tsp, #12", "bl\t20001000 <caller>")
        with self.assertRaisesRegex(Unbounded, "recursion"):
            program(back, caller("bl\t20002000 <leaf>")).depth(0x20001000)

    def test_an_outlined_piece_may_raise_the_stack_but_not_lower_it(self):
        piece = "20003000 <OUTLINED_FUNCTION_0>:\n20003000:\t{}\n20003002:\tbx\tlr\n"
        program(piece.format("add\tsp, #8"))
        with self.assertRaisesRegex(Unbounded, "deeper"):
            program(piece.format("sub\tsp, #8"))

    def test_only_panic_paths_are_cut(self):
        calls = program(leaf("panic_fmt"), caller("bl\t20002000 <leaf>"))
        self.assertEqual(calls.depth(0x20001000)[0], 8)
        self.assertEqual(len(calls.cuts), 1)

    @unittest.skipUnless(
        shutil.which("arm-none-eabi-as") and shutil.which(stack_bound.DISASSEMBLER),
        "needs arm-none-eabi binutils",
    )
    def test_an_assembled_chain_has_its_known_depth(self):
        # A call, a tail call and a conditional tail call, with every way to lower SP.
        functions = {
            "root": "push {r7, lr}; bl one; pop {r7, pc}",
            "one": "push {r4, lr}; sub sp, #24; bl two; add sp, #24; pop {r4, pc}",
            "two": "str lr, [sp, #-4]!; ldr lr, [sp], #4; b.w three",
            "three": "stmdb sp!, {r4-r6, r8}; ldmia.w sp!, {r4-r6, r8}; beq.w four; bx lr",
            "four": "sub.w sp, sp, #512; strd r0, r1, [sp, #-8]!; add.w sp, sp, #520; bx lr",
        }
        source = ".syntax unified\n.thumb\n" + "".join(
            f".section .text.{name},\"ax\"\n.thumb_func\n.global {name}\n{name}:\n{body}\n"
            for name, body in functions.items()
        )
        with tempfile.TemporaryDirectory() as work:
            asm, obj, elf = (Path(work) / name for name in ("a.s", "a.o", "a.elf"))
            asm.write_text(source)
            subprocess.run(["arm-none-eabi-as", "-mcpu=cortex-m3", asm, "-o", obj], check=True)
            subprocess.run(["arm-none-eabi-ld", "-e", "root", obj, "-o", elf], check=True)
            listing = subprocess.run(
                [stack_bound.DISASSEMBLER, "-d", "--no-show-raw-insn", elf],
                check=True, capture_output=True, text=True,
            ).stdout
        root = next(
            int(line.split()[0], 16) for line in listing.splitlines() if line.endswith("<root>:")
        )
        self.assertEqual(Program(listing, {}).depth(root)[0], 8 + 32 + 4 + 16 + 520)


if __name__ == "__main__":
    unittest.main()
