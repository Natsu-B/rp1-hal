#!/usr/bin/env python3
"""Host tests of the l2-startup verifier on made-up text. No image has run on hardware yet."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

VERIFY = Path(__file__).with_name("verify.py")
PLAT = "PLAT_INIT ok=1 clk_sys=200000000\nproc0 ready private=7 bss=0x0\n"


def ready(mode="poll", generation=2):
    return (f"PING_STARTUP elapsed_ns=8123456 result=Ok({generation})\n"
            f"PING_READY mode={mode} generation={generation}\n")


H1_UART0 = PLAT + "H1 call=1 result=Ok(2) status=1\nproc0 tick 31\n"
H1_IGNORED = "H1_IGNORED owner=0 request=0x52518003 ignored_delta=1 status_at_ignore=0 terminal=0\n"
H1_ROW = ("H1 owner=0 ignored_delta=1 status_at_ignore=0 terminal=0 enable_calls=1 posted=0x5251000b ready=1 "
          "ticket=1 seq=1 ack=1 early=0 irq_delta=1 irq_us=9001\n")
H1_CONSOLE = "# l2-startup h1 poll\r\n" + H1_IGNORED + ready() + H1_ROW
H1_WAKE = (H1_CONSOLE.replace("owner=0", "owner=1").replace("mode=poll", "mode=wake")
           .replace("0x52518003", "0x52518007").replace("0x5251000b", "0x5251000f"))

H2_UART0 = (PLAT + "H2 call=1 result=Wait(Timeout) status=0\nproc0 tick 1\n"
            "H2 call=2 result=Ok(2) status=1\n")
H2_GATE = "H2_GATE timeouts=1 request=0x0 status=0\n"
H2_CONSOLE = H2_GATE + ready()

HELD = "status=1 changed_step=0 changed_fresh=0 changed_old=0 doorbell=0\n"
H5_STATUS = "RP1_STATUS epoch=4 shm=Ready shm_generation=2 pcie=Up scmi=Serving(requests=56)\n"
H5_CONSOLE = (ready() + "H5_START generation=2 changed=0\n"
              "H5 epoch=3 boot=2 status=1 fresh=Restarted old=Restarted\n"
              "H5_HELD epoch=3 boot=2 " + HELD +
              "H5 epoch=4 boot=2 status=1 fresh=Restarted old=Restarted\n"
              "H5_HELD epoch=4 boot=2 " + HELD +
              "H5 epoch=4 boot=4 status=1 fresh=TakeoverUnproven old=Restarted\n"
              "H5_HELD epoch=4 boot=4 " + HELD + H5_STATUS)

KILLED = ("KILLED_STARTER owner=1 request=0x0 status=0\nKilled\n"
          "JOIN owner_before=1 result=Ok(2) deadline_us=10000000 elapsed_us=2310 requests=0x5251000b "
          "owners=0x3 samples=900 max_gap_us=61 owner_after=2 request=0x5251000b status=1\n")
# The same row with a client that never posts after a dead starter.
KILLED_CONTROL = ("KILLED_STARTER owner=1 request=0x0 status=0\nKilled\n"
                  "JOIN owner_before=1 result=TakeoverUnproven deadline_us=10000000 elapsed_us=10000214 "
                  "requests=0x0 owners=0x1 samples=4100000 max_gap_us=61 owner_after=1 request=0x0 status=0\n")

POSTED = ("KILLED_STARTER owner=1 request=0x5251000b status=0\nKilled\n"
          "POSTED_QUIET quiet_us=3000410 request=0x5251000b status=0\n"
          "JOIN owner_before=1 result=Ok(2) deadline_us=10000000 elapsed_us=2210 requests=0x5251000b "
          "owners=0x3 samples=900 max_gap_us=61 owner_after=2 request=0x5251000b status=1\n")

ATTACH = (ready("wake") +
          "ATTACH_DEAD side=tx ticket=5 seq=5 ack=3 used=0\nKilled\n"
          "ATTACH side=tx ticket=5 quiet_us=3000040 woken=1 wake_us=190 messages=ok\n"
          "ATTACH_DEAD side=credit ticket=1 seq=1 ack=0 used=8\nKilled\n"
          "ATTACH side=credit ticket=1 quiet_us=3000051 woken=1 wake_us=170 messages=ok\n")


class Rows(unittest.TestCase):
    def verdict(self, row, *texts, owner=None):
        with tempfile.TemporaryDirectory() as tmp:
            paths = []
            for index, text in enumerate(texts):
                paths.append(Path(tmp) / str(index))
                paths[-1].write_text(text)
            args = [row, *([owner] if owner else []), *map(str, paths)]
            run = subprocess.run([sys.executable, VERIFY, *args], capture_output=True, text=True, timeout=60)
        self.assertEqual(run.stdout.count("\n"), 1, run.stdout + run.stderr)
        self.assertIn(f"L2_VERDICT row={row.upper()} result=", run.stdout)
        return run.returncode, run.stdout

    def passes(self, *args, **kw):
        code, out = self.verdict(*args, **kw)
        self.assertEqual(code, 0, out)
        self.assertIn(" result=PASS ", out)

    def rejects(self, reason, *args, code=1, **kw):
        got, out = self.verdict(*args, **kw)
        self.assertEqual(got, code, out)
        self.assertIn({1: " result=FAIL ", 2: " result=UNDECIDED "}[code], out)
        self.assertIn(reason, out)

    def change(self, text, old, new):
        self.assertIn(old, text)
        return text.replace(old, new)

    def test_h1_passes_for_both_owners(self):
        self.passes("h1", H1_UART0, H1_CONSOLE, owner="0")
        self.passes("h1", H1_UART0, H1_WAKE, owner="1")
        self.passes("h1", H1_UART0, H1_CONSOLE.replace("ignored_delta=1", "ignored_delta=3"), owner="0")

    def test_h1_does_not_need_the_ack(self):
        self.passes("h1", H1_UART0, self.change(H1_CONSOLE, " ack=1", " ack=0"), owner="0")

    def test_h1_near_misses_fail(self):
        for old, new, reason in [
            ("owner=0", "owner=1", "owner=1, expected 0"),
            ("ignored_delta=1", "ignored_delta=0", "ignored_delta=0"),
            ("status_at_ignore=0", "status_at_ignore=20", "status_at_ignore=20"),
            ("terminal=0", "terminal=1", "terminal=1"),
            ("0x52518003", "0x5251000b", "request=0x5251000b"),
            ("0x52518003", "0x52518000", "request=0x52518000"),
            ("posted=0x5251000b", "posted=0x52510003", "posted=0x52510003"),
            ("posted=0x5251000b", "posted=0x00000000", "posted=0x00000000"),
            ("enable_calls=1", "enable_calls=2", "enable_calls=2"),
            ("ready=1", "ready=0", "ready=0"),
            ("mode=poll", "mode=wake", "mode=wake"),
            ("result=Ok(2)", "result=Err(NotifyLost)", "Err(NotifyLost)"),
            ("generation=2", "generation=4", "generation=4"),
            ("irq_delta=1 irq_us=9001", "irq_delta=0 irq_us=none", "no interrupt for ticket 1"),
            (" ack=1", "", "a line lacks 'ack'"),
            (H1_ROW, H1_ROW * 2, "H1_IGNORED PING_STARTUP PING_READY H1 H1"),
            (H1_ROW, "L2_ERROR ping-client: exit status: 1\n", "L2_ERROR ping-client"),
        ]:
            with self.subTest(new=new):
                self.rejects(reason, "h1", H1_UART0, self.change(H1_CONSOLE, old, new), owner="0")
        self.rejects("request=0x52518003", "h1", H1_UART0, self.change(H1_WAKE, "0x52518007", "0x52518003"),
                     owner="1")
        for old, new, reason in [
            ("call=1", "call=2", "call=2"),
            ("result=Ok(2) status=1", "result=Wait(Timeout) status=0", "result=Wait(Timeout)"),
            ("Ok(2)", "Ok(4)", "result=Ok(4)"),
            (PLAT, PLAT * 2, "expected one PLAT_INIT"),
        ]:
            with self.subTest(new=new):
                self.rejects(reason, "h1", self.change(H1_UART0, old, new), H1_CONSOLE, owner="0")

    def test_h1_without_an_interrupt_tied_to_the_ticket_is_undecided(self):
        for old, new in [
            ("ticket=1 seq=1", "ticket=0 seq=1"),
            ("seq=1", "seq=0"),
            ("early=0", "early=none"),
            ("early=0", "early=1"),
            ("irq_us=9001", "irq_us=10000000"),
        ]:
            with self.subTest(new=new):
                self.rejects(new, "h1", H1_UART0, self.change(H1_CONSOLE, old, new), owner="0", code=2)
        self.rejects("has waited 101 s", "h1", H1_UART0, "L2_MISSED enable call 1 has waited 101 s\n", owner="0",
                     code=2)

    def test_h2(self):
        self.passes("h2", H2_UART0, H2_CONSOLE)
        for old, new, reason in [
            ("call=1 result=Wait(Timeout) status=0", "call=1 result=Wait(Timeout) status=20", "status=20"),
            ("Wait(Timeout)", "Rejected(Timeout)", "Rejected(Timeout)"),
            ("result=Ok(2) status=1", "result=Ok(2) status=0", "status=0"),
            ("result=Ok(2) status=1", "result=Wait(Timeout) status=0", "result=Wait(Timeout)"),
            ("call=2", "call=3", "call=3"),
            ("Ok(2)", "Ok(4)", "result=Ok(4)"),
            ("H2 call=1 result=Wait(Timeout) status=0\n", "", "expected the lines H2 H2, got H2"),
        ]:
            with self.subTest(new=new):
                self.rejects(reason, "h2", self.change(H2_UART0, old, new), H2_CONSOLE)

    def test_h2_takes_one_start_after_the_timeout(self):
        failed = "PING_STARTUP elapsed_ns=10000000004 result=Err(Timeout)\n"
        self.rejects("PING_STARTUP PING_STARTUP", "h2", H2_UART0, H2_GATE + failed + ready())
        self.rejects("PING_STARTUP H2_GATE", "h2", H2_UART0, failed + H2_CONSOLE)
        self.rejects("expected the lines", "h2", H2_UART0, ready())
        self.rejects("expected the lines", "h2", H2_UART0, ready() + H2_GATE)
        self.rejects("expected the lines", "h2", H2_UART0, "")
        for old, new in [("timeouts=1", "timeouts=0"), ("request=0x0", "request=0x5251000b")]:
            self.rejects(new, "h2", H2_UART0, self.change(H2_CONSOLE, old, new))
        self.rejects("enable call 3", "h2", H2_UART0, "L2_MISSED enable call 3 has waited 4 s\n", code=2)

    def test_h5(self):
        self.passes("h5", H5_CONSOLE)
        for old, new, reason in [
            ("fresh=TakeoverUnproven", "fresh=Restarted", "fresh=Restarted"),
            ("fresh=TakeoverUnproven old=Restarted", "fresh=TakeoverUnproven old=TakeoverUnproven", "old=Takeover"),
            ("boot=2 status=1 fresh=Restarted old=Restarted", "boot=2 status=1 fresh=Ok(2) old=Restarted", "fresh=Ok"),
            ("changed_step=0", "changed_step=1", "changed_step=1"),
            ("changed_fresh=0", "changed_fresh=1", "changed_fresh=1"),
            ("changed_old=0", "changed_old=2", "changed_old=2"),
            ("doorbell=0", "doorbell=1", "doorbell=1"),
            ("H5_HELD epoch=3 boot=2 status=1", "H5_HELD epoch=3 boot=2 status=16", "status=16"),
            ("RP1_STATUS epoch=4 shm=Ready", "RP1_STATUS epoch=2 shm=Ready", "epoch=2"),
            ("shm_generation=2", "shm_generation=4", "shm_generation=4"),
            ("H5_START generation=2 changed=0", "H5_START generation=4 changed=0", "generation=4"),
            ("H5_START generation=2 changed=0", "H5_START generation=2 changed=1", "changed=1"),
            ("H5 epoch=4 boot=4", "H5 epoch=4 boot=2", "boot=2"),
            ("H5_HELD epoch=4 boot=4 " + HELD, "", "expected the lines"),
        ]:
            with self.subTest(new=new):
                self.rejects(reason, "h5", self.change(H5_CONSOLE, old, new))
        self.rejects("still latched", "h5", ready() + "L2_MISSED the doorbell is still latched\n", code=2)

    def test_h5_lines_come_in_order(self):
        body = self.change(H5_CONSOLE, H5_STATUS, "")
        self.rejects("got RP1_STATUS PING_STARTUP", "h5", H5_STATUS + body)

    def test_another_generation_than_two_is_fine(self):
        console = H5_CONSOLE.replace("generation=2", "generation=6").replace("Ok(2)", "Ok(6)")
        self.passes("h5", console)

    def test_killed(self):
        self.passes("killed", KILLED)
        self.rejects("start result TakeoverUnproven", "killed", KILLED_CONTROL)
        for old, new, reason in [
            ("Ok(2)", "Timeout", "start result Timeout"),
            ("Ok(2)", "Ok(3)", "start result Ok(3)"),
            ("deadline_us=10000000", "deadline_us=1000000", "deadline_us=1000000"),
            ("requests=0x5251000b", "requests=0x0", "requests=0x0"),
            ("requests=0x5251000b", "requests=0x0 requests=0x5251000b", "JOIN repeats a field"),
            ("owners=0x3", "owners=0x1", "owners=0x1"),
            ("owner_after=2", "owner_after=1", "owner_after=1"),
            ("owner_before=1", "owner_before=2", "owner_before=2"),
            ("owner=1 request=0x0", "owner=1 request=0x5251000b", "KILLED_STARTER request=0x5251000b"),
            ("status=1", "status=0", "JOIN status=0"),
            ("KILLED_STARTER owner=1 request=0x0 status=0\n", "", "expected the lines"),
            ("Killed\n", ready(), "started in this boot"),
        ]:
            with self.subTest(new=new):
                self.rejects(reason, "killed", self.change(KILLED, old, new))
        late = self.change(KILLED, "elapsed_us=2310", "elapsed_us=1000001")
        self.rejects("Ready after 1000001 us", "killed", late, code=2)

    def test_posted(self):
        self.passes("posted", POSTED)
        # What a client that does not ring for a posted request gives.
        control = self.change(POSTED, "result=Ok(2)", "result=TakeoverUnproven")
        control = self.change(control, "elapsed_us=2210", "elapsed_us=10000214")
        control = self.change(control, "owners=0x3", "owners=0x1")
        control = self.change(control, "owner_after=2", "owner_after=1")
        self.rejects("start result TakeoverUnproven", "posted", self.change(control, "status=1", "status=0"))
        for old, new, reason in [
            ("owner=1 request=0x5251000b", "owner=1 request=0x0", "KILLED_STARTER request=0x0"),
            ("owner=1 request", "owner=2 request", "KILLED_STARTER owner=2"),
            ("quiet_us=3000410", "quiet_us=2999999", "quiet_us=2999999"),
            ("410 request=0x5251000b", "410 request=0x5251000f", "POSTED_QUIET request=0x5251000f"),
            ("requests=0x5251000b", "requests=0x5251000f", "requests=0x5251000f"),
            # A client that rings for the old request without taking the start over.
            ("owners=0x3", "owners=0x1", "owners=0x1"),
            ("owner_after=2", "owner_after=1", "owner_after=1"),
            ("Killed\n", ready(), "started in this boot"),
        ]:
            with self.subTest(new=new):
                self.rejects(reason, "posted", self.change(POSTED, old, new))
        late = self.change(POSTED, "elapsed_us=2210", "elapsed_us=1000001")
        self.rejects("Ready after 1000001 us", "posted", late, code=2)
        woke = POSTED.split("POSTED_QUIET")[0] + "L2_MISSED status 0x1 without a doorbell after 9 us\n"
        self.rejects("without a doorbell", "posted", woke, code=2)

    def test_attach(self):
        self.passes("attach", ATTACH)
        self.assertIn("tx_wake_us=190 credit_wake_us=170", self.verdict("attach", ATTACH)[1])
        for old, new, reason in [
            # What a client that does not test the ticket at open gives.
            ("woken=1 wake_us=190 messages=ok", "woken=0 wake_us=1000100 messages=Timeout", "tx woken=0"),
            ("woken=1 wake_us=170 messages=ok", "woken=0 wake_us=1000100 messages=Timeout", "credit woken=0"),
            ("wake_us=170 messages=ok", "wake_us=170 messages=wrong", "credit messages=wrong"),
            ("ticket=5 seq=5", "ticket=5 seq=3", "tx dead seq=3"),
            ("seq=5 ack=3", "seq=5 ack=5", "ack=5"),
            ("ticket=5 quiet", "ticket=7 quiet", "ticket=7"),
            ("ack=3 used=0", "ack=3 used=1", "tx used=1"),
            ("used=8", "used=0", "credit used=0"),
            ("quiet_us=3000040", "quiet_us=2999999", "quiet_us=2999999"),
            ("mode=wake", "mode=poll", "mode=poll"),
            ("ATTACH_DEAD side=credit", "ATTACH_DEAD side=tx", "side=tx"),
        ]:
            with self.subTest(new=new):
                self.rejects(reason, "attach", self.change(ATTACH, old, new))
        for old, side in (("wake_us=190", "tx"), ("wake_us=170", "credit")):
            self.passes("attach", self.change(ATTACH, old, "wake_us=5000"))
            late = self.change(ATTACH, old, "wake_us=5001")
            self.rejects(f"{side} wake_us=5001", "attach", late, code=2)
        self.rejects("woke on its own", "attach", ready("wake") + "L2_MISSED RP1 woke on its own after 9 us\n",
                     code=2)

    def test_kernel_messages_between_the_lines_do_not_matter(self):
        self.passes("killed", KILLED.replace("Killed\n", "Killed\r\n[   63.123456] nfs: server ok\r\n"))

    def test_the_pass_line_names_weaker_evidence(self):
        self.assertIn("claim=final-words,latched-doorbell", self.verdict("h5", H5_CONSOLE)[1])

    def test_the_control_patch_applies(self):
        # From the root: elsewhere `git apply` leaves out the paths outside its directory.
        subprocess.run(["git", "apply", "--check", "lab/l2-startup/control.patch"], cwd=VERIFY.parents[2], check=True)


if __name__ == "__main__":
    unittest.main()
