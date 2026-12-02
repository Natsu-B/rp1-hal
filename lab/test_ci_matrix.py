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
        self.assertEqual(named["dual-core", "legacy-ping-test"]["features"], "--features legacy,ping-test")

    def test_an_unquoted_comma_fails(self):
        text = CI.read_text().replace("'--features legacy,ping-test'", "--features legacy,ping-test")
        with self.assertRaisesRegex(ValueError, "ping-test"):
            check(text)


if __name__ == "__main__":
    unittest.main()
