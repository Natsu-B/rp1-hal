#!/usr/bin/env python3
"""The placement decision needs repeated runs and a gap beyond their spread."""
import contextlib
import io
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).parent / "dma-irq-parity"))
import retirement
import verify


def log(suite, rmax):
    lines = []
    for run in (1, 2):
        for seq, (kind, channel, sm, words, mode) in enumerate(verify.expected(suite), start=1):
            row = dict.fromkeys(verify.HASH_FIELDS, 0)
            row.update(core=1, run=run, seq=seq, kind=kind, mode=mode, ch=channel, sm=sm, words=words)
            row["rmax"] = 0 if kind == "pair" else rmax(kind)
            values = " ".join(str(row[name]) for name in verify.HASH_FIELDS)
            lines.append(f"D_IRQ_ROW {kind} {mode} {values} {verify.checksum(row)}")
    return "\n".join(lines)


def logs(shared=lambda kind: 600, isram=lambda kind: 400, again=0, suite="transfer"):
    value = {"isram": isram, "shared": shared}
    return [
        (f"{suite}-p1:{placement}:{first}", log(suite, lambda kind: value[placement](kind) + extra))
        for placement in ("isram", "shared")
        for first, extra in (("idle", 0), ("loaded", again))
    ]


def pio_only(slow, fast=400):
    return lambda kind: fast if kind in retirement.MEMORY else slow


class RetirementTests(unittest.TestCase):
    def decide(self, entries):
        with tempfile.TemporaryDirectory() as work, contextlib.redirect_stdout(io.StringIO()) as out:
            arguments = []
            for n, (label, text) in enumerate(entries):
                path = Path(work) / str(n)
                path.write_text(text)
                arguments.append(f"{label}={path}")
            retirement.main(arguments)
        return out.getvalue().splitlines()[-1].split("=")[1]

    def test_a_gap_in_the_pio_rows_keeps_isram(self):
        for suite in ("transfer", "recovery"):
            self.assertEqual(self.decide(logs(shared=pio_only(600), suite=suite)), "keep")

    def test_a_tie_or_a_slower_isram_removes_it(self):
        self.assertEqual(self.decide(logs(shared=pio_only(400))), "remove")
        self.assertEqual(self.decide(logs(shared=pio_only(300))), "remove")

    def test_the_gap_must_exceed_the_spread_of_the_repeats(self):
        # 100 cycles are 500 ns, the gap is 1000 ns.
        self.assertEqual(self.decide(logs(shared=pio_only(600), again=90)), "keep")
        self.assertEqual(self.decide(logs(shared=pio_only(600), again=100)), "remove")
        self.assertEqual(retirement.judge({"isram": [100, 100], "shared": [105, 105]})[0], "even")
        self.assertEqual(retirement.judge({"isram": [100, 100], "shared": [106, 106]})[0], "faster")

    def test_one_slower_row_or_a_gap_in_memory_rows_removes_it(self):
        slower = lambda kind: 300 if kind == "rx" else pio_only(600)(kind)
        self.assertEqual(self.decide(logs(shared=slower)), "remove")
        self.assertEqual(self.decide(logs(shared=lambda kind: 600)), "remove")

    def test_every_load_needs_two_repeats_of_both_placements(self):
        entries = logs()
        for variant in (entries[:-1], entries[1:], entries[:2], []):
            with self.assertRaises(ValueError):
                self.decide(variant)

    def test_a_damaged_row_is_rejected(self):
        label, text = logs()[0]
        with self.assertRaises(ValueError):
            retirement.read([(label, text.replace(" 400 ", " 401 ", 1))])


if __name__ == "__main__":
    unittest.main()
