import unittest
from pathlib import Path

from labverify import load

verify = load(Path(__file__).with_name("verify-wire-witness.py")).verify

# Fixed sample lines for the normalized UART and guest transcript (STATIC).
LAB = ("[00000000, 00000000, 00000000, 00000000, 00000000, 00000000, 00000000, 00000000, "
       "00000000, 00000000, 00000000, 00000000, 00000000, 00000000, 00000000, 00000000]")
LOADER = f"[rp1boot     310] LAB before clear: {LAB}\n"
SAMPLE = ("WITNESS changed=0 first=0x0 old=0x0 new=0x0 "
          "force0=0 force1=0 doorbells=0 requests=0\n")
START = f"WITNESS_START mode=live-abi-1 abi=01044c52 lab={LAB}\nARMED\n"
CLIENT = "Error: Abi { firmware: 260 }\n"
ATTEMPTS = (
    "fixture: Abi { firmware: 260 }\n"
    "force: Abi { firmware: 260 }\n"
    "irq: Abi { firmware: 260 }\n"
    "lab-word: the firmware's status words are RL v260 (wire 4 layout 1), "
    "this rp1-linux reads v772 (wire 4 layout 3): build the firmware and rp1-linux from the same tree\n"
)
GOOD = START + SAMPLE + CLIENT + ATTEMPTS + SAMPLE


class Witness(unittest.TestCase):
    def test_modes(self):
        self.assertIn("R23=not-shown", verify(GOOD, "live-abi-1"))
        for mode, abi, error in [
            ("normal", "03044c52", "Note(OtherVersion { found: 772 })"),
            ("live-abi-3", "00034c52", "Abi { firmware: 3 }"),
        ]:
            boot = f"WITNESS_START mode={mode} abi={abi} lab={LAB}\nARMED\n"
            capture = boot + SAMPLE + f"Error: {error}\n" + SAMPLE
            self.assertIn(f"mode={mode}", verify(capture, mode))
            with self.assertRaises(ValueError):
                verify(capture.replace(error, "Timeout"), mode)

    def test_clear(self):
        self.assertIn("R23=not-shown", verify(LOADER + GOOD, "live-abi-1"))
        prior = LOADER.replace("00000000", "deadbeef", 1)
        self.assertIn("R23=corroborated", verify(prior + GOOD, "live-abi-1"))
        for bad in [prior[1:], prior + prior, prior.replace(", 00000000", "", 1)]:
            with self.assertRaises(ValueError):
                verify(bad + GOOD, "live-abi-1")

    def test_sequence(self):
        for bad in [
            GOOD + GOOD, GOOD.replace("ARMED\n", ""), GOOD.replace("ARMED", "ARMED\nARMED"),
            GOOD.replace("01044c52", "03044c52"), GOOD.replace("live-abi-1", "normal"),
            GOOD.replace("00000000", "00000001", 1), GOOD.replace(", 00000000", "", 1),
            GOOD.replace(CLIENT, ""), GOOD.replace(CLIENT, CLIENT * 2),
            GOOD.replace("260", "3", 1), GOOD.replace(SAMPLE, "", 1),
            GOOD.removesuffix(SAMPLE), GOOD + "WITNESS changed=0", GOOD + "SHM_READY generation=2",
            SAMPLE + GOOD, GOOD.replace(ATTEMPTS, "") + ATTEMPTS,
        ]:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                verify(bad, "live-abi-1")

    def test_each_attempt(self):
        for line in ATTEMPTS.splitlines(keepends=True):
            with self.subTest(line=line), self.assertRaises(ValueError):
                verify(GOOD.replace(line, ""), "live-abi-1")

    def test_every_sample(self):
        for field in SAMPLE.split()[1:]:
            bad = SAMPLE.replace(field, field[:-1] + "1")
            for capture in [START + bad + SAMPLE + CLIENT + ATTEMPTS + SAMPLE,
                            GOOD.replace(CLIENT, CLIENT + bad), GOOD + bad]:
                with self.subTest(field=field), self.assertRaises(ValueError):
                    verify(capture, "live-abi-1")


if __name__ == "__main__":
    unittest.main()
