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
# by `bl`, and a function nothing reaches.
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
.section .bss.state,"aw",%nobits
.space {bss_pad}
.type state,%object
state: .space 8
.size state, 8
"""
BASE = dict(
    mmio="0x40008008", pad=2, helper="adds r0, #1", helper_name="helper", unreached="nop", bss_pad=4
)

TOOLS = all(shutil.which(t) for t in ("arm-none-eabi-as", "arm-none-eabi-ld", identity.OBJDUMP))


def build(directory, name, **changes):
    values = dict(BASE, **changes)
    source = Path(directory, f"{name}.s")
    source.write_text(SOURCE.format(**values))
    obj, elf = source.with_suffix(".o"), Path(directory, f"{name}.elf")
    subprocess.run(["arm-none-eabi-as", "-mcpu=cortex-m3", "-o", obj, source], check=True)
    subprocess.run(
        ["arm-none-eabi-ld", "-e", "__rp1_p0_PROC_MISC", "-Ttext=0x20000000",
         "-Tbss=0x10002000", "-o", elf, obj],
        check=True,
    )
    return elf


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

    def test_a_missing_root_fails(self):
        out = io.StringIO()
        self.assertFalse(identity.compare(self.base, self.base, ["absent"], out))
        self.assertIn("MISSING absent", out.getvalue())


if __name__ == "__main__":
    unittest.main()
