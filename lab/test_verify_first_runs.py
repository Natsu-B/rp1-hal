#!/usr/bin/env python3
"""Fixture logs for the servo-skeleton, ping-custom-link and link-wake-fixture verifiers.

The UART0 lines and client outputs are cut from the first hardware run of these images
(HW 2026-12-08, rp1-hal a84e610), with the runner's shell echo lines kept as they came. That run
used scratch clients: their values are written here in the format of `servo-samples` and
`link-wake-probe`. The link-wake rows' stale/late fields and proc1's completion words are new
in that format and were not observed then; the bundle IDs are those of the run's boot sets.
"""
import json
import re
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

LAB = Path(__file__).parent
SERVO = LAB / "servo-skeleton/verify.py"
CUSTOM = LAB / "ping-firmware/ping-custom-link/verify.py"
LINK_WAKE = LAB / "link-wake/verify.py"

# The RealOS image's ticks before the force-boot.
PREVIOUS = "proc0 tick 1448\nproc0 tick 1449\n"
PLAT = ("PLAT_INIT ok=1 warm=0 ltssm_off=1 link_before_scmi=0 perstn_wait_us=3163845 link_wait_us=8047 "
        "monitor2=0x1b0000 clocks_programmed=1 inte=0x2 intf=0x0 intr_at_arm_bit1=0 nvic53=1 vec53_ok=1 "
        "intr_at_arm=0x6d\n")


# Bundle IDs of the 2026-12-08 boot sets.
BASE, SAFETY, CUSTOM_ID, LINK_WAKE_ID = ("996be83c81690920", "fde9cfb26525c5d0", "327ae9f60f001541",
                                         "2352fe2e07aef18c")
BOOT_S, SENT_S = 27.0, 64.8  # force-boot returned; the first ping-client command was sent


def capture(log, before, after, bundle=BASE, uart0_times=None):
    """The runner's capture: UART0 `before` received before force-boot started and `after` once
    it returned, one chunk per line (at `uart0_times` seconds if given); UART10 with the
    loader's bundle line; force-boot and one console command in the events."""
    run = log / "continuous"
    run.mkdir(parents=True)
    ns = lambda seconds: int(seconds * 1e9)
    after_lines = after.splitlines(keepends=True)
    times = uart0_times or [40 + i / 1000 for i in range(len(after_lines))]
    ports = {
        0: [(ns(10), line) for line in before.splitlines(keepends=True)] + list(zip(map(ns, times), after_lines)),
        1: [(ns(5), "[rp1boot     258] bundle ok: rp1.bundle=0000000000000000 (3 elements)\n"),
            (ns(BOOT_S + 15), f"[rp1boot     258] bundle ok: rp1.bundle={bundle} (3 elements, sha256 in 211 ms)\n")],
    }
    stamps = []
    for port, name in ((0, "uart0"), (1, "uart10")):
        offset = 0
        for at, line in ports[port]:
            stamps.append({"port": port, "offset": offset, "bytes": len(line.encode()), "monotonic_ns": at})
            offset += len(line.encode())
        (run / f"{name}.raw").write_bytes("".join(line for _, line in ports[port]).encode())
    (run / "timestamps.jsonl").write_text("".join(json.dumps(s) + "\n" for s in stamps))
    events = [{"utc": "u", "mono": 15, "kind": "esp_command_start", "command": "force-boot"},
              {"utc": "u", "mono": BOOT_S, "kind": "esp_command_end", "command": "force-boot", "rc": 0},
              {"utc": "u", "mono": SENT_S, "kind": "console_sendraw",
               "text": "timeout 25s '/guest/ping-client' --test irq ready; echo ping-client exit=$?"}]
    (run / "events.jsonl").write_text("".join(json.dumps(e) + "\n" for e in events))


def run(verifier, *args):
    result = subprocess.run([sys.executable, str(verifier), *map(str, args)],
                            capture_output=True, text=True, timeout=60)
    return result.returncode, result.stdout + result.stderr


STATUS_BEFORE = "SERVO_STATUS phase=before shm=NotEnabled pcie=Up scmi=Serving(requests=56) proc0=Running proc1=Running\n"
STATUS_AFTER = "SERVO_STATUS phase=after shm=Ready pcie=Up scmi=Serving(requests=56) proc0=Running proc1=Running\n"


def samples(dt_min=996, dt_max=1000, span=998_996, positions="0", duties="0", lost=0, overruns=0, n=1000,
            mismatches=0, first="-"):
    """servo-base (HW 2026-12-08): 1000 samples, steps 996 then 1000 ticks."""
    result = "PASS" if lost == 0 else "FAIL"
    return ("timeout 25s '/guest/servo-samples'; echo samples exit=$?\n" + STATUS_BEFORE
            + "SERVO_READY generation=2\n"
            f"SERVO_SAMPLES n={n} wanted=1000 lost={lost} errors=0 dt_min={dt_min} dt_max={dt_max} span={span} "
            f"positions={positions} positions_distinct={len(positions.split(','))} duties={duties} "
            f"duties_distinct={len(duties.split(','))} overruns_first=0 overruns_last={overruns} "
            f"duty_mismatches={mismatches} first_mismatch={first} result={result}\n"
            + STATUS_AFTER + "samples exit=0\n")


SAFETY_SAMPLES = samples(dt_min=995, span=998_995, positions="-1", duties="1")


class Servo(unittest.TestCase):
    def verdict(self, variant, text, uart0=PLAT, booted=BASE, expected=None):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)
            capture(log, PREVIOUS, uart0, bundle=booted)
            (log / "samples.txt").write_text(text)
            return run(SERVO, variant, log, "--bundle", expected or booted)

    def passes(self, variant, text, **kw):
        code, out = self.verdict(variant, text, **kw)
        self.assertEqual(code, 0, out)
        self.assertIn(f"SERVO_TELEMETRY_VERDICT variant={variant} result=PASS", out)

    def fails(self, variant, text, reason, **kw):
        code, out = self.verdict(variant, text, **kw)
        self.assertEqual(code, 1, out)
        self.assertIn(reason, out)

    def test_first_run_rows(self):
        self.passes("base", samples())
        self.passes("outputs", samples(dt_min=995, span=998_995), booted="77f41b71c6cb2a84")
        self.passes("safety", SAFETY_SAMPLES, booted=SAFETY)

    def test_the_base_capture_is_not_the_safety_image(self):
        self.fails("safety", samples(), "booted bundle ['996be83c81690920'], expected fde9cfb26525c5d0",
                   booted=BASE, expected=SAFETY)

    def test_bundle(self):
        self.fails("base", samples(), "not 16 hex digits", expected="xyz")

    def test_variant_values(self):
        self.fails("base", SAFETY_SAMPLES, "want 0 and 0")
        self.fails("safety", samples(positions="2", duties="2"), "positions [2]", booted=SAFETY)
        # The value sets of (0, 0) and (-1, 1), paired the other way round.
        self.fails("safety", samples(positions="-1,0", duties="0,1", mismatches=1000, first="0/1"),
                   "1000 samples with duty != |position|, first 0/1", booted=SAFETY)

    def test_rate(self):
        self.fails("base", samples(dt_min=900), "bound 1000±50")
        self.fails("base", samples(dt_max=1100), "bound 1000±50")
        self.fails("base", samples(span=1_002_000), "mean step")
        self.fails("base", samples(overruns=1), "overruns 0..1")

    def test_loss_and_count(self):
        self.fails("base", samples(lost=3), "lost=3")
        self.fails("base", samples(n=999), "999 of 1000")

    def test_uart0(self):
        self.fails("base", samples(), "fault marker", uart0=PLAT + "panicked at link open failed\n")
        self.fails("base", samples(), "only the PLAT_INIT", uart0=PLAT + "proc0 tick 1\n")
        self.fails("base", samples(), "only the PLAT_INIT", uart0="PLAT_INIT ok=0\n")

    def test_status(self):
        self.fails("base", samples().replace("proc1=Running\nsamples", "proc1=Panicked\nsamples"), "after: cores")
        self.fails("base", samples().replace("phase=after shm=Ready", "phase=after shm=NotEnabled"), "shared memory")


# ping-custom-link (HW 2026-12-08): the startup lines before the client, tick 21 and
# `received 42` just after the first client command, then one tick a second.
CUSTOM_LINES = [
    (44.0, PLAT), (44.1, "proc0 ready private=7 bss=0x0\n"), (44.1, "proc0 spi0 10000000 Hz id=[0, 0]\n"),
    (44.1, "proc1 ready private=7 bss=0x0\n"), (44.1, "proc1 temp_mc=69998\n"),
    (64.86, "proc0 tick 21\n"), (64.86, "proc0 received 42\n"),
] + [(65.01 + i * 1.0, f"proc0 tick {22 + i}\n") for i in range(13)]
IRQ = "127:          {}          0          0          0  rp1_irq_chip  29 Edge      rp1:irq\n"
CUSTOM_FILES = {
    "ready.txt": "PING_STARTUP elapsed_ns=13445204 result=Ok(2)\nPING_READY mode=irq generation=2\nping-client exit=0\n",
    "rtt.txt": "PING_RTT mode=irq n=5000 failed=0 p50_us=12 p99_us=13 max_us=38\nping-client exit=0\n",
    "linux-ping.txt": "PING_RTT n=10 failed=0 p50_us=13 p99_us=13 max_us=13\nEXAMPLE_END name=rpc result=PASS\n",
    "channel.txt": "CHANNEL_ECHO nonce=0xff3ed0de\nEXAMPLE_END name=channel result=PASS\n",
    "irq-before.txt": "grep -E '[[:space:]]rp1:irq$' /proc/interrupts\n" + IRQ.format(0),
    "irq-end.txt": "grep -E '[[:space:]]rp1:irq$' /proc/interrupts\n" + IRQ.format(1),
    "status-after.txt": ("RP1_STATUS epoch=2 shm=Ready shm_generation=2 pcie=Up scmi=Serving(requests=60)\n"
                         'RP1_CORE core=0 state=Running reason=0 line=0 aux=0x0 beat=0 file=""\n'
                         'RP1_CORE core=1 state=Running reason=0 line=0 aux=0x0 beat=0 file=""\n'
                         "linux-status exit=0\n"),
}


class CustomLink(unittest.TestCase):
    def verdict(self, lines=CUSTOM_LINES, booted=CUSTOM_ID, **changes):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)
            capture(log, PREVIOUS, "".join(line for _, line in lines), bundle=booted,
                    uart0_times=[at for at, _ in lines])
            for name, text in {**CUSTOM_FILES, **changes}.items():
                (log / name).write_text(text)
            return run(CUSTOM, log, "--bundle", CUSTOM_ID)

    def test_first_run_passes(self):
        code, out = self.verdict()
        self.assertEqual(code, 0, out)
        self.assertIn("PING_CUSTOM_LINK_VERDICT result=PASS bundle=327ae9f60f001541 heartbeat_steps=12 "
                      "rtt_p50_us=12 rtt_p99_us=13 rp1_irq=0->1", out)

    def test_the_client_start_is_the_command_that_runs_it(self):
        sys.path.insert(0, str(LAB))
        import labverify
        verifier = labverify.load(CUSTOM, "custom_link_verify")
        send = lambda mono, text: {"kind": "console_sendraw", "mono": mono, "text": text}
        events = [send(1, "cd '/guest' && sha256sum ping-client linux-ping linux-status"),
                  send(2, "grep -E 'ping-client' /proc/self/cmdline"),
                  send(3, "timeout 25s '/guest/ping-client' --test irq ready; echo ping-client exit=$?"),
                  send(4, "/guest/ping-client --test irq rtt")]
        self.assertEqual(verifier.client_start(events), 3)
        self.assertEqual(verifier.client_start([send(5, "ping-client --test irq ready")]), 5)
        with self.assertRaisesRegex(ValueError, "no ping-client command"):
            verifier.client_start(events[:2] + [send(6, "'/guest/ping-client-old' ready")])

    def test_failures(self):
        replaced = lambda old, new: [(at, new if line == old else line) for at, line in CUSTOM_LINES]
        cases = {
            "baseline": {"booted": "aaaaaaaaaaaaaaaa"},
            "terminal IRQ failed": {"lines": CUSTOM_LINES + [(80.0, "terminal IRQ failed\n")]},
            "wrong value": {"lines": replaced("proc1 ready private=7 bss=0x0\n", "proc1 ready private=0 bss=0x0\n")},
            # One tick after `received 42`, the rest lost: the V7 startup check alone accepts it.
            "heartbeat steps after the client opened": {"lines": CUSTOM_LINES[:8]},
            "heartbeat steps": {"lines": [(at if i < 10 else at + 0.5, line) for i, (at, line) in enumerate(CUSTOM_LINES)]},
            "not consecutive": {"lines": [line for line in CUSTOM_LINES if line[1] != "proc0 tick 25\n"]},
            "did not increase": {"irq-end.txt": IRQ.format(0)},
            "rtt.txt": {"rtt.txt": "PING_RTT mode=irq n=5000 failed=1 p50_us=12 p99_us=13 max_us=38\n"},
            "channel.txt": {"channel.txt": "EXAMPLE_END name=channel result=FAIL\n"},
            "status-after.txt": {"status-after.txt": CUSTOM_FILES["status-after.txt"].replace(
                "core=1 state=Running", "core=1 state=Panicked")},
        }
        for reason, change in cases.items():
            with self.subTest(reason):
                code, out = self.verdict(**change)
                self.assertEqual(code, 1, out)
                self.assertIn(reason if reason != "baseline" else "expected 327ae9f60f001541", out)


def row(seq, command, irq=1, kernel=None, stale=0, stale_late=0, late=0, outcome=None, completion=None,
        proc1="Running", reason=0, core=1, proc0="Running", proc0_reason=0):
    word = seq << 8 | command
    return (f"LINK_WAKE_CMD seq={seq} core={core} command={command} word={word:#x} readback={word:#x} "
            f"stale={stale} stale_late={stale_late} irq={irq} late={late} "
            f"kernel={irq + stale if kernel is None else kernel} vector=1 "
            f"completion_seq={seq if completion is None else completion} "
            f"outcome={outcome or (2 if command == 4 else 1)} proc0={proc0} proc0_reason={proc0_reason} "
            f"proc1={proc1} proc1_reason={reason}\n")


TEST_ROW = row(1, 4)
STOP_ROW = row(2, 1, proc1="Stopped", reason=1)


def probe(rows=(TEST_ROW, STOP_ROW), open_irq=0, kernel_after=None):
    """link-wake-fixture: vector 1, proc1's test pulse, then its stop (HW 2026-12-08 for the
    states; the completion words and the stop's interrupt are what the next run must show)."""
    total = open_irq + sum(int(labfields(r)["irq"]) + int(labfields(r)["stale"]) for r in rows)
    after = total if kernel_after is None else kernel_after
    return ("timeout 20s '/guest/link-wake-probe' 1:4 1:1; echo probe exit=$?\n"
            f"LINK_WAKE_OPEN irq={open_irq} late=0 cmd0=0x0 cmd1=0x0 vector=1 completion_seq=0 outcome=0 "
            "proc0=Running proc0_reason=0 proc1=Running proc1_reason=0\n"
            + "".join(rows)
            + f"LINK_WAKE_END irq={total} stale=0 proc_interrupts_before=0 proc_interrupts_after={after}\n"
            "probe exit=0\n")


def labfields(line):
    return dict(re.findall(r"(\w+)=(\S+)", line))


STATUS_END = ("RP1_STATUS epoch=2 shm=NotEnabled shm_generation=0 pcie=Up scmi=Serving(requests=60)\n"
              'RP1_CORE core=0 state=Running reason=0 line=0 aux=0x0 beat=0 file=""\n'
              'RP1_CORE core=1 state=Stopped reason=1 line=0 aux=0x0 beat=0 file=""\n')


class LinkWake(unittest.TestCase):
    def verdict(self, text, uart0="", status=STATUS_END, booted=LINK_WAKE_ID, plan=None):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp)
            capture(log, "proc0 tick 39\nproc0 tick 40\n", uart0, bundle=booted)
            (log / "probe.txt").write_text(text)
            (log / "status-end.txt").write_text(status)
            return run(LINK_WAKE, log, "--bundle", LINK_WAKE_ID, *(["--plan", plan] if plan else []))

    def check(self, out, name):
        return next(line for line in out.splitlines() if line.startswith(f"LINK_WAKE_CHECK name={name} "))

    def only(self, out, name, result):
        """`name` has `result` and every other check passed."""
        for line in out.splitlines():
            if line.startswith("LINK_WAKE_CHECK "):
                want = result if f"name={name} " in line else "PASS"
                self.assertIn(f"result={want}", line, out)

    def test_every_check_passes(self):
        code, out = self.verdict(probe())
        self.assertEqual(code, 0, out)
        self.assertIn("LINK_WAKE_RESULT=PASS", out)
        self.assertEqual(out.count("result=PASS"), 8, out)

    def test_the_first_run_shape_fails_only_the_stop_pulse(self):
        # The stop's row reads nothing and the kernel counts nothing; the firmware says it pulsed.
        code, out = self.verdict(probe(rows=(TEST_ROW, row(2, 1, irq=0, proc1="Stopped", reason=1))))
        self.assertEqual(code, 1, out)
        self.assertIn("LINK_WAKE_RESULT=FAIL", out)
        self.assertIn("0 interrupts read and 0 counted by the kernel", self.check(out, "stop_pulse"))
        self.only(out, "stop_pulse", "FAIL")

    def test_no_terminal_to_pulse_fails(self):
        code, out = self.verdict(probe(rows=(TEST_ROW, row(2, 1, irq=0, outcome=3, proc1="Stopped", reason=1))))
        self.assertIn("firmware outcome 3", self.check(out, "stop_pulse"))
        self.only(out, "stop_pulse", "FAIL")

    def test_reordered_rows_fail(self):
        code, out = self.verdict(probe(rows=(STOP_ROW, TEST_ROW)))
        self.assertEqual(code, 1, out)
        for name in ("transcript", "vector_ready", "test_pulse", "stop_state", "stop_pulse", "irq_accounting"):
            self.assertIn("result=FAIL", self.check(out, name), name)

    def test_a_stale_event_in_the_stop_window_is_inconclusive(self):
        # An earlier interrupt read in the quiet window before the stop, and the stop's own row
        # still reads one.
        code, out = self.verdict(probe(rows=(TEST_ROW, row(2, 1, stale=1, kernel=1, proc1="Stopped", reason=1))))
        self.assertEqual(code, 2, out)
        self.assertIn("LINK_WAKE_RESULT=INCONCLUSIVE", out)
        self.assertIn("stale activity before seq 2", self.check(out, "stop_pulse"))
        self.only(out, "stop_pulse", "INCONCLUSIVE")

    def test_a_count_in_flight_or_no_completion_is_inconclusive(self):
        for stop, reason in ((row(2, 1, late=1, proc1="Stopped", reason=1), "in flight"),
                             (row(2, 1, completion=1, proc1="Stopped", reason=1), "no completion for seq 2")):
            with self.subTest(reason):
                code, out = self.verdict(probe(rows=(TEST_ROW, stop)))
                self.assertEqual(code, 2, out)
                self.assertIn(reason, self.check(out, "stop_pulse"))

    def test_the_aggregate_alone_never_passes_the_stop(self):
        # Two interrupts read in the test pulse's window, none in the stop's: the totals match.
        code, out = self.verdict(probe(rows=(row(1, 4, irq=2), row(2, 1, irq=0, proc1="Stopped", reason=1))))
        self.assertEqual(code, 1, out)
        self.assertIn("result=PASS", self.check(out, "irq_accounting"))
        self.assertIn("result=FAIL", self.check(out, "stop_pulse"))
        self.assertIn("result=FAIL", self.check(out, "test_pulse"))

    def test_a_pending_interrupt_at_open_is_counted_apart(self):
        code, out = self.verdict(probe(open_irq=1))
        self.assertEqual(code, 0, out)

    def test_failures(self):
        cases = {
            "bundle": dict(booted="0123456789abcdef"),
            "uart0_silent": dict(uart0="panicked\n"),
            "vector_ready": dict(text=probe().replace("cmd1=0x0 vector=1", "cmd1=0x0 vector=2")),
            "test_pulse": dict(text=probe(rows=(row(1, 4, irq=0), STOP_ROW))),
            "stop_state": dict(status=STATUS_END.replace("scmi=Serving(requests=60)", "scmi=Quarantined")),
            "irq_accounting": dict(text=probe(kernel_after=1)),
            "transcript": dict(text=probe().replace("readback=0x201", "readback=0x0")),
        }
        for name, change in cases.items():
            with self.subTest(name):
                code, out = self.verdict(**{"text": probe(), **change})
                self.assertEqual(code, 1, out)
                self.assertIn("result=FAIL", self.check(out, name))


# proc0's terminal commands, one cold boot each: (plan, command, state, reason). Proc1 delivers
# the terminal from its scan, so its completion word stays sequence 1's test pulse.
PROC0_PLANS = (("proc0-stop", 1, "Stopped", 1), ("proc0-panic", 2, "Panicked", 0),
               ("proc0-fault", 3, "Fault", 6))


def proc0_row(command, state, reason, **kw):
    return row(2, command, core=0, proc0=state, proc0_reason=reason, completion=1, outcome=2, **kw)


def proc0_status(state, reason):
    return ("RP1_STATUS epoch=2 shm=NotEnabled shm_generation=0 pcie=Up scmi=Serving(requests=60)\n"
            f'RP1_CORE core=0 state={state} reason={reason} line=0 aux=0x0 beat=0 file=""\n'
            'RP1_CORE core=1 state=Running reason=0 line=0 aux=0x0 beat=0 file=""\n')


class LinkWakeProc0(LinkWake):
    """The proc0 plans (not yet run on hardware): verdicts on made-up probe outputs."""

    def plan_verdict(self, plan, command, state, reason, rows=None, status=None, **kw):
        rows = rows or (TEST_ROW, proc0_row(command, state, reason))
        return self.verdict(probe(rows=rows), status=status or proc0_status(state, reason), plan=plan, **kw)

    def test_each_plan_passes(self):
        for plan, command, state, reason in PROC0_PLANS:
            with self.subTest(plan):
                code, out = self.plan_verdict(plan, command, state, reason)
                self.assertEqual(code, 0, out)
                self.assertIn("LINK_WAKE_RESULT=PASS", out)
                self.assertEqual(out.count("result=PASS"), 8, out)
                self.assertIn("name=terminal_state ", out)
                self.assertIn("name=terminal_pulse ", out)

    def test_a_plan_judges_only_its_own_command(self):
        # The proc1-stop capture under a proc0 plan, and a proc0 capture under the default plan.
        code, out = self.verdict(probe(), plan="proc0-stop")
        self.assertEqual(code, 1, out)
        self.assertIn("result=FAIL", self.check(out, "transcript"))
        code, out = self.verdict(probe(rows=(TEST_ROW, proc0_row(1, "Stopped", 1))),
                                 status=proc0_status("Stopped", 1))
        self.assertEqual(code, 1, out)
        self.assertIn("result=FAIL", self.check(out, "transcript"))
        # Another plan's terminal state.
        code, out = self.plan_verdict("proc0-fault", 3, "Panicked", 0)
        self.assertIn("want Fault reason 6", self.check(out, "terminal_state"))
        code, out = self.plan_verdict("proc0-fault", 3, "Fault", 3)
        self.assertIn("want Fault reason 6", self.check(out, "terminal_state"))

    def test_the_terminal_pulse_needs_its_own_row(self):
        plan, command, state, reason = PROC0_PLANS[1]
        cases = {
            "0 interrupts read and 0 counted": dict(irq=0),
            "2 interrupts read and 2 counted": dict(irq=2),
            "1 interrupts read and 0 counted": dict(kernel=0),
        }
        for why, change in cases.items():
            with self.subTest(why):
                code, out = self.plan_verdict(plan, command, state, reason,
                                              rows=(TEST_ROW, proc0_row(command, state, reason, **change)))
                self.assertEqual(code, 1, out)
                self.assertIn(why, self.check(out, "terminal_pulse"))
        # Proc1 ran a command it was not sent: its completion word moved.
        moved = row(2, command, core=0, proc0=state, proc0_reason=reason, completion=2, outcome=1)
        code, out = self.plan_verdict(plan, command, state, reason, rows=(TEST_ROW, moved))
        self.assertIn("want sequence 1's test pulse", self.check(out, "terminal_pulse"))
        for change, why in ((dict(stale=1, kernel=1), "stale activity before seq 2"),
                            (dict(late=1), "in flight")):
            code, out = self.plan_verdict(plan, command, state, reason,
                                          rows=(TEST_ROW, proc0_row(command, state, reason, **change)))
            self.assertEqual(code, 2, out)
            self.assertIn(why, self.check(out, "terminal_pulse"))

    def test_the_end_status(self):
        plan, command, state, reason = PROC0_PLANS[0]
        for status in (proc0_status("Stopped", 1).replace("scmi=Serving(requests=60)", "scmi=Quarantined"),
                       proc0_status("Running", 0),
                       proc0_status("Stopped", 1).replace("core=1 state=Running", "core=1 state=Panicked")):
            code, out = self.plan_verdict(plan, command, state, reason, status=status)
            self.assertEqual(code, 1, out)
            self.assertIn("result=FAIL", self.check(out, "terminal_state"))
        # proc1 must keep running in the row itself.
        code, out = self.plan_verdict(plan, command, state, reason,
                                      rows=(TEST_ROW, proc0_row(command, state, reason, proc1="Stopped")))
        self.assertIn("proc1 Stopped", self.check(out, "terminal_state"))


if __name__ == "__main__":
    unittest.main()
