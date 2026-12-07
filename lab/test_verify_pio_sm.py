#!/usr/bin/env python3
"""Host tests of the Gate B verifier (lab/pio-sm-parity/verify.py) on an invented capture."""

import contextlib
import io
from pathlib import Path
import re
import tempfile
import unittest

import labverify

LAB = Path(__file__).parent / "pio-sm-parity"
verify = labverify.load(LAB / "verify.py", "pio_sm_verify")


def run_rows(run, base):
    """The rows of one passing run, timestamps from `base` (us) on the 32-bit timer."""
    def w(us):
        return us % (1 << 32)

    rows = [f"PIO_B_BEGIN run={run} start={w(base)}"]
    for _ in range(2):
        rows += ["PIO_B_FDEBUG_CLEAR value=0x200", "PIO_B_FDEBUG latched=0x1010301 retired=0x1010301"]
    rows += ["PIO_B_FDEBUG_END target_reset=0x200 neighbor_reset=0x0", "PIO_B_ECHO word=21"]
    for sm in range(4):
        rows.append(f"PIO_B_FIFO sm={sm} split=34 tx=33 rx=33 tx_16=33 rx_16=33 "
                    f"start={w(base)} end={w(base + 12000)} dreq=0x0")
    clock = base
    for name, (pulses, divider, cycles, drive, period, *_) in verify.CASES.items():
        high = drive + (49_350 - 40_000 if name == "pindirs" else 0)
        for ch in range(2 if name == "phase" else 1):
            span = (pulses - 1) * period // 100  # 10 MHz samples over pulses - 1 periods
            rows.append(
                f"PIO_B_WAVE case={name} channel={ch} clkdiv={divider} cycles={cycles} drive_ns={drive} "
                f"edges={2 * pulses} first=100 last={100 + span} high_min_ns={high - 100} "
                f"high_max_ns={high + 100} period_min_ns={period - 100} period_max_ns={period + 100} "
                "quantum_ns=100")
            for i in range((pulses - 1) // 1000):
                lo = clock + i * period
                hi = lo + period
                rows.append(
                    f"PIO_B_WINDOW case={name} channel={ch} i={i} intervals=1000 first_lo={w(lo)} "
                    f"first_hi={w(lo + 2)} last_lo={w(hi + 1)} last_hi={w(hi + 3)} sum_lo={period - 2} "
                    f"sum_hi={period + 4}")
        if name != "phase":
            rows.append(f"PIO_B_WAVE_END case={name} start={w(clock)} elapsed=100000 pass=1 safety=0xf dma=0x0")
        clock += 20_000_000
    rows += [
        f"PIO_B_PHASE first_ns=0 last_ns=0 uncertainty_ns=100 pulses=10001 start={w(clock)} elapsed=1000289 "
        "pass=1 safety=0xf dma=0x0",
        "PIO_B_GROUP sms=3 flags=0x7 completions=3 remaining=0x0 elapsed=65 dma=0x0",
        "PIO_B_GROUP sms=4 flags=0xf completions=4 remaining=0x0 elapsed=102 dma=0x0",
        f"PIO_B_END run={run} result=Ok(()) start={w(base)} end={w(base + 13_000_000)} safety=0xf dma=0x0 stack_free=848",
        f"PIO_B_STACK run={run} core=0 free=2040",
    ]
    return rows


def capture():
    rows = ["PIO_B_BOOT warm=0", "PIO_B_READY core=1 clk_hz=200000000 safety=0xf"]
    # Run 2 starts close to the 32-bit wrap, so its durations cross it.
    return "\n".join(rows + run_rows(1, 22_439_584) + run_rows(2, (1 << 32) - 5_000_000)) + "\n"


def run(text):
    with tempfile.TemporaryDirectory() as d:
        path = Path(d, "uart0.clean")
        path.write_text(text)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            verify.verify(path)
        return out.getvalue()


def replace_once(text, old, new):
    assert text.count(old) >= 1, old
    return text.replace(old, new, 1)


def without_rxunder(text):
    """Run 1 with SM1's RX underflow absent from both clears; the latched, retired and reset rows
    follow the clear, so only the check that the clear holds exactly that bit fails."""
    first, rest = text.split("PIO_B_BEGIN run=2", 1)
    first = first.replace("FDEBUG_CLEAR value=0x200", "FDEBUG_CLEAR value=0x0")
    first = first.replace("latched=0x1010301 retired=0x1010301", "latched=0x1010101 retired=0x1010101")
    first = replace_once(first, "target_reset=0x200", "target_reset=0x0")
    return first + "PIO_B_BEGIN run=2" + rest


def drop_first(text, prefix):
    lines = text.splitlines(keepends=True)
    index = next(i for i, line in enumerate(lines) if line.startswith(prefix))
    return "".join(lines[:index] + lines[index + 1:])


# Each mutation breaks one kind of check; REJECTED_BY names the message it must cause.
MUTATIONS = {
    "clock": lambda t: replace_once(t, "clk_hz=200000000", "clk_hz=100000000"),
    "safety at READY": lambda t: replace_once(t, "READY core=1 clk_hz=200000000 safety=0xf",
                                              "READY core=1 clk_hz=200000000 safety=0x7"),
    "one run": lambda t: t[:t.index("PIO_B_BEGIN run=2")],
    "END result": lambda t: replace_once(t, "result=Ok(())", "result=Err(Timeout)"),
    "END run number": lambda t: replace_once(t, "PIO_B_END run=1", "PIO_B_END run=2"),
    "END duration": lambda t: replace_once(t, "end=35439584", "end=60000000"),
    "END DMA": lambda t: replace_once(t, "safety=0xf dma=0x0 stack_free", "safety=0xf dma=0x1 stack_free"),
    "stack": lambda t: replace_once(t, "free=2040", "free=0"),
    "missing STACK": lambda t: drop_first(t, "PIO_B_STACK"),
    "duplicate STACK": lambda t: re.sub(r"^(PIO_B_STACK [^\n]*\n)", r"\1\1", t, count=1, flags=re.M),
    "FDEBUG clear": lambda t: replace_once(t, "FDEBUG_CLEAR value=0x200", "FDEBUG_CLEAR value=0x0"),
    "FDEBUG latched": lambda t: replace_once(t, "latched=0x1010301", "latched=0x1010300"),
    "FDEBUG order": lambda t: replace_once(
        t, "PIO_B_FDEBUG_CLEAR value=0x200\nPIO_B_FDEBUG latched=0x1010301 retired=0x1010301\n",
        "PIO_B_FDEBUG latched=0x1010301 retired=0x1010301\nPIO_B_FDEBUG_CLEAR value=0x200\n"),
    "FDEBUG_END neighbor": lambda t: replace_once(t, "neighbor_reset=0x0", "neighbor_reset=0x200"),
    "FDEBUG clear without SM1 RXUNDER": without_rxunder,
    "FDEBUG_END target": lambda t: replace_once(t, "target_reset=0x200", "target_reset=0x0"),
    "echo": lambda t: replace_once(t, "word=21", "word=20"),
    "FIFO count": lambda t: replace_once(t, "split=34 tx=33", "split=33 tx=34"),
    "FIFO join": lambda t: replace_once(t, "tx_16=33", "tx_16=32"),
    "FIFO order": lambda t: replace_once(t, "FIFO sm=1", "FIFO sm=2"),
    "FIFO missing": lambda t: drop_first(t, "PIO_B_FIFO sm=3"),
    "FIFO DREQ": lambda t: replace_once(t, "dreq=0x0", "dreq=0x1"),
    "wave edges": lambda t: replace_once(t, "edges=20000", "edges=19998"),
    "wave divider": lambda t: replace_once(t, "clkdiv=800:128", "clkdiv=800:0"),
    "wave high time": lambda t: replace_once(t, "high_max_ns=500100", "high_max_ns=501100"),
    "pindirs decay": lambda t: replace_once(t, "high_max_ns=49450", "high_max_ns=52100"),
    "wave period": lambda t: replace_once(t, "period_max_ns=1000100", "period_max_ns=1001100"),
    "missing wave": lambda t: drop_first(t, "PIO_B_WAVE case=side"),
    "missing window": lambda t: drop_first(t, "PIO_B_WINDOW case=10khz"),
    "window index": lambda t: replace_once(t, "case=1khz channel=0 i=1 ", "case=1khz channel=0 i=2 "),
    "window summary": lambda t: replace_once(t, "sum_lo=999998", "sum_lo=999997"),
    # Endpoints and summary agree, but the window is 20 us longer than 1,000 periods allow.
    "window bound": lambda t: re.sub(
        r"(case=1khz channel=0 i=0 intervals=1000 first_lo=\d+ first_hi=\d+ last_lo=)(\d+)"
        r"( last_hi=)(\d+) sum_lo=999998 sum_hi=1000004",
        lambda m: f"{m[1]}{int(m[2]) + 20000}{m[3]}{int(m[4]) + 20000} sum_lo=1019998 sum_hi=1020004",
        t, count=1),
    # Inside the int bounds and consistent, but 80,001..80,004 us excludes the 80,000 us period.
    "int window excludes the period": lambda t: re.sub(
        r"(case=int channel=0 i=0 intervals=1000 first_lo=(\d+) first_hi=)\d+(.*) sum_lo=79998",
        lambda m: f"{m[1]}{int(m[2]) - 1}{m[3]} sum_lo=80001", t, count=1),
    "int span": lambda t: replace_once(t, "edges=2002 first=100 last=800100", "edges=2002 first=100 last=800102"),
    "wave end": lambda t: replace_once(t, "elapsed=100000 pass=1", "elapsed=100000 pass=0"),
    "missing wave end": lambda t: drop_first(t, "PIO_B_WAVE_END case=int"),
    "phase skew": lambda t: replace_once(t, "first_ns=0 last_ns=0", "first_ns=100 last_ns=0"),
    # The two channels' first edges 20 samples apart, reported consistently: over 2 us.
    "phase skew bound": lambda t: replace_once(replace_once(
        t, "case=phase channel=1 clkdiv=1000:0 cycles=20 drive_ns=50000 edges=20002 first=100",
        "case=phase channel=1 clkdiv=1000:0 cycles=20 drive_ns=50000 edges=20002 first=120"),
        "first_ns=0 last_ns=0", "first_ns=2000 last_ns=0"),
    "phase pulses": lambda t: replace_once(t, "pulses=10001", "pulses=10000"),
    "group flags": lambda t: replace_once(t, "flags=0x7", "flags=0x3"),
    "group duration": lambda t: replace_once(t, "elapsed=65 ", "elapsed=1001 "),
    "missing group": lambda t: drop_first(t, "PIO_B_GROUP sms=4"),
}


# The message each mutation of GateB must be rejected with: the check it proves.
REJECTED_BY = {
    "clock": "READY needs",
    "safety at READY": "READY needs",
    "one run": "expected idle and loaded runs",
    "END result": "END result and run",
    "END run number": "END result and run",
    "END duration": "END duration",
    "END DMA": "END safety or DMA",
    "stack": "stack headroom",
    "missing STACK": "run 1: no STACK row",
    "duplicate STACK": "run 1: one BEGIN, END and STACK row each",
    "FDEBUG clear": "both FDEBUG clears",
    "FDEBUG latched": "FDEBUG latched/retired",
    "FDEBUG order": "FDEBUG row order",
    "FDEBUG_END neighbor": "neighbor_reset",
    "FDEBUG clear without SM1 RXUNDER": "run 1: cleared FDEBUG holds only SM1 RXUNDER",
    "FDEBUG_END target": "run 1: FDEBUG_END target_reset",
    "echo": "ECHO word",
    "FIFO count": "FIFO lifecycle counts",
    "FIFO join": "FIFO lifecycle counts",
    "FIFO order": "FIFO rows in SM order",
    "FIFO missing": "4 FIFO rows",
    "FIFO DREQ": "FIFO DREQ",
    "wave edges": "1khz channel 0 edges",
    "wave divider": "frac divider",
    "wave high time": "1khz high time",
    "pindirs decay": "pindirs high time",
    "wave period": "1khz period",
    "missing wave": "9 WAVE rows",
    "missing window": "40 WINDOW rows",
    "window index": "window index",
    "window summary": "summary differs",
    "window bound": "1khz window 1019998..1020004",
    "int window excludes the period": "excludes 80000",
    "int span": "int span",
    "wave end": "WAVE_END pass",
    "missing wave end": "7 WAVE_END rows",
    "phase skew": "PHASE first_ns differs",
    "phase skew bound": "PHASE first skew",
    "phase pulses": "PHASE pulses",
    "group flags": "GROUP of 3 flags",
    "group duration": "GROUP of 3 duration",
    "missing group": "2 GROUP rows",
}


class Bounds(unittest.TestCase):
    def test_the_pindirs_decay_is_the_firmwares(self):
        source = (LAB / "src/wave.rs").read_text()
        found = re.findall(r"const PINDIRS_DECAY_NS: \(u32, u32\) = \(([\d_]+), ([\d_]+)\);", source)
        self.assertEqual(len(found), 1, found)
        self.assertEqual(tuple(int(n) for n in found[0]), verify.PINDIRS_DECAY_NS)

    def test_the_derived_counts(self):
        self.assertEqual(verify.MODES, (34, 33, 33))
        self.assertEqual(sum(verify.CHANNELS.values()), 9)
        self.assertEqual(sum(verify.WINDOWS[n] * verify.CHANNELS[n] for n in verify.CASES), 40)


class GateB(unittest.TestCase):
    def test_accepts_the_fixture(self):
        out = run(capture())
        self.assertRegex(out, r"^PASS run=1 fifo=400 waves=7 phase=2 groups=2 begin_line=3 end_line=\d+\n"
                              r"PASS run=2 fifo=400 waves=7 phase=2 groups=2 ")

    def test_accepts_other_markers_and_noise(self):
        text = capture().replace("PIO_B_ECHO", "noise PIO_B_ECHO").replace("\n", "\n[ 1.0] printk\n", 1)
        run(text)

    def test_rejects_each_kind_of_bad_capture(self):
        good = capture()
        for name, mutate in MUTATIONS.items():
            with self.subTest(name):
                bad = mutate(good)
                self.assertNotEqual(bad, good)
                with self.assertRaisesRegex(ValueError, re.escape(REJECTED_BY[name])):
                    run(bad)
        self.assertEqual(set(MUTATIONS), set(REJECTED_BY))


if __name__ == "__main__":
    unittest.main()
