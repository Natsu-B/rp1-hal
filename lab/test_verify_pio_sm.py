import importlib.util
from pathlib import Path
import re
import unittest

LAB = Path(__file__).parent / "pio-sm-parity"
spec = importlib.util.spec_from_file_location("pio_sm_verify", LAB / "verify.py")
verify = importlib.util.module_from_spec(spec)
spec.loader.exec_module(verify)


class Bounds(unittest.TestCase):
    def test_the_pindirs_decay_is_the_firmwares(self):
        source = (LAB / "src/wave.rs").read_text()
        found = re.findall(r"const PINDIRS_DECAY_NS: \(u32, u32\) = \(([\d_]+), ([\d_]+)\);", source)
        self.assertEqual(len(found), 1, found)
        self.assertEqual(tuple(int(n) for n in found[0]), verify.PINDIRS_DECAY_NS)


if __name__ == "__main__":
    unittest.main()
