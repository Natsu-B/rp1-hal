#!/usr/bin/env python3
"""Host tests of the I2C target verifier (lab/i2c-target/verify.py) on an invented boot."""

import contextlib
import io
import itertools
from pathlib import Path
import re
import unittest

import labverify

verify = labverify.load(Path(__file__).parent / "i2c-target" / "verify.py", "i2c_target_verify")


def row(phase, ctrl, khz, irq, kind):
    n = verify.COUNTS[kind]
    rx, tx, quiet = kind in (0, 2, 6), kind in (1, 2, 5), kind in (3, 4)
    values = dict(phase=phase, ctrl=ctrl, khz=khz, irq=irq, kind=kind, n=n, stops=0 if quiet else n,
                  nacks=n if kind == 3 else 0, rx_n=0, rx_max=0, rd_n=0, rd_max=0,
                  service_n=n if tx else 0, service_max=40 if tx else 0,
                  timeout_n=n if quiet else 0, timeout_max=12 if quiet else 0)
    if irq and rx:
        values.update(rx_n=n, rx_max=20)
    if irq and tx:
        values.update(rd_n=n, rd_max=21)
    # Controller 2 shares its core with the thread, so the thread-only maxima may be wider.
    extra = 30 if ctrl == 2 else 0
    for metric in ("rx", "rd", "service"):
        combined = values[metric + "_max"]
        values[metric + "_thread_max"] = combined + extra if combined else 0
    return "TARGET_ROW " + " ".join(f"{key}={values[key]}" for key in verify.KEYS)


def capture():
    lines = ["TARGET_BEGIN phase=0 requests=10", "TARGET_DONE phase=0 requests=10",
             "TARGET_BEGIN phase=1 requests=10", "TARGET_DONE phase=1 requests=25"]
    for key in itertools.product(range(2), (2, 3), (100, 400), range(2), range(len(verify.COUNTS))):
        lines.append(row(*key))
    for phase, ctrl in itertools.product(range(2), (2, 3)):
        lines.append(f"TARGET_TEN_BIT phase={phase} ctrl={ctrl} controller=1 target=1 wire=1")
    for phase, target, gc in itertools.product("01", "23", "01"):
        con = 0x2a4 if gc == "0" else 0x224
        lines.append(f"TARGET_REGS phase={phase} target={target} gc={gc} con={con} hold={0x3c003c} setup=51")
        for pair, sequences in verify.SEQUENCES.items():
            if pair == "GeneralCall" and gc == "0":
                continue
            for restart, sequence in enumerate(sequences):
                n = 1 if restart else 100
                raw = 0 if pair == "MissingStop" else (0x1000 if restart else 0x200)
                raw |= 0x800 if pair == "GeneralCall" else 0
                service = 300 if pair in ("WriteRead", "ReadWrite", "ReadRead") else 0
                lines.append(f"TARGET_BOUNDARY phase={phase} ctrl={target} gc={gc} pair={pair} restart={restart} "
                             f"n={n} raw_n={n} raw={raw} stops={1 if restart else 2 * n} sequence={sequence} "
                             f"service_us={service}")
    lines += ["TARGET_STRETCH phase=1 ctrl=2 scl_low_us=150 stops=1 service_us=180",
              "TARGET_STRETCH phase=1 ctrl=3 scl_low_us=150 stops=1 service_us=180"]
    return "\n".join(lines) + "\n"


def replace(old, new):
    def mutate(text):
        assert old in text, old
        return text.replace(old, new, 1)
    return mutate


def drop(prefix):
    def mutate(text):
        lines = text.splitlines(keepends=True)
        index = next(i for i, line in enumerate(lines) if line.startswith(prefix))
        return "".join(lines[:index] + lines[index + 1:])
    return mutate


def edit_row(prefix, old, new):
    """Replace `old` by `new` in the first line that starts with `prefix`."""
    def mutate(text):
        lines = text.splitlines(keepends=True)
        index = next(i for i, line in enumerate(lines) if line.startswith(prefix))
        assert old in lines[index], (old, lines[index])
        lines[index] = lines[index].replace(old, new, 1)
        return "".join(lines)
    return mutate


def chain(*mutations):
    def mutate(text):
        for one in mutations:
            text = one(text)
        return text
    return mutate


ROW = "TARGET_ROW phase=0 ctrl=2 khz=100 irq=1 kind="
BOUNDARY = "TARGET_BOUNDARY phase=0 ctrl=2 gc=0 pair="
# Each mutation breaks one kind of check; REJECTED_BY names the message it must cause.
MUTATIONS = {
    "malformed row": edit_row(ROW + "0", " n=", " count="),
    "duplicate row": lambda t: t + row(0, 2, 100, 1, 0) + "\n",
    "missing row": drop(ROW + "6"),
    "row count": edit_row(ROW + "0", "n=10000 stops=10000", "n=9999 stops=10000"),
    "row stops": edit_row(ROW + "0", "stops=10000", "stops=9999"),
    "row NACKs": edit_row(ROW + "3", "nacks=100", "nacks=99"),
    "row timeouts": edit_row(ROW + "4", "timeout_n=100", "timeout_n=0"),
    "timeout bound": edit_row(ROW + "4", "timeout_max=12", "timeout_max=51"),
    "service count": edit_row(ROW + "1", "service_n=10000", "service_n=9999"),
    # The thread-only maximum moves with the combined one, so only the bound itself is broken.
    "service bound": chain(edit_row(ROW + "1", "service_max=40 ", "service_max=1000 "),
                           edit_row(ROW + "1", "service_thread_max=70", "service_thread_max=1000")),
    "RX IRQ missing": edit_row(ROW + "0", "rx_n=10000 rx_max=20", "rx_n=0 rx_max=20"),
    "RX bound": chain(edit_row(ROW + "0", "rx_max=20", "rx_max=51"),
                      edit_row(ROW + "0", "rx_thread_max=50", "rx_thread_max=51")),
    "RX without IRQ": edit_row("TARGET_ROW phase=0 ctrl=2 khz=100 irq=0 kind=0", "rx_n=0", "rx_n=1"),
    "thread below combined": edit_row(ROW + "0", "rx_thread_max=50", "rx_thread_max=19"),
    "controller 3 thread differs": edit_row("TARGET_ROW phase=0 ctrl=3 khz=100 irq=1 kind=0",
                                            "rx_thread_max=20", "rx_thread_max=21"),
    "ten-bit rows": drop("TARGET_TEN_BIT phase=1 ctrl=3"),
    "ten-bit duplicate": replace("TARGET_TEN_BIT phase=0 ctrl=3", "TARGET_TEN_BIT phase=0 ctrl=2"),
    "ten-bit wire": replace("controller=1 target=1 wire=1", "controller=1 target=1 wire=0"),
    "CON readback": replace(f"gc=0 con={0x2a4}", f"gc=0 con={0x224}"),
    "SDA readback": replace("setup=51", "setup=50"),
    "missing register row": drop("TARGET_REGS phase=1 target=3 gc=1"),
    "boundary failure": lambda t: t + "TARGET_BOUNDARY_FAILURE phase=0\n",
    "malformed boundary": edit_row(BOUNDARY + "WriteWrite", "pair=WriteWrite", "pair=Write-Write"),
    "duplicate boundary": lambda t: t + next(l for l in t.splitlines() if l.startswith(BOUNDARY)) + "\n",
    "boundary count": edit_row(BOUNDARY + "WriteWrite restart=0", "raw_n=100", "raw_n=99"),
    "boundary raw status": edit_row(BOUNDARY + "WriteWrite restart=0", "raw=512", "raw=4096"),
    "general call bit": edit_row("TARGET_BOUNDARY phase=0 ctrl=2 gc=1 pair=GeneralCall", "raw=2560", "raw=512"),
    "boundary stops": edit_row(BOUNDARY + "WriteWrite restart=0", "stops=200", "stops=199"),
    "boundary sequence": edit_row(BOUNDARY + "WriteWrite restart=0", "sequence=1251225", "sequence=125125"),
    "read without service": edit_row(BOUNDARY + "WriteRead restart=0", "service_us=300", "service_us=0"),
    "write with service": edit_row(BOUNDARY + "WriteWrite restart=0", "service_us=0", "service_us=5"),
    "missing boundary": drop(BOUNDARY + "MissingStop"),
    "missing stretch": drop("TARGET_STRETCH phase=1 ctrl=3"),
    "stretch bound": replace("scl_low_us=150 stops=1 service_us=180", "scl_low_us=99 stops=1 service_us=180"),
    "stretch stops": replace("scl_low_us=150 stops=1", "scl_low_us=150 stops=2"),
    "phase marker": drop("TARGET_DONE phase=0"),
    "no SCMI traffic while loaded": replace("TARGET_DONE phase=1 requests=25", "TARGET_DONE phase=1 requests=10"),
}
REJECTED_BY = {
    "malformed row": "malformed row",
    "duplicate row": "unexpected or duplicate row (0, 2, 100, 1, 0)",
    "missing row": "missing rows [(0, 2, 100, 1, 6)]",
    "row count": ROW + "0",
    "row stops": ROW + "0",
    "row NACKs": ROW + "3",
    "row timeouts": ROW + "4",
    "timeout bound": ROW + "4",
    "service count": ROW + "1",
    "service bound": ROW + "1",
    "RX IRQ missing": ROW + "0",
    "RX bound": ROW + "0",
    "RX without IRQ": "TARGET_ROW phase=0 ctrl=2 khz=100 irq=0 kind=0",
    "thread below combined": ROW + "0",
    "controller 3 thread differs": "TARGET_ROW phase=0 ctrl=3 khz=100 irq=1 kind=0",
    "ten-bit rows": "ten-bit rows",
    "ten-bit duplicate": "unexpected ten-bit row 0 2",
    "ten-bit wire": "missing ten-bit wire result",
    "CON readback": "CON readback 0x224",
    "SDA readback": "SDA readback",
    "missing register row": "missing register rows {('1', '3', '1')}",
    "boundary failure": "TARGET_BOUNDARY_FAILURE",
    "malformed boundary": "malformed boundary row",
    "duplicate boundary": "unexpected or duplicate boundary row ('0', '2', '0', 'WriteWrite', '0')",
    "boundary count": BOUNDARY + "WriteWrite restart=0",
    "boundary raw status": BOUNDARY + "WriteWrite restart=0",
    "general call bit": "TARGET_BOUNDARY phase=0 ctrl=2 gc=1 pair=GeneralCall",
    "boundary stops": BOUNDARY + "WriteWrite restart=0",
    "boundary sequence": BOUNDARY + "WriteWrite restart=0",
    "read without service": BOUNDARY + "WriteRead restart=0",
    "write with service": BOUNDARY + "WriteWrite restart=0",
    "missing boundary": "missing boundary rows [('0', '2', '0', 'MissingStop', '0')]",
    "missing stretch": "missing or duplicate loaded stretch rows",
    "stretch bound": "stretch row 2 99 1 180",
    "stretch stops": "stretch row 2 150 2 180",
    "phase marker": "phase markers 0",
    "no SCMI traffic while loaded": "SCMI counters 10 10",
}


def run(text):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        verify.verify(text)
    return out.getvalue()


class I2cTarget(unittest.TestCase):
    def test_accepts_the_fixture(self):
        out = run(capture())
        self.assertIn("rows=112 upper_us=", out)
        self.assertIn("phase=1 scmi_requests=15", out)

    def test_reports_wide_thread_only_latency_without_failing(self):
        text = edit_row(ROW + "0", "rx_thread_max=50", "rx_thread_max=80")(capture())
        self.assertIn("thread-only over 50 us (0, 2, 100, 1, 0) rx: thread=80 combined=20", run(text))

    def test_rejects_each_kind_of_bad_capture(self):
        self.assertEqual(set(MUTATIONS), set(REJECTED_BY))
        good = capture()
        for name, mutate in MUTATIONS.items():
            with self.subTest(name):
                bad = mutate(good)
                self.assertNotEqual(bad, good)
                with self.assertRaisesRegex(ValueError, re.escape(REJECTED_BY[name])):
                    run(bad)

    def test_an_unexpected_register_row_fails(self):
        with self.assertRaises(KeyError):
            run(capture() + f"TARGET_REGS phase=0 target=2 gc=0 con={0x2a4} hold={0x3c003c} setup=51\n")


if __name__ == "__main__":
    unittest.main()
