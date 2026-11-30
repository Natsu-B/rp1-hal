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
                tmax=1050 if kind == "timeout" else 0, rmin=0 if kind == "pair" else 400,
                rmax=0 if kind == "pair" else 2000, elapsed=1000,
            )
            row["hash"] = GATE.checksum(row)
            lines.append("D_IRQ_ROW " + " ".join(f"{k}={v}" for k, v in row.items()))
        lines.append(f"D_IRQ_STACK core=1 run={run} owner_free=512 peer_free=1024")
        if suite == "recovery":
            lines.append(f"D_IRQ_TIME core=1 run={run} n=100 acks=100 min=200 max=800 step=300")
            lines.append(f"D_IRQ_WAIT core=1 run={run} async=0 drain=100 now=0 irq=0 expired=0")
            lines.append(f"D_IRQ_WAIT core=1 run={run} async=1 drain=0 now=0 irq=100 expired=0")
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


def returns(lines, mode, **counts):
    """Set how the cancel-tx waits of one mode ended, with the row's wait count to match."""
    edited = edit(lines, "cancel-tx", mode, wait=counts["irq"])
    values = " ".join(f"{name}={counts.get(name, 0)}" for name in ("drain", "now", "irq", "expired"))
    which = int(mode == "async")
    return [GATE.re.sub(rf"^(D_IRQ_WAIT .*async={which}) .*", rf"\1 {values}", line) for line in edited]


class GateTests(unittest.TestCase):
    def check(self, lines, suite="transfer"):
        with contextlib.redirect_stdout(io.StringIO()) as out:
            GATE.verify("\n".join(lines), 1, suite)
        return out.getvalue()

    def test_each_suite_needs_its_own_rows(self):
        for suite, other in (("transfer", "recovery"), ("recovery", "transfer")):
            self.check(fixture(suite), suite)
            with self.assertRaises(ValueError):
                self.check(fixture(suite), other)

    def test_recovery_and_pair_rows_are_required_in_both_modes(self):
        lines = fixture("recovery")
        kinds = ("pair", "timeout", "cancel", "cancel-reuse", "cancel-tx", "stop", "fault", "fault-reuse")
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

    def test_a_cancel_without_a_wait_is_reported_as_unproven(self):
        lines = fixture("recovery")
        report = self.check(edit(lines, "cancel", "async", wait=0, wake=0), "recovery")
        self.assertEqual(report.count("kind=cancel mode=async n=100 wait=0"), 2)
        self.assertIn("wait after cancel unproven", report)
        report = self.check(returns(lines, "wfe", drain=50, now=10, irq=40), "recovery")
        self.assertNotIn("wait after cancel unproven", report)
        self.assertIn("kind=cancel-tx mode=wfe n=100 wait=40", report)
        some = returns(lines, "async", drain=60, irq=40)
        self.check(edit(some, "cancel-tx", "async", wake=100), "recovery")
        with self.assertRaises(ValueError):
            self.check(edit(some, "cancel-tx", "async", wake=101), "recovery")

    def test_only_an_irq_counts_as_a_wait_after_a_cancel(self):
        lines = fixture("recovery")
        for split in (dict(now=100), dict(expired=100), dict(drain=30, now=30, expired=40)):
            report = self.check(returns(lines, "wfe", irq=0, **split), "recovery")
            self.assertIn("kind=cancel-tx mode=wfe n=100 wait=0", report)
            self.assertIn("wait after cancel unproven", report)
        bad = (
            returns(lines, "wfe", drain=50, irq=51),
            returns(lines, "async", irq=99, expired=1),
            # The row and the split must agree on what IRQ40 ended.
            edit(returns(lines, "wfe", drain=60, irq=40), "cancel-tx", "wfe", wait=100),
            [line for line in lines if not line.startswith("D_IRQ_WAIT") or "async=1" in line],
        )
        for variant in bad:
            with self.assertRaises(ValueError):
                self.check(variant, "recovery")

    def test_an_ack_that_starts_after_the_measured_step_is_rejected(self):
        lines = fixture("recovery")
        with self.assertRaises(ValueError):
            self.check([line.replace("acks=100", "acks=99") for line in lines], "recovery")

    def test_stack_headroom_is_required_on_both_cores(self):
        lines = fixture("transfer")
        self.assertEqual(GATE.STACK_MARGIN, {0: (1020, 324), 1: (380, 964)})
        self.assertIn("stack_free=512,1024 stack_margin=380,964", self.check(lines))
        self.check([line.replace("=512 peer_free=1024", "=380 peer_free=964") for line in lines])
        for change in ("owner_free=379", "peer_free=963"):
            key = change.split("=")[0]
            bad = [GATE.re.sub(f"{key}=\\d+", change, line) for line in lines]
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.check(bad)
        with self.assertRaises(ValueError):
            self.check([line for line in lines if not line.startswith("D_IRQ_STACK")])

    def test_the_result_line_carries_what_is_unproven(self):
        lines = fixture("recovery")
        report = self.check(lines, "recovery").splitlines()[-1]
        # WFE cancel-tx has no wait in the fixture.
        self.assertEqual(report, "D_IRQ_RESULT core=1 suite=recovery pass=1 unproven=2")
        none = returns(lines, "wfe", irq=100)
        report = self.check(none, "recovery").splitlines()[-1]
        self.assertEqual(report, "D_IRQ_RESULT core=1 suite=recovery pass=1 unproven=0")
        missing = edit(none, "cancel", "async", wait=0, wake=0)
        self.assertTrue(self.check(missing, "recovery").endswith("unproven=2\n"))
        slow = [line.replace("max=800 step", "max=4000 step") for line in none]
        report = self.check(slow, "recovery")
        self.assertIn("EXCEEDS the 20 us Drop bound", report)
        self.assertTrue(report.endswith("unproven=2\n"))
        self.assertTrue(self.check(fixture("transfer")).endswith("unproven=0\n"))

    def test_times_are_required(self):
        lines = fixture("recovery")
        for change in (("n=100 acks", "n=99 acks"), ("min=200", "min=0"), ("max=800", "max=100")):
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.check([line.replace(*change) for line in lines], "recovery")
        with self.assertRaises(ValueError):
            self.check([line for line in lines if not line.startswith("D_IRQ_TIME")], "recovery")
        for kind, rmin in (("stop", 0), ("pair", 1)):
            with self.subTest(kind=kind), self.assertRaises(ValueError):
                self.check(edit(lines, kind, "wfe", rmin=rmin), "recovery")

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
