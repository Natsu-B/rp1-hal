#!/usr/bin/env python3
"""Host tests of the log-end verifier on made-up captures: the image has not run on hardware."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE))
import verify  # noqa: E402

PREFIX = verify.PREFIX
EPOCH = 4


def returned(variant="thread-stop", us=6210, ok=1, entered=1):
    state, reason = verify.ENDS[variant]
    return f"LOG_END_RETURN us={us} ok={ok} entered={entered} p1_state=Some({state}) p1_reason={reason}"


def uart(variant="thread-stop", after=None, stamp=True, epoch=EPOCH):
    lines = ["PLAT_INIT ok=1", f"LOG_END_BOOT variant={variant} epoch={epoch}", "LOG_END_GO"]
    if after is None:
        after = [PREFIX, "P0-DONE", returned(variant)]
    lines += after
    prefix = "[12:00:00.000] " if stamp else ""
    return "".join(f"{prefix}{line}\n" for line in lines)


def status(proc0=("Stopped", 0x600D, 500), proc1=None, variant="thread-stop", epoch=EPOCH,
           header="shm=NotEnabled shm_generation=0 pcie=Up scmi=Serving(requests=56)"):
    state, reason = verify.ENDS[variant]
    proc1 = proc1 or (state, reason, 7)
    rows = [f"RP1_STATUS epoch={epoch} {header}"]
    for core, (s, r, beat) in enumerate((proc0, proc1)):
        rows.append(f"RP1_CORE core={core} state={s} reason={r} line=0 aux=0x0 beat={beat} file=\"\"")
    return "\n".join(rows) + "\n"


def control_uart(variant="thread-stop", stamp=True):
    # The cut line is the last thing on UART0: no line end.
    return uart(variant, after=[], stamp=stamp) + ("[12:00:01.000] " if stamp else "") + PREFIX


RUNNING = [("Running", 0, 1000), ("Running", 0, 2000)]
NO_WITNESS = ("Stopped", verify.NO_WITNESS, 7)
NO_HOLDER = ("Stopped", verify.NO_HOLDER, 500)


def judge(variant="thread-stop", role="fix", text=None, s1=None, s2=None):
    return verify.judge(variant, role, uart(variant) if text is None else text,
                        s1 if s1 is not None else status(variant=variant),
                        s2 if s2 is not None else status(variant=variant))


def control(variant="thread-stop", text=None, s1=None, s2=None):
    return judge(variant, "control", control_uart(variant) if text is None else text,
                 s1 if s1 is not None else status(proc0=RUNNING[0], variant=variant),
                 s2 if s2 is not None else status(proc0=RUNNING[1], variant=variant))


class Fix(unittest.TestCase):
    def test_every_variant_passes_when_the_survivor_returns(self):
        for variant in verify.ENDS:
            for stamp in (True, False):
                result, detail = judge(variant, text=uart(variant, stamp=stamp))
                self.assertEqual(result, "PASS", (variant, detail))

    def test_bytes_of_the_holder_after_the_prefix_fail(self):
        self.assertEqual(judge(text=uart(after=[PREFIX + "x", "P0-DONE", returned()]))[0], "FAIL")

    def test_a_message_joined_to_the_cut_line_fails(self):
        self.assertEqual(judge(text=uart(after=[PREFIX + "P0-DONE", returned()]))[0], "FAIL")

    def test_a_slow_return_an_error_a_wrong_end_or_a_late_line_fails(self):
        for after in ([PREFIX, "P0-DONE", returned(us=100_001)],
                      [PREFIX, "P0-DONE", returned(ok=0)],
                      [PREFIX, "P0-DONE", returned("handler-panic")],
                      [PREFIX, "P0-DONE", returned(), "extra"]):
            self.assertEqual(judge(text=uart(after=after))[0], "FAIL", after)

    def test_a_survivor_that_never_returns_fails(self):
        result, _ = judge(text=control_uart(), s1=status(proc0=RUNNING[0]), s2=status(proc0=RUNNING[1]))
        self.assertEqual(result, "FAIL")

    def test_a_return_without_the_entered_witness_is_invalid(self):
        self.assertEqual(judge(text=uart(after=[PREFIX, "P0-DONE", returned(entered=0)]))[0], "INVALID")


class Control(unittest.TestCase):
    def test_a_waiting_survivor_reproduces(self):
        for variant in verify.ENDS:
            for stamp in (True, False):
                result, detail = control(variant, text=control_uart(variant, stamp))
                self.assertEqual(result, "REPRODUCED", (variant, detail))
        # The capture may end the last line itself.
        self.assertEqual(control(text=control_uart() + "\n")[0], "REPRODUCED")

    def test_a_returning_survivor_does_not_reproduce(self):
        self.assertEqual(judge(role="control")[0], "NOT_REPRODUCED")

    def test_only_the_exact_tail_reproduces(self):
        for text in (control_uart() + "x", control_uart() + "\nlater\n"):
            self.assertEqual(control(text=text)[0], "INVALID", text[-20:])


class Invalid(unittest.TestCase):
    def test_a_live_survivor_that_never_entered_the_wait_is_invalid(self):
        # proc1 stopped with NO_WITNESS inside its message: proc0 runs but was not seen in the call.
        s1, s2 = status(proc0=RUNNING[0], proc1=NO_WITNESS), status(proc0=RUNNING[1], proc1=NO_WITNESS)
        self.assertEqual(control(s1=s1, s2=s2)[0], "INVALID")
        self.assertEqual(judge(s1=s1, s2=s2)[0], "INVALID")

    def test_a_survivor_that_gave_up_before_holding_is_invalid(self):
        # Late HOLDING: proc0 crossed its 1 s timeout just as proc1 took the log, and stopped
        # without logging. Its P0-DONE call never ran, whatever proc1's record shows.
        for proc1 in (NO_WITNESS, None):
            s = status(proc0=NO_HOLDER, proc1=proc1)
            self.assertEqual(control(s1=s, s2=s)[0], "INVALID", proc1)
            self.assertEqual(judge(text=control_uart(), s1=s, s2=s)[0], "INVALID", proc1)

    def test_a_frozen_survivor_is_not_told_from_a_failed_boot(self):
        self.assertEqual(control(s2=status(proc0=RUNNING[0]))[0], "INVALID")
        self.assertEqual(judge(s1=status(proc0=RUNNING[0]), s2=status(proc0=RUNNING[0]))[0], "INVALID")

    def test_missing_witnesses_are_invalid(self):
        for text in ("", uart(after=[]), control_uart().replace("LOG_END_GO\n", ""),
                     control_uart() + "\n" + PREFIX + "\n", control_uart().replace(PREFIX, "LOG_END_NO_HOLDER\n")):
            self.assertEqual(control(text=text)[0], "INVALID", text[-80:])

    def test_the_wrong_end_is_invalid(self):
        self.assertEqual(control(s1=status(proc0=RUNNING[0], proc1=("Running", 0, 3)))[0], "INVALID")
        self.assertEqual(control("handler-panic", text=control_uart("handler-panic"),
                                 s1=status(proc0=RUNNING[0]), s2=status(proc0=RUNNING[1]))[0], "INVALID")

    def test_the_status_must_come_from_the_same_running_boot(self):
        self.assertEqual(control(s2=status(proc0=RUNNING[1], epoch=6))[0], "INVALID")
        self.assertEqual(control(s1=status(proc0=RUNNING[0], epoch=6), s2=status(proc0=RUNNING[1], epoch=6))[0],
                         "INVALID")
        for epoch in (0, 5):
            self.assertEqual(control(text=control_uart().replace(f"epoch={EPOCH}", f"epoch={epoch}"),
                                     s1=status(proc0=RUNNING[0], epoch=epoch),
                                     s2=status(proc0=RUNNING[1], epoch=epoch))[0], "INVALID", epoch)

    def test_malformed_status_is_invalid(self):
        good = status(proc0=RUNNING[0])
        for bad in ("RP1_STATUS epoch=4\n",
                    good.replace("epoch=4 ", ""),
                    good.replace("beat=1000", "beat=1000junk"),
                    good.replace("reason=0 line", "reason=x line"),
                    good + good.splitlines()[1] + "\n",
                    "\n".join(good.splitlines()[:2]) + "\n"):
            self.assertEqual(control(s1=bad)[0], "INVALID", bad)
        for header in ("shm=Bogus shm_generation=0 pcie=Up scmi=NotStarted",
                       "shm=NotEnabled shm_generation=0 pcie=true scmi=NotStarted",
                       "shm=NotEnabled shm_generation=0 pcie=Up scmi=NotStarted junk",
                       "shm=NotEnabled shm_generation=0 pcie=Up scmi=Serving(requests=5)x",
                       "shm=NotEnabled shm_generation=x pcie=Up scmi=NotStarted"):
            self.assertEqual(control(s1=status(proc0=RUNNING[0], header=header))[0], "INVALID", header)
        # Two reads without an epoch are not the same boot.
        bare = good.replace("epoch=4 ", "")
        self.assertEqual(control(s1=bare, s2=bare)[0], "INVALID")


class Header(unittest.TestCase):
    def test_every_printed_form_is_accepted(self):
        for shm in ("NotEnabled", "Ready", "WindowLost", "Error(3)"):
            for pcie in ("NotStarted", "Initializing", "Up", "Lost(monitor2_hi=0x001b)",
                         "DetectorOff(arm_fault)", "DetectorOff(spurious_storm)", "DetectorOff(reason=9)",
                         "Unknown(0x00000105)"):
                for scmi in ("NotStarted", "Serving(requests=56)", "Quarantined", "Unknown(0x00000203)"):
                    header = f"shm={shm} shm_generation=2 pcie={pcie} scmi={scmi}"
                    self.assertEqual(control(s1=status(proc0=RUNNING[0], header=header))[0], "REPRODUCED",
                                     header)


class Command(unittest.TestCase):
    def run_cli(self, role, uart_bytes, s1, s2):
        with tempfile.TemporaryDirectory() as tmp:
            paths = [Path(tmp) / name for name in ("uart0.log", "s1.txt", "s2.txt")]
            paths[0].write_bytes(uart_bytes)
            paths[1].write_text(s1)
            paths[2].write_text(s2)
            out = subprocess.run([sys.executable, str(HERE / "verify.py"), "thread-stop", role,
                                  *map(str, paths)], capture_output=True, text=True, timeout=60)
        return out.returncode, out.stdout

    def control_cli(self, uart_bytes):
        return self.run_cli("control", uart_bytes, status(proc0=RUNNING[0]), status(proc0=RUNNING[1]))

    def test_the_control_tail_is_judged_on_its_bytes(self):
        for stamp in (True, False):
            raw = control_uart(stamp=stamp).encode()
            for tail in (b"", b"\n"):
                code, out = self.control_cli(raw + tail)
                self.assertEqual(code, 0, (stamp, tail, out))
                self.assertIn("result=REPRODUCED", out)
            for tail in (b"\r", b"\r\n", b"\n\n", b"\n[junk]", b"[junk]", b"\n[junk] ", b" ", b"\x00",
                         b"\n\r"):
                code, out = self.control_cli(raw + tail)
                self.assertEqual(code, 1, (stamp, tail, out))
                self.assertIn("result=INVALID", out, (stamp, tail))

    def test_the_boot_starts_at_its_single_marker(self):
        for stamp in (True, False):
            raw = control_uart(stamp=stamp).encode()
            at = raw.index(b"LOG_END_BOOT")
            # The reset's NUL pair, after the previous image's output: accepted.
            reset = raw[:at] + b"\x00\x00" + raw[at:]
            for before in (b"", b"proc0 tick 21\nproc0 tick 22\n"):
                code, out = self.control_cli(before + reset)
                self.assertEqual(code, 0, (stamp, before, out))
                self.assertIn("result=REPRODUCED", out)
            # Printable text on the marker's line, before it: INVALID.
            for lead in (b"x", b"\x00\x00x", b"x\x00\x00", b"\r\x00\x00"):
                code, out = self.control_cli(raw[:at] + lead + raw[at:])
                self.assertEqual((code, "result=INVALID" in out), (1, True), (stamp, lead, out))
            # The marker twice (an earlier boot of the image in the capture, or a repeat): INVALID.
            for twice in (raw + raw, b"LOG_END_BOOT variant=thread-stop epoch=2\n" + raw):
                code, out = self.control_cli(twice)
                self.assertEqual((code, "result=INVALID" in out), (1, True), (stamp, out))
            # A NUL after the marker: INVALID.
            nul = raw.replace(b"LOG_END_GO", b"LOG_END_GO\x00")
            code, out = self.control_cli(nul)
            self.assertEqual((code, "result=INVALID" in out), (1, True), (stamp, out))
        code, out = self.control_cli(b"\x00\x00proc0 tick 1\n")
        self.assertEqual((code, "found 0" in out), (1, True), out)

    def test_a_cr_anywhere_is_not_the_capture_framing(self):
        crlf = uart().replace("\n", "\r\n").encode()
        code, out = self.run_cli("fix", crlf, status(), status())
        self.assertEqual((code, "result=INVALID" in out), (1, True), out)

    def test_exit_status(self):
        with tempfile.TemporaryDirectory() as tmp:
            paths = [Path(tmp) / name for name in ("uart0.log", "s1.txt", "s2.txt")]
            for path, text in zip(paths, (uart(), status(), status())):
                path.write_text(text)
            for role, code in (("fix", 0), ("control", 1)):
                out = subprocess.run([sys.executable, str(HERE / "verify.py"), "thread-stop", role,
                                      *map(str, paths)], capture_output=True, text=True, timeout=60)
                self.assertEqual(out.returncode, code, out.stdout + out.stderr)
                self.assertIn(f"LOG_END_VERDICT variant=thread-stop role={role} result=", out.stdout)


if __name__ == "__main__":
    unittest.main()
