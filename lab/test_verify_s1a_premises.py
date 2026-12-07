#!/usr/bin/env python3
"""Fixture boots for the s1a-premises verifier (lab/s1a-premises/verify.py)."""
import ast
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

HERE = Path(__file__).parent
SPEC = importlib.util.spec_from_file_location("s1p_verify", HERE / "s1a-premises/verify.py")
V = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(V)

# The previous image's lines, received before the power cut; one is cut off.
PREVIOUS = "S1P_TICK_RATE core=0 pass=0 clk_hz=1 period_us=1 window_us=1 count=1\nS1P_ORD"


KINDS = ("MP_SA", "MP_SA_CTL", "MP_SA_SWAP", "MP_AS", "MP_AS_CTL", "MP_AS_DSB", "MP_AS_SWAP", "MP_AF",
         "MP_AF_CTL", "MP_AF_SWAP", "R", "R_CTL", "R_SWAP", "R_SWAP_GAP", "EV", "EV_CTL", "EV_SWAP", "MP_SA_SWAP_G16", "MP_SA_SWAP_G64",
         "MP_AF_SWAP_G16", "MP_AF_SWAP_G64", "R_SWAP_G16")


def tick_lines(core, hold=(1900, 2100), preempt=60):
    irq = 26 + core
    lines = [f"S1P_TICK_RATE core={core} fw=1 clk_hz=200000000 period_us=1000 window_us=1000003"
             f" count=1000 entries=1003 int_min_us=999 int_max_us=1001 delay_max_cyc=40 ipsr=15 shpr3=0x40"]
    lines += [f"S1P_TICK_PREEMPT core={core} prio={p} fw=1 ipr={p << 5:#x} spin_ipsr={16 + irq} trials=10"
              f" done=10 preempted=10 delay_min_cyc=30 delay_max_cyc={preempt}" for p in range(3, 8)]
    lines += [f"S1P_TICK_HOLDOFF core={core} prio={p} fw=1 ipr={p << 5:#x} spin_ipsr={16 + irq} trials=10"
              f" done=10 held=10 delay_min_cyc={hold[0]} delay_max_cyc={hold[1]} lo=1800 hi=2600" for p in (0, 1)]
    lines += [f"S1P_TICK_PRIMASK core={core} fw=1 trials=10 held=10 delay_min_cyc={hold[0]}"
              f" delay_max_cyc={hold[1]} lo=1800 hi=2600",
              f"S1P_TICK_STOP core={core} fw=1 before=10 csr=0x0 extra=1 later=0",
              f"S1P_TICK_STOP_PENDING core={core} fw=1 pending=1 ran=1",
              f"S1P_TICK_END core={core} rows=11 fw_ok=11 fw=1"]
    return lines


# Smallest body cycles of the reversed rows: the gapped ones are longer by the gap.
CYC = {"MP_SA_SWAP": 25, "MP_SA_SWAP_G16": 95, "MP_SA_SWAP_G64": 290, "R_SWAP": 40, "R_SWAP_G16": 110,
       "R_SWAP_GAP": 300}


def order_lines(viol=None, detector=1, control=1, setup=0, below=None, missing=(), completed=1,
                cyc=CYC, masked=2600, rb_other=0, below_all=0):
    """The P2 lines; `viol` maps (row, dir) to a violation count, `below` (row, dir) to the
    phase bins under the minimum, `missing` lists (row, dir) left out."""
    viol, below = viol or {}, below or {}
    lines = [f"S1P_LAT core={c} apb_read_x64=3200 apb_store_x64=3300 apb_store_readback_x64=6400"
             f" sram_read_x64=700" for c in (0, 1)]
    lines.append("S1P_PHASE_ZERO c0=-14 min=-16 max=-12 trials=63")
    trials = V.P2_TRIALS
    flagged = 0
    for name in KINDS:
        for d in V.DIRS:
            if (name, d) in missing:
                continue
            n = viol.get((name, d), control if name.endswith("_CTL") else detector if "_SWAP" in name else 0)
            flagged |= n > 0 and name in ("MP_SA", "MP_AS", "MP_AF", "R", "EV")
            lines.append(f"S1P_ORDER row={name} dir={d} trials={trials} setup={setup} viol={n}"
                         f" first_viol_phase={-3 if n else 0} first_viol_trial={7 if n else 0}"
                         f" viol_phase={'-3..4' if n else '0..-1'} gap_x_insn=0 gap_y_insn=0"
                         f" x_cyc_min={cyc.get(name, 30)} x_cyc_max=90 y_cyc_min={cyc.get(name, 30)} y_cyc_max=90")
            lines.append(f"S1P_MASKED row={name} dir={d} max_cyc={masked} sum_cyc=1 elapsed_cyc=4 duty_ppm=250000")
            b = below.get((name, d), below_all)
            lines.append(f"S1P_PHASE row={name} dir={d} window=200 min_hits={3 if b else 70} below={b}"
                         f" empty=0 out=0 need=16")
            if name.startswith("R"):
                lines.append(f"S1P_ORDER_R row={name} dir={d} fo=20000 fn=9000 un={trials - 29000 - n} uo={n}"
                             f" other=0 rb_other={rb_other if name == 'R' else 0} fo_phase=-200..-20 fn_phase=-40..30 un_phase=10..200 uo_phase=0..-1")
            else:
                lines.append(f"S1P_ORDER_MP row={name} dir={d} covered=30000 lost=0")
    lines.append(f"S1P_ORDER_END rows=44 offsets=257 reps=192 completed={completed} flagged={int(flagged or setup > 0)}")
    return lines


def uart_lines(**order):
    return (["PLAT_INIT ok=1 warm=0 ltssm_off=1", "S1P_START core=0 clk_hz=200000000 uart_hz=50000000 ctrl22=0x5"]
            + tick_lines(0) + tick_lines(1) + order_lines(**order)
            + ["S1P_TICK_WARM core=0 result=NOT_RUN reason=restarting_proc0_restarts_the_SCMI_provider_and_the_link",
               "S1P_TICK_WARM_CONTROL core=1 fw=1 pending=1 taken=1", "S1P_TICK_WARM_ARM core=1 control=1",
               "S1P_TICK_WARM core=1 fw=1 csr=0x0 pending=0 before=20 at_entry=20 after=20",
               "S1P_END groups=4 completed=4 flagged=0"])


def trace(n, start=100.0, long=(), lost=0):
    """A client trace of `n` transfers 10 ms apart, 0.2 ms each; `long` maps index -> ms."""
    out = ["# tracer: nop", "#"]
    long = dict(long)
    for i in range(n):
        begin = start + i * 0.010
        end = begin + long.get(i, 0.2) / 1000
        out.append(f"   python3-77 [001] ..... {begin:.6f}: scmi_xfer_begin: pt=14 msg_id=06 seq={i:04X}"
                   f" transfer_id={i:X} poll=0")
        out.append(f"   python3-77 [001] ..... {end:.6f}: scmi_xfer_end: pt=14 msg_id=06 seq={i:04X}"
                   f" transfer_id={i:X} s=0")
    out += ["# cpu0", "# entries: 0", f"# overrun: {lost}", "# commit overrun: 0", "# dropped events: 0"]
    return "\n".join(out) + "\n"


def console(reads=(40, 40, 1500, 20), before=57, after=None,
            dmesg="[    3.7] arm-scmi arm-scmi.1.auto: SCMI max-rx-timeout: 30ms\n", replies=None,
            traced=False, slow=None, rate=50_000_000):
    """`slow` = (row, index, wall_ms, transfer_ms): one slow read and its transfer."""
    after = before + sum(reads) if after is None else after
    replies = replies or {}
    status = "RP1_STATUS epoch=2 shm=NotRequested shm_generation=0 pcie=Up scmi=Serving(requests={})\n" \
             "RP1_CORE core=0 state=Running reason=0\nRP1_CORE core=1 state=Running reason=0\n"
    files = {"status-before.txt": status.format(before), "status-after.txt": status.format(after),
             "dmesg.txt": dmesg,
             "row-255.txt": f"S1P_REPLY row=255 {replies.get(255, 'completed=1 flagged=0')}\n"}
    for row, n in zip(V.CLIENT_ROWS, reads):
        start = 100.0 * row
        text, wall, over = "", 1.250, 0
        if slow and slow[0] == row:
            wall, over = slow[2], int(slow[2] > 30)
            text = (f"S1P_SCMI_SLOW row={row} ms={slow[2]:.3f} open_ms=0.040 read_ms={slow[2] - 0.1:.3f}"
                    f" mono={start + slow[1] * 0.010 - 0.0001:.6f}\n")
        files[f"row-{row}.txt"] = (text + f"S1P_SCMI row={row} reads={n} errors=0 max_ms={wall:.3f}"
                                   f" over_30ms={over} max_open_ms=0.040 max_read_ms=1.200"
                                   f" rate_min={rate} rate_max={rate}\n"
                                   f"S1P_REPLY row={row} {replies.get(row, 'completed=1 flagged=0')}\n")
        if traced:
            long = {slow[1]: slow[3]} if slow and slow[0] == row else {}
            files[f"trace-row-{row}.txt"] = trace(n, start, long)
    return files


def write_boot(log, lines, files=None, reboots=(100.0,), previous=PREVIOUS):
    """UART0 as one chunk per line; the previous image's bytes 30 s before the reboot."""
    run = log / "continuous"
    run.mkdir(parents=True)
    chunks = [(int((reboots[0] - 30) * 1e9), previous.encode())] if previous else []
    chunks += [(int((reboots[-1] + 5 + i * 0.01) * 1e9), (line + "\r\n").encode()) for i, line in enumerate(lines)]
    (run / "uart0.raw").write_bytes(b"".join(data for _, data in chunks))
    stamps, offset = [], 0
    for at, data in chunks:
        stamps.append({"utc": "u", "monotonic_ns": at, "port": 0, "offset": offset, "bytes": len(data)})
        offset += len(data)
    (run / "timestamps.jsonl").write_text("".join(json.dumps(s) + "\n" for s in stamps))
    events = [{"utc": "u", "mono": 1.0, "kind": "capture_start"}]
    for at in reboots:
        events += [{"utc": "u", "mono": at - 12, "kind": "esp_command_start", "command": "force-boot"},
                   {"utc": "u", "mono": at, "kind": "esp_command_end", "command": "force-boot", "rc": 0,
                    "output": "OK\n"}]
    (run / "events.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events))
    for name, text in (files or console()).items():
        (log / name).write_text(text)


class Verify(unittest.TestCase):
    def run_case(self, lines=None, files=None, **kwargs):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "boot"
            write_boot(log, uart_lines() if lines is None else lines, files, **kwargs)
            out, result = V.verify(log)
        return "\n".join(out), result

    def test_all_shapes_proven_is_a_pass(self):
        out, result = self.run_case()
        self.assertEqual(result, "PASS", out)
        self.assertIn("S1P_VERIFY result=PASS p1=PASS p2=PASS scmi=PASS faults=0 scmi_line=old"
                      " scmi_wall_over_30ms=0 end=1", out)

    def test_a_quiet_control_leaves_the_premise_unproven(self):
        out, result = self.run_case(lines=uart_lines(control=0))
        self.assertEqual(result, "UNPROVEN")
        self.assertIn("shape=R dir=01 status=UNPROVEN", out)
        self.assertIn("p2=UNPROVEN", out)

    def test_one_quiet_control_is_enough_to_withhold_the_pass(self):
        out, result = self.run_case(lines=uart_lines(viol={("R_CTL", "10"): 0}))
        self.assertEqual(result, "UNPROVEN")
        self.assertIn("shape=R dir=10 status=UNPROVEN", out)
        self.assertIn("shape=R dir=01 status=PROVEN", out)

    def test_a_barrier_violation_falsifies(self):
        for row in ("MP_SA", "MP_AS", "MP_AF", "R", "EV"):
            out, result = self.run_case(lines=uart_lines(viol={(row, "10"): 1}))
            self.assertEqual(result, "FAIL", row)
            self.assertIn("status=FALSIFIED", out)

    def test_a_blind_detector_invalidates_its_shape(self):
        out, result = self.run_case(lines=uart_lines(viol={("MP_AS_SWAP", "01"): 0}))
        self.assertEqual(result, "UNPROVEN")
        self.assertIn("shape=AS dir=01 status=INVALID", out)

    def test_a_stale_set_up_word_fails(self):
        out, result = self.run_case(lines=uart_lines(setup=1))
        self.assertEqual(result, "FAIL")

    def test_the_dsb_row_is_information_only(self):
        out, result = self.run_case(lines=uart_lines(viol={("MP_AS_DSB", "01"): 5}))
        self.assertEqual(result, "PASS")
        self.assertIn("S1P_P2_INFO MP_AS_DSB dir=01 viol=5", out)

    def test_a_missing_row_is_unproven_not_a_pass(self):
        out, result = self.run_case(lines=uart_lines(missing=[("EV_CTL", "10")]))
        self.assertEqual(result, "UNPROVEN")
        self.assertIn("shape=EV dir=10 status=MISSING", out)

    def test_a_missing_row_does_not_hide_a_violation(self):
        # A barrier row saw a violation, then proc1 stopped: later rows are missing.
        lines = uart_lines(viol={("MP_SA", "01"): 2}, missing=[(k, d) for k in KINDS[3:] for d in V.DIRS])
        out, result = self.run_case(lines=lines)
        self.assertEqual(result, "FAIL", out)
        self.assertIn("shape=SA dir=01 status=FALSIFIED", out)
        self.assertIn("p2=FAIL", out)

    def test_a_proc1_timeout_fails_even_when_p1_fails_too(self):
        lines = [line for line in uart_lines() if "core=1" not in line or not line.startswith("S1P_TICK_")]
        lines += tick_lines(1, hold=(1700, 2100))[:3] + ["S1P_PROC1_TIMEOUT seq=2"]
        files = console(replies={2: "completed=0 flagged=0"})
        out, result = self.run_case(lines=lines, files=files)
        self.assertEqual(result, "FAIL", out)
        self.assertRegex(out, r"S1P_VERIFY result=FAIL p1=\w+ p2=PASS scmi=PASS faults=2 .*end=1")
        # A reply that did not complete is a fault on its own.
        out, result = self.run_case(files=console(replies={4: "completed=0 flagged=0"}))
        self.assertEqual(result, "FAIL")

    def test_a_violation_with_the_end_marker_and_a_flagged_reply_fails(self):
        lines = uart_lines(viol={("R", "01"): 1})
        self.assertIn("S1P_END groups=4 completed=4 flagged=0", lines)
        self.assertTrue(any(line.endswith("completed=1 flagged=1") for line in lines))
        out, result = self.run_case(lines=lines, files=console(replies={3: "completed=1 flagged=1"}))
        self.assertEqual(result, "FAIL")
        self.assertIn("S1P_P2_FOR_S1A the_gate_store_order_is_redesigned_before_S1a", out)

    def test_uncovered_phase_bins_leave_the_shape_unproven(self):
        out, result = self.run_case(lines=uart_lines(below={("R_CTL", "10"): 4}))
        self.assertEqual(result, "UNPROVEN")
        self.assertIn("shape=R dir=10 status=UNCOVERED", out)
        out, result = self.run_case(lines=uart_lines(below={("MP_AF", "01"): 1}))
        self.assertIn("shape=AF dir=01 status=UNCOVERED", out)
        # A detector's phase is not judged: its violations are what counts.
        self.assertEqual(self.run_case(lines=uart_lines(below={("R_SWAP", "10"): 4}))[1], "PASS")

    def test_the_second_diagnostics_comb_is_uncovered(self):
        # As on hardware (7a47901): about 110 of the 401 bins under 16 hits in every row.
        out, result = self.run_case(lines=uart_lines(control=0, below_all=110))
        self.assertEqual(result, "UNPROVEN")
        self.assertEqual(out.count("status=UNCOVERED"), 10)

    def test_unproven_states_its_meaning_for_s1a(self):
        out, _ = self.run_case(lines=uart_lines(control=0))
        self.assertIn("S1P_P2_FOR_S1A not_a_pass:S1a_only_with_the_premise_carried_as_H", out)

    def test_p1_bounds(self):
        for bad in (dict(hold=(1700, 2100)), dict(hold=(1900, 2700)), dict(preempt=201)):
            lines = [line for line in uart_lines() if not line.startswith("S1P_TICK_") or "core=1" in line]
            lines += tick_lines(0, **bad)
            out, result = self.run_case(lines=lines)
            self.assertEqual(result, "FAIL", bad)
        lines = [line.replace("count=1000", "count=998") for line in uart_lines()]
        self.assertEqual(self.run_case(lines=lines)[1], "FAIL")
        lines = [line.replace("at_entry=20", "at_entry=21") for line in uart_lines()]
        self.assertEqual(self.run_case(lines=lines)[1], "FAIL")
        lines = [line for line in uart_lines() if not line.startswith("S1P_TICK_WARM core=0")]
        self.assertEqual(self.run_case(lines=lines)[1], "UNPROVEN")

    def test_scmi(self):
        self.assertEqual(self.run_case(files=console(after=60))[1], "FAIL")
        self.assertEqual(self.run_case(files=console(dmesg="arm-scmi: timed out in resp(caller: x)\n"))[1], "FAIL")
        files = console()
        files["row-3.txt"] = files["row-3.txt"].replace("max_ms=1.250", "max_ms=31.000")
        self.assertEqual(self.run_case(files=files)[1], "FAIL")
        # The client's extra fields and slow-read lines are reported, the bound is unchanged.
        files = console()
        files["row-3.txt"] = files["row-3.txt"].replace(
            "max_ms=1.250", "max_ms=29.000 over_30ms=0 max_open_ms=0.050 max_read_ms=28.900")
        files["row-3.txt"] = "S1P_SCMI_SLOW row=3 ms=29.000 open_ms=0.050 read_ms=28.900 mono=12.5\n" + files["row-3.txt"]
        out, result = self.run_case(files=files)
        self.assertEqual(result, "PASS", out)
        self.assertIn("S1P_SCMI_SLOW row=3 ms=29.000", out)
        files = console()
        del files["row-2.txt"]
        self.assertEqual(self.run_case(files=files)[1], "UNPROVEN")

    def test_only_bytes_after_the_force_boot_are_judged(self):
        # The previous image's passing lines alone, before the reboot: nothing after it.
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "boot"
            write_boot(log, [], previous="\n".join(uart_lines()) + "\n")
            with self.assertRaisesRegex(ValueError, "S1P_START"):
                V.verify(log)
        # A failing line of the previous image is not judged.
        out, result = self.run_case(previous="S1P_PROC1_TIMEOUT seq=1\npanic\nS1P_ORDER row=MP_SA dir=01 trials=1 setup=1 viol=9\n")
        self.assertEqual(result, "PASS", out)

    def test_the_force_boot_event_is_required_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            for reboots in ((), (100.0, 200.0)):
                log = Path(tmp) / f"boot{len(reboots)}"
                write_boot(log, uart_lines(), reboots=reboots or (100.0,))
                if not reboots:
                    events = log / "continuous/events.jsonl"
                    events.write_text("".join(line + "\n" for line in events.read_text().splitlines()
                                              if "force-boot" not in line))
                with self.assertRaisesRegex(ValueError, "force-boot"):
                    V.verify(log)

    def test_the_capture_helpers_are_the_v7_verifiers(self):
        # booted_uart0 is not compared: lab/v7/verify.py's also judges the V7 start markers.
        def function(path, name):
            tree = ast.parse(path.read_text())
            return next(ast.dump(node) for node in tree.body
                        if isinstance(node, (ast.FunctionDef, ast.Assign))
                        and (getattr(node, "name", None) == name
                             or any(getattr(t, "id", None) == name for t in getattr(node, "targets", []))))
        v7 = HERE / "v7/verify.py"
        for name in ("clean", "jsonl", "ANSI"):
            self.assertEqual(function(HERE / "s1a-premises/verify.py", name), function(v7, name), name)


class Revision3(unittest.TestCase):
    run_case = Verify.run_case

    def test_the_trace_line_passes_and_names_itself(self):
        out, result = self.run_case(files=console(traced=True))
        self.assertEqual(result, "PASS", out)
        self.assertIn("scmi_line=trace scmi_wall_over_30ms=0", out)

    def test_a_transfer_of_30_ms_fails(self):
        out, result = self.run_case(files=console(traced=True, slow=(3, 1499, 31.0, 30.5)))
        self.assertEqual(result, "FAIL", out)
        self.assertIn("a transfer of 30 ms or more", out)

    def test_a_slow_read_with_a_short_transfer_is_linux_side(self):
        out, result = self.run_case(files=console(traced=True, slow=(3, 1499, 99.956, 0.3)))
        self.assertEqual(result, "PASS", out)
        self.assertIn("scmi_wall_over_30ms=1", out)
        self.assertIn("S1P_SCMI_WALL row=3 read_ms=99.956 transfer_ms=0.300 (Linux side)", out)

    def test_without_the_trace_the_old_line_judges(self):
        out, result = self.run_case(files=console(slow=(3, 1499, 99.956, 0.3)))
        self.assertEqual(result, "FAIL", out)
        self.assertIn("scmi_line=old scmi_wall_over_30ms=1", out)
        # A trace of only some rows is no trace: the old line.
        files = console(traced=True, slow=(3, 1499, 99.956, 0.3))
        del files["trace-row-4.txt"]
        self.assertIn("scmi_line=old", self.run_case(files=files)[0])

    def test_the_other_scmi_items(self):
        files = console(traced=True)
        files["trace-row-2.txt"] = trace(39, 200.0)
        self.assertEqual(self.run_case(files=files)[1], "FAIL")
        self.assertEqual(self.run_case(files=console(traced=True, rate=0))[1], "FAIL")
        # The expectation is the image's own clk_uart: 48 MHz against an image of 50 MHz fails,
        # and an image that does not state its clk_uart cannot pass the trace line.
        self.assertEqual(self.run_case(files=console(traced=True, rate=48_000_000))[1], "FAIL")
        lines = [line.replace(" uart_hz=50000000", "") for line in uart_lines()]
        self.assertEqual(self.run_case(lines=lines, files=console(traced=True))[1], "FAIL")
        self.assertEqual(self.run_case(files=console(traced=True, after=57 + 1600 + 1))[1], "FAIL")
        self.assertEqual(self.run_case(lines=uart_lines(masked=400_001), files=console(traced=True))[1], "FAIL")
        dmesg = "arm-scmi arm-scmi.1.auto: Timeout waiting for a free TX channel !\n"
        self.assertEqual(self.run_case(files=console(dmesg=dmesg))[1], "FAIL")

    def test_a_silent_af_detector_invalidates_af(self):
        out, result = self.run_case(lines=uart_lines(viol={("MP_AF_SWAP", "10"): 0}))
        self.assertEqual(result, "UNPROVEN")
        self.assertIn("shape=AF dir=10 status=INVALID", out)

    def test_sa_and_r_use_the_smallest_gap_that_fired(self):
        lines = uart_lines(control=0, viol={("MP_SA_SWAP", "01"): 0, ("MP_SA_SWAP_G16", "01"): 0,
                                            ("R_SWAP", "10"): 0})
        out, result = self.run_case(lines=lines)
        self.assertEqual(result, "UNPROVEN")
        # SA: G16 silent, G64 fired: 290 - 25 cycles (X side). R: G16 fired: 110 - 40 (Y side).
        self.assertIn("shape=SA dir=01 status=UNPROVEN(res=265)", out)
        self.assertIn("detector=MP_SA_SWAP_G64", out)
        self.assertIn("shape=R dir=10 status=UNPROVEN(res=70)", out)
        self.assertIn("shape=AS dir=01 status=UNPROVEN ", out)
        lines = uart_lines(control=0, viol={(k, "01"): 0 for k in ("MP_SA_SWAP_G16", "MP_SA_SWAP_G64")})
        self.assertIn("shape=SA dir=01 status=INVALID", self.run_case(lines=lines)[0])
        # A firing control keeps the meaning of PROVEN and PASS.
        self.assertEqual(self.run_case()[1], "PASS")

    def test_a_readback_that_is_neither_word_fails(self):
        out, result = self.run_case(lines=uart_lines(rb_other=1))
        self.assertEqual(result, "FAIL")
        self.assertIn("p2_readback_other=2", out)


if __name__ == "__main__":
    unittest.main()
