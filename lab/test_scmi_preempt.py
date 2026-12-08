#!/usr/bin/env python3
"""Host tests of scmi-preempt/analyse.py and collect.py with invented records in the recorded format."""
import contextlib
import copy
import io
import json
import tempfile
import unittest
from pathlib import Path

import labverify

LAB = Path(__file__).parent / "scmi-preempt"
a = labverify.load(LAB / "analyse.py")
collect = labverify.load(LAB / "collect.py")

PER_KIND = 1000
STIMULI = {"rate-get": ("RATE_GET", 6), "config": ("CONFIG_SET", 7), "rate-set": ("RATE_SET", 5)}
CLOCK_ID = {"sys": 2, "uart": 1, "i2s": 11}
MODE = {"boot": 0, "thread": 0, "handler": 1, "wrapped": 2}


def header_word(message, token, protocol=0x14):
    return token << 18 | protocol << 10 | message


def batch(name, mode, stimulus, clock, messages, start_token=0, requests_before=100):
    """A consistent batch: one record per message, each with its own token."""
    wrapped = mode == "wrapped"
    records = []
    for i, (message, arg) in enumerate(messages):
        h = header_word(message, (start_token + i) % 1024)
        body = 400 + i % 50
        gap = 8 + (body if wrapped else 400 + i % 50) + 60
        records.append([gap, (i * 1000) & 0xFFFFFF, h, 0, body if wrapped else 0, 1 if wrapped else 0,
                        h if wrapped else 0, arg if wrapped else 0])
    n = len(records)
    header = [0] * 32
    header[:5] = [a.LAYOUT[0], a.LAYOUT[1], 32, 256, 8]
    header[a.MODE] = MODE[mode]
    header[a.THRESHOLD] = 64
    header[a.PASS_MIN], header[a.PASS_MAX] = 8, 12
    header[a.GAPS] = n
    header[a.REQUESTS_BEFORE], header[a.REQUESTS_AFTER] = requests_before, requests_before + n
    header[a.WRAP_ENTRIES] = n if wrapped else 0
    header[a.STAMP_MIN], header[a.STAMP_MAX] = 2, 3
    header[a.MS_CYCLES] = 200_010
    linux = None
    if mode != "boot":
        linux = {}
        for message, _ in messages:
            key = f"14:{message:02x}"
            linux[key] = linux.get(key, 0) + 1
    return {"name": name, "mode": mode, "stimulus": stimulus, "clock": clock, "actions": n, "header": header,
            "records": records, "lost": 0, "linux": linux, "trace_lost": False}


def campaign():
    batches = [batch("boot", "boot", "boot", "-", [(3, 0)] * 12 + [(4, 0)] * 12 + [(7, 4)] * 4)]
    sequence = 0
    for mode in ("thread", "handler", "wrapped"):
        for stimulus in STIMULI:
            clock = {"rate-get": "sys", "config": "uart", "rate-set": "i2s"}[stimulus]
            name, message = STIMULI[stimulus]
            if stimulus == "config":
                action = [(7, 1), (6, 1), (7, 1)]
            elif stimulus == "rate-set":
                action = [(5, 0), (6, 11)]
            else:
                action = [(6, 2)]
            total = 0
            while total < PER_KIND:
                sequence += 1
                messages = (action * 240)[:240 // len(action) * len(action)]
                batches.append(batch(f"batch-{sequence:04}", mode, stimulus, clock, messages, start_token=sequence))
                total += sum(1 for m, _ in messages if m == message)
    run = {"modes": ["thread", "handler", "wrapped"], "stimuli": list(STIMULI), "clocks": ["sys"],
           "uart": "/dev/ttyAMA1", "per_kind": PER_KIND, "pace_us": 300}
    return run, batches


def uart(batches, end=True):
    lines = ["SCMI_PREEMPT_READY nonce=1a2b3c4d threshold=64 stamp_min=2 stamp_max=3 irq57_priority=6 handler_priority=7"]
    lines += [f"SCMI_PREEMPT_BATCH seq={i} mode=0" for i in range(len(batches))]
    if end:
        lines.append(f"SCMI_PREEMPT_END nonce=1a2b3c4d batches={len(batches)}")
    return ("\r\n".join(lines) + "\r\n").encode()


def run_report(run, batches, uart_bytes=None):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        status = a.report(batches, run, uart_bytes)
    return status, out.getvalue()


class Report(unittest.TestCase):
    def setUp(self):
        self.run, self.batches = campaign()

    def test_pass(self):
        status, out = run_report(self.run, self.batches, uart(self.batches))
        self.assertEqual(status, 0, out)
        self.assertIn("SCMI_PREEMPT_REPORT result=OK", out)
        row = next(l for l in out.splitlines() if l.startswith("SCMI_PREEMPT_ROW mode=wrapped kind=RATE_GET clock=sys"))
        f = labverify.fields(row)
        self.assertEqual(f["n"], str(5 * 240))
        # held = gap - pass_min; body = body - stamp_min; outside = held - body.
        self.assertEqual(f["held_ns_min"], str(round((468 - 8) * 5)))
        self.assertEqual(f["body_ns_min"], str(round((400 - 2) * 5)))
        self.assertEqual(f["outside_body_ns_min"], str(round(62 * 5)))
        self.assertIn("SCMI_PREEMPT_ROW mode=thread kind=CONFIG_SET clock=uart", out)
        self.assertIn("SCMI_PREEMPT_ROW mode=boot kind=CLOCK_ATTRIBUTES clock=-", out)

    def test_load_round_trip(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "run.json").write_text(json.dumps(self.run))
            (d / "batches.jsonl").write_text("".join(json.dumps(b) + "\n" for b in self.batches))
            run, batches = a.load(d)
        self.assertEqual(run_report(run, batches)[0], 0)

    def mutate(self, change, expect, status=1, uart_bytes=None):
        batches = copy.deepcopy(self.batches)
        change(batches)
        got, out = run_report(self.run, batches, uart_bytes)
        self.assertEqual(got, status, out)
        self.assertIn(expect, out)

    def target(self, batches, mode="thread", stimulus="rate-get"):
        return next(b for b in batches if b["mode"] == mode and b["stimulus"] == stimulus)

    def test_lost(self):
        def change(batches):
            b = self.target(batches)
            b["records"].pop()
            b["lost"] = 1
        self.mutate(change, "lost=1")

    def test_gap_without_irq57(self):
        def change(batches):
            b = self.target(batches)
            b["header"][a.REQUESTS_AFTER] -= 1
            b["linux"]["14:06"] -= 1
        self.mutate(change, "irq57_entries=239")

    def test_linux_count(self):
        self.mutate(lambda batches: self.target(batches)["linux"].update({"14:06": 7}), "linux_transfers=7")

    def test_trace_lost(self):
        self.mutate(lambda batches: self.target(batches).update(trace_lost=True), "trace lost events")

    def test_stale_header(self):
        def change(batches):
            records = self.target(batches)["records"]
            records[5][a.HEADER_AFTER] = records[4][a.HEADER_AFTER]
        self.mutate(change, "stale header")

    def test_foreign_protocol(self):
        def change(batches):
            r = self.target(batches)["records"][3]
            r[a.HEADER_AFTER] = header_word(6, 999, protocol=0x10)
        self.mutate(change, "protocol 0x10")

    def test_wrapper_entries(self):
        self.mutate(lambda batches: self.target(batches, "wrapped")["records"][0].__setitem__(a.WRAPS, 2),
                    "2 wrapper entries in one gap")

    def test_wrapper_total(self):
        self.mutate(lambda batches: self.target(batches, "wrapped")["header"].__setitem__(a.WRAP_ENTRIES, 1),
                    "wrapper_entries=1")

    def test_wrapper_in_thread_mode(self):
        self.mutate(lambda batches: self.target(batches)["records"][0].__setitem__(a.WRAPS, 1),
                    "wrapper entries in mode thread")

    def test_wrong_clock(self):
        self.mutate(lambda batches: self.target(batches, "wrapped")["records"][0].__setitem__(a.WRAP_ARG, 5),
                    "RATE_GET for clock 5, not sys")

    def test_clock_rate(self):
        self.mutate(lambda batches: self.target(batches)["header"].__setitem__(a.MS_CYCLES, 190_000),
                    "ms_cycles=190000")

    def test_header_mode(self):
        self.mutate(lambda batches: self.target(batches)["header"].__setitem__(a.MODE, 2), "header mode 2")

    def test_pass_above_threshold(self):
        self.mutate(lambda batches: self.target(batches)["header"].__setitem__(a.PASS_MAX, 65), "pass_max=65")

    def test_layout(self):
        self.mutate(lambda batches: self.target(batches)["header"].__setitem__(1, 9), "unexpected layout")

    def test_missing_coverage(self):
        def change(batches):
            batches[:] = [b for b in batches if not (b["mode"] == "handler" and b["stimulus"] == "rate-set")]
        self.mutate(change, "SCMI_PREEMPT_MISSING handler/RATE_SET/i2s n=0", status=3)

    def test_uart_end_missing(self):
        self.mutate(lambda batches: None, "0 END lines", uart_bytes=uart(self.batches, end=False))

    def test_uart_batch_count(self):
        self.mutate(lambda batches: None, "BATCH lines", uart_bytes=uart(self.batches[:-1]))

    def test_percentile(self):
        values = list(range(1, 1001))
        self.assertEqual(a.summary(values), (1, 500, 990, 1000))


class Collector(unittest.TestCase):
    TRACE = (
        "# tracer: nop\n"
        "   python3-812 [001] ..... 120.000001: scmi_xfer_begin: pt=14 msg_id=06 seq=0001 transfer_id=10001 poll=0\n"
        "   python3-812 [001] ..... 120.000101: scmi_xfer_begin: pt=14 msg_id=07 seq=0002 transfer_id=10002 poll=0\n"
        "   python3-812 [001] ..... 120.000201: scmi_xfer_begin: pt=14 msg_id=06 seq=0003 transfer_id=10003 poll=0\n"
    )

    def test_trace_count(self):
        self.assertEqual(collect.count(self.TRACE), ({"14:06": 2, "14:07": 1}, False))
        self.assertTrue(collect.count(self.TRACE + "CPU:1 [LOST 12 EVENTS]\n")[1])

    def test_target_records(self):
        records = [[0, 0, header_word(6, i)] + [0] * 5 for i in range(3)] + [[0, 0, header_word(7, 9)] + [0] * 5]
        self.assertEqual(collect.target_records(records, 6), 3)
        self.assertEqual(collect.target_records(records, 7), 1)

    def test_drain_wraps(self):
        base = 0x100  # word index of the fixture header in the SRAM window
        words = [0] * (0x1_0000 // 4)
        words[collect.DESCRIPTOR // 4] = collect.SRAM_BASE + 4 * base
        words[base:base + 5] = [collect.MAGIC, collect.VERSION, 32, 4, 8]
        ring = base + 32
        fixture = collect.Fixture(words)
        # Head 0x1_0000_0001 wrapped to 1, tail 0xFFFF_FFFE: three records in slots 2, 3, 0.
        words[ring], words[ring + 1] = 1, 0xFFFF_FFFE
        for n, slot in enumerate((2, 3, 0)):
            words[ring + 3 + slot * 8] = 100 + n
        self.assertEqual(fixture.pending(), 3)
        self.assertEqual([r[0] for r in fixture.drain()], [100, 101, 102])
        self.assertEqual(words[ring + 1], 1)

    def test_layout_refused(self):
        words = [0] * (0x1_0000 // 4)
        words[collect.DESCRIPTOR // 4] = collect.SRAM_BASE + 0x400
        with self.assertRaises(RuntimeError):
            collect.Fixture(words)

    def test_layout_matches_firmware(self):
        """The header and record word indices are the ones src/main.rs declares."""
        source = (LAB / "src/main.rs").read_text()
        for name in ("STATE", "MODE", "BATCH", "THRESHOLD", "POLLS", "PASS_MIN", "PASS_MAX", "GAPS",
                     "REQUESTS_BEFORE", "REQUESTS_AFTER", "SPURIOUS_BEFORE", "SPURIOUS_AFTER",
                     "DUPLICATES_BEFORE", "DUPLICATES_AFTER", "WRAP_ENTRIES", "STAMP_MIN", "STAMP_MAX",
                     "MS_CYCLES", "LENGTH_US", "POLL_PASSES"):
            self.assertIn(f"pub const {name}: usize = {getattr(a, name)};", source)
        self.assertEqual(collect.W_STATE, a.STATE)
        self.assertIn('*b"SPRE"', source)
        self.assertIn(f"const VERSION: u32 = {a.LAYOUT[1]};", source)


if __name__ == "__main__":
    unittest.main()
