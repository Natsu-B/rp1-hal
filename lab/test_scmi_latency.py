#!/usr/bin/env python3
"""Host tests of scmi-latency/analyse.py and collect.py with invented traces."""
import contextlib
import io
import json
import re
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

LAB = Path(__file__).parent / "scmi-latency"
import labverify

collect = labverify.load(LAB / "collect.py")
a = collect.analyse  # the module collect.py reads its layout from

NONCE = "1a2b3c4d"
STAMP = 8
BASE = 0x10 << 10 | 3
CLOCK_ATTRIBUTES, RATE_DESCRIBE, RATE_SET, RATE_GET, CONFIG_SET = (0x14 << 10 | m for m in range(3, 8))
HEAVY = [BASE] * 5 + [CLOCK_ATTRIBUTES] * 12 + [RATE_DESCRIBE] * 12 + [CONFIG_SET] * 4
LOAD = [RATE_SET] * 8
META = {"load_command": "true", "load_repeats": 1, "heavy_peer": 0}
EDGE_WIDTH = 60
# Cycle count at the first edge: the 24-bit counter wraps inside most batches.
ORIGIN = a.WRAP - 40_000
FIRST_TICK = 0xFFFF_FF00


def cyc(time):
    """`time` is in cycles since the first edge of the batch."""
    return (ORIGIN + time) % a.WRAP


def tick(time):
    return (FIRST_TICK + time // a.CYCLES_PER_US) % (1 << 32)


V2_LAYOUT, LEGACY_LAYOUT = a.EARLIER_LAYOUTS


class Trace:
    def __init__(self, peer=0, layout=a.LAYOUT):
        self.layout = layout
        self.peer = peer  # condition of the boot batch
        self.batches = []
        self.seq = self.busy = self.alarms = 0

    def header(self, mode, peer, sequence, end):
        words = [*self.layout, collect.STOPPED, mode, peer, sequence]
        for edge in (0, end):
            lo = (ORIGIN + edge - EDGE_WIDTH // 2) % a.WRAP
            words += [tick(edge), lo, (lo + EDGE_WIDTH) % a.WRAP]
        # The product also served 5 requests before the fixture's wrapper was in place.
        requests = min(self.busy + 5, a.REQUESTS_MAX)
        words += [STAMP, STAMP + 2, self.seq, self.busy, requests, 0, self.alarms, self.alarms, 0]
        if self.layout == a.LAYOUT:
            words.append(min(end // a.CYCLES_PER_US, 0xFFFF_FFFF))
        return words + [0] * (a.HEADER_WORDS - len(words))

    def batch(
        self,
        mode,
        peer,
        span=1_000,
        gap=12_000,
        headers=(RATE_GET,) * 100,
        overlap_cost=12,
        phases=None,
        outside=True,
        rate_clock=11,
        clock=None,
        alarm_delay=70,
    ):
        requests, alarms = [], []
        time = 5_000
        for i, header in enumerate(headers):
            self.seq += 1
            self.busy += 1
            nested = mode == 1 and (i % 2 == 0 or not outside)
            length = span + STAMP + (300 if nested else 0)
            args = (0, rate_clock) if header == RATE_SET else (i % 12 if clock is None else clock, 0)
            flags = 1 | (int(nested) << 8) | ((10 << 24) if mode else 0)
            request = [self.seq - 1, header, *args, flags]
            end = time + length
            requests += [*request, cyc(time), cyc(end), tick(time - 30)]
            if self.layout[4] == a.REQUEST_WORDS:
                requests += [(tick(end + 10) - tick(time - 30)) % (1 << 32)]
            if mode == 1:
                self.alarms += 1
                offset = (self.seq * 53 % span) if phases is None else phases
                at = time + offset if nested else time + 4_000
                at -= at % a.CYCLES_PER_US
                start = at + alarm_delay + (overlap_cost if nested else 0)
                word = (self.seq - 1) | int(nested) << 31
                alarms += [word, tick(at), cyc(start), cyc(start + 300)]
                if self.layout == a.LAYOUT:
                    alarms.append(tick(start + 310))
            time += gap + 10 * (i % 20)
        end = time + 1_000 - time % a.CYCLES_PER_US
        header_words = self.header(mode, peer, len(self.batches), end)
        self.batches.append(a.parse(a.pack(header_words, requests, 0, alarms, 0)))
        return self.batches[-1]

    def final(self):
        words = self.header(0, 0, len(self.batches) - 1, 1_000)
        return a.parse(a.pack(words, [], 0, [], 0))

    def uart(self):
        requests = min(self.busy + 5, a.REQUESTS_MAX)
        shared = (
            f"entries57={self.seq} busy57={self.busy} requests={requests} entries53=0 "
            f"alarms={self.alarms} arms={self.alarms} missed=0 lost57=0 lost_alarm=0"
        )
        return (
            "SCMI_LAT_IRQ irq=26 priority=2 enabled=1\r\n"
            "SCMI_LAT_IRQ irq=53 priority=0 enabled=1\r\n"
            "SCMI_LAT_IRQ irq=57 priority=6 enabled=1\r\n"
            f"SCMI_LAT_READY nonce={NONCE} boot_peer={self.peer} stamp_min=8 stamp_max=10\r\n"
            f"SCMI_LAT_SHARED core=0 {shared}\r\nSCMI_LAT_SHARED core=1 {shared}\r\n"
            f"SCMI_LAT_END nonce={NONCE} batches={len(self.batches)}\r\n"
        )


def full(boot=tuple(HEAVY), load=tuple(LOAD), peer=0, rate_clock=11, layout=a.LAYOUT, **changes):
    trace = Trace(peer, layout)
    trace.batch(0, peer, headers=boot)
    for mode in (0, 1):
        for condition in a.PEERS:
            for _ in range(100):
                trace.batch(mode, condition, **changes)
    if load:
        trace.batch(0, peer, headers=load, rate_clock=rate_clock)
    return trace


def save(trace, out, meta=META):
    """Writes what collect.py leaves."""
    (out / "run.json").write_text(json.dumps(meta))
    for batch in trace.batches:
        flat = [w for r in batch.requests for w in raw(r)]
        alarms = [w for x in batch.alarms for w in (x.seq | x.nested << 31, x.target, x.enter, x.exit, x.tick)]
        data = a.pack(batch.header, flat, batch.lost, alarms, 0)
        (out / f"batch-{batch.sequence:05}.bin").write_bytes(data)
    (out / "final.bin").write_bytes(a.pack(trace.final().header, [], 0, [], 0))


def analyse(trace, bounds="baseline", uart=None, meta=META, final=True):
    uart = trace.uart() if uart is None else uart
    return a.analyse(trace.batches, uart, bounds, meta, trace.final() if final else None)


def failures(trace, *args, **kwargs):
    run = analyse(trace, *args, **kwargs)
    return "\n".join(run.failures + run.unproven)


class Analyse(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.good = full()

    def verdict(self, trace, want, *args, **kwargs):
        run = analyse(trace, *args, **kwargs)
        self.assertEqual(run.verdict, want, run.failures + run.unproven)
        return run

    def test_a_complete_run_passes_and_subtracts_the_stamp(self):
        run = self.verdict(self.good, "PASS", "irq57")
        self.assertEqual(set(run.spans[0, 1, "RATE_GET linux"]), {1_000})
        # The nested table has the alarm's time removed, as far as it lies inside the span.
        nested = run.nested[1, 1, "RATE_GET linux"]
        self.assertEqual(round(min(nested)), 1_000)
        self.assertEqual(round(sorted(nested)[len(nested) // 2]), 1_000)
        self.assertEqual(max(run.differences[2]), 12)
        self.assertLessEqual({4, 5, 10}, {reads for _, reads in run.rows})

    def test_the_image_of_the_other_condition(self):
        run = self.verdict(full(peer=1), "PASS", "irq57", meta={**META, "heavy_peer": 1})
        self.assertIn("all requests peer=sram: judged for the requests seen", run.lines)

    def test_message_names_and_reads(self):
        request = a.Request(0, RATE_SET, (9, 3), True, 0, 0, 0, 0, 0, 0)
        self.assertEqual(request.name, "RATE_SET fixed")
        request.args = (9, 4)
        self.assertEqual(request.name, "RATE_SET linux")
        request.header = BASE
        self.assertEqual((request.name, request.clock), ("BASE", None))
        request.header, request.args = RATE_GET, (99, 0)
        self.assertEqual((request.name, request.clock), ("RATE_GET", None))
        request.busy = False
        self.assertEqual(request.name, "no request")
        reads = {(m, c): a.apb_reads(m, c) for m in ("RATE_GET", "CONFIG_SET") for c in range(12)}
        self.assertEqual([reads["RATE_GET", c] for c in (0, 1, 2, 3, 4, 8)], [10, 5, 10, 4, 4, 5])
        self.assertEqual([reads["CONFIG_SET", c] for c in (0, 1, 2, 3, 4, 8)], [10, 5, 10, 4, 5, 6])

    def test_lost_record_missing_entry_and_missing_batch(self):
        trace = full()
        trace.batches[3].lost = 1
        trace.batches[4].requests.pop(50)
        del trace.batches[5]
        text = failures(trace)
        self.assertIn("batch 3: 1 records lost", text)
        self.assertIn("batch 4: IRQ57 entry not recorded", text)
        self.assertIn("batches missing", text)

    def test_too_few_requests_or_overlaps_never_pass(self):
        trace = Trace()
        for mode in (0, 1):
            for peer in a.PEERS:
                trace.batch(mode, peer)
        run = self.verdict(trace, "UNPROVEN", "irq57")
        text = "\n".join(run.unproven)
        self.assertIn("mode 1 peer isram: 100 requests", text)
        self.assertIn("peer wfe: 50 overlaps", text)
        self.assertIn("peer sram reads 10: 18 of 1000 requests", text)
        empty = a.analyse([], "", "baseline", META, None)
        self.assertNotEqual(empty.verdict, "PASS")
        self.assertIn("no batches", empty.unproven)

    def test_an_overlap_that_delays_the_alarm_fails(self):
        self.verdict(full(overlap_cost=a.OVERLAP_LIMIT), "PASS")
        run = self.verdict(full(overlap_cost=a.OVERLAP_LIMIT + 1), "FAIL")
        self.assertIn("peer sram: overlap adds 201", "\n".join(run.failures))

    def test_a_part_of_the_span_without_an_overlap_is_unproven(self):
        run = self.verdict(full(phases=600), "UNPROVEN")
        self.assertRegex("\n".join(run.unproven), r"peer isram: no overlap at \[0, 100")

    def test_overlaps_without_a_comparison_fail(self):
        trace = full()
        trace.batch(1, 1, outside=False)
        self.verdict(trace, "FAIL")
        self.assertIn("100 overlapped alarms and none outside IRQ57", failures(trace))

    def test_missing_heavy_messages_are_unproven(self):
        for message, boot, load in (
            ("7 of 8 RATE_SET", HEAVY, LOAD[1:]),
            ("0 of 8 RATE_SET", HEAVY, []),
            ("11 of 12 CLOCK_ATTRIBUTES", HEAVY[:5] + HEAVY[6:], LOAD),
            ("0 of 12 RATE_DESCRIBE", [h for h in HEAVY if h != RATE_DESCRIBE], LOAD),
            ("3 of 4 CONFIG_SET", HEAVY[:-1], LOAD),
        ):
            for bounds in ("baseline", "irq57"):
                run = self.verdict(full(boot=boot, load=load), "UNPROVEN", bounds)
                self.assertIn(f"peer wfe: {message}", run.unproven)

    def test_rate_set_rows_by_the_clock(self):
        # i2s has one parent, eth two. A fixed clock refuses another rate without choosing one.
        run = self.verdict(full(), "PASS", "irq57")
        self.assertIn("row RATE_SET two parents: UNPROVEN n=0", run.lines)
        run = self.verdict(full(rate_clock=5), "PASS", "irq57")
        self.assertIn("row RATE_SET two parents: measured n=8", run.lines)
        run = self.verdict(full(rate_clock=1), "UNPROVEN", "irq57")
        self.assertIn("peer wfe: 0 of 8 RATE_SET", run.unproven)

    def test_heavy_messages_of_another_condition_do_not_count(self):
        trace = full(load=())
        trace.batch(0, 1, headers=LOAD)
        self.assertIn("peer wfe: 0 of 8 RATE_SET", failures(trace))

    def test_a_run_without_a_load_command_is_unproven(self):
        for meta in ({}, {"load_command": ""}):
            self.verdict(self.good, "UNPROVEN", meta=meta)
        self.verdict(self.good, "FAIL", meta={**META, "heavy_peer": 1})

    def test_the_final_header_is_compared_with_both_cores(self):
        self.verdict(self.good, "UNPROVEN", final=False)
        uart = self.good.uart()
        for name in ("entries57", "busy57", "requests", "arms"):
            self.verdict(self.good, "FAIL", uart=re.sub(rf"{name}=\d+", f"{name}=1", uart))
        self.verdict(self.good, "FAIL", uart=uart.replace("boot_peer=0", "boot_peer=1"))

    def test_the_product_count_must_agree_with_the_wrapper(self):
        trace = Trace()
        trace.batch(0, 0)
        trace.batch(0, 0)
        trace.batches[1].header[a.REQUESTS] += 1
        self.assertIn("the product served 101 requests, the fixture saw 100", failures(trace))
        # Entries that began without a request allow the difference.
        trace.batches[1].header[a.ENTRIES57] += 1
        self.assertNotIn("the product served", failures(trace))
        trace.batches[1].header[a.REQUESTS] -= 2
        self.assertIn("the product served 99 requests", failures(trace))

    def test_stamp_cost_and_missed_alarm(self):
        trace = Trace()
        batch = trace.batch(1, 0)
        batch.header[a.STAMP_MAX] = a.STAMP_LIMIT + 1
        batch.header[a.MISSED] = 1
        text = failures(trace, final=False)
        self.assertIn("stamp cost 61", text)
        self.assertIn("1 alarms missed", text)
        batch.header[a.ARMS] += 1
        self.assertIn("an armed alarm did not run", failures(trace, final=False))

    def test_irq57_bounds_follow_the_reads(self):
        # 1,301 cycles is above the 4-read p99 of WFE and below that of 5 reads.
        text = failures(full(span=1_301), "irq57")
        self.assertIn("peer wfe reads 4: p99 1301 over 1300", text)
        self.assertNotIn("reads 5", text)
        text = failures(full(span=1_655), "irq57")
        self.assertIn("peer wfe reads 4: max 1655 over 1600", text)
        self.assertIn("peer wfe reads 5: p99 1655 over 1359", text)
        self.assertIn("peer wfe reads 10: p99 1655 over 1654", text)
        self.assertNotIn("peer sram reads", text)
        self.assertEqual(failures(full(span=1_655)), "")
        # The former targets are reported, not judged.
        run = self.verdict(full(span=1_300, gap=15_000), "PASS", "irq57")
        self.assertIn("former target peer=wfe: p99=1300/1300 max=1300/1600 met", run.lines)

    def test_every_request_has_a_bound_and_names_the_judged_condition(self):
        trace = full()
        trace.batch(0, 0, headers=[RATE_SET] * 2, span=3_201)
        trace.batch(0, 1, headers=[RATE_SET] * 2, span=4_801)
        run = self.verdict(trace, "FAIL", "irq57")
        self.assertIn("peer wfe: max of all 3201 over 3200", run.failures)
        self.assertIn("peer sram: max of all 4801 over 4800", run.failures)
        self.assertIn("all requests peer=wfe: judged for the requests seen", run.lines)
        self.assertRegex("\n".join(run.lines), "all requests peer=sram: NOT JUDGED")

    def test_occupancy_of_one_millisecond(self):
        spans = [(i * 10_000, i * 10_000 + 2_000) for i in range(50)]
        self.assertEqual(a.occupancy(spans), 40_000)
        self.assertEqual(a.occupancy([(0, 300_000)]), 200_000)
        self.assertEqual(a.occupancy([(0, 100), (199_950, 200_050)]), 150)
        self.assertEqual(a.occupancy([(5, 10), (500_000, 500_001)]), 5)
        self.assertRegex(failures(full(gap=8_000), "irq57"), r"peer wfe: 2\d{4} cycles in 1 ms")

    def test_long_irq57_is_measured_across_wraps(self):
        for layout in (LEGACY_LAYOUT, V2_LAYOUT, a.LAYOUT):
            with self.subTest(layout=layout[1]):
                trace = Trace(layout=layout)
                length = a.WRAP // 2 + 1_000
                trace.batch(0, 0, span=length, gap=length + 5_000, headers=[RATE_GET])
                run = self.verdict(trace, "FAIL", "irq57")
                self.assertEqual(run.spans[0, 0, "RATE_GET fixed"], [length])
                self.assertEqual(run.occupancy[0], 1_000 * a.CYCLES_PER_US)

    def test_legacy_irq57_a_whole_wrap_longer_is_undecided(self):
        trace = Trace(layout=LEGACY_LAYOUT)
        trace.batch(0, 0, span=a.WRAP + 1_000, gap=a.WRAP + 6_000, headers=[RATE_GET])
        run = self.verdict(trace, "UNDECIDED", "irq57")
        self.assertFalse(run.spans[0, 0, "RATE_GET fixed"])
        self.assertIn("occupancy 1ms peer=wfe: UNDECIDED (known spans cover at least 0 cycles)", run.lines)

    def test_v2_exit_bracket_that_spans_a_wrap_is_undecided(self):
        trace = Trace()
        trace.batch(0, 0, span=a.WRAP + 1_000, gap=2 * a.WRAP, headers=[RATE_GET])
        self.assertIn("ambiguous SysTick wrap", self.verdict(trace, "UNDECIDED").undecided[0])

    def test_a_saturated_timer_interval_is_undecided(self):
        trace = Trace()
        request, = trace.batch(0, 0, headers=[RATE_GET]).requests
        request.elapsed = (1 << 32) - 1
        self.assertIn("ambiguous SysTick wrap", self.verdict(trace, "UNDECIDED").undecided[0])

    def test_a_batch_of_half_the_timer_period_is_undecided(self):
        # Each request is followed by `gap`: the batch lasts 2^31 µs, or one gap is 2^32 µs.
        for gap in ((1 << 30) * a.CYCLES_PER_US, (1 << 32) * a.CYCLES_PER_US):
            with self.subTest(gap=gap):
                trace = Trace()
                trace.batch(0, 0, headers=[RATE_GET] * 2, gap=gap, clock=3)
                run = self.verdict(trace, "UNDECIDED", "irq57")
                self.assertRegex(run.undecided[0], r"batch 0: lasts \d+ µs, too long to place its records")
                self.assertFalse(run.spans)
                self.assertIn("row peer=wfe reads=4: n=0 untimed=2", run.lines)
        # Just under half the period is placed.
        trace = Trace()
        trace.batch(0, 0, headers=[RATE_GET] * 2, gap=((1 << 30) - 2_000) * a.CYCLES_PER_US, clock=3)
        run = self.verdict(trace, "UNPROVEN", "irq57")
        self.assertEqual(run.spans[0, 0, "RATE_GET fixed"], [1_000, 1_000])

    def test_a_batch_length_that_disagrees_with_the_edges_fails(self):
        trace = Trace()
        trace.batch(0, 0).header[a.LENGTH_US] += 1
        self.assertRegex(failures(trace), "batch length \\d+ and timer edges \\d+ disagree")

    def test_earlier_layouts_are_never_decided(self):
        for layout in (LEGACY_LAYOUT, V2_LAYOUT):
            with self.subTest(layout=layout[1]):
                run = self.verdict(full(layout=layout), "UNDECIDED", "irq57")
                self.assertEqual(len(run.undecided), 1)
                self.assertIn(f"layout v{layout[1]} has no batch length", run.undecided[0])

    def test_a_late_alarm_keeps_its_lap(self):
        late = a.WRAP // 2 + 20_000
        trace = Trace()
        trace.batch(1, 0, headers=[RATE_GET] * 2, alarm_delay=late)
        run = analyse(trace)
        self.assertEqual(run.latency[0, False], [late])
        self.assertFalse(run.undecided)

    def test_an_alarm_a_whole_wrap_late_is_undecided(self):
        trace = Trace()
        trace.batch(1, 0, headers=[RATE_GET] * 2, alarm_delay=a.WRAP + 1_000)
        run = self.verdict(trace, "UNDECIDED")
        self.assertFalse(run.latency)
        text = "\n".join(run.undecided)
        self.assertIn("batch 0: alarm after IRQ57 entry 0 has an ambiguous SysTick wrap", text)
        # Its nested IRQ57 entry has unknown nested time, the other entry keeps its span.
        self.assertIn("batch 0: IRQ57 entry 0 has a nested alarm of unknown time", text)
        self.assertEqual(sum(map(len, run.spans.values())), 1)

    def test_untimed_requests_count_within_the_p99(self):
        def row(over, untimed):
            trace = Trace()
            batch = trace.batch(0, 0, headers=[RATE_GET] * 1100, clock=3)
            for request in batch.requests[:over]:
                request.exit = (request.exit + 400) % a.WRAP
                request.elapsed += 3
            for request in batch.requests[-untimed:] if untimed else []:
                request.elapsed = 0xFFFF_FFFF
            return analyse(trace, "irq57")

        # 1,100 requests: the p99 is the 1,089th, so 11 may lie above the bound.
        run = row(over=11, untimed=0)
        self.assertNotIn("p99", "\n".join(run.failures + run.undecided))
        run = row(over=11, untimed=1)
        self.assertNotIn("p99", "\n".join(run.failures))
        self.assertIn("peer wfe reads 4: p99 against 1300 depends on 1 untimed requests", run.undecided)
        self.assertIn("row peer=wfe reads=4: n=1099 min=1000 p50=1000 p99=1400 max=1400 untimed=1", run.lines)
        run = row(over=12, untimed=1)
        self.assertIn("peer wfe reads 4: p99 over 1300 even with 1 untimed requests within", run.failures)
        # 201 requests: two may lie above the bound.
        self.assertIs(a.p99_over([1] * 200, 1, 2), False)
        self.assertIsNone(a.p99_over([3] * 2 + [1] * 198, 1, 2))
        self.assertIs(a.p99_over([3] * 3 + [1] * 197, 1, 2), True)

    def test_v2_exit_tick_resolves_a_short_span_before_a_long_gap(self):
        trace = Trace()
        trace.batch(0, 0, gap=2 * a.WRAP, headers=[RATE_GET])
        run = self.verdict(trace, "UNPROVEN", "irq57")
        self.assertEqual(run.spans[0, 0, "RATE_GET fixed"], [1_000])

    def test_v2_cycle_and_exit_tick_must_agree(self):
        trace = Trace()
        request, = trace.batch(0, 0, headers=[RATE_GET]).requests
        request.elapsed = 0
        self.assertIn("cycle and tick disagree", self.verdict(trace, "FAIL").failures[0])

    def test_irq57_shorter_than_its_stamp_fails(self):
        trace = Trace()
        request, = trace.batch(0, 0, headers=[RATE_GET]).requests
        request.exit = (request.enter + STAMP - 1) % a.WRAP
        request.elapsed = 1
        self.verdict(trace, "FAIL")

    def test_irq_priorities_and_enables_are_required(self):
        uart = self.good.uart()
        for irq, priority in ((26, 2), (53, 0), (57, 6)):
            line = f"SCMI_LAT_IRQ irq={irq} priority={priority} enabled=1"
            for invalid in ("", line + "\r\n" + line, line[:-1] + "0",
                            line.replace(f"priority={priority}", "priority=3")):
                with self.subTest(irq=irq, invalid=invalid):
                    self.verdict(self.good, "FAIL", "irq57", uart=uart.replace(line, invalid))

    def test_a_zero_sample_apb_row_is_visible(self):
        run = self.verdict(self.good, "PASS", "irq57")
        self.assertIn("row peer=wfe reads=6: n=1 min=1000 p50=1000 p99=1000 max=1000", run.lines)
        self.assertIn("row peer=sram reads=6: n=0", run.lines)

    def test_clock_disagreement_is_not_scored(self):
        for index, change in ((a.EDGE_END + 1, 200), (a.EDGE_BEGIN + 1, 20_000)):
            trace = Trace()
            header = trace.batch(0, 0).header
            for word in (index, index + 1):
                header[word] = (header[word] + change) % a.WRAP
            self.assertRegex(failures(trace), "disagree")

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
            a.parse(a.pack([*a.LAYOUT, *[0] * 25], [0] * a.REQUEST_WORDS, 0, [], 0) + bytes(4))
        with self.assertRaisesRegex(a.Bad, "layout"):
            a.parse(bytes(256))

    def test_the_exit_status_and_the_last_line(self):
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory)
            (out / "uart0").write_text(self.good.uart())
            save(self.good, out)
            for final, want in ((True, (0, "PASS")), (False, (2, "UNPROVEN"))):
                if not final:
                    (out / "final.bin").unlink()
                text = io.StringIO()
                argv = ["analyse.py", str(out), str(out / "uart0"), "--bounds", "irq57"]
                with mock.patch.object(sys, "argv", argv), contextlib.redirect_stdout(text):
                    status = a.main()
                last = text.getvalue().splitlines()[-1]
                self.assertEqual((status, last.split(" result=")[1]), want)
                self.assertIn("unproven_rows=RATE_SET_two_parents", last)


def raw(r):
    flags = r.busy | r.alarms << 8 | r.resets << 16 | r.delay << 24
    words = (r.seq, r.header, *r.args, flags, r.enter, r.exit, r.tick)
    return words if r.elapsed is None else (*words, r.elapsed)


def open_fixture(words):
    class Link:
        def __setitem__(self, index, value):
            words[collect.LINK // 4 + index] = value

    return collect.Fixture(words, Link(), 2)


def controls(words):
    words[collect.CONTROL_DESC:collect.CONTROL_DESC + 2] = [0x200, 4 * collect.CONTROL_WORDS]
    e = (collect.LINK + 0x40) // 4
    words[e:e + 2] = [2, 0x02044C52]


class Firmware:
    """The words Linux sees, and the fixture's side of the commands."""

    def __init__(self):
        self.words = [0] * (collect.SRAM_SIZE // 4)
        controls(self.words)
        self.base = 0x4F30 // 4
        self.words[collect.DESCRIPTOR // 4] = collect.SRAM_BASE + 0x4F30
        self.words[self.base : self.base + len(a.LAYOUT)] = a.LAYOUT
        self.words[collect.CONTROL] = collect.RUNNING
        self.words[self.base + a.PEER] = 1
        self.ring = self.base + a.HEADER_WORDS
        self.alarms = self.ring + 3 + a.RECORDS * a.REQUEST_WORDS
        self.commands = []

    def __getitem__(self, index):
        return self.words[index]

    def __setitem__(self, index, value):
        self.words[index] = value
        if index != collect.COMMAND // 4:
            return
        self.commands.append(value)
        state = collect.CONTROL
        if value == collect.STOP:
            self.words[state] = collect.STOPPED
        elif value == collect.FINISH:
            self.words[state] = collect.DONE
        else:
            self.words[self.base + a.MODE] = value >> 4 & 1
            self.words[self.base + a.PEER] = value & 0xF
            self.words[self.base + a.BATCH] += 1
            self.words[state] = collect.RUNNING
            self.words[self.ring] += 200


class Collect(unittest.TestCase):
    def test_only_live_control_words_are_writable(self):
        words = Firmware().words
        fixture = open_fixture(words)
        snapshot = list(words)
        for index in (fixture.base, collect.CONTROL - 1, collect.CONTROL + collect.CONTROL_WORDS):
            with self.assertRaises(RuntimeError):
                fixture.store(index, 7)
        self.assertEqual(words, snapshot)
        for offset, value in [(collect.CONTROL_DESC, 0x100),
                              (collect.CONTROL_DESC + 1, 0x4000),
                              ((collect.LINK + 0x40) // 4, 4),
                              ((collect.LINK + 0x44) // 4, 0x00034C52)]:
            words[offset] = value
            with self.assertRaises(RuntimeError):
                fixture.store(collect.CONTROL + 1, 7)
            words[offset] = snapshot[offset]
        self.assertEqual(words, snapshot)

    def test_drains_both_rings_across_the_wrap(self):
        firmware = Firmware()
        words, ring, alarms = firmware.words, firmware.ring, firmware.alarms
        words[ring : ring + 3] = [258, 255, 0]  # head, tail, lost
        for index, seq in ((255, 7), (0, 8), (1, 9)):
            words[ring + 3 + index * a.REQUEST_WORDS] = seq
        words[alarms : alarms + 3] = [2, 1, 5]
        words[alarms + 3 + a.ALARM_WORDS] = 0x8000_0009
        words[collect.CONTROL+1:collect.CONTROL+3] = [255, 1]
        batch = a.parse(open_fixture(words).batch())
        self.assertEqual([r.seq for r in batch.requests], [7, 8, 9])
        self.assertEqual([(r.seq, r.nested) for r in batch.alarms], [(9, True)])
        self.assertEqual(batch.lost, 5)
        self.assertEqual((words[collect.CONTROL + 1], words[collect.CONTROL + 2]), (258, 2))

    def test_a_run_writes_every_batch_and_the_final_header(self):
        firmware = Firmware()
        fixture = open_fixture(firmware)

        def sweep():
            firmware.words[collect.CONTROL] = collect.STOPPED

        with tempfile.TemporaryDirectory() as directory, mock.patch.object(collect, "sweep", sweep):
            out = Path(directory)
            run = collect.Run(fixture, out)
            with contextlib.redirect_stdout(io.StringIO()):
                peer = run.boot()
                run.conditions(400)
                run.heavy(peer, f"touch {out}/loaded", 2)
                run.finish()
            names = sorted(path.name for path in out.glob("*.bin"))
            self.assertTrue((out / "loaded").exists())
        self.assertEqual(peer, 1)
        # The boot batch, two batches in six conditions, two loads.
        self.assertEqual(names, [f"batch-{i:05}.bin" for i in range(15)] + ["final.bin"])
        self.assertEqual(firmware.commands[-1], collect.FINISH)
        self.assertEqual(firmware.commands[-3:-1], [collect.RUN | 1, collect.STOP])

    def test_a_load_command_is_required(self):
        with mock.patch.object(sys, "argv", ["collect.py", "0", "/nowhere"]), self.assertRaises(SystemExit):
            with contextlib.redirect_stderr(io.StringIO()):
                collect.main()

    def test_a_batch_that_never_stops_is_stopped_and_reported(self):
        firmware = Firmware()
        fixture = open_fixture(firmware)
        with self.assertRaisesRegex(TimeoutError, "did not finish"):
            collect.wait(fixture, collect.DONE, collect.pause, timeout=0.01)
        self.assertEqual(firmware.commands, [collect.STOP])

    def test_layout_matches_the_firmware(self):
        source = (LAB / "src/shared.rs").read_text()
        consts = {name: int(value) for name, value in re.findall(r"pub const (\w+): usize = (\d+);", source)}
        for name in ("STATE", "MODE", "PEER", "BATCH", "EDGE_BEGIN", "EDGE_END", "STAMP_MIN", "STAMP_MAX"):
            self.assertEqual(getattr(a, name), consts[name], name)
        for name in ("ENTRIES57", "BUSY57", "REQUESTS", "ENTRIES53", "ENTRIES_ALARM", "ARMS", "MISSED"):
            self.assertEqual(getattr(a, name), consts[name], name)
        for name in ("RUNNING", "STOPPED", "DONE"):
            self.assertIn(f"pub const {name}: u32 = {getattr(collect, name)};", source)
        self.assertEqual(a.HEADER_WORDS, consts["COUNT"])
        self.assertIn(f"const VERSION: u32 = {a.LAYOUT[1]};", source)
        self.assertIn(f"const RECORDS: usize = {a.RECORDS};", source)
        self.assertIn(f"pub requests: Ring<{a.REQUEST_WORDS}>", source)
        self.assertIn(f"pub alarms: Ring<{a.ALARM_WORDS}>", source)
        main = (LAB / "src/main.rs").read_text()
        for name in ("RUN", "STOP", "FINISH"):
            value = int(re.search(rf"const {name}: u32 = (\w+);", main)[1].replace("_", ""), 16)
            self.assertEqual(getattr(collect, name), value)

    def test_bounds_match_the_document(self):
        text = (LAB / "HW-BOUNDS.md").read_text()
        number = "{:,}".format
        for p99, maximum, step, overall in a.IRQ57_BOUNDS.values():
            row = [number(x) for reads in (4, 5, 10) for x in (p99 + step * (reads - 4), maximum + step * (reads - 4))]
            for value in [*row, number(overall)]:
                self.assertIn(f" {value} ", text)
        for message, least in a.HEAVY.items():
            self.assertIn(f"{least} {message}", text)

    def test_a_missing_fixture_is_refused(self):
        with self.assertRaisesRegex(RuntimeError, "descriptor"):
            open_fixture([0] * (collect.SRAM_SIZE // 4))


if __name__ == "__main__":
    unittest.main()
