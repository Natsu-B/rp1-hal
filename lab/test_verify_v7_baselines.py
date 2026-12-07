#!/usr/bin/env python3
"""Host tests of lab/verify-v7-baselines.py (alarm, link and pwm-wire modes) on invented captures."""

import copy
from pathlib import Path
import re
import struct
import unittest

import labverify

verify = labverify.load(Path(__file__).parent / "verify-v7-baselines.py")
RUN, FIRST = "1a2b3c4d", 1_000
TICKS = 100_000
U32 = 1 << 32


def observer(edges, pin):
    return dict(edges=[[tick % U32, pin, high] for tick, high in edges], pcnt=[len(edges), 0, 0],
                state=dict(active=0, expired=0, dropped=0, saturated=0, count=len(edges)))


def alarm_capture():
    """(uart, raw trace, observer) of a passing alarm run on core 0, alarm 0."""
    records, markers = [], []
    for i in range(TICKS):
        enter = FIRST + i * 1000 + i % 5
        records.append(struct.pack("<6I", enter, enter + 1, enter + 2, enter + 3, enter + 4, 0x40 << 9))
        markers.append(enter + 2)
    header = struct.pack("<8I", 0x4D305452, int(RUN, 16), 0, 0, FIRST, TICKS, 100, 100)
    uart = "\n".join([
        f"MOTOR_IRQ_START run={RUN} core=0 alarm=0 priority=2 first={FIRST} period_us=1000",
        f"MOTOR_IRQ_BOOT run={RUN} PLAT_INIT ok=1 rest=1",
        f"MOTOR_IRQ_BASELINE_END run={RUN} core=0 alarm=0 ticks=100000 missed=0 duplicate=0 late_max_us=4 "
        "mask_max_us=5 elapsed_us=99999100 expired=100 cancelled=100 stack_bytes=1024 stack_free=512 result=PASS",
    ]) + "\n"
    # The ESP32 observer counts the marker pin at 80 MHz from an arbitrary origin near the wrap.
    origin = U32 - 40_000
    edges = [(origin + (m - markers[0]) * 80, (i + 1) % 2) for i, m in enumerate(markers[:1000])]
    return uart, header + b"".join(records), observer(edges, 34)


def pwm_capture():
    captures = {}
    for duty in (0, 25, 50, 75, 100):
        if duty in (0, 100):
            captures[str(duty)] = dict(capture=observer([], 4), levels=[duty // 100] * 3)
            continue
        edges = []
        for cycle in range(110):
            edges += [(cycle * 80_000, 1), (cycle * 80_000 + duty * 800, 0)]
        captures[str(duty)] = dict(capture=observer(edges, 4), levels=[])
    return captures


def link_capture(mode, rtt=None):
    """(console, samples, uart) of a passing link run, or of one with the given RPC round trips."""
    value = int(RUN, 16) & 0xffffff
    woken = 1 if mode == "irq" else 0
    rtt = rtt or [10_000 + seq % 100 for seq in range(5000)]
    lines = [f"MOTOR_LINK_START run={RUN} mode={mode}", "MOTOR_LINK_READY generation=1"]
    lines += [f"MOTOR_LINK_SAMPLE endpoint=rpc seq={seq} tx={value + seq:08x} rx={value + seq:08x} "
              f"ns={rtt[seq]} woken={woken}" for seq in range(5000)]
    channel = value ^ (1 << 31)
    lines += [f"MOTOR_LINK_SAMPLE endpoint=channel seq={seq} tx={channel + seq:08x} rx={channel + seq:08x} "
              f"ns=20000 woken={woken}" for seq in range(2)]
    uart = []
    for endpoint, control in (("rpc", value), ("channel", value ^ (1 << 23))):
        prepare, wake = 0xe1000000 | control, 0xe2000000 | control
        lines += [f"MOTOR_LINK_SAMPLE endpoint={endpoint} seq=0 tx={prepare:08x} rx={prepare:08x} ns=30000 woken={woken}",
                  f"MOTOR_LINK_IDLE endpoint={endpoint} us=1000000",
                  f"MOTOR_LINK_SAMPLE endpoint={endpoint} seq=1 tx={wake:08x} rx={wake:08x} ns=2500000 woken={woken}"]
        uart.append(f"MOTOR_LINK_RP1_IDLE endpoint={endpoint} nonce={wake:08x} wfe_us={950000 if woken else 0}")
    lines.append("MOTOR_LINK_TIME elapsed_ms=3000 extra=0")
    ordered = sorted(rtt)
    console = (f"MOTOR_LINK_BASELINE_END run={RUN} mode={mode} rpc=5000 channel=2 idle=2 failed=0 "
               f"min_ns={ordered[0]} p50_ns={ordered[2499]} p99_ns={ordered[4949]} max_ns={ordered[-1]} "
               "elapsed_ms=3000 result=PASS\n")
    return console, "\n".join(lines) + "\n", "\n".join(uart) + "\n"


def run_alarm(capture):
    uart, raw, obs = capture
    return verify.alarm(uart, raw, 0, 0, obs)


def text_edit(index, old, new):
    """Replace `old` once in element `index` of a capture tuple."""
    def mutate(capture):
        capture = list(capture)
        assert old in capture[index], old
        capture[index] = capture[index].replace(old, new, 1)
        return tuple(capture)
    return mutate


def raw_record(i, field, value):
    def mutate(capture):
        uart, raw, obs = capture
        raw = bytearray(raw)
        struct.pack_into("<I", raw, 32 + 24 * i + 4 * field, value % U32)
        return uart, bytes(raw), obs
    return mutate


def observer_edit(change):
    def mutate(capture):
        uart, raw, obs = capture
        obs = copy.deepcopy(obs)
        change(obs)
        return uart, raw, obs
    return mutate


def shift_edge(obs):
    obs["edges"][500][0] += 400  # 5 us late at 80 MHz


def slow_timebase(obs):
    origin = obs["edges"][0][0]
    for edge in obs["edges"]:
        edge[0] = (origin + (edge[0] - origin) % U32 * 81 // 80) % U32


def late_deadline(capture):
    """Deadline 7 entered 51 us late, all its stamps moving with it: the summary, the marker and
    its observed edge agree, so only the 50 us lateness bound is broken."""
    shift = FIRST + 7 * 1000 + 51 - (FIRST + 7 * 1000 + 7 % 5)
    uart, raw, obs = capture
    raw = bytearray(raw)
    offset = 32 + 24 * 7
    stamps = struct.unpack_from("<5I", raw, offset)
    struct.pack_into("<5I", raw, offset, *((stamp + shift) % U32 for stamp in stamps))
    obs = copy.deepcopy(obs)
    obs["edges"][7][0] = (obs["edges"][7][0] + shift * 80) % U32
    return uart.replace("late_max_us=4", "late_max_us=51", 1), bytes(raw), obs


def drop_edge(obs):
    del obs["edges"][500]
    obs["state"]["count"] -= 1
    obs["pcnt"][0] -= 1


ALARM_MUTATIONS = {
    "missing start": text_edit(0, "MOTOR_IRQ_START", "MOTOR_IRQ_STARTED"),
    "wrong priority": text_edit(0, "priority=2", "priority=3"),
    "missing boot": text_edit(0, "PLAT_INIT ok=1", "PLAT_INIT ok=0"),
    "missed tick": text_edit(0, "missed=0", "missed=1"),
    "header": lambda c: (c[0], c[1][:32 - 4] + struct.pack("<I", 99) + c[1][32:], c[2]),
    "truncated trace": lambda c: (c[0], c[1][:-24], c[2]),
    "stack sentinel": text_edit(0, "stack_free=512", "stack_free=0"),
    "run length": text_edit(0, "elapsed_us=99999100", "elapsed_us=120000001"),
    "late deadline": late_deadline,
    "timestamps out of order": raw_record(7, 2, FIRST + 7 * 1000 + 7 % 5),
    "mask state": raw_record(7, 5, 0x41 << 9),
    "summary differs from the trace": text_edit(0, "late_max_us=4", "late_max_us=5"),
    "elapsed before the last marker": text_edit(0, "elapsed_us=99999100", "elapsed_us=99999005"),
    "too few observed edges": observer_edit(lambda o: (o["edges"].__delitem__(slice(150, None)),
                                                       o["state"].__setitem__("count", 150),
                                                       o["pcnt"].__setitem__(0, 150))),
    "observer and counter differ": observer_edit(lambda o: o["pcnt"].__setitem__(1, 1)),
    "observer dropped": observer_edit(lambda o: o["state"].__setitem__("dropped", 1)),
    "observer records missing": observer_edit(lambda o: o["state"].__setitem__("count", 999)),
    "edge order": observer_edit(lambda o: o["edges"][3].__setitem__(2, o["edges"][2][2])),
    "observer timebase": observer_edit(slow_timebase),
    "marker residual": observer_edit(shift_edge),
    "missing edge": observer_edit(drop_edge),
}
ALARM_REJECTED_BY = {
    "missing start": "MOTOR_IRQ_START: expected one line, got 0",
    "wrong priority": "MOTOR_IRQ_START: unexpected fields",
    "missing boot": "MOTOR_IRQ_BOOT: unexpected fields",
    "missed tick": "MOTOR_IRQ_BASELINE_END: unexpected fields",
    "header": "trace header or size",
    "truncated trace": "trace header or size",
    "stack sentinel": "stack sentinel",
    "run length": "run length",
    "late deadline": "deadline 7: late=51",
    "timestamps out of order": "deadline 7: late=2, timestamps=(1, 0, 3, 4)",
    "mask state": "deadline 7: mask state 0x8200",
    "summary differs from the trace": "marker and raw trace differ",
    "elapsed before the last marker": "last marker and elapsed differ",
    "too few observed edges": "M0 first GPIO observation incomplete",
    "observer and counter differ": "GPIO34: MCPWM and PCNT edge counts differ",
    "observer dropped": "GPIO34: bad observer state",
    "observer records missing": "GPIO34: observer records missing",
    "edge order": "GPIO34: inconsistent edge order or level",
    "observer timebase": "GPIO observer timebase",
    "marker residual": "GPIO timestamp residual 4.995 us",
    "missing edge": "GPIO34: inconsistent edge order or level",
}


def pwm_edit(change):
    def mutate(captures):
        captures = copy.deepcopy(captures)
        change(captures)
        return captures
    return mutate


def stretch_one_period(captures):
    for edge in captures["50"]["capture"]["edges"][100:]:
        edge[0] += 1_000  # one 81,000-tick period


PWM_MUTATIONS = {
    "missing plateau": pwm_edit(lambda c: c.pop("75")),
    "constant level": pwm_edit(lambda c: c["100"].__setitem__("levels", [1, 0, 1])),
    "edges at 0 %": pwm_edit(lambda c: c.__setitem__("0", c["25"])),
    "too few cycles": pwm_edit(lambda c: c["25"].__setitem__("capture", observer(
        [(n * 40_000, (n + 1) % 2) for n in range(200)], 4))),
    "period": pwm_edit(stretch_one_period),
    "duty": pwm_edit(lambda c: c["75"]["capture"]["edges"][1].__setitem__(0, 75 * 800 + 900)),
}
PWM_REJECTED_BY = {
    "missing plateau": "missing PWM plateau",
    "constant level": "incorrect constant 100%",
    "edges at 0 %": "incorrect constant 0%",
    "too few cycles": "too few 25% cycles",
    "period": "50% PWM period or duty exceeded bound",
    "duty": "75% PWM period or duty exceeded bound",
}

LINK_MUTATIONS = {
    "missing start": text_edit(1, "MOTOR_LINK_START", "MOTOR_LINK_BEGIN"),
    "summary result": text_edit(0, "result=PASS", "result=FAIL"),
    "nonce mismatch": text_edit(1, "tx=002b3c4f rx=002b3c4f", "tx=002b3c4f rx=002b3c50"),
    "missing sample": text_edit(1, "MOTOR_LINK_SAMPLE endpoint=channel seq=1 tx=802b3c4e", "X"),
    "missing idle gap": text_edit(1, "MOTOR_LINK_IDLE endpoint=rpc us=1000000", "MOTOR_LINK_IDLE endpoint=rpc us=999999"),
    "missing RP1 idle": text_edit(2, "MOTOR_LINK_RP1_IDLE endpoint=channel", "MOTOR_LINK_RP1_WAIT endpoint=channel"),
    "IRQ wake missing": text_edit(2, "wfe_us=950000", "wfe_us=899999"),
    "timed delay missing": text_edit(1, "ns=2500000", "ns=1999999"),
    "unexpected RP1 idle": lambda c: (c[0], c[1], c[2] + "MOTOR_LINK_RP1_IDLE endpoint=rpc nonce=0 wfe_us=0\n"),
    "malformed end": text_edit(1, "extra=0", "extra=1"),
    "run length": lambda c: tuple(part.replace("elapsed_ms=3000", "elapsed_ms=60000") for part in c),
    "RTT summary": text_edit(0, "p50_ns=10049", "p50_ns=10050"),
    # Consistent captures whose raw samples and summary cross one IRQ round-trip limit each.
    "IRQ p99 above 100 us": lambda c: link_capture(
        "irq", [100_001 + seq % 100 if seq >= 4949 else 10_000 + seq % 100 for seq in range(5000)]),
    "IRQ maximum above 1 ms": lambda c: link_capture(
        "irq", [1_000_001 if seq == 0 else 10_000 + seq % 100 for seq in range(5000)]),
}
LINK_REJECTED_BY = {
    "missing start": "MOTOR_LINK_START: expected one line, got 0",
    "summary result": "MOTOR_LINK_BASELINE_END: unexpected fields or failure",
    "nonce mismatch": "rpc 2: invalid sample or nonce mismatch",
    "missing sample": "channel 1: invalid sample or nonce mismatch",
    "missing idle gap": "rpc: missing idle gap",
    "missing RP1 idle": "channel: missing RP1 idle evidence",
    "IRQ wake missing": "rpc: IRQ idle-to-wake missing",
    "timed delay missing": "rpc: timed delay control missing",
    "unexpected RP1 idle": "unexpected RP1 idle report",
    "malformed end": "malformed raw end",
    "run length": "run length",
    "RTT summary": "RTT summary disagrees with raw samples",
    "IRQ p99 above 100 us": "IRQ RTT bounds",
    "IRQ maximum above 1 ms": "IRQ RTT bounds",
}


class Alarm(unittest.TestCase):
    def test_accepts_the_fixture(self):
        result = run_alarm(alarm_capture())
        self.assertEqual((result["result"], result["max_us"], result["mask_max_us"], result["wire_edges"]),
                         ("PASS", 4, 5, 1000))

    def test_rejects_each_kind_of_bad_capture(self):
        self.assertEqual(set(ALARM_MUTATIONS), set(ALARM_REJECTED_BY))
        good = alarm_capture()
        for name, mutate in ALARM_MUTATIONS.items():
            with self.subTest(name):
                with self.assertRaisesRegex(ValueError, re.escape(ALARM_REJECTED_BY[name])):
                    run_alarm(mutate(good))


class PwmWire(unittest.TestCase):
    def test_accepts_the_fixture(self):
        result = verify.pwm_wire(pwm_capture())
        self.assertEqual(result["50"], dict(cycles=109, min_duty=50.0, max_duty=50.0))
        self.assertEqual(result["100"], dict(edges=0, level=1))

    def test_rejects_each_kind_of_bad_capture(self):
        self.assertEqual(set(PWM_MUTATIONS), set(PWM_REJECTED_BY))
        good = pwm_capture()
        for name, mutate in PWM_MUTATIONS.items():
            with self.subTest(name):
                with self.assertRaisesRegex(ValueError, re.escape(PWM_REJECTED_BY[name])):
                    verify.pwm_wire(mutate(good))


class Link(unittest.TestCase):
    def test_accepts_both_modes(self):
        for mode in ("irq", "poll"):
            with self.subTest(mode):
                result = verify.link(*link_capture(mode)[:2], mode, link_capture(mode)[2])
                self.assertEqual((result["result"], result["p99_ns"]), ("PASS", 10_098))

    def test_polling_must_not_report_an_irq_wake(self):
        console, samples, uart = link_capture("poll")
        samples = samples.replace("ns=10000 woken=0", "ns=10000 woken=1", 1)
        with self.assertRaisesRegex(ValueError, "polling samples reported IRQ wake"):
            verify.link(console, samples, "poll", uart)

    def test_rejects_each_kind_of_bad_capture(self):
        self.assertEqual(set(LINK_MUTATIONS), set(LINK_REJECTED_BY))
        good = link_capture("irq")
        for name, mutate in LINK_MUTATIONS.items():
            with self.subTest(name):
                console, samples, uart = mutate(good)
                with self.assertRaisesRegex(ValueError, re.escape(LINK_REJECTED_BY[name])):
                    verify.link(console, samples, "irq", uart)


if __name__ == "__main__":
    unittest.main()
