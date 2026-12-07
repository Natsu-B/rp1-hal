#!/usr/bin/env python3
"""Host tests of lab/spi-tail/harness/verify-loaded.py on an invented boot directory."""

import base64
import contextlib
import gzip
import io
from pathlib import Path
import tempfile
import unittest

import labverify

verify = labverify.load(Path(__file__).parent / "spi-tail" / "harness" / "verify-loaded.py")
LO, HI = verify.launch_window()
PAD = " ".join(["50:0"] * 54)


def clock_trace(replies=100, status=0, overrun=0, sweeps=100):
    events = []
    for n in range(replies):
        stamp = 12_000_000 + 1_000 * n
        events.append(f"  kworker-1 [000] .... {stamp // 1_000_000}.{stamp % 1_000_000:06d}: scmi_xfer_begin: "
                      f"pt=14 msg_id=06 seq={n % 256:02x} transfer_id={n:x} poll=0")
        stamp += 40
        events.append(f"  kworker-1 [000] .... {stamp // 1_000_000}.{stamp % 1_000_000:06d}: scmi_xfer_end: "
                      f"pt=14 msg_id=06 seq={n % 256:02x} transfer_id={n:x} s={status}")
    encoded = base64.b64encode(gzip.compress(("\n".join(events) + "\n").encode())).decode()
    lines = [f"CLOCK_SWEEPS={sweeps}", "CLOCK_TRACE_BEGIN"]
    lines += [encoded[i:i + 76] for i in range(0, len(encoded), 76)]
    # The shell's job notification may land inside the encoded block.
    lines.insert(3, "[1]+  Done                    taskset -c 2 sh /tmp/clock-load.sh")
    lines += ["CLOCK_TRACE_END", f"overrun: {overrun}", "dropped events: 0"]
    return "\n".join(lines) + "\n"


def mode_payload(mode, terminal, pads):
    deferred = mode == "deferred"
    rows = [f"LOAD_BEGIN mode={mode} entries=10 requests=20 duplicates=0 spurious=0",
            "ATTR_PLATFORM irq=53 entries=0 worst_us=0", "ATTR_PLATFORM irq=57 entries=300 worst_us=40"]
    for irq, priority in ((21, "4"), (24, "4"), (27, "4"), (53, "0"), (57, "6")):
        rows += [f"ATTR_IRQ irq={irq} priority={priority} enabled=0", f"ATTR_IRQ irq={irq} priority={priority} enabled=1"]
    for instance in verify.INSTANCES:
        rows.append(f"TAIL_REG instance={instance} sys=200000000 baud=200 hz=1000000 depth=64 ctrlr0=0x800")
        hist = [0, 8950, 50] + [0] * 15
        rows.append(f"LOAD_LAUNCH instance={instance} lo={LO} hi={HI} min={LO + 10} max={HI - 10} outside=0")
        if deferred:
            rows.append(f"LOAD_RESULT instance={instance} hist={','.join(map(str, hist))} max_residual=2 failed=0 "
                        "irq57=0 deferred_entries=0 pending=12 scope_max=300")
            rows.append(f"LOAD_PENDING instance={instance} trial=40 start=4294967000 end=200")
        else:
            rows.append(f"LOAD_RESULT instance={instance} hist={','.join(map(str, hist))} max_residual=2 failed=0 "
                        "irq57=3 deferred_entries=0 pending=0 scope_max=0")
            trial = 8 * 7 + instance
            rows.append(f"ATTR_SAMPLE trial={trial} start=1000 returned=1500 irq57_count=1")
            rows.append(f"ATTR_ISR trial={trial} irq=57 entered=1100 exited=1130")
    rows.append(f"LOAD_END mode={mode} entries=210 requests=220 duplicates=0 spurious=0 gap_us=3000")
    rows += [f"PAD_STATE {window} {part} {PAD}" for window, part in pads]
    if mode == "default":
        rows.append("PAD_GATE window=campaign equal=1")
    return "\n".join(rows + [terminal]) + "\n"


def boot():
    return {
        "ready.payload": "\n".join([f"PAD_STATE window=init part=before {PAD}",
                                    f"PAD_STATE window=init part=after {PAD}", "SPI25_AWAIT_DEFAULT"]) + "\n",
        "default.payload": mode_payload("default", "SPI25_AWAIT_DEFERRED",
                                        [("window=campaign", "part=before"), ("window=campaign", "part=after")]),
        "deferred.payload": mode_payload("deferred", "SPI25_FINISHED",
                                         [("window=deferred", "part=before"), ("window=deferred", "part=after")]),
        "default-trace.txt": clock_trace(),
        "deferred-trace.txt": clock_trace(),
        "bringup.payload": f"PAD_STATE window=bringup part=only {PAD}\n",
        "phase.rc": "0\n",
    }


def proc1_boot():
    """A boot with the SPI tail fixture on proc1 (`--core 1`): proc0 serves SCMI, so the window
    counts no IRQ57 entry on this core and the observer reports how long proc1 masked interrupts."""
    rows = ["LOAD_CORE core=1", "LOAD_BEGIN mode=default entries=10 requests=20 duplicates=0 spurious=0",
            "LOAD_OBSERVER mask_us=100",
            "ATTR_PLATFORM irq=53 entries=0 worst_us=0", "ATTR_PLATFORM irq=57 entries=0 worst_us=0"]
    for irq in (21, 24, 27):
        rows += [f"ATTR_IRQ irq={irq} priority=4 enabled=0", f"ATTR_IRQ irq={irq} priority=4 enabled=1"]
    for instance in verify.INSTANCES:
        rows.append(f"TAIL_REG instance={instance} sys=200000000 baud=200 hz=1000000 depth=64 ctrlr0=0x800")
        rows.append(f"LOAD_LAUNCH instance={instance} lo={LO} hi={HI} min={LO + 10} max={HI - 10} outside=0")
        rows.append(f"LOAD_RESULT instance={instance} hist=0,8950,50{',0' * 15} max_residual=2 failed=0 "
                    "irq57=0 deferred_entries=0 pending=0 scope_max=0")
    rows.append("LOAD_END mode=default entries=10 requests=20 duplicates=0 spurious=0 gap_us=3000")
    rows += [f"PAD_STATE window=campaign {part} {PAD}" for part in ("part=before", "part=after")]
    rows += ["PAD_GATE window=campaign equal=1", "SPI25_FINISHED"]
    files = boot()
    for name in ("deferred.payload", "deferred-trace.txt"):
        del files[name]
    files["default.payload"] = "\n".join(rows) + "\n"
    return files


def run(files, core=None):
    with tempfile.TemporaryDirectory() as d:
        root = Path(d, "boot1")
        root.mkdir()
        for name, text in files.items():
            (root / name).write_text(text)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            good = verify.check(root, core)
        return good, out.getvalue()


def edit(name, old, new, count=1):
    def mutate(files):
        files = dict(files)
        assert old in files[name], (name, old)
        files[name] = files[name].replace(old, new, count)
        return files
    return mutate


def put(name, text):
    def mutate(files):
        return {**files, name: text}
    return mutate


def result(hist, worst):
    """The LOAD_RESULT prefix of instance 2 with an 18-bin histogram."""
    hist = hist + [0] * (18 - len(hist))
    return f"LOAD_RESULT instance=2 hist={','.join(map(str, hist))} max_residual={worst}"


GOOD_RESULT = result([0, 8950, 50], 2)
# Each mutation breaks one kind of check; REJECTED_BY names the FAIL line it must print.
MUTATIONS = {
    "payload not finished": edit("ready.payload", "SPI25_AWAIT_DEFAULT", "SPI25_AWAIT"),
    "two LOAD_BEGIN rows": edit("default.payload", "LOAD_BEGIN", "LOAD_BEGIN mode=default\nLOAD_BEGIN"),
    "too few IRQ57 entries": edit("default.payload", "LOAD_END mode=default entries=210", "LOAD_END mode=default entries=109"),
    "gap": edit("deferred.payload", "gap_us=3000", "gap_us=2000"),
    "PCIe reset entries": edit("default.payload", "irq=53 entries=0", "irq=53 entries=1"),
    "duplicate interrupt": edit("default.payload", "duplicates=0 spurious=0 gap", "duplicates=1 spurious=0 gap"),
    "changed IRQ priority": edit("default.payload", "irq=57 priority=6 enabled=1", "irq=57 priority=5 enabled=1"),
    "SPI clock": edit("default.payload", "instance=5 sys=200000000 baud=200", "instance=5 sys=200000000 baud=100"),
    "missing result": edit("deferred.payload", "LOAD_RESULT instance=5", "LOAD_RESULTS instance=5"),
    "default tail above its bound": edit("default.payload", GOOD_RESULT, result([0, 8900] + [0] * 7 + [100], 9)),
    "residual beyond max_residual": edit("default.payload", GOOD_RESULT, result([0, 8950, 49, 1], 2)),
    "trial count": edit("default.payload", GOOD_RESULT, result([0, 8949, 50], 2)),
    "a zero-residual sample": edit("default.payload", GOOD_RESULT, result([1, 8949, 50], 2)),
    "failed trial": edit("default.payload", "max_residual=2 failed=0 irq57=3", "max_residual=2 failed=1 irq57=3"),
    "launch outside the window": edit("default.payload", "outside=0", "outside=1"),
    "deferred tail above its bound": edit("deferred.payload", GOOD_RESULT, result([0, 8950, 0, 0, 50], 4)),
    "deferred handler entered": edit("deferred.payload", "irq57=0 deferred_entries=0", "irq57=0 deferred_entries=1"),
    "no IRQ57 witness": edit("default.payload", "ATTR_ISR trial=61 irq=57", "ATTR_ISR trial=61 irq=53"),
    "witness too long": edit("default.payload", "entered=1100 exited=1130", "entered=1100 exited=1141"),
    "pending scope too long": edit("deferred.payload", "start=4294967000 end=200", "start=4294967000 end=305"),
    "SCMI reply failed": put("default-trace.txt", clock_trace(status=-110)),
    "trace overrun": put("deferred-trace.txt", clock_trace(overrun=3)),
    "too few replies": put("default-trace.txt", clock_trace(replies=99)),
    "clock sweeps": put("default-trace.txt", clock_trace(sweeps=99)),
    "pad changed": edit("deferred.payload", "window=deferred part=after 50:0", "window=deferred part=after 51:0"),
    "pad differs from bring-up": put("bringup.payload", "PAD_STATE window=bringup part=only 51:0 "
                                     + PAD.split(" ", 1)[1] + "\n"),
    "pad gate": edit("default.payload", "equal=1", "equal=0"),
    "phase exit": put("phase.rc", "1\n"),
}
REJECTED_BY = {
    "payload not finished": "PAYLOAD_FAIL boot=boot1 mode=ready AssertionError",
    "two LOAD_BEGIN rows": "PAYLOAD_FAIL boot=boot1 mode=default AssertionError ('LOAD_BEGIN'",
    "too few IRQ57 entries": "PAYLOAD_FAIL boot=boot1 mode=default",
    "gap": "PAYLOAD_FAIL boot=boot1 mode=deferred",
    "PCIe reset entries": "PAYLOAD_FAIL boot=boot1 mode=default",
    "duplicate interrupt": "PAYLOAD_FAIL boot=boot1 mode=default",
    "changed IRQ priority": "PAYLOAD_FAIL boot=boot1 mode=default AssertionError (57,",
    "SPI clock": "PAYLOAD_FAIL boot=boot1 mode=default",
    "missing result": "PAYLOAD_FAIL boot=boot1 mode=deferred",
    "default tail above its bound": "LOAD_GATE boot=boot1 mode=default instance=2 n=9000 p99=9 max=9",
    "residual beyond max_residual": "instance=2 n=9000 p99=1 max=2 irq57=3 pending=0 scope_max=0 failed=0 FAIL",
    "trial count": "LOAD_GATE boot=boot1 mode=default instance=2 n=8999",
    "a zero-residual sample": "LOAD_GATE boot=boot1 mode=default instance=2 n=9000 p99=1 max=2",
    "failed trial": "failed=1 FAIL",
    "launch outside the window": "LOAD_GATE boot=boot1 mode=default instance=2 n=9000 p99=1 max=2 irq57=3",
    "deferred tail above its bound": "LOAD_GATE boot=boot1 mode=deferred instance=2 n=9000 p99=1 max=4",
    "deferred handler entered": "LOAD_GATE boot=boot1 mode=deferred instance=2",
    "no IRQ57 witness": "WITNESS_FAIL no in-scope IRQ57 stamp",
    "witness too long": "WITNESS_FAIL",
    "pending scope too long": "WITNESS_FAIL",
    "SCMI reply failed": "SCMI_REPLY_FAIL boot=boot1 mode=default",
    "trace overrun": "SCMI_REPLY_FAIL boot=boot1 mode=deferred AssertionError ['3', '0']",
    "too few replies": "SCMI_REPLY_FAIL boot=boot1 mode=default",
    "clock sweeps": "SCMI_REPLY_FAIL boot=boot1 mode=default",
    "pad changed": "BOOT_GATE_FAIL boot=boot1",
    "pad differs from bring-up": "BOOT_GATE_FAIL boot=boot1",
    "pad gate": "BOOT_GATE_FAIL boot=boot1",
    "phase exit": "BOOT_GATE_FAIL boot=boot1",
}

# The same, for a proc1 boot run with `--core 1`.
PROC1_MUTATIONS = {
    "reported core": edit("default.payload", "LOAD_CORE core=1", "LOAD_CORE core=0"),
    "IRQ57 entries on the tail core": edit("default.payload", "LOAD_END mode=default entries=10",
                                           "LOAD_END mode=default entries=11"),
    "masked longer than 160 us": edit("default.payload", "mask_us=100", "mask_us=161"),
    "ISR stamp on the non-owner path": edit("default.payload", "LOAD_END", "ATTR_ISR trial=58 irq=57 entered=1 "
                                            "exited=2\nLOAD_END"),
}
PROC1_REJECTED_BY = {
    "reported core": "PAYLOAD_FAIL boot=boot1 mode=default AssertionError",
    "IRQ57 entries on the tail core": "PAYLOAD_FAIL boot=boot1 mode=default AssertionError ({'mode': 'default'",
    "masked longer than 160 us": "PAYLOAD_FAIL boot=boot1 mode=default AssertionError",
    "ISR stamp on the non-owner path": "WITNESS_FAIL",
}


class VerifyLoaded(unittest.TestCase):
    def test_accepts_the_fixture(self):
        good, out = run(boot())
        self.assertTrue(good, out)
        self.assertNotIn("FAIL", out)
        self.assertEqual(out.count(" PASS\n"), 4, out)
        self.assertIn("SCMI_REPLY boot=boot1 mode=default n=100 max_us=40", out)

    def test_accepts_a_proc1_boot(self):
        good, out = run(proc1_boot(), core=1)
        self.assertTrue(good, out)
        self.assertNotIn("FAIL", out)
        self.assertEqual(out.count(" PASS\n"), 2, out)
        self.assertIn("SCMI_WINDOW boot=boot1 mode=default irq57=0 requests=0", out)

    def test_rejects_each_kind_of_bad_proc1_boot(self):
        self.assertEqual(set(PROC1_MUTATIONS), set(PROC1_REJECTED_BY))
        files = proc1_boot()
        for name, mutate in PROC1_MUTATIONS.items():
            with self.subTest(name):
                bad = mutate(files)
                self.assertNotEqual(bad, files)
                good, out = run(bad, core=1)
                self.assertFalse(good, out)
                self.assertIn(PROC1_REJECTED_BY[name], out)

    def test_rejects_each_kind_of_bad_boot(self):
        self.assertEqual(set(MUTATIONS), set(REJECTED_BY))
        files = boot()
        for name, mutate in MUTATIONS.items():
            with self.subTest(name):
                bad = mutate(files)
                self.assertNotEqual(bad, files)
                good, out = run(bad)
                self.assertFalse(good, out)
                self.assertIn(REJECTED_BY[name], out)


if __name__ == "__main__":
    unittest.main()
