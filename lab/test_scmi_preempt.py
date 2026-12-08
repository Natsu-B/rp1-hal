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
static = labverify.load(LAB / "static_check.py")

NONCE = 0x1A2B3C4D
WANT = 100
MODE = {"boot": 0, "thread": 0, "handler": 1, "wrapped": 2}
MSG = {"RATE_SET": 5, "RATE_GET": 6, "CONFIG_SET": 7}
PATTERN = {"rate-get": None, "config": a.PATTERNS["config"], "rate-set": a.PATTERNS["rate-set"]}
STEADY, AFTER_RECORD, AFTER_POLL = 12, 80, 30  # quiet pass cycles per class
STAMP = 30


def header_word(message, token, protocol=0x14):
    return token << 18 | protocol << 10 | message


def payload(kind, clock, direction):
    words = {"RATE_SET": [0, clock, 25_000_000, 0], "RATE_GET": [clock], "CONFIG_SET": [clock, int(direction == "on")]}[kind]
    return "".join(w.to_bytes(4, "little").hex() for w in words)


def histogram():
    h = [0] * (4 * 128)
    h[0 * 128 + STEADY // 2] = 1_000_000
    h[1 * 128 + AFTER_RECORD // 2] = 1_000
    h[2 * 128 + AFTER_POLL // 2] = 50
    return h


def body(kind):
    return {"RATE_SET": 1900, "RATE_GET": 1000, "CONFIG_SET": 1150}.get(kind, 700)


class Campaign:
    def __init__(self):
        self.sequence, self.token, self.requests = 0, 0, 100

    def header(self, mode, records, requests):
        h = [0] * 32
        h[:5] = [a.LAYOUT[0], a.LAYOUT[1], 32, 256, 10]
        h[a.MODE], h[a.BATCH], h[a.THRESHOLD], h[a.NONCE] = MODE[mode], self.sequence, 256, NONCE
        h[a.GAPS] = records
        h[a.REQUESTS_FIRST], h[a.REQUESTS_LAST] = self.requests, self.requests + requests
        h[a.REQUESTS_BEFORE], h[a.REQUESTS_AFTER] = self.requests, self.requests + requests
        h[a.WRAP_ENTRIES] = requests if mode == "wrapped" else 0
        h[a.STAMP_MIN], h[a.STAMP_MAX] = STAMP, STAMP + 2
        h[a.MS_CYCLES] = 200_010
        h[a.CLASSES], h[a.BINS], h[a.BIN_SHIFT] = 4, 128, 1
        self.requests += requests
        return h

    def record(self, mode, kind_name, message, protocol, words, stable=True, cls=0):
        token = self.token % 1024
        self.token += 1
        h = header_word(message, token, protocol)
        wrapped = mode == "wrapped"
        span = body(kind_name) + STAMP
        gap = {0: STEADY, 1: AFTER_RECORD, 2: AFTER_POLL}[cls] + body(kind_name) + (STAMP + 60 if wrapped else 0)
        args = (words + [0xFFFF_FFFF] * 2)[:2]
        return [gap, 1234, cls | int(stable) << 2 | 1 << 8, h, 0, span if wrapped else 0, int(wrapped),
                h if wrapped else 0, args[0] if wrapped else 0, args[1] if wrapped else 0], token

    def batch(self, mode, stimulus, clock, actions):
        self.sequence += 1
        pattern = PATTERN[stimulus] or [("RATE_GET", clock, "-")]
        records, linux = [], []
        for _ in range(actions):
            for kind_name, clk, direction in pattern:
                p = payload(kind_name, a.CLOCK_IDS[clk], direction)
                r, token = self.record(mode, kind_name, MSG[kind_name], 0x14, a.payload_words(p))
                records.append(r)
                linux.append({"pt": 0x14, "msg": MSG[kind_name], "seq": token, "payload": p, "status": 0})
        return {"name": f"batch-{self.sequence:04}", "mode": mode, "stimulus": stimulus, "clock": clock,
                "actions": actions, "header": self.header(mode, len(records), len(records)), "histogram": histogram(),
                "records": records, "lost": 0, "linux": linux, "trace_loss": None}

    def boot(self):
        records = []
        for protocol, message in [(0x10, 0), (0x10, 1), (0x14, 0), (0x14, 3), (0x14, 3), (0x14, 4), (0x14, 7)]:
            r, _ = self.record("boot", a.kind(protocol, message), message, protocol, [])
            records.append(r)
        return {"name": "boot", "mode": "boot", "stimulus": "boot", "clock": "-", "actions": 0,
                "header": self.header("boot", len(records), len(records)), "histogram": histogram(),
                "records": records, "lost": 0, "linux": None, "trace_loss": None}


def campaign():
    c = Campaign()
    batches = [c.boot()]
    targets = []
    for mode in ("thread", "handler", "wrapped"):
        for stimulus, clock, actions in (("rate-get", "sys", 110), ("config", "uart", 110), ("rate-set", "i2s", 110)):
            for half in (actions // 2, actions - actions // 2):
                batches.append(c.batch(mode, stimulus, clock, half))
            for kind_name, clk, direction in collect.targets(stimulus, clock):
                targets.append({"mode": mode, "stimulus": stimulus, "kind": kind_name, "clock": clk, "dir": direction,
                                "n": WANT})
    meta = {"nonce": NONCE, "finished": True, "targets": targets,
            "runs": [{"modes": ["thread", "handler", "wrapped"], "stimuli": ["rate-get", "config", "rate-set"],
                      "rate_set": {"initial": 50_000_000, "restored": 50_000_000, "cycles": 166,
                                   "kernel": {"of_leak": 1, "probe_fail": 1}, "kernel_lines": []}}]}
    return meta, batches


def uart(batches, end=True, nonce=NONCE):
    lines = [f"SCMI_PREEMPT_READY nonce={nonce:08x} threshold=256 stamp_min=30 stamp_max=32 irq57_priority=6 handler_priority=7"]
    for b in batches:
        h = b["header"]
        lines.append(f"SCMI_PREEMPT_BATCH nonce={nonce:08x} seq={h[a.BATCH]} mode={h[a.MODE]} gaps={h[a.GAPS]} "
                     f"lost={b['lost']} requests={(h[a.REQUESTS_LAST] - h[a.REQUESTS_FIRST]) & 0xFFFF} spurious57=0 "
                     f"duplicates=0 irq53={h[a.ENTRIES53]} wraps={h[a.WRAP_ENTRIES]} ms_cycles=200010 length_us=1")
    if end:
        lines.append(f"SCMI_PREEMPT_END nonce={nonce:08x} batches={len(batches)}")
    return ("\x1b[0m" + "\r\n".join(lines) + "\r\n").encode()


def run_report(meta, batches, uart_bytes=None):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        status = a.report(batches, meta, uart_bytes)
    return status, out.getvalue()


def find(batches, mode="thread", stimulus="rate-get"):
    return next(b for b in batches if b["mode"] == mode and b["stimulus"] == stimulus)


class Report(unittest.TestCase):
    def setUp(self):
        self.meta, self.batches = campaign()

    def test_pass(self):
        status, out = run_report(self.meta, self.batches, uart(self.batches))
        self.assertEqual(status, 0, out)
        self.assertIn("SCMI_PREEMPT_REPORT result=OK", out)
        rows = {(f["mode"], f["kind"], f["clock"], f["dir"]): f for f in
                (labverify.fields(l) for l in out.splitlines() if l.startswith("SCMI_PREEMPT_ROW "))}
        r = rows["wrapped", "RATE_GET", "sys", "-"]
        self.assertEqual(r["n"], "110")
        # held = gap - steady median; span = raw span - stamp; outside = held - span.
        self.assertEqual(r["held_ns_min"], str(round((1000 + STAMP + 60) * 5)))
        self.assertEqual(r["span_ns_min"], str(1000 * 5))
        self.assertEqual(r["outside_span_ns_min"], str((STAMP + 60) * 5))
        self.assertEqual(r["clock_source"], "trace-payload")
        self.assertEqual(rows["thread", "RATE_GET", "sys", "-"]["held_ns_p50"], str(1000 * 5))
        self.assertEqual(rows["handler", "CONFIG_SET", "uart", "on"]["n"], "110")
        self.assertEqual(rows["handler", "CONFIG_SET", "uart", "off"]["n"], "110")
        self.assertEqual(rows["thread", "RATE_GET", "i2s", "-"]["n"], "220")
        self.assertEqual(rows["boot", "CLOCK_ATTRIBUTES", "-", "-"]["clock_source"], "none")
        self.assertIn("SCMI_PREEMPT_BASELINE mode=thread class=steady passes=6000000 min_cyc=12 p50_cyc=12", out)
        self.assertIn("SCMI_PREEMPT_KERNEL_LOG cycles=166 of_leak=1 probe_fail=1", out)

    def test_load_round_trip(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "run.json").write_text(json.dumps(self.meta))
            (d / "batches.jsonl").write_text("".join(json.dumps(b) + "\n" for b in self.batches))
            meta, batches = a.load(d)
        self.assertEqual(run_report(meta, batches)[0], 0)

    def mutate(self, change, expect, status=1, uart_bytes=None, meta_change=None):
        batches, meta = copy.deepcopy(self.batches), copy.deepcopy(self.meta)
        change(batches)
        if meta_change:
            meta_change(meta)
        got, out = run_report(meta, batches, uart_bytes(batches) if uart_bytes else None)
        self.assertEqual(got, status, out)
        self.assertIn(expect, out)
        return out

    # Finding 1: every IRQ57 entry in one interval; merged intervals are not samples.
    def test_gap_without_irq57(self):
        def change(batches):
            b = find(batches)
            b["records"][3][a.INFO] &= ~0xFF00
        self.mutate(change, "record 3: a gap without an IRQ57 entry")

    def test_merged_interval(self):
        def change(batches):
            b = find(batches)
            b["records"][3][a.INFO] += 1 << 8
            del b["records"][4]
            b["header"][a.GAPS] -= 1
        self.mutate(change, "merged=1", status=0)

    def test_carried_count(self):
        """An IRQ57 right after a record's stamp: 2 then 0 requests, both merged, no failure."""
        def change(batches):
            b = find(batches)
            b["records"][3][a.INFO] += 1 << 8
            b["records"][4][a.INFO] = (b["records"][4][a.INFO] & ~0xFF03) | a.AFTER_RECORD
        self.mutate(change, "merged=2", status=0)

    def test_requests_sum(self):
        self.mutate(lambda batches: find(batches)["header"].__setitem__(a.REQUESTS_LAST, find(batches)["header"][a.REQUESTS_LAST] + 1),
                    "records hold 55 requests, the batch 56")

    def test_requests_around_batch(self):
        self.mutate(lambda batches: find(batches)["header"].__setitem__(a.REQUESTS_AFTER, 0), "around the batch")

    def test_saturated(self):
        def change(batches):
            h = find(batches)["header"]
            h[a.REQUESTS_FIRST], h[a.REQUESTS_LAST] = 0xFFFF - 55, 0xFFFF
        self.mutate(change, "request count saturated")

    def test_lost(self):
        def change(batches):
            b = find(batches)
            b["lost"] = 1
            b["header"][a.GAPS] += 1
        self.mutate(change, "lost=1")

    # Finding 2: one-to-one pairing with the trace, stable headers, IRQ53.
    def test_header_mismatch(self):
        """The review's case: a CONFIG_SET record turned into RATE_GET with token and counts unchanged."""
        def change(batches):
            r = find(batches, stimulus="config")["records"][0]
            r[a.HEADER] = (r[a.HEADER] & ~0xFF) | 6
        self.mutate(change, "record 0: header RATE_GET")

    def test_unstable_header_is_attributed_by_trace(self):
        def change(batches):
            r = find(batches, stimulus="config")["records"][0]
            r[a.HEADER] = 0xDEAD
            r[a.INFO] &= ~4
        out = self.mutate(change, "result=OK", status=0)
        self.assertIn("attributed=firmware+trace+trace", out)

    def test_irq53_in_record(self):
        self.mutate(lambda batches: find(batches)["records"][2].__setitem__(a.INFO, find(batches)["records"][2][a.INFO] | 1 << 16),
                    "record 2: 1 IRQ53 entries")

    def test_irq53_in_batch(self):
        self.mutate(lambda batches: find(batches)["header"].__setitem__(a.ENTRIES53, 1), "1 IRQ53 entries")

    def test_linux_count(self):
        self.mutate(lambda batches: find(batches)["linux"].pop(), "Linux traced 54 transfers")

    def test_unfinished_transfer(self):
        self.mutate(lambda batches: find(batches)["linux"][5].update(status=None), "a traced transfer has no end")

    def test_foreign_transfer(self):
        def change(batches):
            t = find(batches)["linux"][7]
            t["payload"] = payload("RATE_GET", a.CLOCK_IDS["eth"], "-")
        self.mutate(change, "first difference at 7")

    # Finding 3: wrapped records against the request payload.
    def test_wrapper_direction(self):
        def change(batches):
            r = find(batches, "wrapped", "config")["records"][0]
            r[a.WRAP_ARG1] = 0
        self.mutate(change, "record 0: wrapper arguments")

    def test_wrapper_header(self):
        self.mutate(lambda batches: find(batches, "wrapped")["records"][1].__setitem__(a.WRAP_HEADER, 0),
                    "record 1: wrapper header differs")

    def test_wrapper_entries(self):
        self.mutate(lambda batches: find(batches, "wrapped")["records"][1].__setitem__(a.WRAPS, 2),
                    "record 1: 2 wrapper entries, 1 requests")

    def test_wrapper_total(self):
        self.mutate(lambda batches: find(batches, "wrapped")["header"].__setitem__(a.WRAP_ENTRIES, 1), "wrapper_entries=1")

    def test_wrapper_in_thread_mode(self):
        self.mutate(lambda batches: find(batches)["records"][0].__setitem__(a.WRAPS, 1), "wrapper entries in mode thread")

    # Finding 4: per-class baselines.
    def test_class_baseline(self):
        def change(batches):
            r = find(batches)["records"][0]
            r[a.INFO] |= a.AFTER_RECORD
            r[a.GAP] += AFTER_RECORD - STEADY
        out = self.mutate(change, "result=OK", status=0)
        row = next(labverify.fields(l) for l in out.splitlines() if l.startswith("SCMI_PREEMPT_ROW mode=thread kind=RATE_GET clock=sys"))
        self.assertEqual(row["held_ns_max"], str(1000 * 5))

    def test_no_baseline(self):
        def change(batches):
            find(batches)["records"][0][a.INFO] |= 3
        self.mutate(change, "no_baseline=1", status=0)

    def test_baseline_near_threshold(self):
        def change(batches):
            find(batches)["histogram"][2 * 128 + 100] = 1
        self.mutate(change, "baseline thread/after-poll: quiet passes up to 200")

    def test_clock_rate(self):
        self.mutate(lambda batches: find(batches)["header"].__setitem__(a.MS_CYCLES, 190_000), "ms_cycles=190000")

    # Finding 5: accounting and failed responses.
    def test_duplicates(self):
        self.mutate(lambda batches: find(batches)["header"].__setitem__(a.DUPLICATES_AFTER, 1), "1 duplicate and 0 spurious")

    def test_spurious(self):
        self.mutate(lambda batches: find(batches)["header"].__setitem__(a.SPURIOUS_AFTER, 2), "0 duplicate and 2 spurious")

    def test_error_response_not_coverage(self):
        def change(batches):
            for b in batches:
                if b["mode"] == "thread" and b["stimulus"] == "rate-set":
                    for i, t in enumerate(b["linux"]):
                        if t["msg"] == 5:
                            t["status"] = -22
                            b["records"][i][a.STATUS] = 0xFFFF_FFFE
        out = self.mutate(change, "SCMI_PREEMPT_MISSING thread/RATE_SET/i2s/- n=0 want=100", status=3)
        self.assertIn("error_responses=110", out)

    def test_status_mismatch(self):
        self.mutate(lambda batches: find(batches)["records"][0].__setitem__(a.STATUS, 1), "record 0: response status 0x1")

    def test_boot_lost_is_partial(self):
        def change(batches):
            batches[0]["lost"] = 2
            batches[0]["header"][a.GAPS] += 2
        out = self.mutate(change, "SCMI_PREEMPT_MISSING boot lost=2", status=3)
        self.assertIn("validity=partial(boot lost=2)", out)

    def test_boot_unattributed_is_partial(self):
        self.mutate(lambda batches: batches[0]["records"][1].__setitem__(a.INFO, 1 << 8),
                    "SCMI_PREEMPT_MISSING boot unattributed=1 merged=0", status=3)

    # Finding 6: trace loss, identity of the evidence, coverage rule.
    def test_trace_loss(self):
        self.mutate(lambda batches: find(batches).update(trace_loss="LOST EVENTS marker"), "trace incomplete: LOST EVENTS")

    def test_nonce(self):
        self.mutate(lambda batches: find(batches)["header"].__setitem__(a.NONCE, 7), "nonce 00000007")

    def test_sequence(self):
        def change(batches):
            batches[2]["header"][a.BATCH] = 1
        self.mutate(change, "not increasing")

    def test_coverage(self):
        self.mutate(lambda batches: batches.remove(find(batches, "handler", "rate-set")),
                    "SCMI_PREEMPT_MISSING handler/RATE_SET/i2s/- n=55 want=100", status=3)

    def test_uart_ok(self):
        self.mutate(lambda batches: None, "result=OK", status=0, uart_bytes=uart)

    def test_uart_ready_nonce(self):
        self.mutate(lambda batches: None, "uart: READY lines", uart_bytes=lambda b: uart(b, nonce=5))

    def test_uart_end_missing(self):
        self.mutate(lambda batches: None, "uart: END []", uart_bytes=lambda b: uart(b, end=False))

    def test_uart_end_not_needed_when_unfinished(self):
        self.mutate(lambda batches: None, "result=OK", status=0, uart_bytes=lambda b: uart(b, end=False),
                    meta_change=lambda m: m.update(finished=False))

    def test_uart_batch_fields(self):
        def bad(batches):
            text = uart(batches).decode().replace(f"seq=3 mode=0", "seq=3 mode=2")
            return text.encode()
        self.mutate(lambda batches: None, "uart: batch 3 logged", uart_bytes=bad)

    # Finding 8: the i2s rate is restored.
    def test_rate_restored(self):
        self.mutate(lambda batches: None, "i2s rate 25000000 after the run, 50000000 before",
                    meta_change=lambda m: m["runs"][0]["rate_set"].update(restored=25_000_000))

    def test_percentile(self):
        self.assertEqual(a.summary(list(range(1, 1001))), (1, 500, 990, 1000))
        self.assertEqual(a.hist_quantile([0, 3, 0, 1], 0.5, 2), 2)
        self.assertEqual(a.hist_quantile([0, 3, 0, 1], 1.0, 2), 6)


class Collector(unittest.TestCase):
    TRACE = (
        "# tracer: nop\n"
        "#\n"
        "# entries-in-buffer/entries-written: 6/6   #P:4\n"
        "   python3-812 [001] ..... 120.000001: scmi_xfer_begin: pt=14 msg_id=07 seq=0001 transfer_id=10001 poll=0\n"
        "   python3-812 [001] ..... 120.000002: scmi_msg_dump: id=0 ch=10 pt=14 t=CMND msg_id=07 seq=0001 s=0 pyld=0100000001000000\n"
        "   python3-812 [001] ..... 120.000009: scmi_msg_dump: id=0 ch=10 pt=14 t=RESP msg_id=07 seq=0001 s=0 pyld=\n"
        "   python3-812 [001] ..... 120.000010: scmi_xfer_end: pt=14 msg_id=07 seq=0001 transfer_id=10001 s=0\n"
        "   python3-812 [001] ..... 120.000101: scmi_xfer_begin: pt=14 msg_id=06 seq=0002 transfer_id=10002 poll=0\n"
        "   python3-812 [001] ..... 120.000102: scmi_msg_dump: id=0 ch=10 pt=14 t=CMND msg_id=06 seq=0002 s=0 pyld=01000000\n"
    )

    def test_transfers(self):
        got = collect.transfers(self.TRACE)
        self.assertEqual(got, [
            {"pt": 0x14, "msg": 7, "seq": 1, "payload": "0100000001000000", "status": 0},
            {"pt": 0x14, "msg": 6, "seq": 2, "payload": "01000000", "status": None},
        ])
        self.assertEqual(collect.describe(got[0]), ("CONFIG_SET", 1, "on"))
        self.assertEqual(a.describe(got[0]), ("CONFIG_SET", "uart", "on"))
        self.assertEqual(collect.successful(got, ("CONFIG_SET", "uart", "on")), 1)
        self.assertEqual(collect.successful(got, ("RATE_GET", "uart", "-")), 0)  # no end yet

    def test_trace_loss(self):
        self.assertIsNone(collect.trace_loss(self.TRACE, [0, 0]))
        self.assertEqual(collect.trace_loss(self.TRACE + "CPU:1 [LOST EVENTS]\n", [0]), "LOST EVENTS marker")
        self.assertEqual(collect.trace_loss(self.TRACE + "CPU:1 [LOST 12 EVENTS]\n", [0]), "LOST EVENTS marker")
        self.assertIn("6/9", collect.trace_loss(self.TRACE.replace("6/6", "6/9"), [0]))
        self.assertIn("overrun", collect.trace_loss(self.TRACE, [0, 3]))
        self.assertIn("no entries", collect.trace_loss("# tracer: nop\n", [0]))

    def test_targets(self):
        self.assertEqual(collect.targets("config", "uart"), [("CONFIG_SET", "uart", "on"), ("CONFIG_SET", "uart", "off")])
        self.assertEqual(collect.targets("rate-get", "eth"), [("RATE_GET", "eth", "-")])
        self.assertEqual(collect.targets("rate-set", "i2s"), [("RATE_SET", "i2s", "-")])

    def window(self):
        base = 0x100
        words = [0] * (0x1_0000 // 4)
        words[collect.DESCRIPTOR // 4] = collect.SRAM_BASE + 4 * base
        words[base:base + 5] = [collect.MAGIC, collect.VERSION, 32, 4, 10]
        words[base + collect.W_CLASSES], words[base + collect.W_BINS] = 4, 128
        words[base + collect.W_NONCE] = NONCE
        return words, base + 32 + 4 * 128

    def test_drain_wraps(self):
        words, ring = self.window()
        fixture = collect.Fixture(words)
        self.assertEqual(fixture.nonce, NONCE)
        # Head 0x1_0000_0001 wrapped to 1, tail 0xFFFF_FFFE: three records in slots 2, 3, 0.
        words[ring], words[ring + 1] = 1, 0xFFFF_FFFE
        for n, slot in enumerate((2, 3, 0)):
            words[ring + 3 + slot * 10] = 100 + n
        self.assertEqual(fixture.pending(), 3)
        self.assertEqual([r[0] for r in fixture.drain()], [100, 101, 102])
        self.assertEqual(words[ring + 1], 1)

    def test_layout_refused(self):
        words, _ = self.window()
        words[0x101] = 1
        with self.assertRaises(RuntimeError):
            collect.Fixture(words)

    def test_layout_matches_firmware(self):
        """The header and record word indices are the ones src/main.rs declares."""
        source = (LAB / "src/main.rs").read_text()
        for name in ("STATE", "MODE", "BATCH", "THRESHOLD", "POLLS", "NONCE", "GAPS", "REQUESTS_FIRST",
                     "REQUESTS_LAST", "REQUESTS_BEFORE", "REQUESTS_AFTER", "SPURIOUS_BEFORE", "SPURIOUS_AFTER",
                     "DUPLICATES_BEFORE", "DUPLICATES_AFTER", "WRAP_ENTRIES", "ENTRIES53", "STAMP_MIN", "STAMP_MAX",
                     "MS_CYCLES", "LENGTH_US", "POLL_PASSES", "CLASSES", "BINS", "BIN_SHIFT"):
            self.assertIn(f"pub const {name}: usize = {getattr(a, name)};", source)
        for name in ("STATE", "MODE", "BATCH", "NONCE", "CLASSES", "BINS"):
            self.assertEqual(getattr(collect, f"W_{name}"), getattr(a, name))
        self.assertIn('*b"SPRE"', source)
        self.assertIn(f"const VERSION: u32 = {a.LAYOUT[1]};", source)
        self.assertEqual(collect.VERSION, a.LAYOUT[1])
        self.assertIn(f"pub const RECORD_WORDS: usize = {a.WRAP_ARG1 + 1};", source)
        self.assertEqual(collect.CLOCK_IDS, a.CLOCK_IDS)



class Static(unittest.TestCase):
    LISTING = """
10000100 <wrap>:
10000100: b580         push {r7, lr}
10000102: f5ad 7d00    sub.w sp, sp, #512
10000106: f000 f801    bl 1000010c <__Thumbv7ABSLongThunk_handler>
1000010a: bd80         pop {r7, pc}

1000010c <__Thumbv7ABSLongThunk_handler>:
1000010c: f240 5c01    movw ip, #1281
10000110: f2c2 0c00    movt ip, #8192
10000114: 4760         bx ip
"""

    def test_listing(self):
        listing = static.functions(self.LISTING)
        self.assertEqual(static.calls(listing["wrap"]), ["__Thumbv7ABSLongThunk_handler"])
        self.assertEqual(static.frame(listing["wrap"]), 8 + 512)
        self.assertEqual([t for _, t in listing["__Thumbv7ABSLongThunk_handler"]],
                         ["movw ip, #1281", "movt ip, #8192", "bx ip"])

    def test_stack_paths_failure(self):
        with self.assertRaisesRegex(RuntimeError, "stack-paths"):
            static.stack_paths(["sh", "-c", "echo unresolved-indirect-call; exit 1", "x"], "elf", ["root"])

    def test_stack_paths_output(self):
        text = "stack root=a vector=extra bytes=192\nstack_static=PASS s_plat=392 h57=160 margin=768 stack0=2816"
        bounds, fields = static.stack_paths(["sh", "-c", f"printf '{text}\\n'", "x"], "elf", ["a"])
        self.assertEqual(bounds, {"a": 192})
        self.assertEqual(fields["margin"], 768)


if __name__ == "__main__":
    unittest.main()
