#!/usr/bin/env python3
"""Gate D-IRQ rejects lost, duplicated and damaged UART summaries."""
import contextlib
import importlib.util
import io
from pathlib import Path
import unittest

SPEC = importlib.util.spec_from_file_location(
    "dma_irq_verify", Path(__file__).parent / "dma-irq-parity" / "verify.py"
)
GATE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GATE)


def fixture(suite):
    lines = [f"D_IRQ_READY core=1 suite={suite} hz=200000000 quantization_us=1"]
    for run in (1, 2):
        for seq, (key, (n, width)) in enumerate(GATE.expected(suite).items(), start=1):
            kind, channel, sm, words, mode = key
            row = dict(
                core=1, run=run, seq=seq, kind=kind, ch=channel, sm=sm, words=words,
                mode=mode, n=n, pending=n, opposite=0, notify=n * width,
                wait=n if mode == "async" else 0,
                wake=n * width if mode == "async" else 0, ack=0,
                paired=n if kind == "pair" else 0, bad=0, max=50, lo=100, hi=101,
                isr=149, tmin=1000 if kind == "timeout" else 0,
                tmax=1050 if kind == "timeout" else 0, elapsed=1000,
            )
            row["hash"] = GATE.checksum(row)
            lines.append("D_IRQ_ROW " + " ".join(f"{k}={v}" for k, v in row.items()))
        lines.append(f"D_IRQ_END core=1 run={run} rows={seq} start=0 end=30000 pass=1 error=none")
    return lines


def edit(lines, kind, mode, **changes):
    edited = []
    for line in lines:
        if line.startswith("D_IRQ_ROW "):
            row = GATE.fields(line)
            if (row["kind"], row["mode"]) == (kind, mode):
                row.update(changes)
                row["hash"] = GATE.checksum(row)
                line = "D_IRQ_ROW " + " ".join(f"{k}={v}" for k, v in row.items())
        edited.append(line)
    return edited


class GateTests(unittest.TestCase):
    def check(self, lines, suite="transfer"):
        with contextlib.redirect_stdout(io.StringIO()):
            GATE.verify("\n".join(lines), 1, suite)

    def test_each_suite_needs_its_own_rows(self):
        for suite, other in (("transfer", "recovery"), ("recovery", "transfer")):
            self.check(fixture(suite), suite)
            with self.assertRaises(ValueError):
                self.check(fixture(suite), other)

    def test_recovery_and_pair_rows_are_required_in_both_modes(self):
        lines = fixture("recovery")
        kinds = ("pair", "timeout", "cancel", "cancel-reuse", "stop", "fault", "fault-reuse")
        for kind in kinds:
            for mode in ("wfe", "async"):
                def selected(line):
                    row = GATE.fields(line)
                    return (row.get("kind"), row.get("mode")) == (kind, mode)

                kept = [line for line in lines if not selected(line)]
                self.assertEqual(len(lines) - len(kept), 2)
                with self.subTest(kind=kind, mode=mode), self.assertRaises((ValueError, KeyError)):
                    self.check(kept, "recovery")

    def test_every_request_ack_delivery_wakes_the_await(self):
        lines = fixture("transfer")
        self.check(edit(lines, "rx", "async", ack=700, wake=1700))
        for wake in (1000, 1699, 1701):
            with self.subTest(wake=wake), self.assertRaises(ValueError):
                self.check(edit(lines, "rx", "async", ack=700, wake=wake))
        with self.assertRaises(ValueError):
            self.check(edit(lines, "rx", "wfe", ack=700, wake=1))

    def test_only_a_fault_may_add_one_wake_for_its_stop(self):
        lines = fixture("recovery")
        self.check(edit(lines, "fault", "async", wake=200), "recovery")
        for wake in (99, 201):
            with self.subTest(wake=wake), self.assertRaises(ValueError):
                self.check(edit(lines, "fault", "async", wake=wake), "recovery")
        for kind in ("stop", "cancel-reuse", "fault-reuse"):
            with self.subTest(kind=kind), self.assertRaises(ValueError):
                self.check(edit(lines, kind, "async", wake=101), "recovery")

    def test_a_cancel_body_may_skip_its_wait_but_not_a_wake(self):
        lines = fixture("recovery")
        good = (dict(wait=0, wake=0), dict(wait=60, wake=60), dict(wait=60, ack=30, wake=90))
        bad = (dict(wait=60, wake=59), dict(wait=60, ack=30, wake=91), dict(wait=101, wake=101))
        for row in good:
            self.check(edit(lines, "cancel", "async", **row), "recovery")
        for row in bad:
            with self.subTest(row=row), self.assertRaises(ValueError):
                self.check(edit(lines, "cancel", "async", **row), "recovery")

    def test_every_other_await_must_have_waited(self):
        for suite, kind in (("transfer", "rx"), ("recovery", "stop"), ("recovery", "fault")):
            lines = fixture(suite)
            with self.subTest(kind=kind), self.assertRaises(ValueError):
                self.check(edit(lines, kind, "async", wait=99), suite)
            with self.subTest(kind=kind), self.assertRaises(ValueError):
                self.check(edit(lines, kind, "wfe", wait=1), suite)

    def test_complete_pair_of_runs(self):
        self.check(fixture("transfer"))

    def test_missing_repeated_or_damaged_row(self):
        lines = fixture("transfer")
        variants = (
            lines[:1] + lines[2:],
            lines[:2] + lines[1:],
            [lines[0], lines[1].replace("pending=1000", "pending=900"), *lines[2:]],
        )
        for variant in variants:
            with self.subTest(variant=variant[1][:60]), self.assertRaises((ValueError, KeyError)):
                self.check(variant)

    def test_wrong_channel_counts_even_with_intact_checksum(self):
        lines = fixture("transfer")
        row = GATE.fields(lines[1])
        row["bad"] = 1
        row["hash"] = GATE.checksum(row)
        lines[1] = "D_IRQ_ROW " + " ".join(f"{k}={v}" for k, v in row.items())
        with self.assertRaises(ValueError):
            self.check(lines)

    def test_terminal_bracket_includes_timer_quantization(self):
        lines = fixture("transfer")
        row = GATE.fields(lines[1])
        row["hi"] = int(row["lo"]) + GATE.LIMIT
        row["hash"] = GATE.checksum(row)
        lines[1] = "D_IRQ_ROW " + " ".join(f"{k}={v}" for k, v in row.items())
        with self.assertRaises(ValueError):
            self.check(lines)

    def test_case_limit_applies_inside_a_longer_corpus(self):
        lines = fixture("transfer")
        lines = [line.replace("end=30000 ", "end=120000000 ") for line in lines]
        self.check(lines)
        row = GATE.fields(lines[1])
        row["elapsed"] = GATE.CASE_LIMIT + 1
        row["hash"] = GATE.checksum(row)
        lines[1] = "D_IRQ_ROW " + " ".join(f"{k}={v}" for k, v in row.items())
        with self.assertRaises(ValueError):
            self.check(lines)


if __name__ == "__main__":
    unittest.main()
