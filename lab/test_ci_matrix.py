#!/usr/bin/env python3
"""A comma in an unquoted flow mapping splits a value into another key, so a row loses it."""
from pathlib import Path
import re
import unittest

import yaml

CI = Path(__file__).parents[1] / ".github/workflows/ci.yml"
KEYS = {"package", "bin", "name", "features", "profile", "alarm", "gpio_priority", "note_version", "budget", "stack",
        "hot_exits"}


def rows(text):
    return yaml.safe_load(text)["jobs"]["firmware"]["strategy"]["matrix"]["include"]


def check(text):
    names = set()
    for row in rows(text):
        for key, value in row.items():
            if key not in KEYS or not isinstance(value, str):
                raise ValueError(f"unexpected {key!r}: {value!r} in {row}")
        name = row["package"], row.get("name")
        if name in names:
            raise ValueError(f"repeated row {name}")
        names.add(name)


class Matrix(unittest.TestCase):
    def test_every_row_keeps_its_arguments(self):
        text = CI.read_text()
        check(text)
        named = {(row["package"], row.get("name")): row for row in rows(text)}
        self.assertEqual(named["dma-irq-parity", "proc0-recovery"]["features"], "--features proc0,recovery")

    def test_ping_ci_expects_layout_three(self):
        text = CI.read_text()
        workflow = yaml.safe_load(text)
        firmware = workflow["jobs"]["firmware"]
        ping = [row for row in rows(text) if row["package"].startswith("ping-")]
        self.assertTrue({"ping-wake", "ping-poll"} <= {row["package"] for row in ping})
        self.assertTrue(all(row.get("note_version", "0x304") == "0x304" for row in ping))
        version = next(step for step in firmware["steps"] if step.get("name") == "Check the link NOTE version")
        self.assertRegex(version["run"], r"--require-note-version 0x304")

    def test_the_check_prints_the_size_report(self):
        root = CI.parents[2]
        source = (root / "cargo-rp1/src/main.rs").read_text()
        self.assertIn(
            "STATIC: image {}/{IMAGE_BYTES} B, ISRAM {}/{ISRAM_BYTES} B, DSRAM {}/{DSRAM_BYTES} B (",
            source,
        )
        # The limits come from rp1-proto's memory map: 48 KiB image, 8 KiB ISRAM and DSRAM.
        proto = (root / "rp1-proto/src/lib.rs").read_text()
        value = lambda name: int(re.search(rf"pub const {name}: u32 = (0x[0-9a-f_]+|[0-9_]+);", proto)[1].replace("_", ""), 0)
        self.assertEqual(value("IMAGE_END") - value("SRAM_START"), 49152)
        self.assertEqual(value("LOCAL_LEN"), 8192)
        memory = (root / "cargo-rp1/src/memory.rs").read_text()
        self.assertIn("ISRAM_START as u64..(ISRAM_START + LOCAL_LEN) as u64", memory)
        self.assertIn("DSRAM_START as u64..(DSRAM_START + LOCAL_LEN) as u64", memory)
        self.assertIn("SRAM_START as u64..IMAGE_END as u64", memory)

    def test_only_two_lab_images_may_leave_isram_on_every_tick(self):
        text = CI.read_text()
        allowed = {(row["package"], row.get("name")): row["hot_exits"] for row in rows(text) if "hot_exits" in row}
        self.assertEqual({package: value for (package, _), value in allowed.items()},
                         {"safe-outputs": "2", "scmi-preempt": "1"})
        steps = yaml.safe_load(text)["jobs"]["firmware"]["steps"]
        check = next(step for step in steps if step.get("name") == "cargo rp1 check")
        self.assertIn("--hot-exits ${{ matrix.hot_exits || '0' }}", check["run"])

    def test_an_unquoted_comma_fails(self):
        text = CI.read_text().replace("'--features proc0,recovery'", "--features proc0,recovery")
        with self.assertRaisesRegex(ValueError, "recovery"):
            check(text)


if __name__ == "__main__":
    unittest.main()
