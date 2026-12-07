#!/usr/bin/env python3
"""Host tests of the shared verifier helpers in lab/labverify."""

from pathlib import Path
import sys
import tempfile
import unittest

import labverify


class Helpers(unittest.TestCase):
    def test_require(self):
        labverify.require(True, "unused")
        with self.assertRaisesRegex(ValueError, "^bad row$"):
            labverify.require(False, "bad row")
        with self.assertRaises(SystemExit):
            labverify.require(0, "bad row", SystemExit)

    def test_elapsed32_wraps(self):
        self.assertEqual(labverify.elapsed32(10, 15), 5)
        self.assertEqual(labverify.elapsed32(0xFFFF_FFFE, 3), 5)
        self.assertEqual(labverify.elapsed32(15, 10), (1 << 32) - 5)

    def test_clean(self):
        raw = b"\x1b[32mA=1\x1b[0m\r\n\x1b]0;title\x07B=2\0\n"
        self.assertEqual(labverify.clean(raw), "A=1\nB=2\n")

    def test_strip_printk_keeps_the_part_before_the_header(self):
        text = "A x=1\r\nROW a=1 b[   54.002] random: crng init\n=2 c=3\n[ 1.000000] all printk\n"
        self.assertEqual(labverify.strip_printk(text), "A x=1\nROW a=1 b=2 c=3\n")

    def test_fields(self):
        self.assertEqual(labverify.fields("ROW a=1 b=0x2 c=Ok(()) a=3 junk"),
                         {"a": "3", "b": "0x2", "c": "Ok(())"})

    def test_load_imports_a_hyphenated_script_and_its_sibling(self):
        with tempfile.TemporaryDirectory() as d:
            Path(d, "sibling_for_load.py").write_text("VALUE = 7\n")
            Path(d, "my-script.py").write_text("from sibling_for_load import VALUE\n")
            before = list(sys.path)
            module = labverify.load(Path(d, "my-script.py"))
            self.assertEqual(module.VALUE, 7)
            self.assertEqual(module.__name__, "my_script")
            self.assertEqual(sys.path, before)


if __name__ == "__main__":
    unittest.main()
