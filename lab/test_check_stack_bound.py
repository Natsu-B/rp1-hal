#!/usr/bin/env python3
"""check-stack-bound.py accepts only a bound within the limit. Runs a stand-in for stack-paths."""
import importlib.util
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

import yaml

REPO = Path(__file__).parents[1]
SCRIPT = REPO / "lab/check-stack-bound.py"
spec = importlib.util.spec_from_file_location("check_stack_bound", SCRIPT)
tool = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tool)

SETUP = "stack_fault_setup=PASS\n"
ROOT = "stack root=f vector=irq57 bytes=584\n"


def result(s_plat, margin=768):
    return f"{SETUP}{ROOT}stack_static=PASS s_plat={s_plat} h57=584 margin={margin} stack0=2816\n"


class Bound(unittest.TestCase):
    def test_the_limit_is_inclusive(self):
        self.assertEqual(tool.bound(result(740), 0), 740)
        self.assertEqual(tool.bound(result(768), 0), 768)
        with self.assertRaisesRegex(tool.NoBound, "exceeds"):
            tool.bound(result(769), 0)
        with self.assertRaisesRegex(tool.NoBound, "exceeds the image's margin=512"):
            tool.bound(result(600, 512), 0)

    def test_a_larger_margin_does_not_raise_the_limit(self):
        self.assertEqual(tool.bound(result(740, 1024), 0), 740)
        with self.assertRaisesRegex(tool.NoBound, "exceeds 768"):
            tool.bound(result(769, 1024), 0)

    def test_everything_but_one_bound_fails(self):
        for output, code in [
            ("", 0),
            ("", 2),
            (result(740), 1),
            (result(740) + result(740), 0),
            (result(740) + result(740).splitlines()[-1], 0),
            (result(740).replace(SETUP, ""), 0),
            (result(740).replace("setup=PASS", "setup=FAIL"), 0),
            (result(740).replace("static=PASS", "static=FAIL"), 0),
            (result(740).replace("static=PASS", "static=DIAG"), 0),
            (result(740).replace(" margin=768", ""), 0),
            (SETUP + "stack_static=FAIL reason=fault-return-instruction at=f+0x58\n", 1),
            (SETUP + ROOT, 0),
        ]:
            with self.subTest(output=output, code=code), self.assertRaises(tool.NoBound):
                tool.bound(output, code)

    def test_repeated_bound_fields_fail(self):
        for output in (
            result(740).replace("margin=768", "margin=512 margin=768"),
            result(740).replace("h57=584", "h57=584 s_plat=900"),
            result(740).replace("margin=768", "margin=bad margin=768"),
        ):
            with self.subTest(output=output), self.assertRaises(tool.NoBound):
                tool.bound(output, 0)

    def test_the_reason_is_reported(self):
        failed = SETUP + "stack_static=FAIL reason=recursion at=f+0x2\n"
        with self.assertRaisesRegex(tool.NoBound, r"reason=recursion at=f\+0x2"):
            tool.bound(failed, 1)

    def test_the_limit_is_the_platform_margin(self):
        source = (REPO / "rp1-build/src/metadata.rs").read_text()
        margin = re.search(r"PLATFORM_STACK_MARGIN: usize = (\d+);", source)
        self.assertEqual(int(margin[1]), tool.LIMIT)


class Run(unittest.TestCase):
    def check(self, *outputs):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            elves = []
            for n, output in enumerate(outputs):
                elves.append(directory / f"fw{n}")
                elves[-1].write_text(output)
            stand_in = directory / "stack-paths"
            stand_in.write_text(f"#!{sys.executable}\nimport sys\nprint(open(sys.argv[1]).read())\n")
            stand_in.chmod(0o755)
            return subprocess.run(
                [sys.executable, SCRIPT, "--stack-paths", stand_in, *elves],
                capture_output=True,
                text=True,
            )

    def test_one_failure_fails_the_run(self):
        done = self.check(result(740), result(572))
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("fw0 PASS s_plat=740/768 (28 left)", done.stdout)
        for outputs in ((result(740), ""), ("", result(740))):
            done = self.check(*outputs)
            self.assertEqual(done.returncode, 1)
            self.assertIn("FAIL", done.stdout)
            self.assertIn("PASS s_plat=740", done.stdout)

    def test_ci_checks_every_budgeted_image(self):
        text = (REPO / ".github/workflows/ci.yml").read_text()
        steps = yaml.safe_load(text)["jobs"]["firmware"]["steps"]
        steps = [s for s in steps if "lab/check-stack-bound.py" in s.get("run", "")]
        self.assertEqual([s["if"] for s in steps], ["matrix.budget"])
        self.assertNotIn("continue-on-error", steps[0])


if __name__ == "__main__":
    unittest.main()
