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



class Capture(unittest.TestCase):
    """`timed_lines` and `check_bundle` on a runner capture directory."""

    def write(self, log, chunks, boot_end=20.0):
        import json
        run = log / "continuous"
        run.mkdir()
        (run / "uart10.raw").write_bytes(b"".join(data for _, data in chunks))
        stamps, offset = [], 0
        for at, data in chunks:
            stamps.append({"port": 1, "offset": offset, "bytes": len(data), "monotonic_ns": int(at * 1e9)})
            offset += len(data)
        (run / "timestamps.jsonl").write_text("".join(json.dumps(s) + "\n" for s in stamps))
        events = [{"mono": boot_end, "kind": "esp_command_end", "command": "force-boot", "rc": 0}]
        (run / "events.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events))

    def test_a_line_takes_the_time_of_its_newline(self):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)
            self.write(log, [(1.0, b"a\nb"), (2.0, b"c\n\x1b[0md"), (3.0, b"")])
            self.assertEqual(labverify.timed_lines(log, "uart10", 1), [(1_000_000_000, "a"), (2_000_000_000, "bc")])

    def test_bundle_after_the_force_boot(self):
        line = lambda bundle: f"[rp1boot     258] bundle ok: rp1.bundle={bundle} (3 elements)\n".encode()
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)
            self.write(log, [(10.0, line("1111111111111111")), (30.0, line("2222222222222222"))])
            labverify.check_bundle(log, "2222222222222222")
            with self.assertRaisesRegex(ValueError, "booted bundle \\['2222222222222222'\\]"):
                labverify.check_bundle(log, "1111111111111111")
            with self.assertRaisesRegex(ValueError, "16 hex digits"):
                labverify.check_bundle(log, "")

        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)
            self.write(log, [(30.0, line("2222222222222222")), (31.0, line("2222222222222222"))])
            with self.assertRaisesRegex(ValueError, "booted bundle"):
                labverify.check_bundle(log, "2222222222222222")


if __name__ == "__main__":
    unittest.main()
