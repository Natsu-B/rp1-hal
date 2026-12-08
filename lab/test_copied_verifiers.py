#!/usr/bin/env python3
"""Hardware procedures copy these lab scripts into a campaign directory and run the copies there.

Each copy must load in a directory that holds only the files a procedure copies with it, so none
of them may import lab/labverify or any other lab module that is not copied alongside.
"""

from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

LAB = Path(__file__).parent

# Each group: (file in lab/, name in the campaign directory). Files copied together share a group.
COPIES = [
    [("pio-dma-parity/verify.py", "verify.py"), ("pio-dma-parity/verify-tx.py", "verify-tx.py")],
    [("pio-deadman/verify.py", "verify.py"), ("pio-deadman/command.py", "command.py")],
    [("s1a-premises/verify.py", "verify.py"), ("s1a-premises/command.py", "command.py")],
    [("spi-tail/harness/verify.py", "verify.py"), ("verify-irq.py", "verify_irq.py")],
    [("dma-irq-parity/verify.py", "verify.py"), ("dma-irq-parity/stack_bound.py", "stack_bound.py")],
    [("v7/verify.py", "verify-v7.py")],
] +[[(path, Path(path).name)] for path in (
    "edge-observer/observe.py",
    "i2c-target/verify.py",
    "irq-priority/clock-load.py",
    "pio-irq-parity/verify.py",
    "pwm-loopback/verify-reload.py",
    "safe-outputs/verify.py",
    "scmi-latency/analyse.py",
    "scmi-preempt/analyse.py",
    "scmi-preempt/collect.py",
    "scmi-relay/trace.py",
    "scmi-relay/verify.py",
    "spi-tail/harness/verify-loaded.py",
    "spi-tail/harness/verify-phase.py",
    "verify-adc-parity.py",
    "verify-delay.py",
    "verify-i2c-parity.py",
    "verify-irq.py",
    "verify-ping.py",
    "verify-spi-parity.py",
    "verify-v7-baselines.py",
)]

# These read their input at the top level rather than in a `__main__` block, so loading one goes on
# to the missing input once its imports and sibling modules have loaded.
TOP_LEVEL = {"spi-tail/harness/verify.py", "spi-tail/harness/verify-phase.py"}
MISSING = "missing-input"
# Runs a script's top level (imports and definitions) as `python3 SCRIPT MISSING` would, without
# its `__main__` block.
LOAD = "import runpy, sys; sys.path.insert(0, '.'); sys.argv = sys.argv[1:]; runpy.run_path(sys.argv[0], run_name='copied')"
IMPORT = re.compile(r"^\s*(import|from)\s+labverify\b", re.M)


class CopiedVerifiers(unittest.TestCase):
    def test_each_copy_loads_on_its_own(self):
        for group in COPIES:
            for source, _ in group:
                with self.subTest(source):
                    self.assertIsNone(IMPORT.search((LAB / source).read_text()), "imports lab/labverify")
            with tempfile.TemporaryDirectory() as d:
                for source, name in group:
                    Path(d, name).write_bytes((LAB / source).read_bytes())
                for source, name in group:
                    with self.subTest(source, loads=name):
                        result = subprocess.run([sys.executable, "-I", "-c", LOAD, name, MISSING], cwd=d,
                                                capture_output=True, text=True)
                        if source in TOP_LEVEL:
                            self.assertNotRegex(result.stderr, r"ImportError|ModuleNotFoundError|\.py'")
                        else:
                            self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
