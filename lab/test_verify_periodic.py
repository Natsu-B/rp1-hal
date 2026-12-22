import unittest
from pathlib import Path

from labverify import load

verify = load(Path(__file__).with_name("verify-periodic.py")).verify
BOOT = "PERIODIC_BOOT nonce=123456ab PLAT_INIT ok=1 sys_hz=200000000\n"
END = "PERIODIC_FW_END nonce=123456ab ticks=6120 injections=60 skipped=40 result=PASS\n"


def core_rows(core, origin, modes):
    # Synthetic UART rows. Each group of three injections consumes eight periods.
    rows = "".join(
        f"PERIODIC_PHASE nonce=123456ab core={core} mode={mode} start={origin} period_us=1000 "
        "ticks=2000 min_us=1 max_us=22 last_us=4 skipped=0 expected=0 mismatches=0\n"
        for mode in modes
    )
    for i in range(30):
        base = len(modes) * 2_000_000 + (i // 3) * 8000
        delay, entered, sample, skipped, phase, recovery = (
            (400, 406, 1004, 0, 4, 2004),
            (1010, 3016, 3018, 0, 18, 4004),
            (3300, 7306, 7308, 2, 308, 8004),
        )[i % 3]
        rows += (
            f"PERIODIC_SKIP nonce=123456ab core={core} i={i} delay_us={delay} "
            f"entered_us={base + entered} sample_us={base + sample} skipped={skipped} "
            f"expected={skipped} phase_us={phase} next_us={base + recovery} next_skipped=0\n"
        )
    return rows


SHARED = core_rows(0, 4294967290, ("irq", "poll"))
DEDICATED = core_rows(1, 5000000, ("irq",))
GOOD = BOOT + SHARED + DEDICATED + END


class PeriodicTest(unittest.TestCase):
    def test_bound_and_overruns(self):
        self.assertEqual(verify(GOOD), "nonce=123456ab ticks=6120 injections=60 skipped=40")

    def test_polling_last_still_checks_drift(self):
        poll = SHARED.splitlines()[1]
        wider = poll.replace("max_us=22", "max_us=30")
        self.assertEqual(verify(GOOD.replace(poll, wider)), verify(GOOD))
        with self.assertRaisesRegex(ValueError, "^drift$"):
            verify(GOOD.replace(poll, wider.replace("last_us=4", "last_us=23")))

    def test_reject_bad_capture(self):
        for field, bad, rule in [
            (BOOT, "", "boot"),
            ("core=0", "core=1", "phase"),
            ("mode=poll", "mode=irq", "phase"),
            ("start=4294967290", "start=17", "start"),
            ("ticks=2000", "ticks=1999", "phase"),
            ("min_us=1", "min_us=-1", "phase_range"),
            ("max_us=22", "max_us=23", "irq_bound"),
            ("max_us=22 last_us=4", "max_us=23 last_us=23", "drift"),
            ("mismatches=0", "mismatches=2", "tick_count"),
            ("expected=0", "expected=1", "phase_sum"),
            ("i=1 ", "i=2 ", "skip"),
            ("delay_us=400", "delay_us=401", "skip"),
            ("entered_us=4000406", "entered_us=4000403", "injection"),
            ("skipped=2", "skipped=1", "skip_count"),
            ("skipped=2 expected=2", "skipped=3 expected=3", "skip_count"),
            ("phase_us=308", "phase_us=-1", "skip_phase"),
            ("entered_us=4007306", "entered_us=4007350", "skip_return"),
            ("sample_us=4001004 skipped=0 expected=0 phase_us=4",
             "sample_us=4001023 skipped=0 expected=0 phase_us=23", "skip_return"),
            ("next_skipped=0", "next_skipped=1", "recovery_count"),
            ("next_us=4002004", "next_us=4002023", "recovery_phase"),
            (DEDICATED, "", "phase"),
            (END, END.replace("123456ab", "123456ac"), "fw_end"),
            ("result=PASS", "result=FAIL", "fw_end"),
            ("ticks=6120", "ticks=6119", "fw_end"),
            ("injections=60", "injections=59", "fw_end"),
            ("skipped=40", "skipped=39", "sum"),
            (END, END + END, "extra"),
        ]:
            with self.subTest(field=field, bad=bad), self.assertRaisesRegex(ValueError, f"^{rule}$"):
                verify(GOOD.replace(field, bad, 1))


if __name__ == "__main__":
    unittest.main()
