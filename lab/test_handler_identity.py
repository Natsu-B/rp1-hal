import importlib.util
import io
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "identity", Path(__file__).with_name("handler-identity.py")
)
identity = importlib.util.module_from_spec(spec)
spec.loader.exec_module(identity)

# A root that reaches one static (literal pool and movw/movt), one MMIO constant and one callee
# by `bl`, and a function nothing reaches. IRQ53's root, a table of a function pointer and a
# panic Location are there for the tests that use them.
SOURCE = """\
.syntax unified
.thumb
.section .text.root,"ax"
.global __rp1_p0_PROC_MISC
.type __rp1_p0_PROC_MISC,%function
.thumb_func
__rp1_p0_PROC_MISC:
  push {{r7, lr}}
  ldr r0, =state
  movw r1, #:lower16:state
  movt r1, #:upper16:state
  ldr r2, ={mmio}
  ldr r3, [r0]
  bl {helper_name}
  pop {{r7, pc}}
  .ltorg
.size __rp1_p0_PROC_MISC, .-__rp1_p0_PROC_MISC
.section .text.pad,"ax"
.type pad,%function
.thumb_func
pad:
  .rept {pad}
  nop
  .endr
  bx lr
.size pad, .-pad
.section .text.helper,"ax"
.type {helper_name},%function
.thumb_func
{helper_name}:
  {helper}
  bx lr
.size {helper_name}, .-{helper_name}
.section .text.unreached,"ax"
.type unreached,%function
.thumb_func
unreached:
  {unreached}
  bx lr
.size unreached, .-unreached
.section .text.pcie,"ax"
.global __rp1_p0_PCIE_OUT
.type __rp1_p0_PCIE_OUT,%function
.thumb_func
__rp1_p0_PCIE_OUT:
  ldr r0, =table
  ldr r1, =.Lanon.loc.1
  ldr r2, =text + 4
  {pcie}
  bx lr
  .ltorg
.size __rp1_p0_PCIE_OUT, .-__rp1_p0_PCIE_OUT
.section .text.pointed,"ax"
.type pointed,%function
.thumb_func
pointed:
  {pointed}
  bx lr
.size pointed, .-pointed
.section .rodata.table,"a"
.type table,%object
table:
  .word pointed + 1
  .word {table_value}
.size table, 8
.section .rodata.loc,"a"
.type .Lanon.loc.1,%object
.Lanon.loc.1:
  .word file
  .word 16
  .word {line}
  .word {column}
.size .Lanon.loc.1, 16
file: .ascii "rp1-hal/src/a.rs"
.section .rodata.text,"a"
.space {text_pad}
text: .ascii "OSPMFifo    NoConversion"
.section .bss.state,"aw",%nobits
.space {bss_pad}
.type state,%object
state: .space 8
.size state, 8
"""
BASE = dict(
    mmio="0x40008008", pad=2, helper="adds r0, #1", helper_name="helper", unreached="nop", bss_pad=4,
    pcie="nop", pointed="adds r0, #4", table_value="0x1234", line=10, column=5, text_pad=0,
)
# Two objects, each with a local function `dup`; the first object's comes first. The second
# object's `twin` branches to its own `dup`, which is `dup#2` in the image.
TWINS_A = """\
.syntax unified
.thumb
.section .text.dup_a,"ax"
.type dup,%function
.thumb_func
dup:
  {dup_a}
  bx lr
.size dup, .-dup
"""
TWINS_B = """\
.syntax unified
.thumb
.section .text.dup_b,"ax"
.type dup,%function
.thumb_func
dup:
  {dup_b}
  bx lr
.size dup, .-dup
.section .text.twin,"ax"
.global twin
.type twin,%function
.thumb_func
twin:
  b dup
.size twin, .-twin
"""

TOOLS = all(shutil.which(t) for t in ("arm-none-eabi-as", "arm-none-eabi-ld", identity.OBJDUMP))


def assemble(directory, name, text):
    source = Path(directory, f"{name}.s")
    source.write_text(text)
    obj = source.with_suffix(".o")
    # -L keeps the `.L` symbols, as rustc's objects have them.
    subprocess.run(["arm-none-eabi-as", "-L", "-mcpu=cortex-m3", "-o", obj, source], check=True)
    return obj


def link(directory, name, objects, entry="__rp1_p0_PROC_MISC"):
    elf = Path(directory, f"{name}.elf")
    subprocess.run(
        ["arm-none-eabi-ld", "-e", entry, "-Ttext=0x20000000", "-Tbss=0x10002000", "-o", elf,
         *objects],
        check=True,
    )
    return elf


def build(directory, name, **changes):
    values = dict(BASE, **changes)
    return link(directory, name, [assemble(directory, name, SOURCE.format(**values))])


def build_twins(directory, name, dup_a="adds r0, #1", dup_b="adds r0, #2"):
    a = assemble(directory, f"{name}-a", TWINS_A.format(dup_a=dup_a))
    b = assemble(directory, f"{name}-b", TWINS_B.format(dup_b=dup_b))
    return link(directory, name, [a, b], "twin")


@unittest.skipUnless(TOOLS, "needs binutils-arm-none-eabi")
class HandlerIdentity(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.base = build(self.dir.name, "base")

    def tearDown(self):
        self.dir.cleanup()

    def compare(self, renames=(), **changes):
        out = io.StringIO()
        same = identity.compare(self.base, build(self.dir.name, "new", **changes),
                                ["__rp1_p0_PROC_MISC"], out, renames)
        return same, out.getvalue()

    def test_same_image_is_raw_identical(self):
        same, text = self.compare()
        self.assertTrue(same, text)
        self.assertIn("RESULT IDENTICAL functions=2 raw_identical=2 different=0", text)

    def test_moved_static_and_callee_are_identical_after_normalising(self):
        same, text = self.compare(pad=40, bss_pad=64)
        self.assertTrue(same, text)
        self.assertIn("raw_identical=1 ", text)
        self.assertIn("SAME __rp1_p0_PROC_MISC", text)
        root = next(line for line in text.splitlines() if "SAME __rp1_p0_PROC_MISC" in line)
        self.assertIn("NORMALISED_IDENTICAL branch=1 literal=1 movw/movt=1", root)

    def test_a_changed_callee_instruction_is_a_difference(self):
        same, text = self.compare(helper="adds r0, #2")
        self.assertFalse(same)
        self.assertIn("DIFFERENT helper", text)
        self.assertIn("RESULT DIFFERENT", text)

    def test_a_changed_mmio_constant_is_a_difference(self):
        same, text = self.compare(mmio="0x4000800c")
        self.assertFalse(same)
        self.assertIn("DIFFERENT __rp1_p0_PROC_MISC", text)
        self.assertIn("+.word\t0x4000800c", text)

    def test_an_unreached_function_is_not_compared(self):
        same, text = self.compare(unreached="adds r1, #3")
        self.assertTrue(same, text)
        self.assertNotIn("unreached", text)

    def test_outlined_functions_are_named_by_their_body(self):
        self.base = build(self.dir.name, "base", helper_name="OUTLINED_FUNCTION_3")
        same, text = self.compare(helper_name="OUTLINED_FUNCTION_7", pad=40)
        self.assertTrue(same, text)
        self.assertIn("SAME OUTLINED[", text)
        same, text = self.compare(helper_name="OUTLINED_FUNCTION_7", helper="adds r0, #2")
        self.assertFalse(same)
        self.assertIn("ONLY_BASE OUTLINED[", text)

    def test_a_renamed_callee_needs_an_explicit_rename(self):
        same, text = self.compare(helper_name="helper_events")
        self.assertFalse(same)
        self.assertIn("ONLY_NEW helper_events", text)
        same, text = self.compare(renames=[("helper", "helper_events")], helper_name="helper_events")
        self.assertTrue(same, text)
        self.assertIn("RENAME helper -> helper_events", text)

    def test_irq53_is_a_root_by_default(self):
        out = io.StringIO()
        new = build(self.dir.name, "new", pcie="adds r2, #1")
        self.assertFalse(identity.compare(self.base, new, out=out))
        self.assertIn("DIFFERENT __rp1_p0_PCIE_OUT", out.getvalue())
        self.assertIn("SAME __rp1_p0_PROC_MISC", out.getvalue())

    def test_the_contents_of_named_data_are_compared(self):
        out = io.StringIO()
        new = build(self.dir.name, "new", table_value="0x1235")
        self.assertFalse(identity.compare(self.base, new, ["__rp1_p0_PCIE_OUT"], out))
        self.assertIn("table{=", out.getvalue())

    def test_a_function_in_a_table_is_compared(self):
        out = io.StringIO()
        self.assertTrue(identity.compare(self.base, self.base, ["__rp1_p0_PCIE_OUT"], out))
        self.assertIn("SAME pointed", out.getvalue())
        new = build(self.dir.name, "new", pointed="adds r0, #5")
        out = io.StringIO()
        self.assertFalse(identity.compare(self.base, new, ["__rp1_p0_PCIE_OUT"], out))
        self.assertIn("DIFFERENT pointed", out.getvalue())

    def test_a_branch_to_the_second_of_two_same_name_functions_is_kept_apart(self):
        base = build_twins(self.dir.name, "twins-base")
        out = io.StringIO()
        self.assertTrue(identity.compare(base, base, ["twin"], out), out.getvalue())
        self.assertIn("SAME dup#2", out.getvalue())
        self.assertNotIn("SAME dup ", out.getvalue())
        # The first `dup` is not reached: a change there is no difference.
        new = build_twins(self.dir.name, "twins-a", dup_a="adds r0, #3")
        self.assertTrue(identity.compare(base, new, ["twin"], io.StringIO()))
        out = io.StringIO()
        new = build_twins(self.dir.name, "twins-b", dup_b="adds r0, #3")
        self.assertFalse(identity.compare(base, new, ["twin"], out))
        self.assertIn("DIFFERENT dup#2", out.getvalue())

    def test_a_location_line_differs_unless_allowed_and_is_printed(self):
        new = build(self.dir.name, "new", line=11)
        out = io.StringIO()
        self.assertFalse(identity.compare(self.base, new, ["__rp1_p0_PCIE_OUT"], out))
        self.assertIn("Location(rp1-hal/src/a.rs:11:5)", out.getvalue())
        out = io.StringIO()
        self.assertTrue(identity.compare(self.base, new, ["__rp1_p0_PCIE_OUT"], out,
                                         allow_location_lines=True), out.getvalue())
        text = out.getvalue()
        self.assertIn("ALLOW location lines", text)
        self.assertIn("SAME __rp1_p0_PCIE_OUT", text)
        self.assertIn("LOCATION_LINES_ONLY", text)
        self.assertIn("-.word\tLocation(rp1-hal/src/a.rs:10:5)+0x0", text)
        self.assertIn("location_lines_only=1", text)

    def test_unnamed_bytes_hash_the_same_at_another_alignment(self):
        out = io.StringIO()
        new = build(self.dir.name, "new", text_pad=1)
        self.assertTrue(identity.compare(self.base, new, ["__rp1_p0_PCIE_OUT"], out), out.getvalue())
        out = io.StringIO()
        new = build(self.dir.name, "new", text_pad=1).read_bytes()
        changed = new.replace(b"OSPMFifo", b"OSPMFifa")
        path = Path(self.dir.name, "changed.elf")
        path.write_bytes(changed)
        self.assertFalse(identity.compare(self.base, path, ["__rp1_p0_PCIE_OUT"], out))

    def test_a_location_column_is_never_allowed(self):
        new = build(self.dir.name, "new", column=6)
        out = io.StringIO()
        self.assertFalse(identity.compare(self.base, new, ["__rp1_p0_PCIE_OUT"], out,
                                          allow_location_lines=True))
        self.assertIn("DIFFERENT __rp1_p0_PCIE_OUT", out.getvalue())

    def test_a_missing_root_fails(self):
        out = io.StringIO()
        self.assertFalse(identity.compare(self.base, self.base, ["absent"], out))
        self.assertIn("MISSING absent", out.getvalue())


if __name__ == "__main__":
    unittest.main()
