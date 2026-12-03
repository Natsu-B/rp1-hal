"""Host tests of lab/scmi-relay's verifier and trace analysis, with the line formats of the
firmware (checked against its source) and of the kernel's trace and linux-status (taken from
earlier hardware records of those tools)."""
import gzip
import importlib.util
import io
import json
import re
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

LAB = Path(__file__).parent / "scmi-relay"


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace("-", "_"), LAB / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


verify = load("verify")
trace = load("trace")

# Formats of earlier hardware records: linux-status and the kernel's SCMI trace events.
STATUS = """RP1_STATUS epoch=2 shm=NotEnabled shm_generation=0 pcie=Up scmi=Serving(requests={requests})
RP1_CORE core=0 state=Running reason=0 line=0 aux=0x0 beat=0 file=""
RP1_CORE core=1 state={state1} reason=0 line=0 aux=0x0 beat=0 file=""
"""
TRACE_HEAD = "# tracer: nop\n#\n#           TASK-PID     CPU#  |||||  TIMESTAMP  FUNCTION\n"
BEGIN = "         python3-1277    [001] .....    {s}.{us:06}: scmi_xfer_begin: pt={pt:02X} msg_id={msg:02X} seq={seq:04X} transfer_id=1{seq:04X} poll=0\n"
END = "         python3-1277    [001] .....    {s}.{us:06}: scmi_xfer_end: pt={pt:02X} msg_id={msg:02X} seq={seq:04X} transfer_id=1{seq:04X} s={status}\n"
STATS = "entries: 4400\noverrun: 0\ncommit overrun: 0\nbytes: 176080\ndropped events: 0\nread events: 0\n"


def write_trace(out, chunks, xfers, kind="replies", held_us=10_000):
    """`xfers`: per chunk a list of (begin_us, took_us, pt, msg, status)."""
    out.mkdir(parents=True)
    for chunk in range(chunks):
        text = TRACE_HEAD
        for seq, (begin, took, pt, msg, status) in enumerate(xfers[chunk]):
            end = begin + took
            text += BEGIN.format(s=begin // 1_000_000, us=begin % 1_000_000, pt=pt, msg=msg, seq=seq)
            text += END.format(s=end // 1_000_000, us=end % 1_000_000, pt=pt, msg=msg, seq=seq, status=status)
        (out / f"trace-{chunk:02}.gz").write_bytes(gzip.compress(text.encode()))
        (out / f"stats-{chunk:02}").write_text(STATS)
    mode = {"kind": kind, "chunks": chunks}
    mode.update({"wanted": chunks * 1_000} if kind == "replies" else {"held_us": held_us})
    (out / "mode.json").write_text(json.dumps(mode))


def run(function, *args):
    out = io.StringIO()
    with redirect_stdout(out):
        rc = function(*args)
    return rc, out.getvalue()


def rate_gets(n, start=80_000_000, took=20, status=0):
    return [(start + 50 * i, took, 0x14, 6, status) for i in range(n)]


def hist(spans, bin_cycles):
    counts = {}
    for s in spans:
        counts[s // bin_cycles] = counts.get(s // bin_cycles, 0) + 1
    return ",".join(f"{b}:{c}" for b, c in sorted(counts.items())) + ","


def uart(relay_spans=(120,) * 12_000, occ0=4_000, occ1=60_000, relays=24_160, requests=24_160,
         empty=0, f1=(30_000, 31_250), boot=(60, 60), stuck="Quarantined(65535)"):
    """proc0's UART0 lines in the firmware's formats (checked in `test_formats_match_the_firmware`).
    `relays` and `requests` are the counts after batch 2, `empty` the relay entries without a
    request in batches 1 and 2, `f1` the relay counts before and after F1, `boot` the relays and
    requests of the first COUNTS command, `stuck` PLAT_SCMI after the stuck force (None: no line)."""
    lines = [
        "PLAT_INIT ok=1 warm=0 ltssm_off=1 link_before_scmi=0 perstn_wait_us=3047239 link_wait_us=8046 monitor2=0x1b0000 clocks_programmed=1 inte=0x2 intf=0x0 intr_at_arm_bit1=0 nvic53=1 vec53_ok=1 intr_at_arm=0x6d",
        "RLY_READY nonce=047af6bb p1_start=1 stamp0_min=14 stamp0_max=14 stamp1_min=14 stamp1_max=16",
    ]
    counted = {0: (60, 60), 1: (12_110, 12_110), 2: (relays, requests)}
    for n, peer in ((0, "wfe"), (1, "wfe"), (2, "sram")):
        if n:
            lines.append(f"RLY_DONE cmd=0x5242010{n - 1} ok=1")
        spans = relay_spans if n else (130,) * 60
        for core, occ in ((0, occ0), (1, occ1)):
            ss = spans if core == 0 else (1_500,) * len(spans)
            extra = empty if n and core == 0 else 0
            # The histogram holds the entries with a request; the maximum takes every entry.
            lines.append(f"RLY_BATCH n={n} peer={peer} core={core} entries={len(ss) + extra} busy={len(ss)} "
                         f"max={max(ss)} occ_max={occ} occ_at_us=123456 lost=0")
            lines.append(f"RLY_HIST n={n} core={core} bin={verify.BIN[core]} counts={hist(ss, verify.BIN[core])}")
        r, q = counted[n]
        lines.append(f"RLY_COUNTS after={n} relays={r} relay_state=Relaying p1_copied=1 "
                     f"p1_requests={q} p1_duplicates=0 p1_spurious=0 plat_scmi=Serving({min(q, 65535)}) p1_unhandled=0")
        if n == 0:
            lines.append(count_line(*boot))
        lines.append(f"RLY_DONE cmd=0x52420{2 if n else 5}00 ok=1")
    lines.append("RLY_IRQ57_WINDOW opened=1 active=1 event=1 first_match=1 header=0x00045006 reentries=1")
    for _ in range(10):
        lines.append("RLY_HOLD ms=20 held_us=20011 requests_before=24100 requests_after=24101 relays=24101")
    lines.append("RLY_HOLD ms=100 held_us=100008 requests_before=24300 requests_after=24301 relays=24302")
    lines.append(count_line(f1[0], f1[0]))
    lines.append("RLY_DONE cmd=0x52420500 ok=1")
    lines.append(count_line(f1[1], 0, copied=0))
    lines.append("RLY_DONE cmd=0x52420500 ok=1")
    if stuck is not None:
        lines.append(count_line(f1[1] + 3, 0, copied=0).replace("after=-", "after=stuck")
                     .replace("plat_scmi=Serving(0)", f"plat_scmi={stuck}"))
        lines.append("RLY_STUCK entries_delta=16 irq1_enabled=0")
        lines.append("RLY_DONE cmd=0x52420600 ok=1")
    return "\n".join(lines) + "\n"


def count_line(relays, requests, copied=1):
    """A COUNTS command's line. After proc1 stopped it does not copy its counters (`p1_copied=0`)."""
    return (f"RLY_COUNTS after=- relays={relays} relay_state=Relaying p1_copied={copied} "
            f"p1_requests={requests} p1_duplicates=0 p1_spurious=0 plat_scmi=Serving({min(requests, 65535)}) p1_unhandled=0")


def capture(directory, text, stale=b"", events=True, end=None):
    """The capture of a boot: `stale` bytes of the image before the reboot, the force-boot end
    event, then `text`, with the layout of capture.py (events.jsonl, timestamps.jsonl)."""
    c = Path(directory) / "continuous"
    c.mkdir(parents=True, exist_ok=True)
    data = text.encode()
    (c / "uart0.raw").write_bytes(stale + data)
    stamps = []
    if stale:
        stamps.append({"utc": "x", "monotonic_ns": 1_000_000_000, "port": 0, "offset": 0, "bytes": len(stale)})
    stamps.append({"utc": "x", "monotonic_ns": 30_000_000_000, "port": 0, "offset": len(stale), "bytes": len(data)})
    (c / "timestamps.jsonl").write_text("".join(json.dumps(s) + "\n" for s in stamps))
    kinds = [{"utc": "x", "mono": 0.5, "kind": "esp_command_start", "command": "force-boot"}]
    if events:
        kinds.append({"utc": "x", "mono": 12.0, "kind": "esp_command_end", "command": "force-boot",
                      "rc": 0, "output": "OK\n", **(end or {})})
    (c / "events.jsonl").write_text("".join(json.dumps(e) + "\n" for e in kinds))


class Boot:
    """A boot directory of a passing run, then changed by a test."""

    def __init__(self, root):
        self.dir = Path(root)
        capture(self.dir, uart())
        (self.dir / "status-boot.txt").write_text(STATUS.format(requests=58, state1="Running"))
        (self.dir / "status-f3.txt").write_text(STATUS.format(requests=65_535, state1="Running"))
        (self.dir / "status-f1.txt").write_text(STATUS.format(requests=65_535, state1="Stopped"))
        (self.dir / "status-stuck.txt").write_text(
            STATUS.format(requests=0, state1="Stopped").replace("scmi=Serving(requests=0)", "scmi=Quarantined"))
        (self.dir / "dmesg-base.txt").write_text("[    3.654711] arm-scmi arm-scmi.1.auto: SCMI max-rx-timeout: 30ms\n")
        for name, n in (("replies-wfe", 10), ("replies-sram", 10), ("f1", 1)):
            self.trace(name, n, [rate_gets(1_200)] * n)
        self.irq57(rate_gets(2))
        self.window("f2", [rate_gets(500) + [(90_000_000, 19_800, 0x14, 6, 0)]])
        self.window("f3", [rate_gets(300) + [(81_000_000, 30_010, 0x14, 6, -110)]
                           + rate_gets(300, start=82_000_000)])

    def trace(self, name, chunks, xfers):
        rc, text = run(trace.verify, self.record(name, chunks, xfers, "replies"))
        (self.dir / f"{name}.txt").write_text(text)

    def irq57(self, xfers):
        with tempfile.TemporaryDirectory(dir=self.dir) as trace_dir:
            out = Path(trace_dir) / "trace"
            write_trace(out, 1, [xfers], "irq57-window")
            _, text = run(trace.verify, out)
        (self.dir / "irq57-window.txt").write_text(text)

    def window(self, name, xfers):
        rc, text = run(trace.verify, self.record(name, 1, xfers, "window"))
        (self.dir / f"{name}.txt").write_text(text)

    def record(self, name, chunks, xfers, kind):
        out = self.dir / "data" / name
        if out.exists():
            import shutil
            shutil.rmtree(out)
        write_trace(out, chunks, xfers, kind)
        return out

    def judge(self):
        rc, text = run(verify.judge, self.dir)
        rows = dict(re.findall(r"^ROW (\S+) (\S+)", text, re.M))
        return rc, rows, text


class Verify(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.boot = Boot(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_a_good_boot_is_inherited_fail_never_pass(self):
        rc, rows, text = self.boot.judge()
        self.assertEqual(rc, 0, text)
        self.assertIn("RELAY_HW result=INHERITED_FAIL rows=S1-occ unproven=-", text)
        self.assertNotIn(" PASS rows", text)
        for name in ("boot", "R1-wfe", "R1-sram", "R2-batch0", "R6", "R6-boot", "R6-linux", "R7-wfe",
                     "R7-boot", "F1", "F2", "F3", "M5-stuck", "S8-irq57-window"):
            self.assertEqual(rows[name], "PASS", text)
        self.assertEqual(rows["S1-occ-batch0"], "INHERITED_FAIL")

    def test_relay_span_bounds(self):
        # 1 % at 400 cycles after the 14-cycle stamp: p99 bin edge above 250.
        spans = (120,) * 11_800 + (420,) * 200
        capture(self.boot.dir, uart(relay_spans=spans))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["R1-wfe"], "FAIL")
        spans = (120,) * 11_999 + (430,)
        capture(self.boot.dir, uart(relay_spans=spans))
        _, rows, text = self.boot.judge()
        self.assertEqual(rows["R1-wfe"], "FAIL", text)  # max 416 > 400
        capture(self.boot.dir, uart(relay_spans=(120,) * 9_999))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["R1-wfe"], "FAIL")  # fewer than 10,000
        # Empty entries count neither towards the minimum nor into the percentiles.
        capture(self.boot.dir, uart(relay_spans=(120,) * 9_999, empty=5_000))
        _, rows, text = self.boot.judge()
        self.assertEqual(rows["R1-wfe"], "FAIL")
        self.assertIn("ROW empty-batch1-core0 REPORT entries=14999 busy=9999 empty=5000", text)

    def test_empty_entries_are_reported_and_not_judged(self):
        capture(self.boot.dir, uart(empty=12_000))
        rc, rows, text = self.boot.judge()
        self.assertEqual(rc, 0, text)
        self.assertEqual(rows["R1-wfe"], "PASS")
        self.assertIn("ROW empty-batch2-core0 REPORT entries=24000 busy=12000 empty=12000", text)

    def test_occupancy_rows(self):
        capture(self.boot.dir, uart(occ0=10_001, occ1=15_000))
        rc, rows, text = self.boot.judge()
        self.assertEqual(rows["R2-batch1"], "FAIL")
        self.assertEqual(rows["S1-occ-batch1"], "INHERITED_FAIL")  # also when within the bound
        self.assertIn("within=1", text)
        self.assertIn("RELAY_HW result=FAIL", text)
        self.assertEqual(rc, 1)

    def test_count_reconciliation(self):
        capture(self.boot.dir, uart(relays=24_102, requests=24_100))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["R6"], "FAIL")
        # One relay whose force proc1 has not taken yet is allowed (design R6).
        capture(self.boot.dir, uart(relays=24_101, requests=24_100))
        _, rows, text = self.boot.judge()
        self.assertEqual(rows["R6"], "PASS", text)
        text = uart().replace("plat_scmi=Serving(24160)", "plat_scmi=Serving(24159)")
        capture(self.boot.dir, text)
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["R6"], "FAIL")  # the published count is not proc1's

    def test_every_traced_reply_was_served_by_proc1(self):
        # Batch 2: proc1 served 12,050 requests, the trace saw 12,000 replies.
        _, rows, text = self.boot.judge()
        self.assertEqual(rows["R6-linux"], "PASS")
        self.assertIn("proc1_requests_batch2=12050 linux_traced_replies=12000 untraced=50", text)
        capture(self.boot.dir, uart(relays=24_109, requests=24_109))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["R6-linux"], "FAIL")  # 11,999 served for 12,000 replies

    def test_boot_requests_and_linux_errors(self):
        (self.boot.dir / "status-boot.txt").write_text(STATUS.format(requests=55, state1="Running"))
        self.boot.trace("replies-sram", 10, [rate_gets(1_199) + [(90_000_000, 30_000, 0x14, 6, -110)]] * 10)
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["R7-boot"], "FAIL")
        self.assertEqual(rows["R7-sram"], "FAIL")

    def test_a_slow_reply_fails_r7(self):
        self.boot.trace("replies-wfe", 10, [rate_gets(1_199) + [(90_000_000, 5_001, 0x14, 6, 0)]] * 10)
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["R7-wfe"], "FAIL")

    def test_f2_needs_no_error_and_a_held_reply(self):
        self.boot.window("f2", [rate_gets(500)])
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["F2"], "FAIL")
        self.boot.window("f2", [rate_gets(500) + [(90_000_000, 30_000, 0x14, 6, -110)]])
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["F2"], "FAIL")

    def test_f3_shapes(self):
        self.boot.window("f3", [rate_gets(300)])
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["F3"], "FAIL")  # no timeout: the hold was not seen
        self.boot.window("f3", [rate_gets(300) + [(81_000_000, 30_000, 0x14, 7, -110)]
                                + rate_gets(300, start=82_000_000)])
        rc, rows, text = self.boot.judge()
        self.assertEqual(rows["F3"], "UNPROVEN")  # a CONFIG_SET timed out, not RATE_GET
        self.assertIn("unproven=F3", text)
        self.assertEqual(rc, 0)
        self.boot.window("f3", [rate_gets(300) + [(81_000_000, 30_000, 0x14, 6, -110)]
                                + rate_gets(50, start=82_000_000)])
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["F3"], "FAIL")  # too few successes after the timeout

    def test_the_first_counts_show_both_sides_serving_the_boot(self):
        for boot in ((55, 55), (60, 58), (62, 60)):
            capture(self.boot.dir, uart(boot=boot))
            _, rows, text = self.boot.judge()
            self.assertEqual(rows["R6-boot"], "FAIL", (boot, text))
        capture(self.boot.dir, uart(boot=(57, 56)))
        _, rows, text = self.boot.judge()
        self.assertEqual(rows["R6-boot"], "PASS", text)
        capture(self.boot.dir, uart().replace("RLY_COUNTS after=- relays=60 relay_state=Relaying",
                                              "RLY_COUNTS after=- relays=60 relay_state=Quarantined", 1))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["R6-boot"], "FAIL")

    def test_boot_counts_must_complete_before_the_first_run(self):
        uart_lines = uart(boot=(55, 55)).splitlines()
        first = next(i for i, line in enumerate(uart_lines) if line.startswith("RLY_COUNTS after=- "))
        later = next(i for i in range(first + 1, len(uart_lines))
                     if uart_lines[i].startswith("RLY_COUNTS after=- "))
        after_zero = next(i for i, line in enumerate(uart_lines) if line.startswith("RLY_COUNTS after=0 "))
        completion = uart_lines.pop(later + 1)
        uart_lines[after_zero:after_zero] = [uart_lines.pop(later), completion]
        capture(self.boot.dir, "\n".join(uart_lines) + "\n")
        _, rows, text = self.boot.judge()
        self.assertEqual(rows["R6-boot"], "FAIL", text)

    def test_boot_counts_need_a_completion_in_the_boot_interval(self):
        completed = "RLY_DONE cmd=0x52420500 ok=1\n"
        run = "RLY_DONE cmd=0x52420100 ok=1\n"
        for text in (uart().replace(completed, "", 1),
                     uart().replace(completed + run, run + completed, 1)):
            capture(self.boot.dir, text)
            _, rows, report = self.boot.judge()
            self.assertEqual(rows["R6-boot"], "FAIL", report)

    def test_irq57_window_requires_reentry_and_one_matching_reply(self):
        for old, new in [("opened=1", "opened=0"), ("active=1", "active=0"),
                         ("first_match=1", "first_match=0"), ("reentries=1", "reentries=2"),
                         ("0x00045006", "0x000c5006")]:
            capture(self.boot.dir, uart().replace(old, new, 1))
            _, rows, report = self.boot.judge()
            self.assertEqual(rows["S8-irq57-window"], "FAIL", report)
        capture(self.boot.dir, uart())
        for replies in [rate_gets(1), rate_gets(1) + rate_gets(1, status=-110)]:
            self.boot.irq57(replies)
            _, rows, report = self.boot.judge()
            self.assertEqual(rows["S8-irq57-window"], "FAIL", report)

    def test_repeated_force_quarantines_proc1(self):
        for stuck in (None, "Serving(65535)"):
            capture(self.boot.dir, uart(stuck=stuck))
            rc, rows, text = self.boot.judge()
            self.assertEqual(rows["M5-stuck"], "FAIL", (stuck, text))
            self.assertEqual(rc, 1)
        capture(self.boot.dir, uart())
        (self.boot.dir / "status-stuck.txt").write_text(STATUS.format(requests=0, state1="Stopped"))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["M5-stuck"], "FAIL")

    def test_repeated_force_needs_proc1_entries_and_its_line_off(self):
        good = "RLY_STUCK entries_delta=16 irq1_enabled=0"
        for line in ("", good + "\n" + good, "RLY_STUCK entries_delta=0 irq1_enabled=-",
                     "RLY_STUCK entries_delta=16 irq1_enabled=1", "RLY_STUCK entries_delta=x irq1_enabled=0"):
            capture(self.boot.dir, uart().replace(good, line))
            _, rows, text = self.boot.judge()
            self.assertEqual(rows["M5-stuck"], "FAIL", (line, text))
        capture(self.boot.dir, uart())
        _, rows, text = self.boot.judge()
        self.assertEqual(rows["M5-stuck"], "PASS", text)

    def test_f1_needs_proc1_stopped_and_the_relays_rising(self):
        # The default boot has PLAT_SCMI saturated at 65,535 before and after F1: the u16 count
        # cannot show the rise, the relays (24 bits) do.
        rc, rows, text = self.boot.judge()
        self.assertEqual(rows["F1"], "PASS", text)
        self.assertIn("relays_rise=1250", text)
        self.assertIn("plat_scmi_before=65535 after=65535", text)
        capture(self.boot.dir, uart(f1=(30_000, 31_199)))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["F1"], "FAIL")  # 1,199 relays for 1,200 replies
        capture(self.boot.dir, uart())
        (self.boot.dir / "status-f1.txt").write_text(STATUS.format(requests=65_535, state1="Running"))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["F1"], "FAIL")

    def test_bytes_before_the_reboot_are_not_judged(self):
        # The image before the reboot printed a ready line; this boot's start was refused.
        stale = uart().encode() + b"RLY_READY nonce=00000000 p1_st"
        capture(self.boot.dir, "PLAT_INIT ok=0 error=ScmiNotReady(Timeout)\n", stale=stale)
        rc, rows, text = self.boot.judge()
        self.assertEqual(rows["start"], "FAIL")
        self.assertIn(f"ignored_bytes_before_boot={len(stale)}", text)
        self.assertEqual(rc, 1)
        # The same bytes before a good boot do not glue to its first line.
        capture(self.boot.dir, uart(), stale=b"proc0 tick 4323\npartial")
        rc, rows, text = self.boot.judge()
        self.assertEqual(rc, 0, text)

    def test_ready_looks_only_after_the_reboot(self):
        self.assertEqual(verify.ready(self.boot.dir), 0)
        capture(self.boot.dir, "PLAT_INIT ok=0 error=ScmiNotReady(Timeout)\n", stale=uart().encode())
        self.assertEqual(verify.ready(self.boot.dir), 1)

    def test_the_boundary_follows_the_v7_rule(self):
        c = self.boot.dir / "continuous"
        # A chunk received at the very time of the event is not after it.
        capture(self.boot.dir, uart(), stale=b"proc0 tick 1\n", end={"mono": 30.0})
        rc, rows, text = self.boot.judge()
        self.assertEqual(rows["start"], "FAIL", text)
        for end, reason in (({"rc": 1}, "force-boot ended with rc 1"),):
            capture(self.boot.dir, uart(), end=end)
            rc, rows, text = self.boot.judge()
            self.assertEqual(rows["boot"], "FAIL")
            self.assertIn(reason, text)
        capture(self.boot.dir, uart())
        events = (c / "events.jsonl").read_text()
        (c / "events.jsonl").write_text(events + events.splitlines()[-1] + "\n")
        rc, rows, text = self.boot.judge()
        self.assertIn("ROW boot FAIL 2 force-boot end events", text)
        # Every byte needs one receive time: a gap, an overlap or a time going back fails.
        for change in ({"offset": 3}, {"bytes": 10**9}, {"monotonic_ns": 0}):
            capture(self.boot.dir, uart(), stale=b"proc0 tick 1\n")
            stamps = [json.loads(l) for l in (c / "timestamps.jsonl").read_text().splitlines()]
            stamps[-1].update(change)
            (c / "timestamps.jsonl").write_text("".join(json.dumps(x) + "\n" for x in stamps))
            rc, rows, text = self.boot.judge()
            self.assertEqual(rows["boot"], "FAIL", (change, text))
            self.assertEqual(rc, 1)

    def test_a_boot_without_its_force_boot_end_fails(self):
        capture(self.boot.dir, uart(), events=False)
        rc, rows, text = self.boot.judge()
        self.assertEqual(rows["boot"], "FAIL")
        self.assertIn("0 force-boot end events", text)
        self.assertEqual(rc, 1)

    def test_a_failed_start_ends_the_judgement(self):
        capture(self.boot.dir, "PLAT_INIT ok=0 error=ScmiNotReady(Timeout)\n")
        rc, rows, text = self.boot.judge()
        self.assertEqual(rows["start"], "FAIL")
        self.assertIn("RELAY_HW result=FAIL", text)
        self.assertEqual(rc, 1)


class Trace(unittest.TestCase):
    def test_every_command_line_of_the_runner_parses(self):
        # The forms hw-r2b's run.sh writes; `replies --chunks 1 OUT` failed on hardware (F1).
        for argv, mode, chunks in (
            (["replies", "/g/f1"], "replies", 10),
            (["replies", "--chunks", "1", "/g/f1"], "replies", 1),
            (["window", "/g/f2", "--seconds", "4", "--held-us", "10000"], "window", 10),
            (["--verify", "/h/f1"], None, 10),
        ):
            args = trace.parse(argv)
            self.assertEqual((args.mode, args.out, args.chunks), (mode, Path(argv[-1] if mode != "window" else "/g/f2"), chunks))
        for argv in (["/g/f1"], ["replies", "--verify", "/g/f1"], ["replies", "/a", "/b"]):
            with self.assertRaises(SystemExit), redirect_stderr(io.StringIO()):
                trace.parse(argv)

    def test_lost_events_and_unended_transfers_fail(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "t"
            write_trace(out, 1, [rate_gets(1_000)])
            (out / "stats-00").write_text(STATS.replace("overrun: 0", "overrun: 3", 1))
            rc, text = run(trace.verify, out)
            self.assertTrue(rc)
            self.assertIn("lost events", text)


class Formats(unittest.TestCase):
    """The synthetic lines above carry the fields the firmware prints, and no others."""

    def test_formats_match_the_firmware(self):
        source = (LAB / "src/main.rs").read_text()
        printed = {}
        for marker in ("RLY_READY", "RLY_BATCH", "RLY_HIST", "RLY_HOLD", "RLY_DONE"):
            formats = re.findall(rf'"{marker} ([^"]*)"', source)
            self.assertEqual(len(formats), 1, marker)
            printed[marker] = re.findall(r"(\w+)=", formats[0])
        counts = re.findall(r'" relays=[^"]*"', source)
        self.assertEqual(len(counts), 1)
        printed["RLY_COUNTS"] = ["after"] + re.findall(r"(\w+)=", counts[0])
        for line in uart().splitlines():
            marker = line.split(" ", 1)[0]
            if marker in printed:
                self.assertEqual(re.findall(r"(\w+)=", line), printed[marker], line)


if __name__ == "__main__":
    unittest.main()
