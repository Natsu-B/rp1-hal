#!/usr/bin/env python3
"""A comma in an unquoted flow mapping splits a value into another key, so a row loses it."""
from pathlib import Path
import unittest

import yaml

CI = Path(__file__).parents[1] / ".github/workflows/ci.yml"
KEYS = {"package", "crate", "name", "features", "profile", "alarm", "gpio_priority", "schema", "budget", "stack"}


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

    def test_ping_ci_expects_note_three(self):
        text = CI.read_text()
        workflow = yaml.safe_load(text)
        firmware = workflow["jobs"]["firmware"]
        ping = [row for row in rows(text) if row.get("crate") == "ping-firmware"]
        self.assertTrue({"ping-test", "ping-poll"} <= {row["name"] for row in ping})
        self.assertTrue(all(row.get("schema", "3") == "3" for row in ping))
        schema = next(step for step in firmware["steps"] if step.get("name") == "Check the link NOTE schema")
        self.assertRegex(schema["run"], r"--require-schema .*3")

    def test_the_check_prints_the_size_report(self):
        source = (CI.parents[2] / "cargo-rp1/src/main.rs").read_text()
        self.assertIn("STATIC: image {}/49152 B, ISRAM {}/8192 B, DSRAM {}/8192 B (", source)

    def test_an_unquoted_comma_fails(self):
        text = CI.read_text().replace("'--features proc0,recovery'", "--features proc0,recovery")
        with self.assertRaisesRegex(ValueError, "recovery"):
            check(text)


if __name__ == "__main__":
    unittest.main()
