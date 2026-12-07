#!/usr/bin/env python3
"""The stack bound follows every kind of call that a linked image holds."""
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import labverify

stack_bound = labverify.load(Path(__file__).parent / "dma-irq-parity" / "stack_bound.py")
Program, Unbounded = stack_bound.Program, stack_bound.Unbounded

ROOT, TARGET = 0x2000_1000, 0x2000_2000
# A wake slot that holds the target.
WAKER = (0, TARGET | 1, 0, 0)


def function(name, start, *instructions):
    lines = [f"{start:08x} <{name}>:"]
    lines += [f"{start + 2 * n:08x}:\t{line}" for n, line in enumerate(instructions)]
    return "\n".join(lines)


def leaf(name="_RINv4leaf4plainNtB2_4CoreKj1_E"):
    return function(
        name, TARGET, "push\t{r4, r5, r6, r7, lr}", "sub\tsp, #12", "add\tsp, #12", "pop\t{r4, r5, r6, r7, pc}"
    )


def framed(*body, name="root"):
    return function(name, ROOT, "push\t{r7, lr}", *body, "pop\t{r7, pc}")


def depth(*functions, waker=None):
    return Program("\n".join(functions), {}, waker).depth(ROOT)[0]


class StackBoundTests(unittest.TestCase):
    def unbounded(self, reason, *functions, waker=None):
        with self.subTest(functions), self.assertRaisesRegex(Unbounded, reason):
            depth(*functions, waker=waker)

    def test_every_kind_of_call_is_followed(self):
        self.assertEqual(depth(leaf(), framed("bl\t20002000 <leaf>")), 8 + 32)
        for jump in ("b.w\t20002000 <leaf>", "beq.w\t20002000 <leaf>", "cbz\tr0, 20002000 <leaf>"):
            self.assertEqual(depth(leaf(), function("root", ROOT, jump, "bx\tlr")), 32)
            # A tail call from below an open frame would not return through it.
            self.unbounded("SP moved", leaf(), framed(jump))

    def test_external_branch_to_an_interior_entry(self):
        split = function(
            "split", TARGET, "bx\tlr", "push\t{r4-r7, lr}", "pop\t{r4-r7, pc}",
        )
        self.unbounded("interior", split, framed("bl\t20002002 <split+0x2>"))
        self.unbounded("interior", split, function("root", ROOT, "b.w\t20002002 <split+0x2>"))

    def test_a_call_through_a_linker_thunk_is_followed(self):
        thunk = function(
            "__Thumbv7ABSLongThunk_leaf", 0x1000_0100,
            "movw\tip, #8193\t@ 0x2001", "movt\tip, #8192\t@ 0x2000", "bx\tip",
        )
        self.assertEqual(depth(leaf(), thunk, framed("bl\t10000100 <__Thumb>")), 8 + 32)

    def test_what_cannot_be_followed_is_an_error(self):
        for instruction, reason in (
            ("blx\tr3", "through a register"),
            ("bx\tr3", "through a register"),
            ("bl\t20002000 <leaf::<u8, u16>>", "without target"),
            ("ldr.w\tpc, [r0, #4]", "computed jump"),
            ("sub.w\tsp, sp, r4", "dynamic stack"),
            ("mov\tsp, r7", "SP written"),
            ("ldmdb\tsp!, {r4}", "SP written"),
            ("pushne\t{r4}", "conditional stack"),
            ("bl\t20001000 <root>", "recursion"),
        ):
            self.unbounded(reason, leaf(), framed(instruction))
        back = function("leaf", TARGET, "push\t{lr}", "bl\t20001000 <root>", "pop\t{pc}")
        self.unbounded("recursion", back, framed("bl\t20002000 <leaf>"))

    def test_conditional_calls_inside_it_are_unbounded(self):
        for condition in ("eq", "al"):
            self.unbounded("conditional call", leaf(), framed(f"it\t{condition}", f"bl{condition}\t20002000 <leaf>"))
        for body in (
            # Outside an IT block, or under IT AL.
            ("blxeq\tr3",),
            ("it\tal", "blxal\tr3"),
            # The block ended before the call.
            ("it\tne", "movne\tr0, r2", "blxne\tr3"),
            # Not the block's last slot.
            ("itt\tne", "blxne\tr3", "movne\tr0, r2"),
            # A suffix other than the slot's condition.
            ("itt\tne", "movne\tr0, r2", "blxeq\tr3"),
            ("ite\tne", "movne\tr0, r2", "blxne\tr3"),
        ):
            self.unbounded("conditional call", leaf(), framed(*body))
        # Under IT, a register call that is not the waker site stays unresolved.
        self.unbounded("through a register", leaf(), framed("it\teq", "blxeq\tr3"))

    def test_a_conditional_wake_counts_its_callee(self):
        def handler(*body):
            return framed(*body, name="__rp1_p0_DMA")

        site = ("cmp.w\tsl, #0", "ittt\tne", "ldrne.w\tr1, [sl, #4]", "movne\tr0, r2", "blxne\tr1")
        # The load and the call in the final else slots.
        other = ("cmp.w\tsl, #0", "itee\tne", "movne\tr0, r2", "ldreq.w\tr1, [sl, #4]", "blxeq\tr1")
        for good in (site, other):
            program = Program("\n".join((leaf(), handler(*good))), {}, WAKER)
            # The callee counts as if the call were always taken.
            self.assertEqual(program.depth(ROOT)[0], 8 + 32)
            self.assertEqual(len(program.wakes), 1)
        reason = "through a register"
        for bad in (
            # The load under the other condition of the same block.
            ("cmp.w\tsl, #0", "itte\tne", "movne\tr0, r2", "ldrne.w\tr1, [sl, #4]", "blxeq\tr1"),
            # An else slot between the load and the call may change the flags.
            ("itet\tne", "ldrne.w\tr1, [sl, #4]", "cmpeq\tr0, #0", "blxne\tr1"),
            # The call register written again, by a second destination.
            ("ittt\tne", "ldrne.w\tr1, [sl, #4]", "ldrdne\tr0, r1, [r3]", "blxne\tr1"),
            # A move into the call register, or not of an argument register.
            ("ittt\tne", "ldrne.w\tr1, [sl, #4]", "movne\tr1, r2", "blxne\tr1"),
            ("ittt\tne", "ldrne.w\tr1, [sl, #4]", "movne\tr4, r2", "blxne\tr1"),
            # The load in an earlier IT block.
            ("it\tne", "ldrne.w\tr1, [sl, #4]", "it\tne", "blxne\tr1"),
            # A load before the block: no reaching definition is shown for the call.
            ("ldr.w\tr1, [sl, #4]", "it\tne", "blxne\tr1"),
            # A conditional load before an unconditional call.
            ("it\tne", "ldrne.w\tr1, [sl, #4]", "blx\tr1"),
            # A predicated write between an unconditional load and its call.
            ("ldr\tr1, [sl, #4]", "it\teq", "moveq\tr1, r5", "blx\tr1"),
            # A branch into the sequence bypasses the load (the call is at root+0xc).
            ("cbz\tr0, 2000100c <root+0xc>", *site),
            ("cbz\tr0, 20001006 <root+0x6>", "ldr\tr2, [r4, #4]", "blx\tr2"),
            # Not a waker slot.
            ("itt\tne", "ldrne.w\tr1, [sl, #0]", "blxne\tr1"),
            ("itt\tne", "movne\tr1, sl", "blxne\tr1"),
        ):
            self.unbounded(reason, leaf(), handler(*bad), waker=WAKER)
        # Only in the DMA handler, and only once.
        self.unbounded(reason, leaf(), framed(*site), waker=WAKER)
        self.unbounded(reason, leaf(), handler(*site, *site), waker=WAKER)

    def test_a_conditional_call_through_thunks_must_not_move_the_stack(self):
        # The waker slot leads through two linker thunks to an outlined piece that raises SP.
        first = function(
            "__Thumbv7ABSLongThunk_a", TARGET,
            "movw\tip, #12288\t@ 0x3000", "movt\tip, #8192\t@ 0x2000", "bx\tip",
        )
        second = function(
            "__Thumbv7ABSLongThunk_b", 0x2000_3000,
            "movw\tip, #16385\t@ 0x4001", "movt\tip, #8192\t@ 0x2000", "bx\tip",
        )
        piece = function("OUTLINED_FUNCTION_0", 0x2000_4000, "add\tsp, #4", "bx\tlr")
        site = ("ittt\tne", "ldrne.w\tr1, [sl, #4]", "movne\tr0, r2", "blxne\tr1")
        handler = framed(*site, name="__rp1_p0_DMA")
        self.unbounded("conditional stack", first, second, piece, handler, waker=WAKER)
        self.assertEqual(Program("\n".join((first, second, piece)), {}).outlined_net(TARGET), -4)

    def test_a_predicated_or_unmodelled_sp_write_is_unbounded(self):
        # Both stores counted would balance; with r0 != 0 each round lowers SP by 4.
        loop = ("cmp\tr0, #0", "ite\tne", "strne.w\tr4, [sp, #-4]!", "streq.w\tr4, [sp, #4]!",
                "b.n\t20001002 <root+0x2>")
        self.unbounded("conditional stack", framed(*loop))
        self.unbounded("conditional stack", framed("it\tne", "ldrne.w\tr4, [sp], #4"))
        for write in ("msr\tMSP, r0", "msr\tPSP, r0", "ldmia.w\tr0, {r4, sp}", "pop\t{r4, sp}"):
            self.unbounded("SP written", framed(write))

    def test_a_loop_must_restore_the_stack(self):
        self.assertEqual(depth(framed("bne.n\t20001002 <root+0x2>")), 8)
        body = ("push\t{r4, r5}", "pop\t{r4, r5}", "bne.n\t20001002 <root+0x2>")
        self.assertEqual(depth(framed(*body)), 16)
        for loop in (
            # Back to the push: 8 more bytes on every round.
            ("bne.n\t20001000 <root>",),
            ("b.n\t20001000 <root>",),
            # A push inside the body without its pop.
            ("push\t{r4, r5}", "bne.n\t20001002 <root+0x2>"),
        ):
            self.unbounded("depth [0-9]+ or", framed(*loop))

    def test_paths_must_agree_on_the_stack(self):
        self.unbounded("depth", framed("beq.n\t20001006 <root+0x6>", "push\t{r4}", "nop"))
        self.unbounded("SP moved", framed("bx\tlr"))
        self.assertEqual(depth(framed("popne\t{r7, pc}", "nop")), 8)

    def test_every_target_of_a_jump_table_is_followed(self):
        table = framed("tbb\t[pc, r0]", ".short\t0x0102", "bl\t20002000 <leaf>")
        self.assertEqual(depth(leaf(), table), 8 + 32)

    def test_a_literal_call_in_a_straight_line_is_followed(self):
        # The literal is reached from 0x1002, with Align(PC+4, 4) = 0x1004.
        name = "scmi_name"
        instructions = (
            "push\t{r7, sl, lr}", "ldr.w\tsl, [pc, #8]", "blx\tsl",
            "mov\tr7, r0", "blx\tsl", "pop\t{r7, sl, pc}", ".word\t0x20002001",
        )
        self.assertEqual(depth(leaf(), function(name, ROOT, *instructions)), 12 + 32)
        for replacement, reason in (
            ("mov\tsl, r0", "through a register"),
            ("bne\t2000100a <scmi_name+0xa>", "through a register"),
            ("ldr.w\tpc, [r0, #4]", "through a register"),
        ):
            bad = (*instructions[:3], replacement, *instructions[4:])
            self.unbounded(reason, leaf(), function(name, ROOT, *bad))
        middle = (*instructions[:-1], ".word\t0x20002003")
        self.unbounded("interior", leaf(), function(name, ROOT, *middle))

    def test_only_the_waker_site_may_call_through_a_register(self):
        def handler(*body, name="__rp1_p0_DMA"):
            return framed(*body, name=name)

        site = ("ldr\tr2, [r4, #4]", "blx\tr2")
        self.assertEqual(depth(leaf(), handler(*site), waker=WAKER), 8 + 32)
        reason = "through a register"
        self.unbounded(reason, leaf(), handler(*site))
        self.unbounded(reason, leaf(), handler(*site, name="other"), waker=WAKER)
        self.unbounded(reason, leaf(), handler(*site, *site), waker=WAKER)
        for load in ("mov\tr2, r4", "ldr\tr2, [r4, #0]", "ldr\tr3, [r4, #4]", "nop"):
            self.unbounded(reason, leaf(), handler(load, "blx\tr2"), waker=WAKER)
        apart = handler(site[0], "bl\t20002000 <leaf>", site[1])
        self.unbounded(reason, leaf(), apart, waker=WAKER)

    def test_an_outlined_piece_may_raise_the_stack_but_not_lower_it(self):
        def piece(instruction):
            return function("OUTLINED_FUNCTION_0", TARGET, instruction, "bx\tlr")

        call = "bl\t20002000 <OUTLINED_FUNCTION_0>"
        root = function("root", ROOT, "sub\tsp, #8", call, "bx\tlr")
        self.assertEqual(depth(piece("add\tsp, #8"), root), 8)
        self.unbounded("SP moved", piece("nop"), root)
        self.unbounded("deeper", piece("sub\tsp, #8"), root)

    def test_only_panic_paths_are_cut(self):
        calls = Program("\n".join((leaf("panic_fmt"), framed("bl\t20002000 <panic_fmt>"))), {})
        self.assertEqual(calls.depth(ROOT)[0], 8)
        self.assertEqual(calls.cuts, {"panic_fmt"})

    def test_irq40_is_bound_on_the_owner_and_default_on_the_peer(self):
        default, handler = 0x2000_0101, 0x2000_0401
        symbols = {handler: ("__rp1_p1_DMA", 8), default: ("__rp1_default", 2)}

        def vectors(owner_vector):
            tables = [[default] * stack_bound.VECTORS for _ in (0, 1)]
            tables[1][stack_bound.DMA] = owner_vector
            return tables

        self.assertIsNone(stack_bound.dma_binding(vectors(handler), symbols, 1))
        # A missing owner vector, the handler on the wrong core, another handler.
        self.assertIn("owner", stack_bound.dma_binding(vectors(default), symbols, 1))
        self.assertIn("core0 (owner)", stack_bound.dma_binding(vectors(handler), symbols, 0))
        both = vectors(handler)
        both[0][stack_bound.DMA] = 0x2000_0601
        with_p0 = {**symbols, 0x2000_0601: ("__rp1_p0_DMA", 8)}
        self.assertIsNone(stack_bound.dma_binding(vectors(handler), with_p0, 1))
        self.assertIn("core1 (peer)", stack_bound.dma_binding(both, with_p0, 0))
        other = {**symbols, 0x2000_0501: ("__rp1_p1_SPI", 8)}
        self.assertIn("owner", stack_bound.dma_binding(vectors(0x2000_0501), other, 1))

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
