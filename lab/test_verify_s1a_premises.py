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


def tick_lines(core, hold=(1900, 2100), preempt=60):
    irq = 26 + core
    lines = [f"S1P_TICK_RATE core={core} pass=1 clk_hz=200000000 period_us=1000 window_us=1000003"
             f" count=1000 entries=1003 int_min_us=999 int_max_us=1001 delay_max_cyc=40 ipsr=15 shpr3=0x40"]
    lines += [f"S1P_TICK_PREEMPT core={core} prio={p} pass=1 ipr={p << 5:#x} spin_ipsr={16 + irq} trials=10"
              f" done=10 preempted=10 delay_min_cyc=30 delay_max_cyc={preempt}" for p in range(3, 8)]
    lines += [f"S1P_TICK_HOLDOFF core={core} prio={p} pass=1 ipr={p << 5:#x} spin_ipsr={16 + irq} trials=10"
              f" done=10 held=10 delay_min_cyc={hold[0]} delay_max_cyc={hold[1]} lo=1800 hi=2600" for p in (0, 1)]
    lines += [f"S1P_TICK_PRIMASK core={core} pass=1 trials=10 held=10 delay_min_cyc={hold[0]}"
              f" delay_max_cyc={hold[1]} lo=1800 hi=2600",
              f"S1P_TICK_STOP core={core} pass=1 before=10 csr=0x0 extra=1 later=0",
              f"S1P_TICK_STOP_PENDING core={core} pass=1 pending=1 ran=1",
              f"S1P_TICK_END core={core} rows=11 passed=11 pass=1"]
    return lines


def order_lines(viol=None, detector=1, control=1, setup=0):
    """One line per row and direction; `viol` maps (row, dir) to a violation count."""
    viol = viol or {}
    lines = [f"S1P_LAT core={c} apb_read_x64=3200 sram_read_x64=700 apb_store_readback_x64=6400" for c in (0, 1)]
    trials = V.P2_TRIALS
    for name in ("MP_SA", "MP_SA_CTL", "MP_SA_SWAP", "MP_AS", "MP_AS_CTL", "MP_AS_DSB", "MP_AS_SWAP",
                 "R", "R_CTL", "R_SWAP", "EV", "EV_CTL"):
        for d in V.DIRS:
            n = viol.get((name, d), control if name.endswith("_CTL") else detector if name.endswith("_SWAP") else 0)
            head = (f"S1P_ORDER row={name} dir={d} trials={trials} setup={setup} viol={n}"
                    f" first_viol_offset={-3 if n else 0} first_viol_trial={7 if n else 0}")
            if name.startswith("R"):
                lines.append(f"{head} fo=20000 fn=9000 un={trials - 29000 - n} uo={n} other=0")
            else:
                lines.append(f"{head} covered=30000 lost=0")
    lines.append(f"S1P_ORDER_END rows=24 offsets=193 reps=256 alive=1")
    return lines


def uart_lines(**order):
    return (["PLAT_INIT ok=1 warm=0 ltssm_off=1", "S1P_START core=0 clk_hz=200000000 ctrl22=0x5"]
            + tick_lines(0) + tick_lines(1) + order_lines(**order)
            + ["S1P_TICK_WARM core=0 result=NOT_RUN reason=restarting_proc0_restarts_the_SCMI_provider_and_the_link",
               "S1P_TICK_WARM_CONTROL core=1 pass=1 pending=1 taken=1", "S1P_TICK_WARM_ARM core=1 control=1",
               "S1P_TICK_WARM core=1 pass=1 csr=0x0 pending=0 before=20 at_entry=20 after=20",
               "S1P_END rows=4 passed=4 pass=1"])


def console(reads=(40, 40, 1500, 20), before=57, after=None, dmesg="[    3.7] arm-scmi arm-scmi.1.auto: SCMI max-rx-timeout: 30ms\n"):
    after = before + sum(reads) + 3 if after is None else after
    status = "RP1_STATUS epoch=2 shm=NotRequested shm_generation=0 pcie=Up scmi=Serving(requests={})\n" \
             "RP1_CORE core=0 state=Running reason=0\nRP1_CORE core=1 state=Running reason=0\n"
    files = {"status-before.txt": status.format(before), "status-after.txt": status.format(after),
             "dmesg.txt": dmesg, "row-255.txt": "S1P_REPLY row=255 pass=1\n"}
    for row, n in zip(V.CLIENT_ROWS, reads):
        files[f"row-{row}.txt"] = f"S1P_SCMI row={row} reads={n} errors=0 max_ms=1.250\nS1P_REPLY row={row} pass=1\n"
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
        self.assertIn("S1P_VERIFY result=PASS p1=PASS p2=PASS scmi=PASS end=1", out)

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
        for row in ("MP_SA", "MP_AS", "R", "EV"):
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
        lines = [line for line in uart_lines() if not line.startswith("S1P_ORDER row=EV_CTL dir=10")]
        out, result = self.run_case(lines=lines)
        self.assertEqual(result, "UNPROVEN")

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
        out, result = self.run_case(previous="S1P_PROC1_TIMEOUT seq=1\npanic\n")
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

    def test_the_boundary_code_is_verify_v7s(self):
        def function(path, name):
            tree = ast.parse(path.read_text())
            return next(ast.dump(node) for node in tree.body
                        if isinstance(node, (ast.FunctionDef, ast.Assign))
                        and (getattr(node, "name", None) == name
                             or any(getattr(t, "id", None) == name for t in getattr(node, "targets", []))))
        v7 = HERE / "i2c-target/verify-v7.py"
        for name in ("booted_uart0", "clean", "jsonl", "ANSI"):
            self.assertEqual(function(HERE / "s1a-premises/verify.py", name), function(v7, name), name)


if __name__ == "__main__":
    unittest.main()
