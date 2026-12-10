"""Fixtures for the ADC UART acceptance gate."""

from pathlib import Path
import runpy
import unittest

verify = runpy.run_path(str(Path(__file__).with_name("verify-adc-parity.py")))["verify"]

IRQ = "irq=1 stray=0 alarm=0 dropped=0"
NONE = "irq=0 stray=0 alarm=0 dropped=0"


def trial(i, us=None, drained=1, busy=None):
    idle = i % 2 == 1
    busy = (0 if idle else 1) if busy is None else busy
    us = (19 if idle else 26) if us is None else us
    return [f"ADC_IRQ_FILL i={i}",
            f"ADC_IRQ_TRIAL i={i} treatment={'idle' if idle else 'busy'} drained={drained} uart_busy={busy} "
            f"raw=777 us={us} {IRQ}"]


def transcript(trials=None):
    rows = ["ADC_PARITY_READY", f"ADC_IRQ_FIRST treatment=busy drained=1 uart_busy=1 raw=777 us=15 {IRQ}"]
    for i in range(200):
        rows += (trials or {}).get(i, trial(i))
    rows += [f"ADC_NB_SAMPLE i={i} raw=777 us=8" for i in range(100)]
    rows += [f"ADC_NB_END trials=100 {NONE}"]
    rows += ["ADC_STRAY us=2 irq=0 stray=1 alarm=0 dropped=0 lowered=1"]
    for i in range(10):
        rows += [f"ADC_TIMEOUT i={i} us=1012 irq=0 stray=0 alarm=1 dropped=1",
                 f"ADC_REARM i={i} raw=778 us=19 {IRQ}"]
    rows += [f"ADC_OVERRUN injected=1 cleared=1 busy=1 {NONE}",
             f"ADC_ADMISSION expired=1 masked_irq=1 masked_poll=1 {NONE}",
             f"ADC_CANCEL raw=777 us=20 {IRQ} retained=1",
             f"ADC_REINIT raw=777 us=20 {IRQ}"]
    rows += [f"ADC_POLL i={i} raw=777 us=8 {NONE}" for i in range(100)]
    rows += ["ADC_PARITY_FIRMWARE_END result=PASS"]
    return "\n".join(rows) + "\n"


class VerifyAdc(unittest.TestCase):
    def test_complete_trace(self):
        result = verify(transcript())
        self.assertIn("trials=100 irq=100 unexpected_adc_irq=0", result)
        self.assertIn("idle_valid: n=100 us_range=19..19 spread_us=0 idle_invalid=0 "
                      "busy: n=100 us_range=26..26 spread_us=0 busy_uart_busy=100 "
                      "first: treatment=busy drained=1 uart_busy=1 raw=777 us=15", result)
        self.assertIn("PARITY_ADC_NB_END trials=100", result)

    def test_two_sided_timing_bounds(self):
        for original, replacement in [("us=19 ", "us=2 "), ("us=19 ", "us=33 "),
                                      ("us=1012", "us=999"), ("us=1012", "us=1017"),
                                      ("ADC_STRAY us=2", "ADC_STRAY us=6"),
                                      ("raw=777 us=8", "raw=777 us=2"),
                                      ("raw=777 us=8", "raw=777 us=11"),
                                      ("ADC_POLL i=0 raw=777 us=8", "ADC_POLL i=0 raw=777 us=11")]:
            with self.subTest(replacement=replacement), self.assertRaises(ValueError):
                verify(transcript().replace(original, replacement, 1))

    def test_only_valid_idle_trials_are_judged(self):
        # Busy trials, the first read and invalid idle trials are reported, not judged.
        slow_busy = {2: trial(2, us=31)}
        self.assertIn("busy: n=100 us_range=26..31 spread_us=5", verify(transcript(slow_busy)))
        late = {1: trial(1, us=25, drained=0), 3: trial(3, us=25, busy=1)}
        result = verify(transcript(late))
        self.assertIn("idle_valid: n=98 us_range=19..19 spread_us=0 idle_invalid=2", result)
        many = {i: trial(i, drained=0) for i in range(1, 200, 2) if i < 25}
        with self.assertRaisesRegex(ValueError, "12 invalid idle trials"):
            verify(transcript(many))
        swapped = {4: [trial(4)[0], trial(5)[1].replace("i=5", "i=4")]}
        with self.assertRaisesRegex(ValueError, "expected .*ADC_IRQ_TRIAL i=4 treatment=busy"):
            verify(transcript(swapped))
        with self.assertRaisesRegex(ValueError, "ADC_IRQ_FILL i=3"):
            verify(transcript({3: trial(3)[1:]}))

    def test_spread_and_relative_limit(self):
        with self.assertRaisesRegex(ValueError, "spread 4"):
            verify(transcript({1: trial(1, us=15)}))
        with self.assertRaisesRegex(ValueError, "spread"):
            verify(transcript({5: trial(5, us=23)}))
        with self.assertRaisesRegex(ValueError, "below polling min"):
            verify(transcript().replace("us=20", "us=6", 1))
        with self.assertRaisesRegex(ValueError, "exceeds polling max"):
            verify(transcript(), irq_slack_us=11)
        self.assertIn("irq_poll_delta_us=12", verify(transcript(), irq_slack_us=12))

    def test_count_and_recovery_failures(self):
        for original, replacement in [(IRQ, NONE), (IRQ, IRQ.replace("stray=0", "stray=1")),
                                      ("raw=777", "raw=4095"), ("cleared=1", "cleared=0"),
                                      ("retained=1", "retained=0"), ("alarm=1", "alarm=0"),
                                      ("ADC_REARM i=0", "ADC_REARM i=1")]:
            with self.subTest(replacement=replacement), self.assertRaises(ValueError):
                verify(transcript().replace(original, replacement, 1))

    def test_unexpected_markers(self):
        for appended in ("ADC_PARITY_READY\n", "RP1 panicked\n"):
            with self.subTest(appended=appended), self.assertRaises(ValueError):
                verify(transcript() + appended)


if __name__ == "__main__":
    unittest.main()
