#!/usr/bin/env python3
"""Host tests of scmi-preempt/analyse.py, collect.py and static_check.py with invented records in
the recorded format, a fake firmware/Linux world for whole collector runs and invented listings."""
import contextlib
import copy
import io
import json
import tempfile
import types
import unittest
from pathlib import Path

import labverify

LAB = Path(__file__).parent / "scmi-preempt"
a = labverify.load(LAB / "analyse.py")
collect = labverify.load(LAB / "collect.py")
static = labverify.load(LAB / "static_check.py")

NONCE = 0x1A2B3C4D
WANT = 100
SERVING = 2
MODE = {"boot": 0, "thread": 0, "handler": 1, "wrapped": 2}
MSG = {"RATE_SET": 5, "RATE_GET": 6, "CONFIG_SET": 7}
STEADY, AFTER_RECORD, AFTER_POLL = 28, 300, 52  # quiet pass cycles per class (multiples of the bin)
STAMP = 30
QUIET = 100  # cycles of quiet passes between two records


def word(n):
    return n << 16 | SERVING


def header_word(message, token, protocol=0x14):
    return token << 18 | protocol << 10 | message


def payload(kind, clock, direction="-", rate=25_000_000):
    words = {"RATE_SET": [0, clock, rate, 0], "RATE_GET": [clock], "CONFIG_SET": [clock, int(direction == "on")]}[kind]
    return "".join(w.to_bytes(4, "little").hex() for w in words)


def a_word(value):
    """One payload word as the trace prints it."""
    return value.to_bytes(4, "little").hex()


def histogram():
    h = [0] * (4 * 256)
    h[0 * 256 + STEADY // 4] = 1_000_000
    h[1 * 256 + AFTER_RECORD // 4] = 1_000
    h[2 * 256 + AFTER_POLL // 4] = 50
    return h


def body(kind):
    return {"RATE_SET": 1900, "RATE_GET": 1000, "CONFIG_SET": 1150}.get(kind, 700)


def make_batch(sequence, mode, messages, first):
    """Header, histogram and records of a clean batch: two edges and one record per message, each
    with certified boundaries and the firmware's evidence. `messages`: (protocol, message id,
    token, payload words, status, kind name). Returns them and the count after the batch."""
    wrapped = mode == "wrapped"
    stamp, n = 1000, first
    records = [[40, stamp + 40, a.EDGE, word(n), word(n), word(n), word(n), word(n), 0, 0, 0, 0, 0, 0]]
    stamp += 40
    for protocol, message, token, words, status, name in messages:
        stamp += QUIET
        gap = STEADY + body(name) + (STAMP + 60 if wrapped else 0)
        h = header_word(message, token, protocol)
        args = (words + [0xFFFF_FFFF] * 2)[:2]
        end = (stamp + gap) & a.MASK24
        records.append([gap, end, 1 << 8 | a.STABLE, word(n), word(n), word(n + 1), word(n + 1), word(n + 1), h, status,
                        body(name) + STAMP if wrapped else 0, h if wrapped else 0,
                        args[0] if wrapped else 0, args[1] if wrapped else 0])
        stamp, n = end, n + 1
    stamp += QUIET
    records.append([25, (stamp + 25) & a.MASK24, a.AFTER_POLL | a.EDGE, word(n), word(n), word(n), word(n), word(n),
                    0, 0, 0, 0, 0, 0])
    header = [0] * 40
    header[:5] = [a.LAYOUT[0], a.LAYOUT[1], 40, 256, 14]
    header[a.MODE], header[a.BATCH], header[a.LIMIT], header[a.NONCE] = MODE[mode], sequence, 1024, NONCE
    header[a.GAPS] = len(records)
    header[a.REQUESTS_FIRST], header[a.REQUESTS_LAST] = word(first), word(n)
    header[a.REQUESTS_BEFORE], header[a.REQUESTS_AFTER] = first, n
    header[a.WRAP_ENTRIES] = n - first if wrapped else 0
    header[a.STAMP_MIN], header[a.STAMP_MAX] = STAMP, STAMP + 2
    header[a.MS_CYCLES] = 200_010
    header[a.CLASSES], header[a.BINS], header[a.BIN_SHIFT] = 4, 256, 2
    return header, histogram(), records, n


def command(kind, clock, token, direction="-", rate=25_000_000, status=0):
    return {"pt": 0x14, "msg": MSG[kind], "seq": token, "tid": f"{token:x}", "payload": payload(kind, clock, direction, rate),
            "status": status, "instance": 0, "ch": 0x14, "problem": None}


class Campaign:
    def __init__(self):
        self.sequence, self.token, self.count = 0, 0, 100

    def batch(self, mode, stimulus, clock, actions):
        self.sequence += 1
        pattern = a.PATTERNS.get(stimulus) or [("RATE_GET", clock, "-")]
        messages, linux = [], []
        for _ in range(actions):
            for kind_name, clk, direction in pattern:
                self.token += 1
                t = command(kind_name, a.CLOCK_IDS[clk], self.token, direction)
                linux.append(t)
                messages.append((0x14, MSG[kind_name], self.token, a.payload_words(t["payload"]), 0, kind_name))
        header, hist, records, self.count = make_batch(self.sequence, mode, messages, self.count)
        return {"name": f"batch-{self.sequence:04}", "mode": mode, "stimulus": stimulus, "clock": clock,
                "actions": actions, "header": header, "histogram": hist, "records": records, "lost": 0,
                "linux": linux, "trace_problems": [], "trace_loss": None}

    def boot(self):
        messages = []
        for protocol, message in [(0x10, 0), (0x10, 1), (0x14, 0), (0x14, 3), (0x14, 3), (0x14, 4), (0x14, 7)]:
            self.token += 1
            messages.append((protocol, message, self.token, [], 0, a.kind(protocol, message)))
        header, hist, records, self.count = make_batch(0, "boot", messages, self.count)
        return {"name": "boot", "mode": "boot", "stimulus": "boot", "clock": "-", "actions": 0, "header": header,
                "histogram": hist, "records": records, "lost": 0, "linux": None, "trace_problems": None,
                "trace_loss": None}


def campaign():
    c = Campaign()
    batches = [c.boot()]
    stages = []
    for mode in ("thread", "handler", "wrapped"):
        for stimulus, clock, actions in (("rate-get", "sys", 110), ("config", "uart", 110), ("rate-set", "i2s", 110)):
            for half in (actions // 2, actions - actions // 2):
                batches.append(c.batch(mode, stimulus, clock, half))
            stages.append({"mode": mode, "stimulus": stimulus, "clock": clock, "state": "done",
                           "targets": [{"stimulus": stimulus, "kind": k, "clock": cl, "dir": d, "n": WANT}
                                       for k, cl, d in collect.targets(stimulus, clock)]})
    meta = {"nonce": NONCE, "finished": True, "instance": 0,
            "runs": [{"stages": stages, "outcome": "ok", "needs_restore": True,
                      "restore": {"initial": 50_000_000, "restored": 50_000_000, "cycles": 166, "ok": True,
                                  "kernel": {"of_leak": 1, "probe_fail": 1}, "kernel_lines": []}}]}
    return meta, batches


def uart(batches, end=True, nonce=NONCE):
    lines = [f"SCMI_PREEMPT_READY nonce={nonce:08x} limit=1024 stamp_min=30 stamp_max=32 irq57_priority=6 handler_priority=7"]
    for b in batches:
        h = b["header"]
        lines.append(f"SCMI_PREEMPT_BATCH nonce={nonce:08x} seq={h[a.BATCH]} mode={h[a.MODE]} gaps={h[a.GAPS]} "
                     f"lost={b['lost']} requests={(a.count(h[a.REQUESTS_LAST]) - a.count(h[a.REQUESTS_FIRST])) & 0xFFFF} "
                     f"spurious57=0 duplicates=0 irq53={h[a.ENTRIES53]} wraps={h[a.WRAP_ENTRIES]} ms_cycles=200010 length_us=1")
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


def report_fields(out):
    return labverify.fields(next(l for l in out.splitlines() if l.startswith("SCMI_PREEMPT_REPORT ")))


def drop(batch, index):
    """Removes record `index` (keeps the header's gap count)."""
    del batch["records"][index]
    batch["header"][a.GAPS] -= 1


def adjacent(batch, i):
    """Makes record i start at record i-1's end stamp."""
    r, q = batch["records"][i - 1], batch["records"][i]
    q[a.END] = (r[a.END] + q[a.GAP]) & a.MASK24


class Report(unittest.TestCase):
    def setUp(self):
        self.meta, self.batches = campaign()

    def mutate(self, change, expect, status=1, uart_bytes=uart, meta_change=None):
        batches, meta = copy.deepcopy(self.batches), copy.deepcopy(self.meta)
        change(batches)
        if meta_change:
            meta_change(meta)
        got, out = run_report(meta, batches, uart_bytes(batches) if uart_bytes else None)
        self.assertEqual(got, status, out[-3000:])
        self.assertIn(expect, out)
        return out

    def test_pass(self):
        status, out = run_report(self.meta, self.batches, uart(self.batches))
        self.assertEqual(status, 0, out[-3000:])
        self.assertIn("SCMI_PREEMPT_REPORT result=OK", out)
        rows = {(f["mode"], f["kind"], f["clock"], f["dir"]): f for f in
                (labverify.fields(l) for l in out.splitlines() if l.startswith("SCMI_PREEMPT_ROW "))}
        r = rows["wrapped", "RATE_GET", "sys", "-"]
        self.assertEqual(r["n"], "110")
        # held = gap - steady median; span = raw span - stamp; outside = held - span.
        self.assertEqual(r["held_ns_min"], str(round((1000 + STAMP + 60) * 5)))
        self.assertEqual(r["span_ns_min"], str(1000 * 5))
        self.assertEqual(r["outside_span_ns_min"], str((STAMP + 60) * 5))
        self.assertEqual(r["clock_source"], "wrapper")
        self.assertEqual(rows["thread", "RATE_GET", "sys", "-"]["clock_source"], "trace-payload")
        self.assertEqual(r["baseline_spread_cyc"], "0")
        self.assertEqual(rows["thread", "RATE_GET", "sys", "-"]["held_ns_p50"], str(1000 * 5))
        self.assertEqual(rows["handler", "CONFIG_SET", "uart", "on"]["n"], "110")
        self.assertEqual(rows["handler", "CONFIG_SET", "uart", "off"]["n"], "110")
        self.assertEqual(rows["thread", "RATE_GET", "i2s", "-"]["n"], "220")
        self.assertEqual(rows["boot", "CLOCK_ATTRIBUTES", "-", "-"]["clock_source"], "none")
        self.assertIn("SCMI_PREEMPT_BOOT coverage_from=first_stamp_after_ready requests_before=100 window=7", out)
        self.assertIn("SCMI_PREEMPT_BASELINE mode=thread class=steady passes=6000000 min_cyc=28 p50_cyc=28", out)
        self.assertEqual(r["baseline_cyc"], "steady:28")
        self.assertEqual(r["stamp_cyc"], str(STAMP))
        self.assertIn("SCMI_PREEMPT_RESTORE run=0 initial=50000000 restored=50000000 cycles=166 of_leak=1 probe_fail=1", out)
        f = report_fields(out)
        self.assertTrue(all(f[k] == "0" for k in a.CATEGORIES), f)

    def test_load_round_trip(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "run.json").write_text(json.dumps(self.meta))
            (d / "batches.jsonl").write_text("".join(json.dumps(b) + "\n" for b in self.batches))
            meta, batches = a.load(d)
        self.assertEqual(run_report(meta, batches, uart(batches))[0], 0)

    # Finding 1: boundaries, edges and the window.
    def test_interleaving_2_1(self):
        """A after record 1's start, B across its end stamp, C before record 2's end: the counts
        would read 2, 1 after the stamp; the uncertified boundary joins both into one group."""
        def change(batches):
            b = find(batches)
            r1, r2 = b["records"][1], b["records"][2]
            n = a.count(r1[a.START_AFTER])
            r1[a.END_BEFORE], r1[a.END_AFTER] = word(n + 1), word(n + 2)
            r2[a.START_BEFORE], r2[a.START_AFTER] = word(n + 1), word(n + 2)
            r2[a.END_BEFORE] = r2[a.END_AFTER] = r2[a.EVIDENCE] = word(n + 3)
            adjacent(b, 2)
            drop(b, 3)
        out = self.mutate(change, "ambiguous=3", status=3)
        self.assertNotIn("SANITY_FAIL", out)

    def test_interleaving_2_0(self):
        def change(batches):
            b = find(batches)
            r1, r2 = b["records"][1], b["records"][2]
            n = a.count(r1[a.START_AFTER])
            r1[a.END_BEFORE], r1[a.END_AFTER] = word(n + 1), word(n + 2)
            r2[a.START_BEFORE], r2[a.START_AFTER] = word(n + 1), word(n + 2)
            adjacent(b, 2)
        self.mutate(change, "ambiguous=2", status=3)

    def test_boundary_chain_checked(self):
        def change(batches):
            b = find(batches)
            b["records"][2][a.START_AFTER] += 1 << 16
        self.mutate(change, "record 2: the published word moved between records 1 and 2")

    def test_boot_header_advance(self):
        """An IRQ57 after the end stamp but before the header read: the header is the next one."""
        def change(batches):
            r = batches[0]["records"][2]
            r[a.EVIDENCE] += 1 << 16
        self.mutate(change, "unattributed=1", status=3)

    def test_wrapped_evidence_advance(self):
        def change(batches):
            find(batches, "wrapped")["records"][2][a.EVIDENCE] += 1 << 16
        self.mutate(change, "unattributed=1", status=3)

    def test_direct_needs_firmware_header(self):
        """Direct mode: an interval whose header read is not evidence is tied to the command by
        the trace alone, so it is not published."""
        def change(batches):
            find(batches)["records"][2][a.EVIDENCE] += 1 << 16
        out = self.mutate(change, "unattributed=1", status=3)
        self.assertNotIn("attributed=firmware+trace+trace", out)

    def test_direct_needs_stable_header(self):
        def change(batches):
            find(batches)["records"][2][a.INFO] &= ~a.STABLE
        self.mutate(change, "unattributed=1", status=3)

    # An empty batch that is rejected still prevents OK (a183 finding 2).
    @staticmethod
    def empty_batch(batches):
        first = a.count(batches[-1]["header"][a.REQUESTS_LAST])
        header, hist, records, _ = make_batch(len(batches), "thread", [], first)
        batch = {"name": f"batch-{len(batches):04}", "mode": "thread", "stimulus": "rate-get", "clock": "sys",
                 "actions": 0, "header": header, "histogram": hist, "records": records, "lost": 0, "linux": [],
                 "trace_problems": [], "trace_loss": None}
        batches.append(batch)
        return batch

    def test_empty_batch_is_harmless(self):
        self.mutate(self.empty_batch, "rejected_batches=0", status=0)

    def test_empty_batch_irq53_rejected(self):
        out = self.mutate(lambda batches: self.empty_batch(batches)["header"].__setitem__(a.ENTRIES53, 1),
                          "rejected_batches=1", status=3)
        self.assertIn("rejected_batch=0", out)
        self.assertIn("SCMI_PREEMPT_MISSING 1 rejected batches", out)

    def test_empty_batch_orphan_trace_rejected(self):
        def change(batches):
            self.empty_batch(batches)["trace_problems"] = ["end of transfer id 99 without a begin"]
        out = self.mutate(change, "rejected_batches=1", status=3)
        self.assertIn("trace_unpaired=0", out)

    # The command channel (a183 finding 3).
    def test_foreign_channel(self):
        def change(batches):
            find(batches)["linux"][4]["ch"] = 0x13
        self.mutate(change, "trace_unpaired=55", status=3, meta_change=lambda meta: meta.__setitem__("channel", 0x14))

    def test_two_channels_without_manifest(self):
        def change(batches):
            find(batches)["linux"][4]["ch"] = 0x13
        self.mutate(change, "the RP1 SCMI instance and channel are not known", status=1)

    def test_channel_from_manifest(self):
        out = self.mutate(lambda batches: None, "result=OK", status=0,
                          meta_change=lambda meta: meta.__setitem__("channel", 0x14))
        self.assertIn("SCMI_PREEMPT_TRACE instance=0 channel=0x14 source=manifest", out)

    def test_channel_inferred(self):
        out = self.mutate(lambda batches: None, "result=OK", status=0)
        self.assertIn("SCMI_PREEMPT_TRACE instance=0 channel=0x14 source=inferred", out)

    def test_manifest_channel_differs(self):
        self.mutate(lambda batches: None, "trace_unpaired=", status=3,
                    meta_change=lambda meta: meta.__setitem__("channel", 0x13))

    def test_entry_in_acknowledgement_edge(self):
        def change(batches):
            b = find(batches)
            n = a.count(b["records"][0][a.END_AFTER])
            b["records"][0][a.END_BEFORE] = b["records"][0][a.END_AFTER] = b["records"][0][a.EVIDENCE] = word(n + 1)
            drop(b, 1)
        self.mutate(change, "edge=1", status=3)

    def test_entry_in_stop_edge(self):
        def change(batches):
            b = find(batches)
            last = b["records"][-1]
            n = a.count(last[a.START_AFTER])
            drop(b, len(b["records"]) - 2)
            last[a.START_BEFORE] = last[a.START_AFTER] = word(n - 1)
        self.mutate(change, "edge=1", status=3)

    def test_edges_required(self):
        def change(batches):
            find(batches)["records"][0][a.INFO] &= ~a.EDGE
        self.mutate(change, "edges are not the first and the last record")

    def test_outside_window(self):
        def change(batches):
            find(batches)["header"][a.REQUESTS_AFTER] += 1
        out = self.mutate(change, "outside_window=1", status=3)
        self.assertIn("rejected_batch=55", out)

    def test_requests_sum(self):
        def change(batches):
            h = find(batches)["header"]
            h[a.REQUESTS_LAST] += 1 << 16
            h[a.REQUESTS_AFTER] += 1
        self.mutate(change, "the edges do not hold the batch's first and last published word")

    def test_saturated(self):
        def change(batches):
            h = find(batches)["header"]
            h[a.REQUESTS_LAST] = word(0xFFFF)
        self.mutate(change, "request count saturated")

    def test_lost(self):
        def change(batches):
            b = find(batches)
            b["lost"] = 1
            b["header"][a.GAPS] += 1
        self.mutate(change, "lost=1")

    # Finding 2: anything but a certified, attributed, baselined sample is INCOMPLETE.
    def test_merged_with_surplus(self):
        def change(batches):
            b = find(batches)
            r1, r2 = b["records"][1], b["records"][2]
            r1[a.END_BEFORE] = r1[a.END_AFTER] = r1[a.EVIDENCE] = r2[a.END_AFTER]
            drop(b, 2)
        self.mutate(change, "merged=2", status=3)

    def test_error_with_surplus(self):
        def change(batches):
            b = find(batches)
            b["linux"][4]["status"] = -110
            b["records"][5][a.STATUS] = 0xFFFF_FFFD
        self.mutate(change, "error=1", status=3)

    def test_no_baseline_with_surplus(self):
        self.mutate(lambda batches: find(batches)["records"][1].__setitem__(a.INFO, a.STABLE | 3), "no_baseline=1", status=3)

    def test_boot_no_baseline(self):
        def change(batches):
            batches[0]["histogram"] = [0] * (4 * 256)
        self.mutate(change, "no_baseline=7", status=3)

    def test_boot_error_status_is_a_row(self):
        def change(batches):
            batches[0]["records"][-2][a.STATUS] = 0xFFFF_FFFF
        out = self.mutate(change, "boot_error_status=1", status=0)
        self.assertIn("status=0xffffffff", out)

    def test_irq53_rejects_batch(self):
        out = self.mutate(lambda batches: find(batches)["header"].__setitem__(a.ENTRIES53, 1), "rejected_batch=55", status=3)
        self.assertIn("1 IRQ53 entries", out)

    def test_duplicates_reject_batch(self):
        self.mutate(lambda batches: find(batches)["header"].__setitem__(a.DUPLICATES_AFTER, 1), "rejected_batch=55", status=3)

    def test_spurious_reject_batch(self):
        self.mutate(lambda batches: find(batches)["header"].__setitem__(a.SPURIOUS_AFTER, 2), "0 duplicate and 2 spurious", status=3)

    # Pairing with the trace.
    def test_header_mismatch(self):
        """A CONFIG_SET record turned into RATE_GET with token and counts unchanged."""
        def change(batches):
            r = find(batches, stimulus="config")["records"][1]
            r[a.HEADER] = (r[a.HEADER] & ~0xFF) | 6
        self.mutate(change, "group 1: header RATE_GET")

    def test_linux_count(self):
        self.mutate(lambda batches: find(batches)["linux"].pop(), "Linux traced 54 commands")

    def test_foreign_clock(self):
        """Direct mode: only the trace names the clock, and it is not the stimulus's."""
        def change(batches):
            find(batches)["linux"][7]["payload"] = payload("RATE_GET", a.CLOCK_IDS["eth"])
        out = self.mutate(change, "unattributed=1", status=3)
        self.assertNotIn("clock=eth", out)

    def test_foreign_kind(self):
        def change(batches):
            find(batches)["linux"][7]["msg"] = 7
        self.mutate(change, "kinds are not 55 x")

    def test_payload_race_wrapped(self):
        """a179 boot 2: a RATE_GET's traced CMND payload held the rate just set (6,250,000);
        the wrapper's certified capture says clock 11. The capture counts."""
        def change(batches):
            b = find(batches, "wrapped", "rate-set")
            b["linux"][1]["payload"] = "105e5f00"
        out = self.mutate(change, "trace_payload_mismatch=1", status=0)
        self.assertNotIn("id6250000", out)

    def race(self, stimulus, index, payload, expect, status, mode="thread", also=None):
        """Replaces one traced request payload; `also` changes the command and its record."""
        def change(batches):
            b = find(batches, mode, stimulus)
            b["linux"][index]["payload"] = payload
            if also:
                also(b["linux"][index], b["records"][index + 1])
        return self.mutate(change, expect, status=status)

    def test_reply_in_request_is_counted(self):
        """HW, 2026-12-23: a direct-mode RATE_GET's traced request held the rate just set. The
        sample is left out of the rows; nothing else changes."""
        for mode in ("thread", "handler"):
            for stimulus, index, rate, clock, n in (("rate-set", 1, 25_000_000, "i2s", 219),
                                                    ("rate-set", 2, 25_000_000, "i2s", 219),
                                                    ("rate-get", 7, 200_000_000, "sys", 109),
                                                    ("config", 1, 50_000_000, "uart", 109)):
                with self.subTest(mode=mode, stimulus=stimulus, index=index):
                    out = self.race(stimulus, index, a_word(rate), "trace_artifacts=1 ", 0, mode)
                    f = report_fields(out)
                    self.assertEqual((f["result"], f["unattributed"], f["trace_payload_mismatch"]), ("OK", "0", "0"))
                    self.assertRegex(out, f"ROW mode={mode} kind=RATE_GET clock={clock} .* n={n} ")

    def test_reply_in_request_follows_the_last_rate_set(self):
        def change(batches):
            linux = find(batches, "thread", "rate-set")["linux"]
            linux[3]["payload"] = payload("RATE_SET", a.CLOCK_IDS["i2s"], rate=6_250_000)
            linux[5]["payload"] = a_word(6_250_000)
        self.mutate(change, "trace_artifacts=1 ", status=0)

    def test_reply_in_request_near_misses(self):
        rate = a_word(25_000_000)
        for name, stimulus, index, text in (
                ("other value", "rate-set", 1, a_word(25_000_001)),
                ("an earlier rate", "rate-set", 1, a_word(50_000_000)),
                ("another clock's rate", "rate-get", 7, a_word(125_000_000)),
                ("another clock's ID", "rate-get", 7, a_word(5)),
                ("both reply words", "rate-set", 1, rate + a_word(0)),
                ("no payload", "rate-set", 1, ""),
                ("RATE_SET", "rate-set", 3, rate),
                ("CONFIG_SET", "config", 0, a_word(50_000_000))):
            with self.subTest(name):
                out = self.race(stimulus, index, text, "unattributed=1 ", 3)
                self.assertIn("trace_artifacts=0 ", out)

    def test_reply_in_request_needs_a_clean_firmware_record(self):
        rate = a_word(25_000_000)

        def linux_status(t, r):
            t["status"] = -1

        def firmware_status(t, r):
            r[a.STATUS] = 0xFFFF_FFFF

        def both_status(t, r):
            linux_status(t, r)
            firmware_status(t, r)

        def header(t, r):
            r[a.HEADER] = header_word(MSG["RATE_SET"], t["seq"])

        def token(t, r):
            r[a.HEADER] = header_word(MSG["RATE_GET"], t["seq"] + 1)

        def unstable(t, r):
            r[a.INFO] &= ~a.STABLE

        def short(t, r):  # held off for less than a quiet pass
            r[a.GAP] = STEADY

        for also, expect, status in ((linux_status, "response status", 1), (firmware_status, "response status", 1),
                                     (both_status, "unattributed=1 ", 3), (header, "header RATE_SET", 1),
                                     (token, "token", 1), (unstable, "unattributed=1 ", 3), (short, "held off", 1)):
            with self.subTest(also.__name__):
                out = self.race("rate-set", 1, rate, expect, status, also=also)
                self.assertIn("trace_artifacts=0 ", out)

    def test_reply_in_request_of_a_clock_without_known_rate(self):
        def recognised(clock, rate):
            t = dict(command("RATE_GET", a.CLOCK_IDS[clock], 1), payload=a_word(rate))
            r = [0] * 14
            r[a.HEADER] = header_word(MSG["RATE_GET"], 1)
            return a.reply_in_request([t], 0, r, ("RATE_GET", clock, "-"))
        self.assertTrue(recognised("eth", 125_000_000))
        self.assertFalse(recognised("adc", 50_000_000))
        self.assertFalse(recognised("i2s", 50_000_000))  # no RATE_SET before it in the batch

    def test_trace_problem_rejects_pairing(self):
        def change(batches):
            find(batches)["linux"][3]["problem"] = "ambiguous begin"
        self.mutate(change, "trace_unpaired=55", status=3)

    def test_trace_events_without_command(self):
        def change(batches):
            find(batches)["trace_problems"] = ["begin pt=14 msg=06 seq=0001 without a command"]
        self.mutate(change, "trace_unpaired=55", status=3)

    def test_trace_loss(self):
        self.mutate(lambda batches: find(batches).update(trace_loss="LOST EVENTS marker"), "trace incomplete: LOST EVENTS")

    # Wrapped records against the request payload.
    def test_wrapper_direction(self):
        def change(batches):
            find(batches, "wrapped", "config")["records"][1][a.WRAP_ARG1] = 0
        self.mutate(change, "group 1: the wrapper captured ('CONFIG_SET', 'uart', 'off')")

    # Round 4: an uncertified stamp is no boundary; the interval spans k passes.
    @staticmethod
    def span(batch, index, k, polls=0, entries=1, irq=None):
        """Makes record `index` span k passes (a179: the entry ran across a skipped stamp) and
        hold `entries` entries; its gap grows by the extra passes."""
        r = batch["records"][index]
        r[a.INFO] = (r[a.INFO] & 0xFF) | k << 8 | polls << 16
        r[a.GAP] += (k - 1 - polls) * STEADY + polls * AFTER_POLL
        r[a.END] = (r[a.END] + (k - 1 - polls) * STEADY + polls * AFTER_POLL) & a.MASK24
        return r

    def test_a179_entry_before_skipped_stamp(self):
        """a179 case A: IRQ between the before-read and the stamp; old format: a 1,120-1,260
        cycle record with an uncertified end, then a push pass. Now one record over 2 passes."""
        out = self.mutate(lambda batches: self.span(find(batches), 1, 2), "result=OK", status=0)
        rows = [labverify.fields(l) for l in out.splitlines() if l.startswith("SCMI_PREEMPT_ROW mode=thread kind=RATE_GET clock=sys")]
        by_k = {r["spans"]: r for r in rows}
        self.assertEqual(sorted(by_k), ["1", "2"])
        self.assertEqual(by_k["2"]["n"], "1")
        self.assertEqual(by_k["2"]["held_ns_p50"], by_k["1"]["held_ns_p50"])
        self.assertEqual(by_k["2"]["baseline_cyc"], f"steady:{STEADY}x2")
        self.assertEqual(by_k["2"]["raw_cyc_min"], str(2 * STEADY + 1000))

    def test_a179_entry_after_stamp(self):
        """a179 case B: IRQ between the stamp and the after-read (old format: a ~50-cycle record
        and a long one). Now the same 2-pass record; its first pass after a record push."""
        def change(batches):
            r = self.span(find(batches), 2, 2)
            r[a.INFO] |= a.AFTER_RECORD
            r[a.GAP] += AFTER_RECORD - STEADY
        out = self.mutate(change, "result=OK", status=0)
        self.assertIn(f"baseline_cyc=after-record:{AFTER_RECORD}+steady:{STEADY}", out)

    def test_span_with_poll(self):
        out = self.mutate(lambda batches: self.span(find(batches), 1, 3, polls=1), "result=OK", status=0)
        self.assertIn("spans=3 n=1", out)
        self.assertIn(f"baseline_cyc=steady:{STEADY}x2+after-poll:{AFTER_POLL}", out)

    def test_span_k3(self):
        out = self.mutate(lambda batches: self.span(find(batches), 1, 3), "result=OK", status=0)
        self.assertIn(f"baseline_cyc=steady:{STEADY}x3", out)

    def test_two_entries_in_a_span(self):
        def change(batches):
            b = find(batches)
            r1, r2 = b["records"][1], b["records"][2]
            r1[a.END_BEFORE] = r1[a.END_AFTER] = r1[a.EVIDENCE] = r2[a.END_AFTER]
            drop(b, 2)
            self.span(b, 1, 2)
        self.mutate(change, "merged=2", status=3)

    def test_wrapper_header(self):
        self.mutate(lambda batches: find(batches, "wrapped")["records"][2].__setitem__(a.WRAP_HEADER, 0),
                    "group 2: wrapper header differs")

    def test_wrapper_total(self):
        self.mutate(lambda batches: find(batches, "wrapped")["header"].__setitem__(a.WRAP_ENTRIES, 1), "wrapper_entries=1")

    # Baselines.
    def test_class_baseline(self):
        def change(batches):
            r = find(batches)["records"][1]
            r[a.INFO] |= a.AFTER_RECORD
            r[a.GAP] += AFTER_RECORD - STEADY
        out = self.mutate(change, "result=OK", status=0)
        row = next(labverify.fields(l) for l in out.splitlines() if l.startswith("SCMI_PREEMPT_ROW mode=thread kind=RATE_GET clock=sys"))
        self.assertEqual(row["held_ns_max"], str(1000 * 5))

    # The steady pass derived from the batch lengths.
    def lengths(self, batches, mode, mean):
        """Sets LENGTH_US of `mode`'s batches so that their steady passes average `mean` cycles."""
        for b in batches:
            if b["mode"] != mode:
                continue
            h, hist = b["header"], b["histogram"]
            others = sum(i * 4 * n for c in range(1, 4) for i, n in enumerate(hist[c * 256:(c + 1) * 256]))
            cycles = mean * sum(hist[:256]) + others + sum(r[a.GAP] for r in b["records"])
            h[a.LENGTH_US] = round(cycles * 1000 / h[a.MS_CYCLES])

    def pass_check(self, out, mode):
        return labverify.fields(next(l for l in out.splitlines()
                                     if l.startswith(f"SCMI_PREEMPT_PASS_CHECK mode={mode} ")))

    def rate_get_sys(self, out):
        return next(labverify.fields(l) for l in out.splitlines()
                    if l.startswith("SCMI_PREEMPT_ROW mode=thread kind=RATE_GET clock=sys"))

    def test_derived_steady_pass_is_subtracted(self):
        # Every steady pass is in the bin 28..31; the batch lengths say they take 29 cycles.
        out = self.mutate(lambda batches: self.lengths(batches, "thread", STEADY + 1), "result=OK", status=0)
        check = self.pass_check(out, "thread")
        self.assertEqual((check["bin_cyc"], check["inside_bin"], check["used"]), ("28..31", "1", "derived"))
        self.assertAlmostEqual(float(check["derived_mean_cyc"]), STEADY + 1, places=2)
        row = self.rate_get_sys(out)
        self.assertEqual(row["baseline_cyc"], f"steady:{STEADY + 1}.000")
        # Raw interval STEADY + 1000: one cycle (5 ns) less than with the bin's lower edge.
        self.assertEqual(row["held_ns_max"], str(999 * 5))
        self.assertIn("used_cyc=29.000", out)

    def test_derived_steady_pass_outside_the_bin_is_not_used(self):
        out = self.mutate(lambda batches: self.lengths(batches, "thread", STEADY + 5), "result=OK", status=0)
        check = self.pass_check(out, "thread")
        self.assertEqual((check["inside_bin"], check["used"]), ("0", "bin_edge"))
        self.assertEqual(self.rate_get_sys(out)["held_ns_max"], str(1000 * 5))

    def test_no_derivation_without_batch_lengths(self):
        # The fixtures' batches carry no LENGTH_US.
        status, out = run_report(self.meta, self.batches, uart(self.batches))
        self.assertEqual(status, 0, out[-3000:])
        self.assertIn("SCMI_PREEMPT_PASS_CHECK mode=thread class=steady bin_cyc=28..31 derived=none used=bin_edge", out)
        # One mode's batch with lost records leaves that mode without a derived pass.
        def lost(batches):
            self.lengths(batches, "thread", STEADY + 1)
            find(batches)["lost"] = 1
        self.assertEqual(a.Baselines.derived(self.baselines_of(lost), "thread"), None)

    def baselines_of(self, change):
        batches = copy.deepcopy(self.batches)
        change(batches)
        baselines = a.Baselines()
        for b in batches:
            baselines.add(b["mode"], b["header"], b["histogram"], b["records"], b["lost"])
        return baselines

    def test_unexplained_long_pass(self):
        """A quiet pass (no entry) longer than the shortest IRQ57 interval of its mode."""
        def change(batches):
            h = find(batches)["header"]
            h[a.OVERFLOW + 0], h[a.LONGEST + 0] = 1, 1500
        out = self.mutate(change, "unexplained long pass: thread/steady quiet pass of 1500 cycles", status=3)
        self.assertIn("overflow=1", out)

    def test_overflowing_median_is_no_baseline(self):
        def change(batches):
            for b in batches:
                if b["mode"] == "thread":
                    b["histogram"][1 * 256 + AFTER_RECORD // 4] = 0
                    b["header"][a.OVERFLOW + 1], b["header"][a.LONGEST + 1] = 1000, 1100
            find(batches)["records"][1][a.INFO] |= a.AFTER_RECORD
        self.mutate(change, "no_baseline=1", status=3)

    def test_negative_held_off(self):
        def change(batches):
            find(batches)["records"][1][a.GAP] = STEADY - 4
        self.mutate(change, "held off -4 cycles (raw 24 - baseline 28)")

    def test_negative_outside_span(self):
        """a176: a wrapped sample whose span exceeds its interval (outside span -3.795 us)."""
        def change(batches):
            r = find(batches, "wrapped")["records"][1]
            r[a.SPAN] = r[a.GAP] + 500
        self.mutate(change, "calibrated span")

    def test_record_chain_of_a176(self):
        """a176's defect in this format: after-record passes of 292 cycles recorded although no
        entry happened, until the ring was full; records lost. The firmware no longer decides by
        duration, so such records cannot come from it; the analyser names them."""
        def change(batches):
            b = find(batches)
            r = b["records"][1]
            chain, end = [], r[a.END]
            for _ in range(5):
                end = (end + 292) & a.MASK24
                chain.append([292, end, a.AFTER_RECORD, r[a.END_AFTER], r[a.END_AFTER], r[a.END_AFTER], r[a.END_AFTER],
                              r[a.END_AFTER], r[a.HEADER], 0, 0, 0, 0, 0])
            b["records"][2:2] = chain
            b["lost"] = 3
            b["header"][a.GAPS] += 5 + 3
        out = self.mutate(change, "record 2: recorded although the entry word did not move")
        self.assertIn("lost=3", out)
        self.assertIn("merged=0", out)

    def test_clock_rate(self):
        self.mutate(lambda batches: find(batches)["header"].__setitem__(a.MS_CYCLES, 190_000), "ms_cycles=190000")

    # Finding 4: manifest, sequence and completion.
    def test_sequence_gap(self):
        def change(batches):
            batches.remove(find(batches, "handler", "config"))
        self.mutate(change, "is not 0, 1, 2, ...")

    def test_unfinished(self):
        self.mutate(lambda batches: None, "the campaign is not finished", status=3,
                    uart_bytes=lambda b: uart(b, end=False), meta_change=lambda m: m.update(finished=False))

    def test_no_uart(self):
        self.mutate(lambda batches: None, "no UART log", status=3, uart_bytes=None)

    def test_failed_stage(self):
        def meta_change(m):
            m["runs"][0]["stages"][-1].update(state="failed", error="RuntimeError: i2s has a consumer")
            m["runs"][0].update(outcome="failed")
        self.mutate(lambda batches: None, "stage wrapped/rate-set/i2s: failed RuntimeError: i2s has a consumer",
                    status=3, meta_change=meta_change)

    def test_open_stage(self):
        self.mutate(lambda batches: None, "stage thread/config/uart: running", status=3,
                    meta_change=lambda m: m["runs"][0]["stages"][1].update(state="running"))

    def test_restore_missing(self):
        self.mutate(lambda batches: None, "i2s rate not restored: None", status=3,
                    meta_change=lambda m: m["runs"][0].update(restore=None))

    def test_restore_failed(self):
        self.mutate(lambda batches: None, "i2s rate not restored", status=3,
                    meta_change=lambda m: m["runs"][0]["restore"].update(ok=False, restored=25_000_000))

    def test_coverage_short(self):
        def meta_change(m):
            for stage in m["runs"][0]["stages"]:
                for t in stage["targets"]:
                    t["n"] = 111
        self.mutate(lambda batches: None, "SCMI_PREEMPT_MISSING thread/RATE_GET/sys/- n=110 want=111", status=3,
                    meta_change=meta_change)

    # Finding 6 evidence: UART.
    def test_uart_ready_nonce(self):
        self.mutate(lambda batches: None, "uart: READY lines", uart_bytes=lambda b: uart(b, nonce=5))

    def test_uart_end_missing(self):
        self.mutate(lambda batches: None, "uart: END []", status=3, uart_bytes=lambda b: uart(b, end=False))

    def test_uart_batch_fields(self):
        def bad(batches):
            return uart(batches).decode().replace("seq=3 mode=0", "seq=3 mode=2").encode()
        self.mutate(lambda batches: None, "uart: batch 3 logged", uart_bytes=bad)

    def test_nonce(self):
        self.mutate(lambda batches: find(batches)["header"].__setitem__(a.NONCE, 7), "nonce 00000007")

    def test_percentile(self):
        self.assertEqual(a.summary(list(range(1, 1001))), (1, 500, 990, 1000))
        self.assertEqual(a.hist_quantile([0, 3, 0, 1], 0.5, 2), 2)
        self.assertEqual(a.hist_quantile([0, 3, 0, 1], 1.0, 2), 6)


class Trace(unittest.TestCase):
    HEAD = "# tracer: nop\n#\n# entries-in-buffer/entries-written: 9/9   #P:4\n"

    @staticmethod
    def begin(seq, tid, msg=6):
        return f"  p-1 [001] ..... 1.0: scmi_xfer_begin: pt=14 msg_id={msg:02X} seq={seq:04X} transfer_id={tid:X} poll=0\n"

    @staticmethod
    def cmnd(seq, payload_hex, instance=0, msg=6, ch=0x14):
        return (f"  p-1 [002] ..... 1.0: scmi_msg_dump: id={instance} ch={ch:x} pt=14 t=CMND msg_id={msg:02X} seq={seq:04X} "
                f"s=0 pyld={payload_hex}\n")

    @staticmethod
    def end(seq, tid, s=0, msg=6):
        return f"  p-1 [001] ..... 1.0: scmi_xfer_end: pt=14 msg_id={msg:02X} seq={seq:04X} transfer_id={tid:X} s={s}\n"

    def test_foreign_channel_on_our_instance(self):
        text = (self.HEAD + self.begin(1, 0x10) + self.cmnd(1, "02000000") + self.end(1, 0x10)
                + self.begin(2, 0x11) + self.cmnd(2, "02000000", ch=0x13) + self.end(2, 0x11))
        commands, problems = collect.transfers(text)
        self.assertEqual(problems, [])
        mine = collect.ours(commands, 0, 0x14)
        self.assertEqual([t["problem"] is None for t in mine], [True, False])
        self.assertIn("channel 0x13", mine[1]["problem"])

    def test_end_header_differs(self):
        """The right transfer id, but the END names another message and sequence."""
        text = self.HEAD + self.begin(1, 0x10) + self.cmnd(1, "02000000") + self.end(3, 0x10, msg=7)
        commands, problems = collect.transfers(text)
        self.assertEqual(problems, [])
        self.assertIn("end of transfer id 10 has pt=14 msg=07 seq=0003", commands[0]["problem"])

    def test_send_order(self):
        """BEGIN 1, BEGIN 2, but 2 sends first: the commands come in CMND order."""
        text = (self.HEAD + self.begin(1, 0x10) + self.begin(2, 0x11) + self.cmnd(2, "02000000") + self.cmnd(1, "05000000")
                + self.end(2, 0x11) + self.end(1, 0x10))
        commands, problems = collect.transfers(text)
        self.assertEqual([t["seq"] for t in commands], [2, 1])
        self.assertEqual([a.describe(t)[1] for t in commands], ["sys", "eth"])
        self.assertEqual(problems, [])
        self.assertTrue(all(t["problem"] is None and t["status"] == 0 for t in commands))

    def test_two_instances_equal_token(self):
        text = (self.HEAD + self.begin(5, 0x10) + self.begin(5, 0x20) + self.cmnd(5, "02000000", instance=0)
                + self.cmnd(5, "02000000", instance=1) + self.end(5, 0x10) + self.end(5, 0x20))
        commands, _ = collect.transfers(text)
        mine = collect.ours(commands, 0, 0x14)
        self.assertTrue(mine and all(t["problem"] for t in mine))

    def test_other_instance_dropped(self):
        text = self.HEAD + self.begin(5, 0x20) + self.cmnd(5, "02000000", instance=1) + self.end(5, 0x20)
        commands, problems = collect.transfers(text)
        self.assertEqual(collect.ours(commands, 0, 0x14), [])
        self.assertEqual(problems, [])

    def test_orphans(self):
        text = self.HEAD + self.begin(1, 0x10) + self.end(9, 0x99) + self.begin(2, 0x11) + self.cmnd(2, "02000000")
        commands, problems = collect.transfers(text)
        self.assertEqual([t["problem"] for t in commands], ["no end"])
        self.assertEqual(len(problems), 2)  # end without begin, begin without command

    def test_trace_loss(self):
        self.assertIsNone(collect.trace_loss(self.HEAD, [0, 0]))
        self.assertEqual(collect.trace_loss(self.HEAD + "CPU:1 [LOST EVENTS]\n", [0]), "LOST EVENTS marker")
        self.assertEqual(collect.trace_loss(self.HEAD + "CPU:1 [LOST 12 EVENTS]\n", [0]), "LOST EVENTS marker")
        self.assertIn("9/12", collect.trace_loss(self.HEAD.replace("9/9", "9/12"), [0]))
        self.assertIn("overrun", collect.trace_loss(self.HEAD, [0, 3]))
        self.assertIn("no entries", collect.trace_loss("# tracer: nop\n", [0]))


class World:
    """RP1's fixture and Linux's SCMI side, enough for whole collector runs."""

    def __init__(self):
        self.count, self.token, self.sequence, self.state = 100, 0, 0, collect.RUNNING
        self.running, self.tracing, self.served, self.trace = True, False, [], []
        self.rate, self.bound_ok, self.live_node, self.bound_now = 50_000_000, True, False, False
        self.counts, self.users, self.dtbos, self.kernel = {}, [], {50_000_000, *collect.RATES}, []
        self.batches = []
        for protocol, message in [(0x10, 0), (0x14, 3), (0x14, 7)]:
            self.token += 1
            self.served.append((protocol, message, self.token, [], 0, a.kind(protocol, message)))

    def serve(self, kind_name, clock, direction="-", rate=0):
        self.token += 1
        t = command(kind_name, a.CLOCK_IDS[clock], self.token, direction, rate)
        if self.tracing:
            self.trace.append(t)
        if self.running:
            self.served.append((0x14, MSG[kind_name], self.token, a.payload_words(t["payload"]), 0, kind_name))
        else:
            self.count += 1


class FakeFixture:
    nonce, capacity = NONCE, 256

    def __init__(self, world):
        self.world = world

    def word(self, index):
        return {collect.W_STATE: self.world.state, collect.W_BATCH: self.world.sequence}[index]

    def pending(self):
        return 0

    def start(self, mode):
        w = self.world
        w.sequence += 1
        w.state, w.running, w.mode, w.served = collect.RUNNING, True, mode, []

    def stop(self):
        w = self.world
        mode = "boot" if w.sequence == 0 else {0: "thread", 1: "handler", 2: "wrapped"}[w.mode]
        header, hist, records, w.count = make_batch(w.sequence, mode, w.served, w.count)
        w.state, w.running, w.served = collect.STOPPED, False, []
        return header, hist, records, 0

    def finish(self):
        self.world.state = collect.DONE


class FakeTrace:
    def __init__(self, world):
        self.world = world

    def begin(self):
        self.world.tracing, self.world.trace = True, []

    def end(self):
        self.world.tracing = False
        return [dict(t) for t in self.world.trace], [], None


class FakeSystem:
    def __init__(self, world):
        self.w = world

    def clk_rate(self, clock):
        self.w.serve("RATE_GET", clock)
        return self.w.rate if clock == "i2s" else 200_000_000

    def clk_counts(self, clock):
        return self.w.counts.get(clock, (0, 0))

    def tty_users(self, path):
        return self.w.users

    def open_close(self, path):
        for kind_name, clock, direction in a.PATTERNS["config"]:
            self.w.serve(kind_name, clock, direction)

    def dtbo(self, hz):
        return str(hz).encode() if hz in self.w.dtbos else None

    def overlay_apply(self, data):
        hz = int(data)
        self.w.serve("RATE_SET", "i2s", rate=hz)
        self.w.serve("RATE_GET", "i2s")
        self.w.rate, self.w.live_node, self.w.bound_now = hz, True, self.w.bound_ok
        return "applied"

    def overlay_remove(self):
        self.w.live_node, self.w.bound_now = False, False

    def bound(self):
        return self.w.bound_now

    def live(self):
        return self.w.live_node

    def kmsg(self):
        return list(enumerate(self.w.kernel))


def args(out, **overrides):
    base = collect.parse([str(0x1F00400000), str(out), "--dtbo", "unused", "--per-kind", "4",
                          "--rate-set-per-kind", "3", "--pace-us", "0", "--max-actions", "3", "--max-batches", "4"])
    base.uart = "/dev/ttyAMA1"
    for k, v in overrides.items():
        setattr(base, k, v)
    return base


class Collector(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.out = Path(self.tmp.name) / "run"
        self.world = World()

    def tearDown(self):
        self.tmp.cleanup()

    def collect(self, **overrides):
        w = self.world
        c = collect.Campaign(FakeFixture(w), FakeTrace(w), collect.Stimuli(FakeSystem(w), "/dev/ttyAMA1"),
                             args(self.out, **overrides))
        with contextlib.redirect_stdout(io.StringIO()):
            c.run()

    def analyse(self, end=None):
        meta, batches = a.load(self.out)
        finished = meta["finished"] if end is None else end
        return run_report(meta, batches, uart(batches, end=finished))

    def test_split_success(self):
        self.collect(stimuli=["rate-get"], clock=["sys"], no_finish=True)
        status, out = self.analyse()
        self.assertEqual(status, 3, out[-2000:])
        self.assertIn("the campaign is not finished", out)
        self.collect(stimuli=["config", "rate-set"])
        status, out = self.analyse()
        self.assertEqual(status, 0, out[-3000:])
        meta = json.loads((self.out / "run.json").read_text())
        self.assertEqual(len(meta["runs"]), 2)
        self.assertEqual(meta["runs"][1]["restore"]["restored"], 50_000_000)
        self.assertEqual(self.world.rate, 50_000_000)
        self.assertEqual(self.world.state, collect.DONE)

    def test_failed_preflight(self):
        self.collect(stimuli=["rate-get"], clock=["sys"], no_finish=True)
        self.world.users = ["812"]
        with self.assertRaisesRegex(RuntimeError, "users"):
            self.collect(stimuli=["config"])
        meta = json.loads((self.out / "run.json").read_text())
        self.assertEqual(meta["runs"][1]["outcome"], "failed")
        self.assertEqual(meta["runs"][1]["stages"][0]["state"], "failed")
        status, out = self.analyse(end=False)
        self.assertEqual(status, 3)
        self.assertIn("stage thread/config/uart: failed RuntimeError", out)

    def test_failed_restore_after_valid_data(self):
        real = FakeSystem.overlay_apply

        def apply(system, data):
            if int(data) == 50_000_000:
                raise OSError("configfs refused the overlay")
            return real(system, data)
        FakeSystem.overlay_apply = apply
        try:
            with self.assertRaisesRegex(RuntimeError, "i2s rate not restored"):
                self.collect(stimuli=["rate-set"])
        finally:
            FakeSystem.overlay_apply = real
        meta = json.loads((self.out / "run.json").read_text())
        run = meta["runs"][0]
        self.assertEqual([s["state"] for s in run["stages"]], ["done"] * 3)
        self.assertFalse(run["restore"]["ok"])
        self.assertIn("configfs refused", run["restore"]["error"])
        status, out = self.analyse(end=False)
        self.assertEqual(status, 3)
        self.assertIn("i2s rate not restored", out)

    def test_append_after_missing_batch(self):
        self.collect(stimuli=["rate-get"], clock=["sys"], no_finish=True)
        self.world.sequence += 1  # a batch that OUT does not hold
        with self.assertRaisesRegex(RuntimeError, "a batch is missing"):
            self.collect(stimuli=["config"])

    def test_other_boot_refused(self):
        self.collect(stimuli=["rate-get"], clock=["sys"], no_finish=True)
        FakeFixture.nonce = 5
        try:
            with self.assertRaisesRegex(RuntimeError, "another boot"):
                self.collect(stimuli=["config"])
        finally:
            FakeFixture.nonce = NONCE

    def test_planned_targets_before_measuring(self):
        self.world.counts["i2s"] = (1, 1)
        with self.assertRaisesRegex(RuntimeError, "consumer"):
            self.collect(stimuli=["rate-get", "rate-set"], clock=["sys"])
        meta = json.loads((self.out / "run.json").read_text())
        states = [(s["mode"], s["stimulus"], s["state"]) for s in meta["runs"][0]["stages"]]
        self.assertIn(("thread", "rate-set", "failed"), states)
        self.assertIn(("wrapped", "rate-set", "planned"), states)


class Overlay(unittest.TestCase):
    def stimuli(self, world):
        s = collect.Stimuli(FakeSystem(world))
        with contextlib.redirect_stdout(io.StringIO()):
            s.rate_set_begin()
        return s

    def test_restore_from_50_mhz(self):
        world = World()
        world.running = False
        s = self.stimuli(world)
        s.rate_set()
        s.rate_set()
        self.assertEqual(world.rate, 6_250_000)  # 25 MHz, then one of the others
        with contextlib.redirect_stdout(io.StringIO()) as out:
            outcome = s.restore()
        self.assertIn("SCMI_PREEMPT_BIND_WAIT cycles=3 ", out.getvalue())
        self.assertTrue(outcome["ok"], outcome)
        self.assertEqual(world.rate, 50_000_000)
        self.assertFalse(world.live_node)

    def test_unsupported_initial_rate(self):
        world = World()
        world.rate = 33_000_000
        with self.assertRaisesRegex(RuntimeError, "rate-33000000.dtbo"):
            self.stimuli(world)

    def test_binding_timeout_with_matching_rate(self):
        world = World()
        world.running, world.bound_ok = False, False
        s = self.stimuli(world)
        saved = collect.BIND_TIMEOUT
        collect.BIND_TIMEOUT = 0.01
        try:
            with self.assertRaisesRegex(RuntimeError, "did not bind"):
                s.rate_set()
        finally:
            collect.BIND_TIMEOUT = saved
        self.assertEqual(world.rate, 25_000_000)  # the rate matched; the cycle failed anyway
        self.assertFalse(world.live_node)

    def test_driver_link_before_the_rate(self):
        """The driver core links the driver before the probe sets the assigned rate and registers
        the regulator: the cycle must wait for the regulator, not read the rate at the link."""
        world = World()
        world.running = False
        s = self.stimuli(world)
        with tempfile.TemporaryDirectory() as tmp:
            system = collect.System()
            system.DEVICES = Path(tmp)
            node = system.DEVICES / collect.RATE_NODE
            old, polls = world.rate, []

            def apply(data):
                node.mkdir()
                (node / "driver").mkdir()  # linked; the rate is still the old one
                return "applied"

            def bound():
                polls.append(system.bound())
                if len(polls) == 1:
                    self.assertEqual(world.rate, old)
                    world.rate = 25_000_000
                    (node / "regulator").mkdir()  # the class directory alone is no regulator
                elif len(polls) == 2:
                    (node / "regulator/regulator.7").mkdir()
                return polls[-1]
            s.system.overlay_apply, s.system.bound = apply, bound
            s.rate_set()
        self.assertEqual(polls, [False, False, True])
        self.assertEqual(world.rate, 25_000_000)
        self.assertEqual(len(s.bind_waits), 1)

    def test_node_left_in_live_tree(self):
        world = World()
        world.running = False
        s = self.stimuli(world)
        s.system.overlay_remove = lambda: None
        saved = collect.REMOVE_TIMEOUT
        collect.REMOVE_TIMEOUT = 0.01
        try:
            with self.assertRaisesRegex(RuntimeError, "still in the live device tree"):
                s.rate_set()
        finally:
            collect.REMOVE_TIMEOUT = saved

    def test_kernel_log_counts(self):
        world = World()
        world.running = False
        world.kernel = ["boot line"]
        s = self.stimuli(world)
        world.kernel += [
            "OF: ERROR: memory leak, expected refcount 1 instead of 2",
            # a179, 6.12: the line the first pattern missed.
            "reg-fixed-voltage scmi-preempt-rate: probe with driver reg-fixed-voltage failed with error -12",
            "reg-fixed-voltage scmi-preempt-rate: probe of scmi-preempt-rate failed with error -12",
            "reg-fixed-voltage other-node: probe with driver reg-fixed-voltage failed with error -12",
        ]
        with contextlib.redirect_stdout(io.StringIO()):
            outcome = s.restore()
        self.assertEqual(outcome["kernel"], {"of_leak": 1, "probe_fail": 2})


def open_fixture(words):
    class Link:
        def __setitem__(self, index, value):
            words[collect.LINK // 4 + index] = value

    return collect.Fixture(words, Link(), 2)


def controls(words):
    words[collect.CONTROL_DESC:collect.CONTROL_DESC + 2] = [0x200, 4 * collect.CONTROL_WORDS]
    e = (collect.LINK + 0x40) // 4
    words[e:e + 2] = [2, 0x03044C52]


class Layout(unittest.TestCase):
    def test_only_live_control_words_are_writable(self):
        words = self.window()[0]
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

    def window(self):
        base = 0x100
        words = [0] * (0x1_0000 // 4)
        controls(words)
        words[collect.DESCRIPTOR // 4] = collect.SRAM_BASE + 4 * base
        words[base:base + 5] = [collect.MAGIC, collect.VERSION, 40, 4, 14]
        words[base + collect.W_CLASSES], words[base + collect.W_BINS] = 4, 256
        words[base + collect.W_NONCE] = NONCE
        return words, base + 40 + 4 * 256

    def test_drain_wraps(self):
        words, ring = self.window()
        fixture = open_fixture(words)
        self.assertEqual(fixture.nonce, NONCE)
        words[ring], words[collect.CONTROL + 1] = 1, 0xFFFF_FFFE
        for n, slot in enumerate((2, 3, 0)):
            words[ring + 3 + slot * 14] = 100 + n
        self.assertEqual(fixture.pending(), 3)
        self.assertEqual([r[0] for r in fixture.drain()], [100, 101, 102])
        self.assertEqual(words[collect.CONTROL + 1], 1)

    def test_layout_refused(self):
        words, _ = self.window()
        words[0x101] = 2
        with self.assertRaises(RuntimeError):
            open_fixture(words)

    def test_layout_matches_firmware(self):
        source = (LAB / "src/main.rs").read_text()
        for name in ("STATE", "MODE", "BATCH", "LIMIT", "POLLS", "NONCE", "GAPS", "REQUESTS_FIRST",
                     "REQUESTS_LAST", "REQUESTS_BEFORE", "REQUESTS_AFTER", "SPURIOUS_BEFORE", "SPURIOUS_AFTER",
                     "DUPLICATES_BEFORE", "DUPLICATES_AFTER", "WRAP_ENTRIES", "ENTRIES53", "STAMP_MIN", "STAMP_MAX",
                     "MS_CYCLES", "LENGTH_US", "POLL_PASSES", "CLASSES", "BINS", "BIN_SHIFT", "OVERFLOW", "LONGEST"):
            self.assertIn(f"pub const {name}: usize = {getattr(a, name)};", source)
        for name in ("STATE", "MODE", "BATCH", "NONCE", "CLASSES", "BINS"):
            self.assertEqual(getattr(collect, f"W_{name}"), getattr(a, name))
        self.assertIn('*b"SPRE"', source)
        self.assertIn(f"const VERSION: u32 = {a.LAYOUT[1]};", source)
        self.assertEqual(collect.VERSION, a.LAYOUT[1])
        self.assertIn(f"pub const RECORD_WORDS: usize = {a.WRAP_ARG1 + 1};", source)
        for name in ("AFTER_RECORD", "AFTER_POLL", "STABLE", "EDGE"):
            self.assertIn(f"const {name}: u32 = {getattr(a, name)};", source)
        self.assertEqual(collect.CLOCK_IDS, a.CLOCK_IDS)
        self.assertTrue((LAB / "rate-50000000.dts").is_file())
        for hz in collect.RESTORABLE:
            self.assertIn(f"<{hz}>", (LAB / f"rate-{hz}.dts").read_text())


class Static(unittest.TestCase):
    WRAP = "_RNv12scmi_preempt9wrapped57"
    CAL = "_RNv12scmi_preempt9calibrate"
    EMPTY = "_RNv12scmi_preempt10empty_sram"

    def listing(self, thunk_a="movw\tip, #3097\nmovt\tip, #8192\nbx\tip", thunk_b="movw\tip, #4591\nmovt\tip, #8192\nbx\tip",
                between=True, frame_late=""):
        def caller(name, start, thunk):
            reads = ["movw\tr4, #57368", "movt\tr4, #57344", "ldr\tr5, [r4, #0]"]
            call = [f"bl\t{start + 0x40:x} <{thunk}>"]
            after = ["ldr\tr0, [r4, #0]"] if between else []
            lines = ["push\t{r4, r5, r7, lr}", *reads, *call, *after, "pop\t{r4, r5, r7, pc}"]
            return f"{start:08x} <{name}>:\n" + "".join(f"{start + 2 * i:x}:\t0000 \t{t}\n" for i, t in enumerate(lines))

        def thunk(name, start, text):
            lines = text.splitlines() if text else []
            return f"{start:08x} <{name}>:\n" + "".join(f"{start + 4 * i:x}:\t0000 0000 \t{t}\n" for i, t in enumerate(lines))

        def plain(name, start, extra=""):
            lines = ["push\t{r4, r5, r6, r7, lr}", "sub\tsp, #100", "mov\tr0, r1", *([extra] if extra else []),
                     *["nop"] * 8, *([frame_late] if frame_late else []), "pop\t{r4, r5, r6, r7, pc}"]
            return f"{start:08x} <{name}>:\n" + "".join(f"{start + 2 * i:x}:\t0000 \t{t}\n" for i, t in enumerate(lines))

        text = (caller(self.WRAP, 0x10000100, "__Thumbv7ABSLongThunk___rp1_p0_PROC_MISC")
                + thunk("__Thumbv7ABSLongThunk___rp1_p0_PROC_MISC", 0x10000140, thunk_a)
                + caller(self.CAL, 0x10000200, f"__Thumbv7ABSLongThunk_{self.EMPTY}")
                + thunk(f"__Thumbv7ABSLongThunk_{self.EMPTY}", 0x10000240, thunk_b)
                + plain("main0", 0x10000300) + plain("batch", 0x10000400))
        return static.functions(text)

    def sym(self):
        return {"scmi_preempt::wrapped57": (0x10000100, ".isram", 0x40, self.WRAP),
                "scmi_preempt::calibrate": (0x10000200, ".isram", 0x40, self.CAL),
                "__rp1_p0_PROC_MISC": (0x20000C18, ".text.cold", 0x5D6, "__rp1_p0_PROC_MISC"),
                "scmi_preempt::empty_sram": (0x200011EE, ".text.cold", 2, self.EMPTY),
                "scmi_preempt::main0": (0x10000300, ".text", 0x40, "main0"),
                "scmi_preempt::batch": (0x10000400, ".text", 0x40, "batch")}

    def test_call_paths_pass(self):
        self.assertEqual(static.check_call_paths(self.sym(), self.listing()), [])

    def test_missing_thunk_body(self):
        failures = static.check_call_paths(self.sym(), self.listing(thunk_a="", thunk_b=""))
        self.assertEqual(len(failures), 2, failures)
        self.assertIn("is not a movw/movt/bx ip veneer", failures[0])

    def test_unequal_thunks(self):
        failures = static.check_call_paths(self.sym(), self.listing(thunk_b="movw\tip, #4591\nmovt\tip, #8192\nnop\nbx\tip"))
        self.assertTrue(any("is not a movw/movt/bx ip veneer" in f for f in failures), failures)

    def test_thunk_destination(self):
        failures = static.check_call_paths(self.sym(), self.listing(thunk_a="movw\tip, #3099\nmovt\tip, #8192\nbx\tip"))
        self.assertTrue(any("goes to 0x20000c1b" in f for f in failures), failures)

    def test_bl_not_between_reads(self):
        failures = static.check_call_paths(self.sym(), self.listing(between=False))
        self.assertTrue(any("not between two SysTick reads" in f for f in failures), failures)

    BOUNDS = {"wrapped57": 192, "counted53": 8, "sample": 168, "timer0": 168}
    STATIC = {"h57": 160, "h53": 8, "hhard": 24, "hfault": 56, "margin": 768, "stack0": 2816}

    def test_stack_pass(self):
        failures, line = static.check_stack(self.sym(), self.listing(), self.BOUNDS, self.STATIC)
        self.assertEqual(failures, [])
        self.assertIn("scope=sampling-chain", line)
        self.assertIn("thread_frames=240", line)

    def test_stack_growth_outside_prologue(self):
        failures, _ = static.check_stack(self.sym(), self.listing(frame_late="sub.w\tsp, sp, #3000"), self.BOUNDS, self.STATIC)
        self.assertTrue(any("outside a constant prologue" in f for f in failures), failures)

    def test_platform_margin_overflow(self):
        failures, _ = static.check_stack(self.sym(), self.listing(), dict(self.BOUNDS, wrapped57=600), self.STATIC)
        self.assertTrue(any("> margin 768" in f for f in failures), failures)

    def test_sampling_chain_overflow(self):
        failures, _ = static.check_stack(self.sym(), self.listing(), dict(self.BOUNDS, sample=2400), self.STATIC)
        self.assertTrue(any("sampling chain" in f and "> stack0 2816" in f for f in failures), failures)

    def test_stack_paths_failure(self):
        with self.assertRaisesRegex(RuntimeError, "stack-paths"):
            static.stack_paths(["sh", "-c", "echo unresolved-indirect-call; exit 1", "x"], "elf", ["root"])
        with self.assertRaisesRegex(RuntimeError, "stack-paths"):
            static.stack_paths(["/nonexistent/stack-paths"], "elf", ["root"])


if __name__ == "__main__":
    unittest.main()
