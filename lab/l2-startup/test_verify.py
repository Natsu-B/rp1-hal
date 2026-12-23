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
H1_IGNORED = ("H1_IGNORED owner=0 request=0x52518003 ignored_delta=1 status_at_ignore=0 terminal=0\n")
H1_ROW = ("H1 owner=0 ignored_delta=1 status_at_ignore=0 terminal=0 enable_calls=1 first_scan=0 ready=1 "
          "ticket=1 seq=1 ack=1 irq_delta=1 irq_us=9001 deadline_us=10000000\n")
H1_CONSOLE = "# l2-startup h1 poll\r\n" + H1_IGNORED + ready() + H1_ROW

H2_UART0 = (PLAT + "H2 call=1 result=Wait(Timeout) status=0\nproc0 tick 1\n"
            "H2 call=2 result=Ok(2) status=1\n")

H5_CONSOLE = (ready()
              + "H5 epoch=3 boot=2 status=1 fresh=Restarted old=Restarted\n"
              "H5_HELD epoch=3 boot=2 status=1 changed=0\n"
              "H5 epoch=4 boot=2 status=1 fresh=Restarted old=Restarted\n"
              "H5_HELD epoch=4 boot=2 status=1 changed=0\n"
              "H5 epoch=4 boot=4 status=1 fresh=TakeoverUnproven old=Restarted\n"
              "H5_HELD epoch=4 boot=4 status=1 changed=0\n"
              "RP1_STATUS epoch=4 shm=Ready shm_generation=2 pcie=Up scmi=Serving(requests=56)\n")

KILLED = ("KILLED_STARTER owner=1 request=0x0 status=0\nKilled\n"
          "JOIN owner=1 result=TakeoverUnproven deadline_us=10000000 elapsed_us=10000214 requests=0x0 "
          "request=0x0 status=0\n")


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
        wake = H1_CONSOLE.replace("owner=0", "owner=1").replace("mode=poll", "mode=wake")
        self.passes("h1", H1_UART0, wake, owner="1")
        self.passes("h1", H1_UART0, H1_CONSOLE.replace("ignored_delta=1", "ignored_delta=3"), owner="0")

    def test_h1_near_misses_fail(self):
        for old, new, reason in [
            ("owner=0", "owner=1", "owner=1, expected 0"),
            ("ignored_delta=1", "ignored_delta=0", "ignored_delta=0"),
            ("status_at_ignore=0", "status_at_ignore=20", "status_at_ignore=20"),
            ("terminal=0", "terminal=1", "terminal=1"),
            ("0x52518003", "0x52510003", "is not the bad one"),
            ("enable_calls=1", "enable_calls=2", "enable_calls=2"),
            ("ready=1", "ready=0", "ready=0"),
            ("mode=poll", "mode=wake", "mode=wake"),
            ("generation=2", "generation=4", "generation=4"),
            ("seq=1", "seq=3", "seq=3"),
            ("ack=1", "ack=0", "ack=0"),
            ("irq_delta=1 irq_us=9001", "irq_delta=0 irq_us=none", "irq_delta=0"),
            ("irq_us=9001", "irq_us=10000000", "irq_us=10000000"),
            (" ack=1", "", "ack=None"),
            (H1_ROW, H1_ROW * 2, "found 2"),
            (H1_ROW, "L2_ERROR ping-client: exit status: 1\n", "L2_ERROR ping-client"),
        ]:
            with self.subTest(new=new):
                self.rejects(reason, "h1", H1_UART0, self.change(H1_CONSOLE, old, new), owner="0")
        for old, new, reason in [
            ("call=1", "call=2", "call=2"),
            ("result=Ok(2) status=1", "result=Wait(Timeout) status=0", "status=0"),
            (PLAT, PLAT * 2, "PLAT_INIT line, found 2"),
        ]:
            with self.subTest(new=new):
                self.rejects(reason, "h1", self.change(H1_UART0, old, new), H1_CONSOLE, owner="0")

    def test_h1_without_the_clients_own_wait_is_undecided(self):
        for old, new in [("first_scan=0", "first_scan=unseen"), ("ticket=1", "ticket=0")]:
            self.rejects(new, "h1", H1_UART0, self.change(H1_CONSOLE, old, new), owner="0", code=2)

    def test_h2(self):
        self.passes("h2", H2_UART0, ready())
        for old, new, reason in [
            ("call=1 result=Wait(Timeout) status=0", "call=1 result=Wait(Timeout) status=20", "status=20"),
            ("Wait(Timeout)", "Rejected(Timeout)", "Rejected(Timeout)"),
            ("result=Ok(2) status=1", "result=Ok(2) status=0", "status=0"),
            ("call=2", "call=3", "H2 calls"),
            ("Ok(2)", "Ok(3)", "Ok(3)"),
            ("Ok(2)", "Ok(4)", "expected 4"),
        ]:
            with self.subTest(new=new):
                self.rejects(reason, "h2", self.change(H2_UART0, old, new), ready())
        self.rejects("PING_READY", "h2", H2_UART0, "Error: timed out\n")

    def test_h2_with_a_client_at_the_wrong_time_is_undecided(self):
        early = PLAT + "H2 call=1 result=Ok(2) status=1\n"
        self.rejects("before the first timeout", "h2", early, ready(), code=2)
        late = self.change(H2_UART0, "H2 call=2 result=Ok(2)",
                           "H2 call=2 result=Wait(Timeout) status=0\nH2 call=3 result=Ok(2)")
        self.rejects("after 2 timeouts", "h2", late, ready(), code=2)
        self.rejects("no client", "h2", PLAT + "H2 call=1 result=Wait(Timeout) status=0\n", "", code=2)

    def test_h5(self):
        self.passes("h5", H5_CONSOLE)
        for old, new, reason in [
            ("fresh=TakeoverUnproven", "fresh=Restarted", "fresh=Restarted"),
            ("fresh=TakeoverUnproven old=Restarted", "fresh=TakeoverUnproven old=TakeoverUnproven", "old=Takeover"),
            ("boot=2 status=1 fresh=Restarted old=Restarted", "boot=2 status=1 fresh=Ok(2) old=Restarted", "fresh=Ok"),
            ("H5_HELD epoch=4 boot=2 status=1 changed=0", "H5_HELD epoch=4 boot=2 status=1 changed=1", "changed=1"),
            ("H5_HELD epoch=3 boot=2 status=1", "H5_HELD epoch=3 boot=2 status=16", "status=16"),
            ("RP1_STATUS epoch=4 shm=Ready", "RP1_STATUS epoch=2 shm=Ready", "epoch=2"),
            ("H5 epoch=4 boot=4", "H5 epoch=4 boot=2", "boot=2"),
            ("H5_HELD epoch=4 boot=4 status=1 changed=0\n", "", "2 H5_HELD"),
        ]:
            with self.subTest(new=new):
                self.rejects(reason, "h5", self.change(H5_CONSOLE, old, new))

    def test_killed(self):
        self.passes("killed", KILLED)
        for old, new, reason in [
            ("elapsed_us=10000214", "elapsed_us=9999999", "1 us before the deadline"),
            ("elapsed_us=10000214", "elapsed_us=11000001", "after the deadline"),
            ("TakeoverUnproven", "Timeout", "result=Timeout"),
            ("requests=0x0", "requests=0x52510003", "requests=0x52510003"),
            ("JOIN owner=1", "JOIN owner=2", "owner=2"),
            ("KILLED_STARTER owner=1 request=0x0 status=0\n", "", "KILLED_STARTER"),
            ("Killed\n", ready(), "started in this boot"),
        ]:
            with self.subTest(new=new):
                self.rejects(reason, "killed", self.change(KILLED, old, new))

    def test_kernel_messages_between_the_lines_do_not_matter(self):
        self.passes("killed", KILLED.replace("Killed\n", "Killed\r\n[   63.123456] nfs: server ok\r\n"))


if __name__ == "__main__":
    unittest.main()
