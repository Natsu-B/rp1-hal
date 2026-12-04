#!/usr/bin/env python3
"""Host tests of scmi-relay-probe: the classifier on invented logs (every outcome, aborted and
partial runs), the decision of two boots, the write set in the source, and the static check
on invented disassembly."""
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

LAB = Path(__file__).parent / "scmi-relay-probe"
sys.path.insert(0, str(LAB))
import classify as c  # noqa: E402
import static_check as s  # noqa: E402

NONCE = "1a2b3c4d"
BANKS = (
    "b1_intr b1_p0_inte b1_p0_intf b1_p0_ints b1_p1_inte b1_p1_intf b1_p1_ints b1_pcie_inte "
    "b1_pcie_intf b1_pcie_ints b0_intr b0_p1_inte b0_p1_intf b0_p1_ints p0_iser0 p0_ispr0 intstatl "
    "monitor2 gate_a gate_b"
).split()
NVIC = "p1_iser0 p1_iser1 p1_ispr0 p1_ispr1 p1_iabr0 p1_iabr1".split()
PULSE = (
    "skip pulses delivered p0_leak pcie msix msix_before intf_set ints_set p0_ints released after "
    "control quick_msix quick_before quick_intf"
).split()
LH = (
    "skip forces entries empty self_off ipsr_bad p0_leak msix msix_before clr_by_p0 lat_max_us "
    "requests_begin requests_end"
).split()
LB2 = "approved window_requests pends entries unexpected ipsr_bad requests_begin requests_end".split()
SATURATE = 0xFFFF


def banks(**f):
    base = {k: "0x0" for k in BANKS}
    base.update(monitor2="0x30000", gate_a=1, gate_b=1, p0_iser0="0x0")
    base.update(f)
    return base


def pulses(quick, **f):
    base = dict(skip="-", pulses=3, delivered=3, p0_leak=0, pcie=0, msix=0, msix_before=0, intf_set=3,
                ints_set=3, p0_ints=0, released=3, after=0, control=0)
    base.update(quick_msix=0, quick_before=0, quick_intf=1) if quick else base.update(
        quick_msix="-", quick_before="-", quick_intf="-")
    base.update(result="DONE")
    base.update(f)
    return base


def skipped(reason, quick):
    f = {k: 0 for k in PULSE}
    f.update(skip=reason, control="-", quick_msix="-", quick_before="-", quick_intf="-", result="SKIPPED")
    return f


def run(approve=1, **stage):
    """A complete, passing run; `stage` replaces or updates the fields of a stage line."""
    s = {
        "P0": banks(),
        "P1": dict(launch="ok", alive=1, launch_us=21, start_us=48),
        "P2": {k: "0x0" for k in NVIC},
        "PA": pulses(False),
        "PB1": pulses(False),
        "L0": dict(banks(b1_pcie_inte="0x0", monitor2="0x1130000"), **{k: "0x0" for k in NVIC}, requests=60),
        "LA": pulses(True),
        "LH": dict(skip="-", forces=1000, entries=1000, empty=0, self_off=0, ipsr_bad=0, p0_leak=0, msix=0,
                   msix_before=0, clr_by_p0=0, lat_max_us=3, requests_begin=61, requests_end=430),
        "LB1": pulses(True),
        "LB2": dict(approved=approve, window_requests=122, pends=1000 if approve else 0,
                    entries=1000 if approve else 0, unexpected=0, ipsr_bad=0, requests_begin=430,
                    requests_end=553 if approve else 430),
        "L9": dict(banks(monitor2="0x1130000"), **{k: "0x0" for k in NVIC}, requests=560),
    }
    for name in ("P0", "P1", "P2", "L0", "L9"):
        s[name]["result"] = "OK"
    s["LH"]["result"] = "DONE"
    s["LB2"]["result"] = "DONE" if approve else "NOT_APPROVED"
    if not approve:
        s["LB2"]["window_requests"] = 0
    for name, f in stage.items():
        if isinstance(f, dict) and f.pop("__replace", False):
            s[name] = f
        else:
            s[name].update(f)
    return s


def text(s, summary="RELAY_SUMMARY abort=none a_stop=none b_stop=none b2=DONE", end="COMPLETE", requests=560,
         ready="RUN", cut=None, extra=()):
    out = [f"RELAY_START nonce={NONCE}"]
    marks = "started=0x7f done=0x7f"
    for name in c.STAGES:
        if name == "L0":
            out.append("PLAT_INIT ok=1 warm=0 ltssm_off=1")
            out.append(f"RELAY_READY nonce={NONCE} state={ready}")
        if cut == name:
            break
        f = dict(s[name])
        result = f.pop("result")
        body = " ".join(f"{k}={v}" for k, v in f.items())
        out.append(f"RELAY_BEGIN {name}")
        out.append(f"RELAY_DONE {name} {body} result={result} {f.pop('__marks', marks)}".replace("  ", " "))
    else:
        out.append(summary)
        out.append(f"RELAY_END nonce={NONCE} requests={requests} result={end}")
    out[1:1] = list(extra)
    return "\r\n".join(out) + "\r\n"


def result(s=None, approve=1, dmesg=(), **kw):
    notes, out, complete = c.classify(text(s or run(approve), **kw), dmesg, approve)
    return out, notes, complete


class Outcomes(unittest.TestCase):
    def letters(self, s, approve=1, **kw):
        out, notes, _ = result(s, approve, **kw)
        return out["a"], out["b1"], out["b2"]

    def test_the_passing_run(self):
        out, notes, complete = result()
        self.assertTrue(complete)
        self.assertEqual((out["a"], out["b1"], out["b2"]), ("OK", "OK", "OK"), notes)
        self.assertEqual(c.line(out), "RELAY_PROBE a=OK b1=OK b2=OK launch_us=21 start_us=48 "
                                      "b1_proc1=0x0,0x0,0x0 b0_proc1_bit27=0")
        self.assertEqual(self.letters(run(0), approve=0), ("OK", "OK", "NOT_APPROVED"))

    def test_gates(self):
        s = run(P0=banks(b1_p1_inte="0x4", gate_a=0), PA=skipped("REFUSED", False), LA=skipped("REFUSED", True),
                LH=dict(skip="REFUSED", result="SKIPPED", forces=0, entries=0))
        out, _, _ = result(s)
        self.assertEqual(out["a"], "REFUSED")
        self.assertEqual(out["b1_proc1"], "0x4,0x0,0x0")
        s = run(L0=dict(b1_p1_intf="0x1", gate_a=0), LA=skipped("REFUSED_AFTER_LINK", True),
                LH=dict(skip="REFUSED_AFTER_LINK", result="SKIPPED", forces=0, entries=0))
        self.assertEqual(self.letters(s)[0], "REFUSED_AFTER_LINK")
        s = run(P0=banks(b0_p1_inte="0x8000000", gate_b=0), PB1=skipped("REFUSED", False),
                LB1=skipped("REFUSED", True))
        out, _, _ = result(s)
        self.assertEqual(out["b1"], "REFUSED")
        self.assertEqual(out["b0_proc1_bit27"], 1)
        s = run(L0=dict(b0_p1_ints="0x8000000", gate_b=0), LB1=skipped("REFUSED_AFTER_LINK", True))
        self.assertEqual(self.letters(s)[1], "REFUSED")

    def test_pending_before(self):
        s = run(PA=dict(result="PENDING_BEFORE", pulses=1, delivered=0, control="-"),
                LA=skipped("PENDING_BEFORE", True), LH=dict(skip="PENDING_BEFORE", result="SKIPPED", forces=0, entries=0))
        self.assertEqual(self.letters(s)[0], "PENDING_BEFORE")
        s = run(LB1=dict(result="PENDING_BEFORE", pulses=1, delivered=0))
        self.assertEqual(self.letters(s)[1], "INCONSISTENT")

    def test_msix_is_seen_on_rp1(self):
        self.assertEqual(self.letters(run(PA=dict(msix=3)))[0], "MSIX")
        self.assertEqual(self.letters(run(LA=dict(result="MSIX", quick_msix=1, pulses=0, delivered=0)))[0], "MSIX")
        # The quick pulse alone decides, whatever the stage's result word says.
        self.assertEqual(self.letters(run(LA=dict(quick_msix=1)))[0], "MSIX")
        self.assertEqual(self.letters(run(LH=dict(result="MSIX", msix=1, forces=7, entries=7)))[0], "MSIX")
        self.assertEqual(self.letters(run(LB1=dict(result="MSIX", quick_msix=1, pulses=0, delivered=0)))[1], "MSIX")
        # A source that was already up cannot show the force.
        self.assertEqual(self.letters(run(PA=dict(msix=3, msix_before=3)))[0], "UNPROVEN")
        self.assertEqual(self.letters(run(PB1=dict(msix_before=1)))[1], "UNPROVEN")

    def test_leak(self):
        self.assertEqual(self.letters(run(PA=dict(p0_leak=1)))[0], "LEAK")
        self.assertEqual(self.letters(run(LH=dict(p0_leak=4)))[0], "LEAK")
        self.assertEqual(self.letters(run(LB1=dict(p0_leak=3)))[1], "LEAK")

    def test_no_line_needs_clean_reads_and_a_skipped_link_stage(self):
        s = run(PA=dict(delivered=0), LA=skipped("PRELINK", True),
                LH=dict(skip="PRELINK", result="SKIPPED", forces=0, entries=0))
        self.assertEqual(self.letters(s)[0], "NO_LINE")
        s = run(PB1=dict(delivered=0), LB1=skipped("PRELINK", True))
        self.assertEqual(self.letters(s)[1], "NO_LINE")
        # The force did not show in PROC1_INTF: not a line result.
        s = run(PA=dict(delivered=0, intf_set=0), LA=skipped("PRELINK", True),
                LH=dict(skip="PRELINK", result="SKIPPED", forces=0, entries=0))
        self.assertEqual(self.letters(s)[0], "INCONSISTENT")

    def test_partial_delivery_is_inconsistent(self):
        s = run(PA=dict(delivered=2), LA=skipped("PRELINK", True),
                LH=dict(skip="PRELINK", result="SKIPPED", forces=0, entries=0))
        self.assertEqual(self.letters(s)[0], "INCONSISTENT")
        self.assertEqual(self.letters(run(LA=dict(control=1)))[0], "INCONSISTENT")
        self.assertEqual(self.letters(run(LB1=dict(after=1)))[1], "INCONSISTENT")
        self.assertEqual(self.letters(run(L9=dict(b1_p1_intf="0x1", gate_a=0)))[0], "INCONSISTENT")
        self.assertEqual(self.letters(run(L9=dict(p1_ispr1="0x2000000")))[2], "INCONSISTENT")

    def test_handler(self):
        self.assertEqual(self.letters(run(LH=dict(result="HANDLER", forces=12, entries=11)))[0], "HANDLER")
        self.assertEqual(self.letters(run(LH=dict(empty=1)))[0], "HANDLER")
        self.assertEqual(self.letters(run(LH=dict(ipsr_bad=1)))[0], "HANDLER")
        self.assertEqual(self.letters(run(LH=dict(result="VECTOR_NOT_DEFAULT", forces=0, entries=0)))[0], "HANDLER")

    def test_load_is_a_measured_request_count(self):
        out, notes, _ = result(run(LH=dict(result="CAP", forces=3500, entries=3500, requests_end=300)))
        self.assertEqual(out["a"], "UNPROVEN")
        self.assertIn("239 of 360", notes[0])
        self.assertEqual(self.letters(run(LH=dict(requests_end=420)))[0], "UNPROVEN")
        self.assertEqual(self.letters(run(LH=dict(requests_end=421)))[0], "OK")
        self.assertEqual(self.letters(run(LB2=dict(window_requests=119)))[2], "UNPROVEN")

    def test_b2(self):
        self.assertEqual(self.letters(run(LB2=dict(result="DIRECT57", unexpected=1, pends=0, entries=0)))[2], "DIRECT57")
        self.assertEqual(self.letters(run(LB2=dict(result="NO_ENTRY", pends=17, entries=17)))[2], "NO_ENTRY")
        self.assertEqual(self.letters(run(LB2=dict(ipsr_bad=2)))[2], "INCONSISTENT")
        # The campaign file and the image must agree on the approval.
        self.assertEqual(self.letters(run(0), approve=1)[2], "ABORT")
        out, _, _ = result(run(1), approve=0)
        self.assertEqual(out["b2"], "ABORT")


class Incomplete(unittest.TestCase):
    def aborted(self, s=None, dmesg=(), **kw):
        out, notes, complete = result(s, dmesg=dmesg, **kw)
        self.assertFalse(complete, notes)
        self.assertEqual((out["a"], out["b1"], out["b2"]), ("ABORT", "ABORT", "ABORT"))
        return notes

    def test_missing_end_marker_is_never_a_pass(self):
        good = text(run())
        for cut in c.STAGES[5:]:
            self.aborted(cut=cut)
        notes, out, complete = c.classify(good.split("RELAY_END")[0], (), 1)
        self.assertFalse(complete)
        self.assertEqual(out["a"], "ABORT")
        notes, out, complete = c.classify("", (), 1)
        self.assertEqual((out["a"], out["launch_us"], out["b1_proc1"]), ("ABORT", "-", "-"))

    def test_firmware_aborts(self):
        self.aborted(end="ABORTED", summary="RELAY_SUMMARY abort=STUCK a_stop=STUCK b_stop=none b2=NOT_RUN")
        self.aborted(summary="RELAY_SUMMARY abort=STALL a_stop=none b_stop=none b2=NOT_RUN")
        self.aborted(end="ABORTED")
        notes = self.aborted(extra=["RELAY_STALL LH started=0x1000003 done=0x1000001"])
        self.assertIn("RELAY_STALL LH", notes[0])
        self.aborted(run(P1=dict(alive=0, start_us="-", result="ABORT")), ready="ABORTED")
        self.aborted(run(P2=dict(p1_iser0="0x2", result="ABORT")))
        self.aborted(run(LA=dict(__marks="started=0x47 done=0x7")))

    def test_invalid_boots(self):
        good = text(run())
        notes, out, complete = c.classify(good.replace("PLAT_INIT ok=1", "PLAT_INIT ok=0"), (), 1)
        self.assertFalse(complete)
        notes, out, complete = c.classify(good.replace(f"RELAY_END nonce={NONCE}", "RELAY_END nonce=00000001"), (), 1)
        self.assertFalse(complete)
        notes, out, complete = c.classify(good + good, (), 1)
        self.assertFalse(complete)
        self.aborted(run(P0=banks(monitor2="0x100000")))
        self.aborted(requests=SATURATE)
        notes = self.aborted(dmesg=["[ 12.0] arm-scmi arm-scmi.1.auto: timed out in resp(caller: scmi_clock_rate_get)"])
        self.assertIn("SCMI", notes[0])
        # The lines every boot prints are not errors.
        boot = (
            "[    3.742007] arm-scmi arm-scmi.1.auto: Using scmi_mailbox_transport\n"
            "[    3.748258] arm-scmi arm-scmi.1.auto: SCMI max-rx-timeout: 30ms\n"
            "[    3.754452] arm-scmi arm-scmi.1.auto: SCMI Notifications - Core Enabled.\n"
        )
        out, notes, complete = result(dmesg=[boot])
        self.assertTrue(complete, notes)

    def test_the_runner_exit_code(self):
        with tempfile.TemporaryDirectory() as d:
            ok, bad = Path(d, "ok.log"), Path(d, "bad.log")
            ok.write_text(text(run()))
            bad.write_text(text(run(), cut="LB1"))
            tool = [sys.executable, str(LAB / "classify.py")]
            a = subprocess.run(tool + [str(ok), "--approve-b2", "1"], capture_output=True, text=True)
            b = subprocess.run(tool + [str(bad), "--approve-b2", "1"], capture_output=True, text=True)
            self.assertEqual((a.returncode, b.returncode), (0, 1))
            self.assertTrue(a.stdout.endswith("b0_proc1_bit27=0\n"))
            self.assertIn("RELAY_LIMIT msix=INTSTATL positive_control=none", a.stdout)
            self.assertIn("intstatl_l0=0x0 intstatl_l9=0x0", a.stdout)
            self.assertIn("RELAY_LIMIT", b.stdout)
            d = subprocess.run(tool + ["--decide", str(ok), str(ok)], capture_output=True, text=True)
            self.assertEqual(d.stdout.splitlines()[1], c.LIMIT)
            self.assertRegex(b.stdout, r"RELAY_NOTE incomplete: .*\nRELAY_LIMIT .*\nRELAY_PROBE a=ABORT b1=ABORT b2=ABORT ")


class Format(unittest.TestCase):
    def test_the_invented_lines_use_the_firmware_fields_in_order(self):
        main = (LAB / "src/main.rs").read_text()

        def keys(pattern):
            return re.findall(r"(\w+)=", re.search(pattern, main, re.S)[1])

        self.assertEqual(keys(r'"RELAY_DONE LH (.*?)",'), LH)
        self.assertEqual(keys(r'"RELAY_DONE LB2 (.*?)",'), LB2)
        names = re.findall(r'"(\w+)"', re.search(r"let names = \[(.*?)\];", main, re.S)[1])
        self.assertEqual(names + keys(r'"( b0_intr=.*?)",'), BANKS)
        self.assertEqual(keys(r'"( p1_iser0=.*?)",'), NVIC)
        pulse = keys(r'"( pulses=\{\}.*?)",') + ["control"] + keys(r'"( quick_msix=\{\}.*?)",')
        self.assertEqual(["skip"] + pulse, PULSE)
        self.assertIn('log!("RELAY_DONE {name} skip={skip}")', main)
        self.assertEqual(keys(r'"RELAY_DONE P1 (.*?)"') + keys(r'"( launch_us=\{\} start_us=\{start\})"'),
                         ["launch", "alive", "launch_us", "start_us"])
        self.assertIn('" result={result} started=0x{started:x} done=0x{done:x}\\n"', main)


class Decision(unittest.TestCase):
    def probe(self, a="OK", b1="OK", b2="OK", launch=21, proc1="0x0,0x0,0x0", bit27=0):
        return (f"RELAY_PROBE a={a} b1={b1} b2={b2} launch_us={launch} start_us=48 b1_proc1={proc1} "
                f"b0_proc1_bit27={bit27}\n")

    def decide(self, one, two):
        return c.decide([one, two])

    def test_rules(self):
        self.assertIn("design=A ", self.decide(self.probe(), self.probe(launch=25)))
        self.assertIn("design=B ", self.decide(self.probe(a="NO_LINE"), self.probe(a="NO_LINE")))
        self.assertIn("design=PENDING_B2 ", self.decide(self.probe(a="MSIX", b2="NOT_APPROVED"),
                                                        self.probe(a="MSIX", b2="NOT_APPROVED")))
        self.assertIn("design=NONE reason=boots_differ",
                      self.decide(self.probe(), self.probe(a="UNPROVEN")))
        self.assertIn("design=NONE reason=boots_differ", self.decide(self.probe(), self.probe(bit27=1)))
        self.assertIn("design=NONE reason=a=NO_LINE,b1=LEAK,b2=OK",
                      self.decide(self.probe(a="NO_LINE", b1="LEAK"), self.probe(a="NO_LINE", b1="LEAK")))
        self.assertIn("design=NONE reason=fewer_than_2_boots", self.decide(self.probe(), ""))
        both = self.decide(self.probe(b2="DIRECT57"), self.probe(b2="DIRECT57"))
        self.assertIn("design=A ", both)
        self.assertIn("direct57=1", both)
        self.assertIn("compared=a,b1,b2,b1_proc1,b0_proc1_bit27", both)
        self.assertIn("direct57=1", self.decide(self.probe(b2="DIRECT57"), self.probe()))
        # A neither shown nor refuted: no B, no PENDING_B2, whatever b1 and b2 say.
        for a in ("UNPROVEN", "INCONSISTENT"):
            for b2 in ("OK", "NOT_APPROVED"):
                got = self.decide(self.probe(a=a, b2=b2), self.probe(a=a, b2=b2))
                self.assertIn(f"design=A_UNDECIDED reason=a={a},new_campaign_needed", got)
        # A refuted: B stays possible.
        for a in ("NO_LINE", "LEAK", "MSIX", "HANDLER", "REFUSED", "REFUSED_AFTER_LINK", "PENDING_BEFORE"):
            self.assertIn("design=B ", self.decide(self.probe(a=a), self.probe(a=a)))
        # Every boot must be OK: an aborted second boot decides nothing.
        self.assertIn("design=NONE", self.decide(self.probe(), self.probe(a="ABORT", b1="ABORT", b2="ABORT")))


class WriteSet(unittest.TestCase):
    """The image's own writes, in the source: R2-0-PROBE.md §4, unchanged by the amendment."""

    def test_every_register_write_is_a_row_of_the_write_set(self):
        main = (LAB / "src/main.rs").read_text()
        w = (LAB / "src/w.rs").read_text()
        self.assertEqual(re.findall(r"(\w+)\.write_volatile\(([^)]*)\)", main), [("COMMAND", "0")])
        self.assertNotRegex(main, r"ptr::write|as \*mut u(8|16|32)\)?\.write|asm!\([^)]*\bstr")
        self.assertNotRegex(main + w, r"fetch_(add|or|and|sub)|compare_exchange|swap\(")
        functions = re.findall(r"#\[inline\(never\)\]\npub fn (\w+)", w)
        self.assertEqual(sorted(functions), sorted(f.split("::")[1] for f, _ in s.WRITE_SET.values()))
        constants = dict(re.findall(r"pub const (\w+): u32 = (0x[0-9a-f_]+);", w))
        addresses = {k: int(v.replace("_", ""), 16) for k, v in constants.items()}
        for row, (function, rows) in s.WRITE_SET.items():
            body = re.search(rf"pub fn {function.split('::')[1]}\([^)]*\) \{{\n(.*?)\n\}}", w, re.S)[1]
            if rows[0] in ("vector17", "vector73"):
                self.assertIn(f"vector1_entry({int(rows[0][6:]) - 16})", body)
                continue
            names = re.findall(r"\b([A-Z][A-Z0-9_]+)\b", body)
            self.assertIn(rows[0], [addresses[n] for n in names if n in addresses], row)
        # Never written (R2-0-PROBE.md §4): none of these addresses is a constant of the crate.
        for forbidden in ("0x400d_0110", "0x400d_4110", "0x400d_411c", "0x400d_0104", "0x4000_8008",
                          "0xf800_0008", "0x400d_4120", "0x400d_0120"):
            self.assertNotIn(forbidden, main + w)
        # The only proc1 handler writes: the CLR alias and the line's own ICER.
        handlers = re.findall(r"handler_access\(Access::\w+, (w::\w+)\)", main)
        self.assertEqual(sorted(set(handlers)), ["w::wa_clr", "w::wc_icer1", "w::wn_icer0"])
        self.assertIn("const INTSTATL: u32 = 0x4010_8108;", main)

    def test_lb2_needs_the_approval_word(self):
        main = (LAB / "src/main.rs").read_text()
        self.assertIn("4 => probe.lb2(word == RUN | 4 | APPROVE_B2),", main)
        self.assertEqual(main.count("w::wc_iser1"), 1)
        self.assertIn("} else if !approved {\n            \"NOT_APPROVED\"", main)

    def test_the_document_has_the_commands_rows_and_outcomes(self):
        text = (LAB / "README.md").read_text()
        for n in range(6):
            self.assertIn(f"`{0x5230_0000 | n:#x}`", text)
        self.assertIn(f"`{0x5230_0000 | 4 | 0xb200:#x}`", text)
        for row in s.WRITE_SET:
            self.assertIn(f"`{row.split('(')[0]}", text)
        for name in ("OK", "NO_LINE", "LEAK", "MSIX", "HANDLER", "REFUSED", "REFUSED_AFTER_LINK", "PENDING_BEFORE",
                     "INCONSISTENT", "ABORT", "UNPROVEN", "NOT_APPROVED", "DIRECT57", "NO_ENTRY"):
            self.assertIn(f"`{name}`", text)
        for stage in c.STAGES:
            self.assertIn(f"| {stage} |", text)


DIS = """
20000100 <scmi_relay_probe::w::wa_set>:
20000100:\tmovw\tr0, #24852\t@ 0x6114
20000104:\tmovt\tr0, #16397\t@ 0x400d
20000108:\tmovs\tr1, #1
2000010a:\tstr\tr1, [r0, #0]
2000010c:\tbx\tlr

20000110 <scmi_relay_probe::main1>:
20000110:\tpush\t{r4, r7, lr}
20000112:\tsub\tsp, #8
20000114:\tmovw\tr4, #28672\t@ 0x7000
20000118:\tmovt\tr4, #8192\t@ 0x2000
2000011c:\tstr\tr1, [r4, #4]
2000011e:\tstr\tr1, [sp, #4]
20000120:\tadd\tr0, sp, #0
20000122:\tbl\t20000140 <scmi_relay_probe::helper>
20000126:\tpop\t{r4, r7, pc}

20000140 <scmi_relay_probe::helper>:
20000140:\tmovs\tr1, #0
20000142:\tstr\tr1, [r0, #0]
20000144:\tbx\tlr
"""
NM = """20000100 0000000e t scmi_relay_probe::w::wa_set
20000110 00000018 t scmi_relay_probe::main1
20000140 00000006 t scmi_relay_probe::helper
20000200 T __vectors1
20000500 0000000e t rp1_hal::x
20007000 00000008 d scmi_relay_probe::WORDS
"""


class StaticCheck(unittest.TestCase):
    def check(self, dis, nm=NM):
        with tempfile.TemporaryDirectory() as d:
            Path(d, "dis").write_text(dis)
            Path(d, "nm").write_text(nm)
            r = subprocess.run([sys.executable, str(LAB / "static_check.py"), "-", "--disassembly", str(Path(d, "dis")),
                                "--symbols", str(Path(d, "nm"))], capture_output=True, text=True)
        return r.returncode, r.stdout

    def test_accepts_the_stack_its_statics_and_the_rows(self):
        rc, out = self.check(DIS)
        # The other 15 rows have no function here.
        self.assertIn("WRITE_SET WA-set 0x400d6114", out)
        self.assertIn("PROBE_STATIC WORDS 0x20007004", out)
        self.assertNotIn("UNRESOLVED", out)
        self.assertEqual(out.count("FAIL ROW_WITHOUT_STORE"), 15)

    def test_ignores_fill_but_refuses_unknown_stores_inside_the_symbol(self):
        padded = DIS.replace(
            "\n20000140 <", "\n20000128:\tbmi.n\t20000118 <scmi_relay_probe::main1+0x8>\n20000140 <",
        )
        self.assertEqual(self.check(padded), self.check(DIS))

        bad = padded.replace("str\tr1, [r4, #4]", "str\tr1, [r3, #4]")
        rc, out = self.check(bad)
        self.assertEqual(rc, 1)
        self.assertIn("FAIL UNRESOLVED 2000011c main1: str r1, [r3, #4]", out)

    def test_refuses_a_function_without_a_positive_symbol_size(self):
        for size in ("", "00000000 "):
            with self.subTest(size=size):
                rc, out = self.check(DIS, NM.replace("00000018 ", size))
                self.assertEqual(rc, 1)
                self.assertIn("FAIL MISSING_FUNCTION_SIZE 20000110 scmi_relay_probe::main1", out)

    def test_refuses_a_register_store_in_a_probe_function(self):
        bad = DIS.replace("movt\tr4, #8192\t@ 0x2000", "movt\tr4, #16397\t@ 0x400d").replace(
            "movw\tr4, #28672\t@ 0x7000", "movw\tr4, #272\t@ 0x110")
        rc, out = self.check(bad)
        self.assertIn("FAIL PROBE_STORE_OUTSIDE_WRITE_SET 0x400d0114 (peripheral)", out)

    def test_refuses_another_store_in_a_row_function_and_unresolved_or_exclusive_stores(self):
        rc, out = self.check(DIS.replace("str\tr1, [r0, #0]\n2000010c", "str\tr1, [r0, #4]\n2000010c"))
        self.assertIn("FAIL WRITE_SET_FUNCTION_OTHER_STORE 0x400d6118", out)
        rc, out = self.check(DIS.replace("add\tr0, sp, #0", "ldr\tr0, [r4, #0]"))
        self.assertIn("FAIL UNRESOLVED 20000142 helper", out)
        rc, out = self.check(DIS.replace("movs\tr1, #0", "ldrex\tr1, [r0]"))
        self.assertIn("FAIL EXCLUSIVE 20000140 helper", out)

    def test_refuses_product_code_on_a_shared_row_address(self):
        rc, out = self.check(DIS + DIS.split("\n\n")[0].replace("scmi_relay_probe::w::wa_set", "rp1_hal::x")
                             .replace("2000010", "2000050").replace("20000100", "20000500"))
        self.assertIn("FAIL PRODUCT_STORE_TO_SHARED_WRITE_SET_ADDRESS 0x400d6114", out)


if __name__ == "__main__":
    unittest.main()
