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
from contextlib import redirect_stdout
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


def uart(relay_spans=(120,) * 12_000, occ0=4_000, occ1=60_000, relays=24_100, requests=24_100):
    """proc0's UART0 lines in the firmware's formats (checked in `test_formats_match_the_firmware`)."""
    lines = [
        "PLAT_INIT ok=1 warm=0 ltssm_off=1 link_before_scmi=0 perstn_wait_us=3047239 link_wait_us=8046 monitor2=0x1b0000 clocks_programmed=1 inte=0x2 intf=0x0 intr_at_arm_bit1=0 nvic53=1 vec53_ok=1 intr_at_arm=0x6d",
        "RLY_READY nonce=047af6bb p1_start=1 stamp0_min=14 stamp0_max=14 stamp1_min=14 stamp1_max=16",
    ]
    for n, peer in ((0, "wfe"), (1, "wfe"), (2, "sram")):
        spans = relay_spans if n else (130,) * 60
        for core, occ in ((0, occ0), (1, occ1)):
            ss = spans if core == 0 else (1_500,) * len(spans)
            lines.append(f"RLY_BATCH n={n} peer={peer} core={core} entries={len(ss)} busy={len(ss)} "
                         f"max={max(ss)} occ_max={occ} occ_at_us=123456 lost=0")
            lines.append(f"RLY_HIST n={n} core={core} bin={verify.BIN[core]} counts={hist(ss, verify.BIN[core])}")
        lines.append(f"RLY_COUNTS after={n} relays={relays} relay_state=Relaying p1_copied=1 "
                     f"p1_requests={requests} p1_duplicates=0 p1_spurious=0 plat_scmi=Serving({min(requests, 65535)}) p1_unhandled=0")
        lines.append(f"RLY_DONE cmd=0x52420{2 if n else 5}00 ok=1")
    for _ in range(10):
        lines.append("RLY_HOLD ms=20 held_us=20011 requests_before=24100 requests_after=24101 relays=24101")
    lines.append("RLY_HOLD ms=100 held_us=100008 requests_before=24300 requests_after=24301 relays=24302")
    return "\n".join(lines) + "\n"


class Boot:
    """A boot directory of a passing run, then changed by a test."""

    def __init__(self, root):
        self.dir = Path(root)
        (self.dir / "uart0.clean").write_text(uart())
        (self.dir / "status-boot.txt").write_text(STATUS.format(requests=58, state1="Running"))
        (self.dir / "status-f3.txt").write_text(STATUS.format(requests=24_400, state1="Running"))
        (self.dir / "status-f1.txt").write_text(STATUS.format(requests=25_600, state1="Stopped"))
        (self.dir / "dmesg-base.txt").write_text("[    3.654711] arm-scmi arm-scmi.1.auto: SCMI max-rx-timeout: 30ms\n")
        for name, n in (("replies-wfe", 10), ("replies-sram", 10), ("f1", 1)):
            self.trace(name, n, [rate_gets(1_200)] * n)
        self.window("f2", [rate_gets(500) + [(90_000_000, 19_800, 0x14, 6, 0)]])
        self.window("f3", [rate_gets(300) + [(81_000_000, 30_010, 0x14, 6, -110)]
                           + rate_gets(300, start=82_000_000)])

    def trace(self, name, chunks, xfers):
        rc, text = run(trace.verify, self.record(name, chunks, xfers, "replies"))
        (self.dir / f"{name}.txt").write_text(text)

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
        for name in ("R1-wfe", "R1-sram", "R2-batch0", "R6", "R7-wfe", "R7-boot", "F1", "F2", "F3"):
            self.assertEqual(rows[name], "PASS", text)
        self.assertEqual(rows["S1-occ-batch0"], "INHERITED_FAIL")

    def test_relay_span_bounds(self):
        # 1 % at 400 cycles after the 14-cycle stamp: p99 bin edge above 250.
        spans = (120,) * 11_800 + (420,) * 200
        (self.boot.dir / "uart0.clean").write_text(uart(relay_spans=spans))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["R1-wfe"], "FAIL")
        spans = (120,) * 11_999 + (430,)
        (self.boot.dir / "uart0.clean").write_text(uart(relay_spans=spans))
        _, rows, text = self.boot.judge()
        self.assertEqual(rows["R1-wfe"], "FAIL", text)  # max 416 > 400
        (self.boot.dir / "uart0.clean").write_text(uart(relay_spans=(120,) * 9_999))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["R1-wfe"], "FAIL")  # fewer than 10,000

    def test_occupancy_rows(self):
        (self.boot.dir / "uart0.clean").write_text(uart(occ0=10_001, occ1=15_000))
        rc, rows, text = self.boot.judge()
        self.assertEqual(rows["R2-batch1"], "FAIL")
        self.assertEqual(rows["S1-occ-batch1"], "INHERITED_FAIL")  # also when within the bound
        self.assertIn("within=1", text)
        self.assertIn("RELAY_HW result=FAIL", text)
        self.assertEqual(rc, 1)

    def test_count_reconciliation(self):
        (self.boot.dir / "uart0.clean").write_text(uart(relays=24_102, requests=24_100))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["R6"], "FAIL")
        # One relay whose force proc1 has not taken yet is allowed (design R6).
        (self.boot.dir / "uart0.clean").write_text(uart(relays=24_101, requests=24_100))
        _, rows, text = self.boot.judge()
        self.assertEqual(rows["R6"], "PASS", text)
        text = uart().replace("plat_scmi=Serving(24100)", "plat_scmi=Serving(24099)")
        (self.boot.dir / "uart0.clean").write_text(text)
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["R6"], "FAIL")  # the published count is not proc1's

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

    def test_f1_needs_proc1_stopped_and_the_count_rising(self):
        (self.boot.dir / "status-f1.txt").write_text(STATUS.format(requests=24_400, state1="Stopped"))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["F1"], "FAIL")
        (self.boot.dir / "status-f1.txt").write_text(STATUS.format(requests=25_600, state1="Running"))
        _, rows, _ = self.boot.judge()
        self.assertEqual(rows["F1"], "FAIL")

    def test_a_failed_start_ends_the_judgement(self):
        (self.boot.dir / "uart0.clean").write_text("PLAT_INIT ok=0 error=ScmiNotReady(Timeout)\n")
        rc, rows, text = self.boot.judge()
        self.assertEqual(rows["start"], "FAIL")
        self.assertIn("RELAY_HW result=FAIL", text)
        self.assertEqual(rc, 1)


class Trace(unittest.TestCase):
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
