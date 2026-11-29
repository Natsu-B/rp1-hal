#!/usr/bin/env python3
import copy
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "verify_motion", Path(__file__).parent / "pio-parity" / "verify-motion.py")
motion = importlib.util.module_from_spec(spec)
spec.loader.exec_module(motion)


def window(case, i, nominal):
    a = (0xFFFF0000 + nominal * i) & motion.MASK
    b, c, d = ((a + tick) & motion.MASK for tick in (10, nominal, nominal + 10))
    return dict(case=case, i=i, a=a, b=b, c=c, d=d, lo=nominal-11, hi=nominal+11)


def digital():
    rows = {"ENCODER": [], "WINDOW": [], "STEP": [], "SYNC": []}
    for i, (pattern, us, direction) in enumerate([
        ([1, 3, 2, 0], 100, 1), ([2, 3, 1, 0], 100, -1),
        ([1, 3, 2, 0], 1000, 1), ([2, 3, 1, 0], 1000, -1),
        ([3, 0, 3, 0], 100, 1),
    ]):
        invalid = 100 if i == 4 else 0
        count = invalid or 10_000
        rows["ENCODER"].append(dict(
            case=i, us=us, direction=direction, count=count, invalid_samples=invalid,
            detected=invalid, errors=0, position=0 if invalid else direction * count,
            quiet=1, digest=motion.digest(pattern, count), start=4, stop=4+count*us+1000,
            sample_div=100, source_div=us*20))
        if not invalid:
            rows["WINDOW"].extend(window(i, j, us * 1000) for j in range(10))
    a = 0
    for i in range(2):
        rise = a + 200
        fall = rise + 999_100
        rows["STEP"].append(dict(
            i=i, direction=1-i, count=1000, pmin=1000, pmax=1000, hmin=100, hmax=100,
            d0=a, rise=rise, fall=fall, d1=fall+200, start=4, stop=202_000,
            prefill=3, quiet=1000, sample_ns=100))
        a = fall + 200
    rows["SYNC"].append(dict(rise0=200, rise1=201, fall0=300, fall1=301,
                             start=4, stop=3000, prefill0=1, prefill1=1, quiet=1000, sample_ns=100))
    return rows


def pwm():
    rows = {"PWM": [], "WINDOW": [], "TIMEOUT": []}
    for i in range(5, 11):
        hz = 1000 if i < 8 else 10_000
        duty = (25, 50, 75)[(i - 5) % 3]
        period = 20_000_000 // hz
        high = period * duty // 100
        rows["PWM"].append(dict(
            case=i, hz=hz, duty=duty, count=10000, invalid=0,
            hmin=high, hmax=high, pmin=period, pmax=period, start=4,
            stop=4+10_000_000_000//hz, sample_hz=20_000_000, sample_cycles=3, dma_words=9990))
        rows["WINDOW"].extend(window(i, j, 1_000_000_000 // hz) for j in range(10))
    for case, duty in [(11, 0), (12, 100)]:
        rows["TIMEOUT"].append(dict(case=case, duty=duty, start=12, stop=1013,
                                    lo=1000, hi=1002, flags=0, empty=1, stalled=0,
                                    before=duty//100, after=duty//100))
    return rows


def lines(rows, profile, cases):
    yield "PIO_E_BOOT clock=200000000 stack0_free=200"
    yield f"PIO_E_READY profile={profile} clock=200000000 quantum_us=1"
    yield f"PIO_E_BEGIN run=1 profile={profile} start=1"
    yield from (f"PIO_E_CASE run=1 case={case}" for case in cases)
    for tag, records in rows.items():
        for row in records:
            yield f"PIO_E_{tag} run=1 " + " ".join(f"{k}={v}" for k, v in row.items())
    yield f"PIO_E_END run=1 profile={profile} start=1 end=2 pass=1 error=none stack_free=200"


class MotionGate(unittest.TestCase):
    def test_nominal_and_inclusive_endpoints(self):
        rows = digital()
        rows["STEP"][0].update(pmin=991, pmax=1009, hmin=81, hmax=119)
        motion.verify(lines(rows, "digital", motion.DIGITAL), "digital", 1)
        rows = pwm()
        rows["PWM"][0].update(hmin=4983, hmax=5017, pmin=19983, pmax=20017)
        rows["TIMEOUT"][0].update(stop=1061, lo=1048, hi=1050)
        motion.verify(lines(rows, "pwm", motion.PWM), "pwm", 1)

    def test_bad_direction_illegal_count_lost_and_extra_edges(self):
        for tag, idx, updates in [
            ("ENCODER", 1, {"direction": 1}),
            ("ENCODER", 4, {"invalid_samples": 99}),
            ("ENCODER", 4, {"detected": 99}),
            ("ENCODER", 0, {"count": 9999}),
            ("ENCODER", 1, {"digest": 0}),
            ("STEP", 1, {"count": 1001}),
            ("STEP", 0, {"pmin": 990}),
            ("STEP", 0, {"hmax": 120}),
            ("STEP", 0, {"rise": 180}),
            ("STEP", 0, {"quiet": 0}),
            ("SYNC", 0, {"rise1": 220}),
            ("WINDOW", 0, {"lo": 0}),
        ]:
            with self.subTest(tag=tag, updates=updates):
                rows = digital()
                rows[tag][idx].update(updates)
                with self.assertRaises(ValueError):
                    motion.verify(lines(rows, "digital", motion.DIGITAL), "digital", 1)

    def test_pwm_missing_extra_reordered_timeout_and_bandwidth(self):
        for tag, idx, updates in [
            ("PWM", 0, {"count": 9999}),
            ("PWM", 0, {"count": 10001}),
            ("PWM", 0, {"invalid": 1}),
            ("PWM", 0, {"dma_words": 9989}),
            ("PWM", 0, {"pmin": 19982}),
            ("TIMEOUT", 0, {"stop": 1012, "lo": 999, "hi": 1001}),
            ("TIMEOUT", 1, {"stop": 1062, "lo": 1049, "hi": 1051}),
            ("TIMEOUT", 1, {"stalled": 1}),
        ]:
            with self.subTest(tag=tag, updates=updates):
                rows = pwm()
                rows[tag][idx].update(updates)
                with self.assertRaises(ValueError):
                    motion.verify(lines(rows, "pwm", motion.PWM), "pwm", 1)
        with self.assertRaises(ValueError):
            motion.verify(lines(pwm(), "pwm", tuple(reversed(motion.PWM))), "pwm", 1)

    def test_duplicate_missing_and_firmware_failure(self):
        rows = pwm()
        rows["WINDOW"].pop()
        with self.assertRaises(ValueError):
            motion.verify(lines(rows, "pwm", motion.PWM), "pwm", 1)
        rows = pwm()
        rows["WINDOW"].append(copy.copy(rows["WINDOW"][-1]))
        with self.assertRaises(ValueError):
            motion.verify(lines(rows, "pwm", motion.PWM), "pwm", 1)
        capture = list(lines(pwm(), "pwm", motion.PWM))
        capture[-1] = capture[-1].replace("pass=1 error=none", "pass=0 error=pwm_bandwidth")
        with self.assertRaises(ValueError):
            motion.verify(capture, "pwm", 1)


if __name__ == "__main__":
    unittest.main()
