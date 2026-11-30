#!/usr/bin/env python3
"""Host tests of scmi-latency/analyse.py and collect.py with invented traces."""
import re
import sys
import unittest
from pathlib import Path

LAB = Path(__file__).parent / "scmi-latency"
sys.path.insert(0, str(LAB))
import analyse as a  # noqa: E402
import collect  # noqa: E402

NONCE = "1a2b3c4d"
STAMP = 8
RATE_GET, RATE_SET, CONFIG_SET = (0x14 << 10 | m for m in (6, 5, 7))
EDGE_WIDTH = 60
# Cycle count at the first edge: the 24-bit counter wraps inside most batches.
ORIGIN = a.WRAP - 40_000
FIRST_TICK = 0xFFFF_FF00


def cyc(time):
    """`time` is in cycles since the first edge of the batch."""
    return (ORIGIN + time) % a.WRAP


def tick(time):
    return (FIRST_TICK + time // a.CYCLES_PER_US) % (1 << 32)


class Trace:
    """Builds batches of 100 requests, 60 us apart by default."""

    def __init__(self):
        self.batches = []
        self.seq = self.busy = self.alarms = 0

    def batch(self, mode, peer, span=1_000, gap=12_000, count=100, overlap_cost=12, header=RATE_GET):
        requests, alarms = [], []
        time = 5_000
        for i in range(count):
            self.seq += 1
            self.busy += 1
            nested = mode == 1 and i % 2 == 0
            length = span + STAMP + (300 if nested else 0)
            flags = 1 | (int(nested) << 8) | ((10 << 24) if mode else 0)
            request = [self.seq - 1, header, i % 12, 0, flags]
            requests += [*request, cyc(time), cyc(time + length), tick(time - 30)]
            if mode == 1:
                self.alarms += 1
                at = time + 400 if nested else time + 4_000
                at -= at % a.CYCLES_PER_US
                start = at + 70 + (overlap_cost if nested else 0)
                word = (self.seq - 1) | int(nested) << 31
                alarms += [word, tick(at), cyc(start), cyc(start + 300)]
            time += gap
        header_words = [*a.LAYOUT, collect.STOPPED, mode, peer, len(self.batches)]
        for edge in (0, time + 1_000 - time % a.CYCLES_PER_US):
            lo = (ORIGIN + edge - EDGE_WIDTH // 2) % a.WRAP
            header_words += [tick(edge), lo, (lo + EDGE_WIDTH) % a.WRAP]
        header_words += [STAMP, STAMP + 2, self.seq, self.busy, self.seq, 0, self.alarms, self.alarms, 0]
        header_words += [0] * (a.HEADER_WORDS - len(header_words))
        self.batches.append(a.parse(a.pack(header_words, requests, 0, alarms, 0)))
        return self.batches[-1]

    def uart(self):
        shared = f"entries57={self.seq} busy57={self.busy} lost57=0"
        return (
            f"SCMI_LAT_READY nonce={NONCE} stamp_min=8 stamp_max=10\r\n"
            f"SCMI_LAT_SHARED core=0 {shared}\r\nSCMI_LAT_SHARED core=1 {shared}\r\n"
            f"SCMI_LAT_END nonce={NONCE} batches={len(self.batches)}\r\n"
        )


def full(**changes):
    trace = Trace()
    for mode in (0, 1):
        for peer in a.PEERS:
            for _ in range(100):
                trace.batch(mode, peer, **changes)
    return trace


def failures(trace, bounds="baseline", uart=None):
    return a.analyse(trace.batches, trace.uart() if uart is None else uart, bounds).failures


class Analyse(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.good = full()

    def test_a_complete_run_passes_and_subtracts_the_stamp(self):
        run = a.analyse(self.good.batches, self.good.uart(), "irq57")
        self.assertEqual(run.failures, [])
        self.assertEqual(set(run.spans[0, 1, "RATE_GET linux"]), {1_000})
        # The nested table has the alarm's time removed.
        self.assertEqual({round(v) for v in run.nested[1, 1, "RATE_GET linux"]}, {1_000})
        self.assertEqual(max(run.differences[2]), 12)

    def test_message_names(self):
        request = a.Request(0, RATE_SET, (9, 3), True, 0, 0, 0, 0, 0, 0)
        self.assertEqual(request.name, "RATE_SET fixed")
        request.args = (9, 4)
        self.assertEqual(request.name, "RATE_SET linux")
        request.header = 0x10 << 10 | 3
        self.assertEqual(request.name, "BASE")
        request.busy = False
        self.assertEqual(request.name, "no request")

    def test_lost_record_missing_entry_and_missing_batch(self):
        trace = full()
        trace.batches[3].lost = 1
        trace.batches[4].requests.pop(50)
        del trace.batches[5]
        text = "\n".join(failures(trace))
        self.assertIn("batch 3: 1 records lost", text)
        self.assertIn("batch 4: IRQ57 entry not recorded", text)
        self.assertIn("batches missing", text)

    def test_too_few_requests_or_overlaps(self):
        trace = Trace()
        for mode in (0, 1):
            for peer in a.PEERS:
                trace.batch(mode, peer)
        text = "\n".join(failures(trace))
        self.assertIn("mode 1 peer isram: 100 requests", text)
        self.assertIn("peer wfe: 50 overlaps", text)
        self.assertIn("no batches", "\n".join(a.analyse([], "", "baseline").failures))

    def test_an_overlap_that_delays_the_alarm_fails(self):
        self.assertEqual(failures(full(overlap_cost=a.OVERLAP_LIMIT)), [])
        text = "\n".join(failures(full(overlap_cost=a.OVERLAP_LIMIT + 1)))
        self.assertIn("peer sram: overlap adds 201", text)

    def test_stamp_cost_and_missed_alarm(self):
        trace = Trace()
        batch = trace.batch(1, 0)
        batch.header[a.STAMP_MAX] = a.STAMP_LIMIT + 1
        batch.header[a.MISSED] = 1
        batch.header[a.ARMS] += 1
        text = "\n".join(failures(trace))
        self.assertIn("stamp cost 61", text)
        self.assertIn("1 alarms missed", text)
        self.assertIn("an armed alarm did not run", text)

    def test_irq57_bounds_apply_to_peer_and_message(self):
        # 1,601 cycles is above the WFE maximum and below the SRAM one.
        text = "\n".join(failures(full(span=1_601), "irq57"))
        self.assertIn("peer wfe: max 1601", text)
        self.assertNotIn("peer sram: max", text)
        self.assertEqual(failures(full(span=1_601)), [])
        # RATE_SET has only the bound of every request.
        self.assertEqual(
            failures(full(span=3_000, gap=40_000, header=RATE_SET), "irq57"),
            [f"peer {name}: no RATE_GET or CONFIG_SET" for name in ("wfe", "sram")],
        )

    def test_occupancy_of_one_millisecond(self):
        spans = [(i * 10_000, i * 10_000 + 2_000) for i in range(50)]
        self.assertEqual(a.occupancy(spans), 40_000)
        self.assertEqual(a.occupancy([(0, 300_000)]), 200_000)
        self.assertEqual(a.occupancy([(0, 100), (199_950, 200_050)]), 150)
        self.assertEqual(a.occupancy([(5, 10), (500_000, 500_001)]), 5)
        text = "\n".join(failures(full(gap=8_000), "irq57"))
        self.assertIn("peer wfe: 25200 cycles in 1 ms", text)

    def test_clock_disagreement_is_not_scored(self):
        for index, change in ((a.EDGE_END + 1, 200), (a.EDGE_BEGIN + 1, 20_000)):
            trace = Trace()
            header = trace.batch(0, 0).header
            for word in (index, index + 1):
                header[word] = (header[word] + change) % a.WRAP
            self.assertRegex("\n".join(failures(trace)), "disagree")

    def test_uart_needs_both_cores_and_the_end(self):
        uart = self.good.uart()
        other = uart.replace("core=1 entries57=", "core=1 entries57=9")
        self.assertIn("the cores read different shared counters", failures(self.good, uart=other))
        one = re.sub("SCMI_LAT_SHARED core=1[^\n]*\n", "", uart)
        self.assertIn("a core did not report the shared counters", failures(self.good, uart=one))
        self.assertIn("incomplete UART log", failures(self.good, uart=uart.split("SCMI_LAT_END")[0]))
        self.assertIn("incomplete UART log", failures(self.good, uart=uart.replace("batches=6", "batches=5")))

    def test_truncated_batch(self):
        with self.assertRaisesRegex(a.Bad, "record count"):
            a.parse(a.pack([*a.LAYOUT, *[0] * 25], [0] * 8, 0, [], 0) + bytes(4))
        with self.assertRaisesRegex(a.Bad, "layout"):
            a.parse(bytes(256))


class Collect(unittest.TestCase):
    def test_drains_both_rings_across_the_wrap(self):
        words = [0] * (collect.SRAM_SIZE // 4)
        base = 0x4F30 // 4
        words[collect.DESCRIPTOR // 4] = collect.SRAM_BASE + 0x4F30
        words[base : base + len(a.LAYOUT)] = a.LAYOUT
        ring = base + a.HEADER_WORDS
        words[ring : ring + 3] = [258, 255, 0]  # head, tail, lost
        for index, seq in ((255, 7), (0, 8), (1, 9)):
            words[ring + 3 + index * 8] = seq
        alarms = ring + 3 + a.RECORDS * 8
        words[alarms : alarms + 3] = [2, 1, 5]
        words[alarms + 3 + 4] = 0x8000_0009
        fixture = collect.Fixture(words)
        batch = a.parse(fixture.batch())
        self.assertEqual([r.seq for r in batch.requests], [7, 8, 9])
        self.assertEqual([(r.seq, r.nested) for r in batch.alarms], [(9, True)])
        self.assertEqual(batch.lost, 5)
        self.assertEqual((words[ring + 1], words[alarms + 1]), (258, 2))

    def test_layout_matches_the_firmware(self):
        source = (LAB / "src/shared.rs").read_text()
        consts = {name: int(value) for name, value in re.findall(r"pub const (\w+): usize = (\d+);", source)}
        for name in ("STATE", "MODE", "PEER", "BATCH", "EDGE_BEGIN", "EDGE_END", "STAMP_MIN", "STAMP_MAX"):
            self.assertEqual(getattr(a, name), consts[name], name)
        for name in ("ENTRIES57", "BUSY57", "REQUESTS", "ENTRIES53", "ENTRIES_ALARM", "ARMS", "MISSED"):
            self.assertEqual(getattr(a, name), consts[name], name)
        self.assertEqual(a.HEADER_WORDS, consts["COUNT"])
        self.assertIn(f"const RECORDS: usize = {a.RECORDS};", source)
        self.assertIn(f"pub requests: Ring<{a.REQUEST_WORDS}>", source)
        self.assertIn(f"pub alarms: Ring<{a.ALARM_WORDS}>", source)
        main = (LAB / "src/main.rs").read_text()
        for name in ("RUN", "STOP", "FINISH"):
            value = int(re.search(rf"const {name}: u32 = (\w+);", main)[1].replace("_", ""), 16)
            self.assertEqual(getattr(collect, name), value)

    def test_a_missing_fixture_is_refused(self):
        with self.assertRaisesRegex(RuntimeError, "descriptor"):
            collect.Fixture([0] * (collect.SRAM_SIZE // 4))


if __name__ == "__main__":
    unittest.main()
