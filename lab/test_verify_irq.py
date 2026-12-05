#!/usr/bin/env python3
"""Host tests for verify-irq.py: `python3 lab/test_verify_irq.py`."""
import importlib.util
import pathlib
import unittest

spec = importlib.util.spec_from_file_location(
    "verify_irq", pathlib.Path(__file__).with_name("verify-irq.py"))
v = importlib.util.module_from_spec(spec)
spec.loader.exec_module(v)

NONCE = "1a2b3c4d"
OTHER = "0badf00d"


def uart0(nonce=NONCE):
    """The UART0 lines of one passing boot (values invented; the shape is the firmware's)."""
    lines = [
        "PLAT_INIT ok=1 warm=0 ltssm_off=1 link_before_scmi=0 perstn_wait_us=1766406 link_wait_us=8204 "
        "monitor2=0x1b0000 clocks_programmed=1 sys_hz=200000000 uart_hz=50000000",
        "IRQ_PROOF_BEGIN sweep=0",
        "p1 spi0 init true",
        "IRQ_P1_TIMER1 n=1000 ipsr=43 us=1000004 late_max_us=3 resync=0 pre_pending=0 post_pending=0",
        "IRQ_INTF_ONLY core=0 pin=22 pre_pending=0 ints=1 nvic=1 post_pending=0 need_inte=0",
        "IRQ_CS iters=412345 isr_n=1000 torn=0 control_torn=57 max_masked_us=2",
        "IRQ_P0_GPIO22 n=100 ipsr=16 pre_pending=0 post_pending=0",
        "IRQ_P0_DBELL pin=26 n=1 ipsr=16 pre_pending=0 post_pending=0",
    ]
    for i in range(v.LOG_MAIN_LINES):
        lines.append(f"IRQ_LOG_MAIN i={i}")
        if i == 7:
            lines.append("IRQ_LOG_ISR k=31")
    lines += [
        "IRQ_LOG main_lines=20 isr_tries=75 isr_dropped=74 isr_logged=1 drop_max_us=4",
        "IRQ_DEFAULT irq=28 count=1 masked=1 pre_count=0 pre_pending=0",
        "IRQ_P1_DBELL pin=27 n=1 ipsr=16 pre_pending=0 post_pending=0",
        "IRQ_WRAP spi0 pre_pending=0 off_stat=1 off_pending=0 on_n=1 ipsr=35 post_pending=0",
        "IRQ_P1_GPIO27 ipsr=16 entries=997",
        "IRQ_P1_PING ipsr=0 seen=1000",
        "IRQ_XCORE p0_seen_27=0 p1_seen_26=0",
        "IRQ_UNHANDLED p0=0 p1=1",
        "IRQ_STACK p0_free=1320 p1_free=1104 p0_size=2048 p1_size=2048",
        "IRQ_MASKED p0_max_us=3 p1_max_us=2",
        "IRQ_PROOF_PASS",
        "p0 shm enable Ok(())",
    ]
    lines += [f"p1 shm cmd={c} count=1000000 errors=0 us=2000000 stack_free=880"
              for c in (1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13)]
    # The firmware ends every marker line with the nonce, except a handler's log line.
    return "".join(
        (f"{l} nonce={nonce}" if l.startswith("IRQ_") and "LOG_ISR" not in l else l) + "\r\n"
        for l in lines)


def local_uart0(nonce="1234abcd"):
    return "".join(f"{line} nonce={nonce}\n" for line in [
        "IRQ_LOCAL_I2C_BEGIN",
        "IRQ_WRAP i2c1 pre_pending=0 off_stat=1 off_pending=0 on_n=1 ipsr=24 post_pending=0",
        "IRQ_LOCAL_I2C_PASS",
    ])


def local_uart10(nonce="1234abcd"):
    return (
        "RPi: BOOTSYS\nusb_pd_init status 3\nmax-current 3000\n"
        f"IRQ_CHECK_PROFILE=local-i2c\nIRQ_NONCE=0x{nonce}\n"
        "I2C1_DT=/example/i2c@74000 status=disabled\n"
        "IRQ_CHECK_RESULT=PASS\nIRQ_CHECK_END\n"
    )


# check-irq.sh's notification steps as shm-linux prints them (values invented).
NOTIFY = """\
DOWNIRQ ring=down1 n=1000000 missing=0 corrupt=0 stalls=0 max=16 burst=1 entries=412001 raises=0 stale=0 errors=0 seconds=4.100000 msgs_per_s=243902
DOWNIRQ_PASS
DOWNIRQ_RC=0
DOWNIRQ ring=down1 n=100000 missing=0 corrupt=0 stalls=0 max=1 burst=128 entries=100020 raises=99000 stale=0 errors=0 seconds=2.000000 msgs_per_s=50000
DOWNIRQ_MORE n=100000 max=1 burst=128 raises=99000 missing=0 corrupt=0 stalls=0
DOWNIRQ_MORE_PASS
DOWNIRQ_MORE_RC=0
DOWNIRQ_KILLS=50
DOWNIRQ ring=down1 n=10000 missing=0 corrupt=0 stalls=0 max=16 burst=1 entries=9000 raises=0 stale=3000 errors=0 seconds=0.050000 msgs_per_s=200000
DOWNIRQ_PASS
DOWNIRQ_KILL_RC=0
DOWNIRQ_KILL_PASS
DOWNIRQ_UNRUNG ring=down1 sent=8 pending=8
DOWNIRQ_UNRUNG_PASS
DOWNIRQ_UNRUNG_RC=0
DOWNIRQ_REOPEN ring=down1 n=8 received=8 corrupt=0 stale=0 errors=0 seconds=0.000120
DOWNIRQ_REOPEN_PASS
DOWNIRQ_REOPEN_RC=0
CONTROL_J1 n=20000 stalls=0 late=2 received=20000 corrupt=0 seconds=3.000 (record only)
CONTROL_J2 n=20000 stalls=1 late=0 received=20000 corrupt=0 seconds=4.000 (record only)
CONTROLS_RC=0
"""

PROC0_NOTIFY = """\
DOWN0IRQ ring=down0 n=10000 missing=0 corrupt=0 stalls=0 max=16 burst=1 entries=9000 raises=0 stale=0 errors=0 seconds=0.100000 msgs_per_s=100000
DOWN0IRQ_PASS
DOWN0IRQ_RC=0
RP1_STATUS epoch=2 shm=Ready shm_generation=2 pcie=Up scmi=Serving(requests=120)
RINGIRQ0 name=burst-irq n=100000 missing=0 corrupt=0 stale=0 batch=32 gap_us=0 seconds=0.500000 sleeps=3 woken=3 late=0 check=ok
RINGIRQ0 name=paced-irq n=100000 missing=0 corrupt=0 stale=0 batch=32 gap_us=100 seconds=0.400000 sleeps=3000 woken=2990 late=10 check=ok
RINGIRQ0_PASS count=100000
RINGIRQ0_RC=0
RP1_STATUS epoch=2 shm=Ready shm_generation=2 pcie=Up scmi=Serving(requests=131)
RP1_CORE core=0 state=Running reason=0 line=0 aux=0x0 beat=10 file=None
RP1_CORE core=1 state=Running reason=0 line=0 aux=0x0 beat=10 file=None
RP1_HEALTH Ok
LINUX_STATUS_RC=0
MIXIRQ events=100000 ticks=2000 ticks_sent=2000 ticks_full=0 tick_errors=0 tick_late_max_us=12 missing=0 corrupt=0 waits=2100 late=3 late_pct=0.14 seconds=1.100
MIXIRQ_PASS
MIXIRQ_RC=0
IRQ_LISTENER_BUSY
IRQ_LISTENER_READY generation=2
IRQ_LISTENER_PASS generation=2
IRQ_LISTENER_RC=0
"""


def proc0_uart0(nonce=OTHER):
    return "".join(f"{line} nonce={nonce}\r\n" for line in [
        "IRQ_PROC0_BEGIN",
        "IRQ_P0_TIMER0 n=1000 ipsr=42 us=1000006 late_max_us=5 resync=0 pre_pending=0 post_pending=0",
        "IRQ_P0_DBELL pin=26 n=1 ipsr=16 pre_pending=0 post_pending=0",
        "IRQ_PROC0_XCORE p0_wrong=0 p1_wrong=0",
        "IRQ_PROC0_UNHANDLED p0=0 p1=0",
        "IRQ_PROC0_STACK p0_free=1320 p1_free=1104",
        "IRQ_PROC0_MASKED p0_max_us=40 p1_max_us=2",
        "IRQ_PROC0_PASS",
    ])


def proc0_uart10(nonce=OTHER):
    banner = uart10(nonce).split("IRQ_CHECK_BEGIN", 1)[0]
    return banner + f"""\
IRQ_CHECK_BEGIN
IRQ_CHECK_PROFILE=proc0
IRQ_NONCE=0x{nonce.upper()}
SHM_READY generation=2
SHM_READY_RC=0
{PROC0_NOTIFY}IRQ_CHECK_RESULT=PASS
IRQ_CHECK_END
"""


def proc0_failures(u0, u10, regression=True):
    f0, _, nonce = v.verify_uart0(u0, regression=regression, profile="proc0")
    if nonce is None:
        return f0
    steps = v.UART10_PROC0_PROOF + (v.UART10_PROC0_REGRESSION if regression else [])
    return f0 + v.verify_uart10(u10, nonce, steps)[0]


def uart10(nonce=NONCE):
    return f"""
  1.00 RPi: BOOTSYS release VERSION:9cd61c53 DATE: 2026/04/14 TIME: 22:20:24
  4.13 RPi: BOOTLOADER release VERSION:9cd61c53 DATE: 2026/04/14 TIME: 22:20:24
  4.15 usb_pd_init status 3
 16.42 usb_max_current_enable default 0 max-current 3000
[    0.000000] Linux version 6.12.75-v8-16k
IRQ_CHECK_BEGIN
IRQ_CHECK_PROFILE=proc1
IRQ_NONCE=0x{nonce.upper()}
WINDOW_PASS bytes=3145728 all_words errors=0
SHM_READY generation=1
SHM_PROBE_RC=0
PING_RTT n=1000 failed=0 p50_us=1000 p99_us=1100 max_us=1200
PING_BEFORE_RC=0
SHM_PASS
SHM_RC=0
PING_RTT n=1000 failed=0 p50_us=1001 p99_us=1101 max_us=1201
PING_AFTER_RC=0
{NOTIFY}IRQ_CHECK_RESULT=PASS
IRQ_CHECK_END
"""


def failures(u0, u10=None, nonce=None, regression=True):
    f0, _, found = v.verify_uart0(u0, nonce, regression)
    if found is None:
        return f0
    steps = v.UART10_PROOF + (v.UART10_REGRESSION if regression else [])
    return f0 + v.verify_uart10(uart10() if u10 is None else u10, found, steps)[0]


def changed(old, new, text=None):
    text = uart0() if text is None else text
    assert old in text, old
    return text.replace(old, new)


class VerifyIrq(unittest.TestCase):
    def assertFails(self, found, *needles):
        self.assertTrue(found, "expected a failure")
        for needle in needles:
            self.assertTrue(any(needle in f for f in found), f"{needle!r} not in {found}")

    def test_passing_boot(self):
        self.assertEqual(failures(uart0()), [])
        self.assertEqual(proc0_failures(proc0_uart0(), proc0_uart10()), [])
        # A capture with a timestamp before every line.
        stamped = "".join(f"2026-11-14T10:00:00+0900 {l}\n" for l in uart0().splitlines())
        self.assertEqual(failures(stamped), [])
        _, info, _ = v.verify_uart0(uart0())
        # proc0's GPIO22 only: proc1's item is its doorbell self-test now.
        self.assertEqual(sum("IRQ_INTF_ONLY" in i for i in info), 1)

    def test_missing_marker(self):
        without = "".join(l for l in uart0().splitlines(True) if "IRQ_WRAP spi0" not in l)
        self.assertFails(failures(without), "IRQ_WRAP spi0: missing")
        without = "".join(l for l in uart0().splitlines(True) if "IRQ_PROOF_PASS" not in l)
        self.assertFails(failures(without), "IRQ_PROOF_PASS: missing")
        self.assertFails(failures("p0 ready\n"), "no IRQ_PROOF_BEGIN")

    def test_wrong_values(self):
        for old, new, needle in [
            ("ipsr=43", "ipsr=42", "IRQ_P1_TIMER1: ipsr=42"),
            ("us=1000004", "us=1200000", "IRQ_P1_TIMER1: us=1200000"),
            ("IRQ_P0_GPIO22 n=100 ipsr=16 pre_pending=0", "IRQ_P0_GPIO22 n=100 ipsr=16 pre_pending=1",
             "IRQ_P0_GPIO22: pre_pending=1"),
            ("IRQ_P1_GPIO27 ipsr=16", "IRQ_P1_GPIO27 ipsr=0", "IRQ_P1_GPIO27: ipsr=0"),
            ("IRQ_P1_PING ipsr=0 seen=1000", "IRQ_P1_PING ipsr=16 seen=1000", "IRQ_P1_PING: ipsr=16"),
            ("IRQ_P1_PING ipsr=0 seen=1000", "IRQ_P1_PING ipsr=0 seen=999", "IRQ_P1_PING: seen=999"),
            ("off_stat=1 off_pending=0 on_n=1 ipsr=35", "off_stat=0 off_pending=0 on_n=1 ipsr=35",
             "IRQ_WRAP spi0: off_stat=0"),
            ("torn=0", "torn=1", "IRQ_CS: torn=1"),
            ("control_torn=57", "control_torn=0", "IRQ_CS: control_torn=0"),
            ("max_masked_us=2", "max_masked_us=101", "IRQ_CS: max_masked_us=101"),
            ("count=1 masked=1", "count=2 masked=0", "IRQ_DEFAULT: count=2"),
            ("p1_seen_26=0", "p1_seen_26=3", "IRQ_XCORE: p1_seen_26=3"),
            ("IRQ_UNHANDLED p0=0", "IRQ_UNHANDLED p0=1", "IRQ_UNHANDLED: p0=1"),
            ("p1_free=1104", "p1_free=508", "IRQ_STACK: p1_free=508"),
            ("p0_max_us=3", "p0_max_us=250", "IRQ_MASKED: p0_max_us=250"),
            ("isr_dropped=74 isr_logged=1", "isr_dropped=0 isr_logged=75", "IRQ_LOG: isr_dropped=0"),
            ("stack_free=880", "stack_free=96", "stack after a shm command"),
            ("iters=412345", "iters=", "IRQ_CS: iters="),
        ]:
            with self.subTest(new=new):
                self.assertFails(failures(changed(old, new)), needle)

    def test_local_i2c_wrapper_and_boot_binding(self):
        local = local_uart0(OTHER)
        console = local_uart10(OTHER)
        self.assertEqual(v.verify_uart0(local, profile="local-i2c")[0], [])
        self.assertEqual(v.verify_uart10(console, OTHER, v.UART10_LOCAL_I2C)[0], [])
        closed = local.replace("off_pending=0", "off_pending=1")
        self.assertFails(v.verify_uart0(closed, profile="local-i2c")[0], "IRQ_WRAP i2c1: off_pending=1")
        self.assertFails(v.verify_uart10(console, NONCE, v.UART10_LOCAL_I2C)[0], "IRQ_NONCE")
        enabled = console.replace("status=disabled", "status=okay")
        self.assertFails(v.verify_uart10(enabled, OTHER, v.UART10_LOCAL_I2C)[0], "I2C1 disabled")

    def test_proc0_timer_bound_and_boot_binding(self):
        low = proc0_uart0().replace("IRQ_P0_TIMER0 n=1000", "IRQ_P0_TIMER0 n=999")
        self.assertFails(proc0_failures(low, proc0_uart10()), "IRQ_P0_TIMER0: n=999")
        bad_stack = proc0_uart0().replace("p0_free=1320", "p0_free=511")
        self.assertFails(proc0_failures(bad_stack, proc0_uart10()), "IRQ_PROC0_STACK: p0_free=511")
        for old, new, needle in [
            ("p0_wrong=0", "p0_wrong=1", "IRQ_PROC0_XCORE: p0_wrong=1"),
            ("p1_wrong=0", "p1_wrong=2", "IRQ_PROC0_XCORE: p1_wrong=2"),
            ("IRQ_PROC0_UNHANDLED p0=0", "IRQ_PROC0_UNHANDLED p0=1", "IRQ_PROC0_UNHANDLED: p0=1"),
            ("p1=0 nonce", "p1=1 nonce", "IRQ_PROC0_UNHANDLED: p1=1"),
            ("p0_max_us=40", "p0_max_us=101", "IRQ_PROC0_MASKED: p0_max_us=101"),
            ("p1_max_us=2", "p1_max_us=150", "IRQ_PROC0_MASKED: p1_max_us=150"),
        ]:
            with self.subTest(new=new):
                self.assertFails(proc0_failures(changed(old, new, proc0_uart0()), proc0_uart10()), needle)
        for marker in ("IRQ_PROC0_XCORE", "IRQ_PROC0_UNHANDLED", "IRQ_PROC0_MASKED"):
            with self.subTest(missing=marker):
                without = "".join(l for l in proc0_uart0().splitlines(True) if marker not in l)
                self.assertFails(proc0_failures(without, proc0_uart10()), f"{marker}: missing")
        self.assertFails(proc0_failures(proc0_uart0(), proc0_uart10(NONCE)), "IRQ_NONCE")

    def test_log_lines(self):
        self.assertFails(failures(changed(f"IRQ_LOG_MAIN i=5 nonce={NONCE}\r\n", "")), "IRQ_LOG_MAIN")
        self.assertFails(failures(changed("IRQ_LOG_ISR k=31\r\n", "")), "IRQ_LOG_ISR: 0 lines")

    def test_lines_of_another_boot(self):
        # A marker of another boot inside this boot's range, even with passing values.
        stray = f"IRQ_CS iters=100000 isr_n=1000 torn=0 control_torn=9 max_masked_us=1 nonce={OTHER}\r\n"
        self.assertFails(failures(changed("IRQ_DEFAULT", stray + "IRQ_DEFAULT")), "another boot")
        # It cannot stand in for this boot's own line either.
        mixed = changed(f"max_masked_us=2 nonce={NONCE}", f"max_masked_us=2 nonce={OTHER}")
        self.assertFails(failures(mixed), "another boot", "IRQ_CS: missing")

    def test_several_boots_in_one_capture(self):
        both = uart0(OTHER) + uart0()
        consoles = uart10(OTHER) + uart10()
        self.assertEqual(failures(both, consoles), [])
        self.assertEqual(failures(both, consoles, nonce=OTHER), [])
        # The earlier boot failed; the default (last) boot does not hide it when asked for.
        bad = changed("torn=0", "torn=4", uart0(OTHER)) + uart0()
        self.assertEqual(failures(bad, consoles), [])
        self.assertFails(failures(bad, consoles, nonce=OTHER), "IRQ_CS: torn=4")
        self.assertFails(failures(both, consoles, nonce="ffffffff"), "0 boots with nonce")
        # The Linux console of a different boot does not count for this one.
        self.assertFails(failures(uart0(), uart10(OTHER)), "0 boots with IRQ_NONCE")
        # Same nonce twice (a capture pasted together): refuse to choose.
        self.assertFails(failures(uart0() + uart0(), nonce=NONCE), "2 boots with nonce")

    def test_fail_marker_and_order(self):
        after = uart0() + f"IRQ_PROOF_FAIL p1_gpio27 nonce={NONCE}\r\n"
        self.assertFails(failures(after), "failure marker")
        late = uart0() + f"IRQ_MASKED p0_max_us=3 p1_max_us=2 nonce={NONCE}\r\n"
        self.assertFails(failures(late), "more than once", "after IRQ_PROOF_PASS")
        summary = changed("IRQ_PROOF_PASS", "IRQ_PROOF_FAIL summary p0_fails=0 p1_fails=1")
        self.assertFails(failures(summary), "failure marker", "IRQ_PROOF_PASS: missing")
        self.assertFails(failures(changed("IRQ_XCORE", "IRQ_XCORES")), "unknown marker", "IRQ_XCORE: missing")

    def test_power_banner(self):
        self.assertFails(failures(uart0(), uart10().replace("usb_pd_init status 3", "usb_pd_init status 1")),
                         "USB-PD negotiated")
        self.assertFails(failures(uart0(), uart10().replace("max-current 3000", "max-current 900")),
                         "3 A supply")
        # A capture that starts after the banner cannot show the supply.
        headless = uart10()[uart10().index("[    0.000000]"):]
        self.assertFails(failures(uart0(), headless), "0 boots with IRQ_NONCE")

    def test_linux_side(self):
        self.assertFails(failures(uart0(), uart10().replace("PING_BEFORE_RC=0", "PING_BEFORE_RC=137")),
                         "ping before exit")
        self.assertFails(failures(uart0(), uart10().replace("failed=0", "failed=1", 1)), "ping before exit")
        self.assertFails(failures(uart0(), uart10() + "IRQ_CHECK_END\n"), "multiple IRQ_CHECK_END")
        no_shm = uart10().replace("SHM_PASS\n", "").replace("SHM_RC=0", "SHM_RC=1").replace(
            "IRQ_CHECK_RESULT=PASS", "CHECK_FAIL shm\nIRQ_CHECK_RESULT=FAIL shm")
        self.assertFails(failures(uart0(), no_shm), "SHM_PASS", "failure marker")
        # --proof-only drops the regression lines, not the failure markers.
        self.assertFails(failures(uart0(), no_shm, regression=False), "failure marker")
        proof_only = uart10().replace("SHM_PASS\nSHM_RC=0\n", "")
        self.assertFails(failures(uart0(), proof_only), "SHM_PASS")
        self.assertEqual(failures(uart0(), proof_only, regression=False), [])
        self.assertFails(failures(uart0(), uart10() + "Kernel panic - not syncing\n"), "Kernel panic")
        self.assertFails(failures(changed("IRQ_PROOF_BEGIN sweep=0", "IRQ_PROOF_BEGIN sweep=1")), "sweep=1")
        # The stack figure after each shm command is part of the regression.
        short = uart0().replace("p1 shm cmd=13 ", "p1 shm command 13 ")
        self.assertFails(failures(short), "11 lines, not 12")
        self.assertEqual(failures(short, proof_only, regression=False), [])

    def test_doorbell_self_tests(self):
        for old, new, needle in [
            ("IRQ_P1_DBELL pin=27 n=1", "IRQ_P1_DBELL pin=27 n=2", "IRQ_P1_DBELL: n=2"),
            ("IRQ_P0_DBELL pin=26 n=1 ipsr=16 pre_pending=0 post_pending=0",
             "IRQ_P0_DBELL pin=26 n=1 ipsr=16 pre_pending=0 post_pending=1",
             "IRQ_P0_DBELL: post_pending=1"),
            ("IRQ_P0_DBELL pin=26", "IRQ_P0_DBELL pin=23", "IRQ_P0_DBELL: pin=23"),
        ]:
            with self.subTest(new=new):
                self.assertFails(failures(changed(old, new)), needle)
        without = "".join(l for l in uart0().splitlines(True) if "IRQ_P1_DBELL" not in l)
        self.assertFails(failures(without), "IRQ_P1_DBELL: missing")

    def test_notification_proofs(self):
        def console(old, new):
            assert old in uart10(), old
            return uart10().replace(old, new, 1)
        # A stall fails the boot even with every pass line present (here before the pass line).
        stall = console("DOWNIRQ_PASS", "DOWNIRQ_STALL ring=down1 at=512 pending=3\nDOWNIRQ_PASS")
        self.assertFails(failures(uart0(), stall), "DOWNIRQ_STALL")
        # Without the opening notify the reader sleeps on the unrung messages.
        reopen = console("DOWNIRQ_REOPEN_PASS", "DOWNIRQ_REOPEN_STALL ring=down1 pending=8\nDOWNIRQ_REOPEN_PASS")
        self.assertFails(failures(uart0(), reopen), "DOWNIRQ_REOPEN_STALL")
        unrung = console("DOWNIRQ_UNRUNG_PASS", "DOWNIRQ_UNRUNG_FAIL\nDOWNIRQ_UNRUNG_PASS")
        self.assertFails(failures(uart0(), unrung), "DOWNIRQ_UNRUNG_FAIL")
        for old, new, needle in [
            ("DOWNIRQ ring=down1 n=1000000 missing=0 corrupt=0 stalls=0",
             "DOWNIRQ ring=down1 n=1000000 missing=1 corrupt=0 stalls=0", "(b) DOWNIRQ"),
            ("raises=99000 missing", "raises=0 missing", "(h) DOWNIRQ_MORE"),
            # A reduced budget-exhaustion workload.
            ("DOWNIRQ_MORE n=100000", "DOWNIRQ_MORE n=1", "(h) DOWNIRQ_MORE"),
            ("DOWNIRQ_MORE n=100000 max=1", "DOWNIRQ_MORE n=100000 max=16", "(h) DOWNIRQ_MORE"),
            ("max=1 burst=128 raises", "max=1 burst=2 raises", "(h) DOWNIRQ_MORE"),
            ("DOWNIRQ_KILLS=50", "DOWNIRQ_KILLS=12", "(i) 50 killed writers"),
            ("DOWNIRQ_KILL_PASS\n", "", "(i) DOWNIRQ_KILL_PASS"),
            # The reader took them before the reopen: the step proves nothing.
            ("sent=8 pending=8", "sent=8 pending=0", "(i) unrung messages left"),
            ("n=8 received=8", "n=8 received=0", "(i) reopen drained them"),
            ("DOWNIRQ_REOPEN_PASS\n", "", "(i) DOWNIRQ_REOPEN_PASS"),
        ]:
            with self.subTest(new=new):
                self.assertFails(failures(uart0(), console(old, new)), needle)
        # The final DOWNIRQ_PASS of (i) cannot stand in for the one of (b).
        no_b = console("DOWNIRQ_PASS\nDOWNIRQ_RC=0\n", "DOWNIRQ_RC=1\n")
        self.assertFails(failures(uart0(), no_b), "out of order")
        # The controls are recorded, never a pass condition: a stall there or no line at all.
        controls = console("CONTROL_J1 n=20000 stalls=0", "CONTROL_J1 n=20000 stalls=7")
        self.assertEqual(failures(uart0(), controls), [])
        _, info = v.verify_uart10(controls, NONCE, v.UART10_PROOF + v.UART10_REGRESSION)
        self.assertTrue(any(i.startswith("CONTROL_J1 n=20000 stalls=7") for i in info), info)
        silent = console("CONTROL_J2 n=20000", "nothing")
        self.assertEqual(failures(uart0(), silent), [])
        _, info = v.verify_uart10(silent, NONCE, v.UART10_PROOF + v.UART10_REGRESSION)
        self.assertIn("CONTROL_J2: not recorded", info)
        # --proof-only does not ask for them.
        bare = uart10().replace(NOTIFY, "")
        self.assertFails(failures(uart0(), bare), "(b) DOWNIRQ")
        self.assertEqual(failures(uart0(), bare.replace("SHM_PASS\nSHM_RC=0\n", ""), regression=False), [])

    def test_proc0_notification_proofs(self):
        for old, new, needle in [
            ("DOWN0IRQ_PASS", "DOWN0IRQ_STALL ring=down0 pending=1\nDOWN0IRQ_PASS", "DOWN0IRQ_STALL"),
            ("DOWN0IRQ_PASS\n", "", "(c)(d) DOWN0IRQ_PASS"),
            ("RINGIRQ0_PASS count=100000\n", "RINGIRQ0_FAIL runs=['paced-irq']\n", "RINGIRQ0_PASS"),
            ("scmi=Serving(requests=131)", "scmi=Stalled", "(g) SCMI still serving"),
            ("late_pct=0.14", "late_pct=1.50", "(e) MIXIRQ"),
            # A reduced workload: each row must report the work check-irq.sh asked for.
            ("RINGIRQ0 name=burst-irq n=100000", "RINGIRQ0 name=burst-irq n=1", "(g) RINGIRQ0 burst row"),
            ("RINGIRQ0 name=paced-irq n=100000", "RINGIRQ0 name=paced-irq n=1", "(g) RINGIRQ0 paced row"),
            ("RINGIRQ0 name=burst-irq n=100000 missing=0 corrupt=0 stale=0 batch=32 gap_us=0 seconds=0.500000 sleeps=3 woken=3 late=0 check=ok\n",
             "", "(g) RINGIRQ0 burst row"),
            ("RINGIRQ0 name=paced-irq n=100000 missing=0 corrupt=0 stale=0 batch=32 gap_us=100 seconds=0.400000 sleeps=3000 woken=2990 late=10 check=ok\n",
             "", "(g) RINGIRQ0 paced row"),
            ("gap_us=100", "gap_us=0", "(g) RINGIRQ0 paced row"),
            ("sleeps=3000 woken=2990", "sleeps=0 woken=0", "(g) RINGIRQ0 paced row"),
            ("RINGIRQ0_PASS count=100000", "RINGIRQ0_PASS count=1", "(g) RINGIRQ0_PASS"),
            # The 1 % wait bound, with the client's own verdict still printed as ok.
            ("sleeps=3000 woken=2990 late=10", "sleeps=3000 woken=2990 late=31", "RINGIRQ0 paced-irq: woken=2990 late=31"),
            ("sleeps=3 woken=3 late=0", "sleeps=3 woken=0 late=0", "RINGIRQ0 burst-irq: woken=0"),
            ("MIXIRQ events=100000", "MIXIRQ events=1", "(e) MIXIRQ"),
            ("ticks=2000 ticks_sent=2000 ticks_full=0", "ticks=1 ticks_sent=1 ticks_full=0", "not all 2000 ticks"),
            ("ticks=2000 ticks_sent=2000 ticks_full=0", "ticks=1990 ticks_sent=2000 ticks_full=0", "not all 2000 ticks"),
            ("ticks=2000 ticks_sent=2000 ticks_full=0", "ticks=1900 ticks_sent=1900 ticks_full=99", "not all 2000 ticks"),
            ("ticks_sent=2000 ticks_full=0 tick_errors=0", "ticks_sent=2000 ticks_full=0 tick_errors=1", "(e) MIXIRQ"),
            ("IRQ_LISTENER_BUSY\n", "", "(f) listener refused"),
            ("IRQ_LISTENER_READY generation=2\n", "", "(f) listener reopened"),
            ("IRQ_LISTENER_PASS generation=2\n", "", "(f) listener pass"),
            ("IRQ_LISTENER_PASS generation=2\n", "IRQ_LISTENER_PASS generation=4\n",
             "matching reopen generation"),
        ]:
            with self.subTest(new=new):
                bad = changed(old, new, proc0_uart10())
                self.assertFails(proc0_failures(proc0_uart0(), bad), needle)

    def verify_cli(self, path, u0, u10):
        captures = {"--uart0": u0, "--uart10": u10,
                    "--proc0-uart0": proc0_uart0(), "--proc0-uart10": proc0_uart10(),
                    "--local-i2c-uart0": local_uart0(), "--local-i2c-uart10": local_uart10()}
        args = []
        for flag, text in captures.items():
            file = pathlib.Path(path, flag[2:])
            file.write_bytes(text.encode())
            args.extend((flag, str(file)))
        return v.main(args)

    def test_terminal_control_sequences_are_removed(self):
        import tempfile
        # The console echo of a pasted command: bracketed paste on, the paste markers, colours.
        noisy = uart10().replace("DOWNIRQ_PASS", "\x1b[?2004h\x1b[200~DOWNIRQ_PASS\x1b[201~\x1b[0m", 1)
        noisy = noisy.replace("IRQ_CHECK_END", "\x1b[?2004lIRQ_CHECK_END\x1b[?2004h")
        with tempfile.TemporaryDirectory() as d:
            self.assertEqual(self.verify_cli(d, uart0(), noisy), 0)
        self.assertEqual(v.clean("a\x1b[?2004hb\x1b[200~c\x1b[201~d\x1b[1;32me\r"), "abcde")

    def test_contract_matches_the_firmware_source(self):
        # Every field the checker decides on is one the firmware prints in that marker.
        import re
        source = "".join(p.read_text() for p in sorted(
            pathlib.Path(__file__).with_name("irq-proof").glob("src/*.rs")))
        formats = re.findall(r'mark!\(\s*"([^"]+)"', source)
        for key, wanted in (v.CONTRACT | v.PROC0_CONTRACT | v.LOCAL_I2C_CONTRACT).items():
            name = key.split()[0]
            printed = [f for f in formats
                       if re.fullmatch(f.split()[0].replace("{}", r"\d"), name)]
            self.assertTrue(printed, f"{name} is not in the firmware")
            fields = {field for f in printed for field in re.findall(r"([a-z][a-z0-9_]*)=[{\d]", f)}
            self.assertLessEqual(set(wanted), fields, key)

    def test_workloads_match_check_irq_and_shm_linux(self):
        import re
        here = pathlib.Path(__file__).parent
        script = here.joinpath("check-irq.sh").read_text()
        self.assertIn(f"step RINGIRQ0 180 host0-irq {v.HOST0_COUNT}\n", script)
        self.assertIn(f"step MIXIRQ 120 mix-irq {v.MIX_COUNT}\n", script)
        self.assertIn(f"step DOWNIRQ_MORE 120 down-irq --max {v.MORE_MAX} --burst {v.MORE_BURST} "
                      f"{v.MORE_COUNT}\n", script)
        up_irq = here.joinpath("shm-linux", "src", "up_irq.rs").read_text()
        self.assertRegex(up_irq, rf"const TICK_COUNT: u32 = {v.MIX_TICKS};")
        self.assertRegex(up_irq, r'\("burst-irq", 32, 0, false\), \("paced-irq", 32, 100, true\)')

    def test_command_line(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            self.assertEqual(self.verify_cli(d, uart0(), uart10()), 0)
            self.assertEqual(self.verify_cli(d, changed("torn=0", "torn=1"), uart10()), 1)


BOOT = "5eed0001"
ZERO = "00000000,00000000"


def pair(bits, width=0):
    return f"{bits & 0xffffffff:0{width}x},{bits >> 32:0{width}x}"


def sweep_records(irq):
    """The PRE, TRIAL and result lines the image prints for a line routed as expected (the
    shape and values of the 2026-11-15 hardware boots)."""
    stages, wanted, source = v.SWEEP_KINDS[v.SWEEP_TABLE[irq].rstrip("0123456789")]
    target = 1 << irq
    fs = "-" if irq in (52, 1, 2) else "8:1f,9:1f"
    lines = [f"IRQ_SWEEP_PRE irq={irq} fs={fs} found=0,44570140"]
    for i in range(v.SWEEP_TRIALS * len(stages)):
        stage = stages[i % len(stages)]
        status = source | (1 << 16 if stage in ("wrap1", "real") else 0)
        post = target if wanted[i % len(stages)] else 0
        lines.append(f"IRQ_SWEEP_TRIAL irq={irq} stage={stage} trial={i // len(stages)} pre=0,0 base=0,0 "
                     f"raised=1 post={pair(post)} status={status:x} intstat=0,0 us=1 clr=0,0")
    routed_by = stages[wanted.index(v.SWEEP_TRIALS)]
    lines.append(f"IRQ_SWEEP irq={irq} block={v.SWEEP_TABLE[irq]} result=ROUTED reason={routed_by} detail=0 "
                 f"exit=left hits={v.expected_hits(stages, wanted)} ispr_before={ZERO} "
                 f"ispr_after={pair(target, 8)} new={ZERO} status={source:x}")
    return lines


def sweep_uart0(nonce=NONCE, results=None):
    """The UART0 lines of one passing boot of lab/irq-sweep. `results` maps an IRQ to the list
    of lines that replaces its own."""
    results = results or {}
    lines = ["proc0 clocks sys_hz=200000000 uart_hz=50000000",
             "p0 pwm1 init Some(true) adc init true",
             f"IRQ_SWEEP_BEGIN lines={len(v.SWEEP_TABLE)} iser={ZERO} ispr={ZERO}"]
    for irq in v.SWEEP_TABLE:
        lines += results.get(irq, sweep_records(irq))
    lines += [f"IRQ_SWEEP_END lines={len(v.SWEEP_TABLE)} iser={ZERO} us=731638",
              "PLAT_INIT ok=1 warm=0 ltssm_off=1 link_before_scmi=0 perstn_wait_us=1766406 "
              "link_wait_us=8204 monitor2=0x1b0000 clocks_programmed=1",
              f"IRQ_SWEEP_BOOT boot={BOOT}"]
    return "".join((f"{l} nonce={nonce}" if l.startswith("IRQ_") else l) + "\r\n" for l in lines)


def edited(irq, *edits):
    """The lines of `irq`, with each (index, old, new) replacement applied."""
    lines = sweep_records(irq)
    for index, old, new in edits:
        assert old in lines[index], (old, lines[index])
        lines[index] = lines[index].replace(old, new)
    return lines


def sweep_failures(results):
    return v.verify_sweep(sweep_uart0(results=results))[0]


def sweep_uart10(boot=BOOT):
    return f"""
  1.00 RPi: BOOTSYS release VERSION:9cd61c53 DATE: 2026/04/14 TIME: 22:20:24
  4.15 usb_pd_init status 3
 16.42 usb_max_current_enable default 0 max-current 3000
SWEEP_CHECK_BEGIN
IRQ_NONCE=0x{boot.upper()}
LAB_FINAL_BEGIN check=sweep nonce={boot}
RP1_CORE core=0 state=Running reason=0
RP1_CORE core=1 state=Running reason=0
LAB_FINAL_END check=sweep nonce={boot} result=PASS
SWEEP_CHECK_RESULT=PASS
SWEEP_CHECK_END
"""


def sweep_changed(old, new):
    text = sweep_uart0()
    assert old in text, old
    return text.replace(old, new, 1)


class VerifySweep(unittest.TestCase):
    assertFails = VerifyIrq.assertFails

    def test_all_lines_routed_pass(self):
        found, summary = v.verify_sweep(sweep_uart0())
        self.assertEqual(found, [])
        self.assertEqual((summary["nonce"], summary["boot"]), (NONCE, BOOT))
        self.assertEqual([r["irq"] for r in summary["lines"]], list(v.SWEEP_TABLE))
        self.assertEqual({r["result"] for r in summary["lines"]}, {"ROUTED"})
        stamped = "".join(f"2026-11-15T22:38:00+0900 {l}\n" for l in sweep_uart0().splitlines())
        self.assertEqual(v.verify_sweep(stamped)[0], [])

    def test_any_other_result_fails(self):
        # What the image prints when I2C0's output lands on IRQ 8: the first wrap1 trial shows
        # a foreign bit and the line stops.
        other = sweep_records(7)[:3]
        other[2] = other[2].replace("post=80,0", "post=100,0")
        other.append(f"IRQ_SWEEP irq=7 block=i2c0 result=OTHER_LINE reason=- detail=0 exit=left "
                     f"hits=wrap0:0/3,wrap1:0/3 ispr_before={ZERO} ispr_after=00000100,00000000 "
                     f"new=00000100,00000000 status=10010")
        self.assertFails(sweep_failures({7: other}), "irq=7: result=OTHER_LINE", "not ROUTED by wrap1")
        # PWM1 never pending.
        dead = [l.replace("post=0,200", "post=0,0") for l in sweep_records(41)]
        dead[-1] = dead[-1].replace("result=ROUTED reason=force", "result=NOT_ROUTED reason=-").replace(
            "force:3/3", "force:0/3")
        self.assertFails(sweep_failures({41: dead}), "irq=41: result=NOT_ROUTED")
        for result in ("SKIP reason=pin_routed", "ABORT reason=rearm", "NEW_PENDING reason=-"):
            line = edited(20, (-1, "ROUTED reason=wrap1", result))
            with self.subTest(result=result):
                self.assertFails(sweep_failures({20: line}), f"irq=20: result={result.split()[0]}")

    def test_routed_by_the_wrong_stimulus_fails(self):
        # The wrapper did not gate the line: the bit is not shown to be this block's output.
        ungated = [l.replace("post=0,0", "post=80,0") for l in sweep_records(7)]
        ungated[-1] = ungated[-1].replace("wrap0:0/3", "wrap0:3/3").replace("reason=wrap1", "reason=wrap0")
        self.assertFails(sweep_failures({7: ungated}), "irq=7: result=ROUTED reason=wrap0")
        # ADC routed by force only.
        forced = edited(52, *[(i, "post=0,100000", "post=0,0") for i in (2, 4, 6)],
                        (-1, "real:3/3", "real:0/3"))
        self.assertFails(sweep_failures({52: forced}), "irq=52: result=ROUTED reason=force hits=force:3/3,real:0/3")

    def test_trials_must_bear_out_the_result(self):
        cases = [
            (edited(7, (2, "post=80,0", "post=0,0")), "the trials say wrap0:0/3,wrap1:2/3"),
            (sweep_records(7)[:-2] + sweep_records(7)[-1:], "5 trials, not 6"),
            (edited(7, (1, "stage=wrap0", "stage=wrap1")), "trial 0 (trial=0 stage=wrap1): out of order"),
            (edited(7, (1, "raised=1", "raised=0")), "trial 0 (trial=0 stage=wrap0): raised=0"),
            (edited(7, (1, "status=10 ", "status=0 ")), "does not show the wrap0 source"),
            (edited(7, (2, "status=10010", "status=10")), "does not show the wrap1 source"),
            (edited(7, (1, "base=0,0", "base=80,0")), "target bit pending before the stimulus"),
            (edited(7, (2, "clr=0,0", "clr=80,0")), "or after the deassert"),
            (edited(7, (2, "post=80,0", "post=180,0")), "another line became pending: post=180,0"),
            (edited(7, (1, " post=0,0", "")), "base, post, clr or status missing"),
            (edited(7, (-1, "exit=left", "exit=cleanup")), "exit=cleanup"),
        ]
        for lines, needle in cases:
            with self.subTest(needle=needle):
                self.assertFails(sweep_failures({7: lines}), needle)
        moved = sweep_records(9)
        moved.insert(1, sweep_records(7)[1])
        self.assertFails(sweep_failures({9: moved}), "preceded by another line's trials")
        orphan = sweep_changed("IRQ_SWEEP_END lines=9", f"{sweep_records(7)[1]} nonce={NONCE}\r\nIRQ_SWEEP_END lines=9")
        self.assertFails(v.verify_sweep(orphan)[0], "without their result")

    def test_frame(self):
        self.assertFails(v.verify_sweep("PLAT_INIT ok=1\n")[0], "no IRQ_SWEEP_BEGIN")
        end = f"IRQ_SWEEP_END lines=9 iser={ZERO} us=731638 nonce={NONCE}\r\n"
        self.assertFails(v.verify_sweep(sweep_changed(end, ""))[0], "no IRQ_SWEEP_END", "before IRQ_SWEEP_END")
        self.assertFails(v.verify_sweep(sweep_changed(end, end + end))[0], "more than once")
        self.assertFails(sweep_failures({20: []}), "irq=20: missing", "lines=9")
        self.assertFails(sweep_failures({20: sweep_records(20) * 2}), "irq=20: more than once")
        self.assertFails(v.verify_sweep(sweep_changed(f"iser={ZERO} ispr", "iser=00000080,00000000 ispr"))[0],
                         "IRQ_SWEEP_BEGIN: iser=00000080")
        self.assertFails(v.verify_sweep(sweep_changed(f"iser={ZERO} us", "iser=00000080,00000000 us"))[0],
                         "IRQ_SWEEP_END: iser=00000080")
        self.assertFails(v.verify_sweep(sweep_uart0() + f"IRQ_SWEEP_PANIC nonce={NONCE}\r\n")[0], "IRQ_SWEEP_PANIC")

    def test_table(self):
        dma = [l.replace("irq=7 block=i2c0", "irq=40 block=dma").replace("irq=7 ", "irq=40 ")
               for l in sweep_records(7)]
        self.assertFails(sweep_failures({7: dma}), "must not be swept")
        self.assertFails(sweep_failures({7: edited(7, (-1, "block=i2c0", "block=i2c1"))}), "not in the sweep table")
        # A line without its IRQ and block is reported, not a crash.
        self.assertFails(sweep_failures({7: edited(7, (-1, "irq=7 block=i2c0 ", ""))}),
                         "irq=None block=None: not in the sweep table", "irq=7: missing")
        self.assertFails(sweep_failures({7: sweep_records(9), 9: sweep_records(7)}), "out of table order")

    def test_lines_of_another_boot(self):
        stale = f"{sweep_records(22)[-1]} nonce={OTHER}\r\n"
        mine = f"{sweep_records(22)[-1]} nonce={NONCE}\r\n"
        self.assertFails(v.verify_sweep(sweep_changed(mine, stale + mine))[0], "another boot")
        # Two boots in one capture: the last by default, either by nonce.
        both = sweep_uart0(OTHER) + sweep_uart0()
        self.assertEqual(v.verify_sweep(both)[0], [])
        self.assertEqual(v.verify_sweep(both, OTHER)[0], [])
        self.assertFails(v.verify_sweep(both, "ffffffff")[0], "0 boots")

    def test_sweep_ends_before_the_link(self):
        pcie = "PLAT_INIT ok=1 warm=0 ltssm_off=1 link_before_scmi=0 perstn_wait_us=1766406"
        self.assertFails(v.verify_sweep(sweep_changed(pcie, pcie.replace("1766406", "4294967295")))[0],
                         "no fresh PCIe bring-up")
        self.assertFails(v.verify_sweep(sweep_changed("PLAT_INIT ok=1", "PLAT_INIT ok=0"))[0],
                         "no fresh PCIe bring-up")
        early = sweep_changed("IRQ_SWEEP_PRE irq=7", pcie + " link_wait_us=1 monitor2=0x0\r\nIRQ_SWEEP_PRE irq=7")
        self.assertFails(v.verify_sweep(early)[0], "before IRQ_SWEEP_END")

    def test_command_line_and_json(self):
        import json
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            u0, u10, out = (pathlib.Path(d, n) for n in ("uart0.raw", "uart10.raw", "sweep.json"))
            u0.write_bytes(sweep_uart0().encode())
            u10.write_bytes(sweep_uart10().encode())
            args = ["--sweep", "--uart0", str(u0), "--json", str(out)]
            self.assertEqual(v.main(args), 3)
            self.assertEqual(v.main(args + ["--uart10", str(u10)]), 0)
            summary = json.loads(out.read_text())
            self.assertEqual(summary["verdict"], "PASS")
            self.assertEqual(len(summary["lines"]), len(v.SWEEP_TABLE))
            u10.write_bytes(sweep_uart10("0badf00d").encode())
            self.assertEqual(v.main(args + ["--uart10", str(u10)]), 1)
            self.assertEqual(json.loads(out.read_text())["verdict"], "FAIL")
            u0.write_bytes(sweep_uart0(results={41: edited(41, (-1, "result=ROUTED", "result=NOT_ROUTED"))}).encode())
            self.assertEqual(v.main(args), 1)

    def test_sweep_requires_nonce_bound_final_running_status(self):
        for edit in (
            lambda text: text.replace("core=0 state=Running", "core=0 state=Panicked"),
            lambda text: text.replace("core=1 state=Running", "core=1 state=Fault"),
            lambda text: text.replace(f"check=sweep nonce={BOOT}", "check=sweep nonce=00000001"),
            lambda text: "\n".join(l for l in text.splitlines() if not l.startswith("LAB_FINAL")),
        ):
            failures, _ = v.verify_uart10(edit(sweep_uart10()), BOOT, v.UART10_SWEEP,
                                          final_check="sweep")
            self.assertTrue(failures)

    def test_table_matches_the_firmware_source(self):
        import re
        source = pathlib.Path(__file__).with_name("irq-sweep").joinpath("src/sweep.rs").read_text()
        standalone = re.search(r"^pub const TABLE: &\[Line\] = &\[(.*?)^\];", source, re.M | re.S)
        self.assertIsNotNone(standalone)
        table = {int(irq): name for irq, name in re.findall(
            r'irq: (\d+),\s+name: "(\w+)"', standalone.group(1)
        )}
        self.assertEqual(table, v.SWEEP_TABLE)

    def test_records_match_the_firmware_source(self):
        import re
        src = pathlib.Path(__file__).with_name("irq-sweep").joinpath("src")
        sweep, blocks = (src.joinpath(n).read_text() for n in ("sweep.rs", "blocks.rs"))
        for name in ("IRQ_SWEEP_TRIAL", "IRQ_SWEEP"):
            fmt = re.search(r'"' + name + r' (irq=[^"]*)"', sweep).group(1)
            line = next(l for l in sweep_records(9) if l.startswith(name + " "))
            self.assertEqual(re.findall(r"(\w+)=", fmt), re.findall(r"(\w+)=", line), name)
        kinds = {"I2c": "i2c", "Spi": "spi", "Adc": "adc", "Pwm1": "pwm", "Bank": "io_bank"}
        found = re.findall(r'impl Source for (\w+) \{.*?fn stages\(&self\)[^{]*\{\s*&\[([^\]]*)\]', blocks, re.S)
        self.assertEqual({kinds[k]: tuple(re.findall(r'"(\w+)"', s)) for k, s in found},
                         {k: stages for k, (stages, _, _) in v.SWEEP_KINDS.items()})
        self.assertEqual(int(re.search(r"const TRIALS: usize = (\d+);", sweep).group(1)), v.SWEEP_TRIALS)


if __name__ == "__main__":
    unittest.main()
