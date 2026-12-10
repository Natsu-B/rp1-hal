#!/usr/bin/env python3
"""Fixture logs for the V7 image verifier."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

VERIFIER = Path(__file__).parent / "v7/verify.py"
# The previous image's ticks, received before the power cut.
PREVIOUS = b"proc0 tick 30\nproc0 tick 31\n"
# What the power cut leaves of the next tick line.
CUT_TICK = b"proc0 t\xe9"
PROBES = ("proc0 ready private=7 bss=0x0\nproc0 spi0 10000000 Hz id=[0, 0]\n"
          "proc1 ready private=7 bss=0x0\nproc1 temp_mc=67674\n")
PLAT = "PLAT_INIT ok=1 warm=0 ltssm_off=1\n"
LINK = "proc0 tick 18\nproc0 received 42\nproc0 tick 19\n"
EXAMPLE = PLAT + LINK
PROBED = PLAT + PROBES + LINK
CONSOLE = {
    "rpc.txt": "PING_RTT n=1000 failed=0 p50_us=13 p99_us=14 max_us=40\n"
               "EXAMPLE_END name=rpc result=PASS\n",
    "channel.txt": "CHANNEL_ECHO nonce=0x12345678\nEXAMPLE_END name=channel result=PASS\n",
    "status.txt": "RP1_STATUS epoch=2 shm=Ready pcie=Up scmi=Serving(requests=55)\n"
                  "RP1_CORE core=0 state=Running reason=0\nRP1_CORE core=1 state=Running reason=0\n"
                  "RP1_HEALTH Ok\n",
}


CLIENT = "timeout 30s '/guest/linux-ping' 1000"
HASHES = "cd '/guest' && sha256sum linux-ping linux-status"


def write_chunks(log, chunks, reboots, sends=(), plat_init=100.0):
    """UART0 as (receive time in ns, bytes) chunks. force-boot returns at each reboot time."""
    run = log / "continuous"
    run.mkdir()
    (run / "uart0.raw").write_bytes(b"".join(data for _, data in chunks))
    stamps, offset = [], 0
    for at, data in chunks:
        stamps.append({"port": 0, "offset": offset, "bytes": len(data), "monotonic_ns": at})
        offset += len(data)
    stamps.append({"port": 1, "offset": 0, "bytes": offset, "monotonic_ns": 1})
    (run / "timestamps.jsonl").write_text("".join(json.dumps(stamp) + "\n" for stamp in stamps))
    events = [{"utc": "u", "mono": mono, "kind": kind, "command": "force-boot", "rc": 0}
              for reboot in reboots for mono, kind in ((reboot - 12, "esp_command_start"),
                                                         (reboot, "esp_command_end"))]
    events += [{"utc": "u", "mono": plat_init + delay, "kind": "console_sendraw", "text": text}
               for delay, text in sends]
    events.insert(0, {"utc": "u", "mono": 1, "kind": "capture_start"})
    (run / "events.jsonl").write_text("".join(json.dumps(event) + "\n" for event in events))


def write_capture(log, uart0, sends, plat_init=100.0, before=PREVIOUS, reboots=None):
    """One chunk per line. The previous image's lines come before the reboot, 30 s before
    PLAT_INIT, the new image's lines after it, and the PLAT_INIT line at plat_init."""
    ns = lambda seconds: int(seconds * 1e9)
    chunks = [(ns(plat_init - 40), line) for line in before.splitlines(keepends=True)]
    at = plat_init - 5
    for line in uart0.splitlines(keepends=True):
        if at == plat_init - 5 and line.startswith("PLAT_INIT"):
            at = plat_init
        elif at == plat_init:
            at = plat_init + 20
        chunks.append((ns(at), line.encode()))
    write_chunks(log, chunks, [plat_init - 30] if reboots is None else reboots, sends, plat_init)


# Two captured peripherals boots of one counted run: the UART0 chunks with their receive times,
# and when force-boot returned. In the first the power cut broke off the previous image's
# 'proc0 tick 37' after 'proc0 t' and a byte with bit 7 set, which the new image's first line
# followed 33 s later. The two NUL bytes are the power cut and the power-on.
CUT_REBOOT = 731398.381232701
CUT = [
    (731386334617485, b"proc0 tick 32\n"),
    (731387326067927, b"proc0 tick 33\n"),
    (731388333582052, b"proc0 tick 34\n"),
    (731389325049123, b"proc0 tick 35\n"),
    (731390332526827, b"proc0 tick 36\n"),
    (731391323969328, b"proc0 t\xe9"),
    (731391331127114, b"\x00"),
    (731397337581218, b"\x00"),
    (731427496851801, b"hello from RP1 proc0\nEXAMPLE_END name=log result=PASS\n"),
    (731427608655161, b"EXAMPLE_END name=blinky"),
    (731427624602880, b" result=PASS\n"),
    (731427693664251, b"EXAMPLE_END name=interrupt result=PASS\nEXAMPLE_END name=spi result=PASS\n"
                      b"adc raw=[788, 784, 783] temperature_mc=71160\nEXAMPLE_END name=adc result=PASS\n"),
    (731427885497974, b"EXAMPLE_END name=pwm result=PASS\n"),
    (731427901529034, b"EXAMPLE_END name=i2c result=PASS\nUART1 READY\n"),
    (731428061457756, b"EXAMPLE_END name=uart result=PASS\n"),
]
WHOLE_REBOOT = 731120.879592825
WHOLE = [
    (731108529995933, b"proc0 tick 32\n"),
    (731109521239888, b"proc"),
    (731109537306601, b"0 tick 33\n"),
    (731110528849314, b"proc0 tick 34\n"),
    (731111536301782, b"proc0 tick 35\n"),
    (731112527853643, b"proc0 tick 36\n"),
    (731113535267054, b"proc0 tick 37\n"),
    (731113856766297, b"\x00"),
    (731119837611630, b"\x00"),
    (731150028863856, b"hello from RP1 proc0\nEXAMPLE_END name=log result=PASS\n"),
    (731150140762484, b"EXAMPLE_END name=blinky result=PASS\n"),
    (731150222150874, b"EXAMPLE_END name=interrupt result=PASS\nEXAMPLE_END name=spi result=PASS\n"
                      b"adc raw=[788, 784, 783] temperature_mc=71160\nEXAMPLE_END name=adc result=PASS\n"),
    (731150413626500, b"EXAMPLE_END name=pwm result=PASS\n"),
    (731150429644673, b"EXAMPLE_END name=i2c result=PASS\nUART1 READY\n"),
    (731150557626929, b"EXAMPLE_END name=uart result=PASS\n"),
]
PERIPHERAL_FILES = {
    "uart1-peer.log": "UART_PEER_ARMED\nUART_PEER_TX nonce=f94c212e1ec78c5c\nUART_PEER_END rc=0\n",
    "esp32-before.txt": "nrpiboot=release pwr_boot=release trace=disarmed\n"
                        "i2c_addr=0x2d rx=0 bytes=0 bad_frames=0 reads=0 preload_errors=0\nOK\n",
    "esp32-after.txt": "nrpiboot=release pwr_boot=release trace=disarmed\n"
                       "i2c_addr=0x2d rx=1 bytes=16 bad_frames=0 reads=2 preload_errors=0\nOK\n",
}
# The first chunk of the new image.
NEW = 8
HELLO = b"hello from RP1 proc0\n"
AFTER_HELLO = CUT[NEW][1][len(HELLO):]


def booted(chunks, reboot):
    return b"".join(data for at, data in chunks if at > reboot * 1e9)


class V7Fixtures(unittest.TestCase):
    def run_verifier(self, fixture, uart0, sends=((3, HASHES), (15, CLIENT)), capture=None, **console):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory)
            for name, text in {**CONSOLE, **console}.items():
                (log / name).write_text(text)
            if uart0 is not None:
                write_capture(log, uart0, sends, **(capture or {}))
            return subprocess.run([sys.executable, VERIFIER, fixture, log],
                                  capture_output=True, text=True)

    def passes(self, fixture, uart0, **capture):
        result = self.run_verifier(fixture, uart0, capture=capture)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(result.stdout.endswith(f"V7 {fixture} PASS\n"), result.stdout)

    def rejects(self, fixture, uart0, reason, capture=None, **console):
        result = self.run_verifier(fixture, uart0, capture=capture, **console)
        self.assertEqual(result.returncode, 1, (uart0, result.stdout))
        self.assertNotIn("PASS", result.stdout)
        self.assertIn(reason, result.stderr)

    def test_each_image_passes_only_its_own_row(self):
        self.passes("dual-core", EXAMPLE)
        self.passes("startup-probes", PROBED)
        self.rejects("dual-core", PROBED, "another image")
        self.rejects("dual-core", PROBES + EXAMPLE, "another image")
        self.rejects("startup-probes", EXAMPLE, "found 0")

    def test_every_probe_is_required_once_and_in_order(self):
        for line in PROBES.splitlines(keepends=True):
            with self.subTest(line=line):
                self.rejects("startup-probes", PROBED.replace(line, ""), "found 0")
                self.rejects("startup-probes", PROBED.replace(line, line + line), "found 2")
        first, second, *_ = PROBES.splitlines(keepends=True)
        self.rejects("startup-probes", PROBED.replace(first + second, second + first), "ordered")

    def test_wrong_probe_values_fail(self):
        for old, new in (("proc0 ready private=7", "proc0 ready private=8"),
                         ("proc1 ready private=7", "proc1 ready private=0"),
                         ("proc1 ready private=7 bss=0x0", "proc1 ready private=7 bss=0xb551007"),
                         ("10000000 Hz", "5000000 Hz"), ("id=[0, 0]", "id=[0]"),
                         ("temp_mc=67674", "temp_mc=none"), ("temp_mc=67674", "temp_mc=125001"),
                         ("received 42", "received 41"), ("ok=1", "ok=0")):
            with self.subTest(new=new):
                self.rejects("startup-probes", PROBED.replace(old, new), "uart0.raw")

    def test_a_conflicting_second_value_fails(self):
        self.rejects("startup-probes", PROBED + "proc0 ready private=8 bss=0x0\n", "found 2")
        for fixture, uart0 in (("dual-core", EXAMPLE), ("startup-probes", PROBED)):
            self.rejects(fixture, uart0 + "proc0 received 43\n", "found 2")
            self.rejects(fixture, uart0 + PLAT, "found 2")

    def test_link_start_and_faults(self):
        for fixture, uart0 in (("dual-core", EXAMPLE), ("startup-probes", PROBED)):
            self.rejects(fixture, uart0.replace("proc0 received 42\n", ""), "found 0")
            self.rejects(fixture, uart0.replace("tick 18", "tick 9"), "did not wait")
            self.rejects(fixture, uart0.replace("proc0 tick 18\n", ""), "did not wait")
            self.rejects(fixture, uart0 + "proc1 panic\n", "fault marker")
            self.rejects(fixture, "", "found 0")
            self.rejects(fixture, None, "uart0.raw")

    def test_start_up_lines_precede_the_first_tick(self):
        tick = "proc0 tick 18\n"
        early = PLAT + tick + PROBES + LINK.replace(tick, "")
        self.rejects("startup-probes", early, "a tick came before 'proc0 ready")
        *probes, last = PROBES.splitlines(keepends=True)
        self.rejects("startup-probes", PLAT + "".join(probes) + tick + last + LINK,
                     "a tick came before 'proc1 temp_mc")

    def test_the_first_client_starts_late(self):
        for fixture, uart0 in (("dual-core", EXAMPLE), ("startup-probes", PROBED)):
            self.assertIn("delay_s=15.000", self.run_verifier(fixture, uart0).stdout)
            for sends, reason in ((((9.9, CLIENT),), "9.900 s after"),
                                  (((3, "linux-status --health 1"), (15, CLIENT)), "3.000 s after"),
                                  (((3, HASHES),), "no client start")):
                self.rejects(fixture, uart0, reason, sends=sends)

    def test_wait_open_blocks_until_the_client_may_start(self):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory)
            write_capture(log, EXAMPLE, (), plat_init=time.monotonic() - 9)
            begin = time.monotonic()
            result = subprocess.run([sys.executable, VERIFIER, "wait-open", log],
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertRegex(result.stdout, r"^OPEN_ALLOWED utc=\S+ monotonic_ns=\d+ plat_init_ns=\d+\n$")
            self.assertGreaterEqual(time.monotonic() - begin, 1.9)

    def peripherals(self, chunks, reboots, mutate=None):
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory)
            for name, text in PERIPHERAL_FILES.items():
                (log / name).write_text(text)
            write_chunks(log, chunks, reboots)
            if mutate:
                mutate(log / "continuous")
            return subprocess.run([sys.executable, VERIFIER, "peripherals", log],
                                  capture_output=True, text=True)

    def peripherals_pass(self, chunks, reboots=(CUT_REBOOT,)):
        result = self.peripherals(chunks, reboots)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "V7 peripherals PASS\n")

    def peripherals_fail(self, chunks, reason, reboots=(CUT_REBOOT,), mutate=None):
        result = self.peripherals(chunks, reboots, mutate)
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertNotIn("PASS", result.stdout)
        self.assertIn(reason, result.stderr)

    def test_a_line_cut_before_the_reboot_is_not_judged(self):
        # Both captured boots pass, and the new image sent the same bytes in both.
        self.peripherals_pass(CUT)
        self.peripherals_pass(WHOLE, (WHOLE_REBOOT,))
        self.assertEqual(booted(CUT, CUT_REBOOT), booted(WHOLE, WHOLE_REBOOT))
        # Judged from the first byte, the cut line is glued to the hello line.
        self.peripherals_fail(CUT, "hello from RP1 proc0", (CUT[0][0] / 1e9 - 1,))

    def test_the_new_image_is_still_judged_exactly(self):
        # A corrupted, missing or repeated first line, a fault, or no new bytes at all.
        for data in (b"hellp from RP1 proc0\n" + AFTER_HELLO, AFTER_HELLO,
                     b"\xe9" + HELLO + AFTER_HELLO, HELLO + HELLO + AFTER_HELLO,
                     HELLO + AFTER_HELLO + b"proc0 panic\n"):
            with self.subTest(data=data):
                self.peripherals_fail(CUT[:NEW] + [(CUT[NEW][0], data)] + CUT[NEW + 1:], "uart0.raw: ")
        self.peripherals_fail(CUT[:NEW], "hello from RP1 proc0")

    def test_the_reboot_and_the_receive_times_are_required(self):
        self.peripherals_fail(CUT, "expected one force-boot, found 0", ())
        self.peripherals_fail(CUT, "expected one force-boot, found 2", (CUT_REBOOT - 60, CUT_REBOOT))
        for fixture, uart0 in (("dual-core", EXAMPLE), ("startup-probes", PROBED)):
            self.rejects(fixture, uart0, "expected one force-boot, found 0", capture={"reboots": []})
            self.rejects(fixture, uart0, "expected one force-boot, found 2", capture={"reboots": [50, 70]})

        def drop(name):
            return lambda run: (run / name).unlink()

        def rewrite(edit):
            def mutate(run):
                path = run / "timestamps.jsonl"
                stamps = [json.loads(line) for line in path.read_text().splitlines()]
                path.write_text("".join(json.dumps(stamp) + "\n" for stamp in edit(stamps)))
            return mutate

        def failed_reboot(run):
            path = run / "events.jsonl"
            path.write_text(path.read_text().replace('"rc": 0', '"rc": 1'))

        self.peripherals_fail(CUT, "force-boot returned 1", mutate=failed_reboot)
        self.peripherals_fail(CUT, "events.jsonl", mutate=drop("events.jsonl"))
        self.peripherals_fail(CUT, "timestamps.jsonl", mutate=drop("timestamps.jsonl"))
        # A chunk without its time, two times for one byte, a time going back, and bytes after
        # the last chunk.
        self.peripherals_fail(CUT, "no receive time for byte 70",
                              mutate=rewrite(lambda stamps: stamps[:5] + stamps[6:]))
        self.peripherals_fail(CUT, "no receive time for byte 80", mutate=rewrite(
            lambda stamps: stamps[:8] + [{**stamps[8], "offset": 79}] + stamps[9:]))
        self.peripherals_fail(CUT, "no receive time for byte 134", mutate=rewrite(
            lambda stamps: stamps[:9] + [{**stamps[9], "monotonic_ns": stamps[7]["monotonic_ns"]}] + stamps[10:]))
        self.peripherals_fail(CUT, "no receive time for byte 398",
                              mutate=rewrite(lambda stamps: [s for s in stamps if s["offset"] != 398 or s["port"]]))

    def test_old_bytes_received_after_the_reboot_are_judged(self):
        # The boundary is the receive time of a whole chunk. Old bytes in a chunk received
        # after force-boot returned stay in, alone or with new bytes, and fail the exact lines.
        cut, rest = CUT[:8], CUT[8:]
        late = int(CUT_REBOOT * 1e9) + 5_000_000
        self.peripherals_fail(cut + [(late, CUT_TICK)] + rest, "hello from RP1 proc0")
        self.peripherals_fail(cut + [(rest[0][0], CUT_TICK + rest[0][1])] + rest[1:], "hello from RP1 proc0")
        # A whole old line received late is one more line. It matches no required line, so it
        # neither replaces nor hides one, as a whole old line before the reboot did not.
        self.peripherals_pass(cut + [(late, b"proc0 tick 38\n")] + rest)
        # A harmless fragment at the same nanosecond as the reboot is ambiguous.
        self.peripherals_pass(cut + [(round(CUT_REBOOT * 1e9), CUT_TICK)] + rest)

    def test_the_dual_core_rows_ignore_a_line_cut_before_the_reboot(self):
        for fixture, uart0 in (("dual-core", EXAMPLE), ("startup-probes", PROBED)):
            with self.subTest(fixture=fixture):
                self.passes(fixture, uart0, before=PREVIOUS + CUT_TICK)
                # Judged from the first byte, PLAT_INIT is glued to the cut line.
                self.rejects(fixture, uart0, "found 0", capture={"before": PREVIOUS + CUT_TICK, "reboots": [1]})
                self.rejects(fixture, "\ufffd" + uart0, "found 0")
                # Every line after the reboot is the new image's, also before PLAT_INIT.
                self.rejects(fixture, "proc1 panic\n" + uart0, "fault marker")
                self.rejects(fixture, uart0.replace(PLAT, ""), "found 0")

    def test_ambiguous_fault_and_repeated_start_are_rejected(self):
        at = round(CUT_REBOOT * 1e9)
        for marker in (b"HardFault\n", b"HardFault", b"cutHardFault\n", HELLO):
            with self.subTest(marker=marker):
                self.peripherals_fail(CUT[:NEW] + [(at, marker)] + CUT[NEW:], "ambiguous")

    def test_fault_split_across_the_boundary_is_rejected(self):
        end = round(CUT_REBOOT * 1e9)
        self.peripherals_fail(
            CUT[:NEW] + [(end, b"Hard"), (end + 1, b"Fault\n")] + CUT[NEW:], "ambiguous fault"
        )

    def test_conflicting_peripherals_prefix_is_rejected(self):
        self.peripherals_fail(
            CUT + [(CUT[-1][0], b"adc raw=invalid\n")], "found 2"
        )

    def test_every_fixture_rejects_hard_fault(self):
        fault = "HardFault"
        self.peripherals_fail(CUT + [(CUT[-1][0], (fault + "\n").encode())], "fault marker")
        for fixture, uart0 in (("dual-core", EXAMPLE), ("startup-probes", PROBED)):
            self.rejects(fixture, uart0 + fault + "\n", "fault marker")

    def test_fault_detection_still_rejects_panicked_lines(self):
        message = "proc0 panicked at example.rs:42\n"
        self.peripherals_fail(CUT + [(CUT[-1][0], message.encode())], "fault marker")
        for fixture, uart0 in (("dual-core", EXAMPLE), ("startup-probes", PROBED)):
            self.rejects(fixture, uart0 + message, "fault marker")

    def test_key_value_fields_are_not_fault_markers(self):
        # a244: servo-observe prints `stalled=0`; the case-insensitive STALL matched it.
        fields = ("SOBS_P1_STEADY duty=low ticks=625 result=ok flags=0 stalled=0 n=64 words=f2fcfcbf\n"
                  "SOBS_P2_WINDOW w=0 stall_in_window=0 stall_at_done=0 stall_after=1 fault=0 panic=0\n")
        for fixture, uart0 in (("dual-core", EXAMPLE), ("startup-probes", PROBED)):
            self.passes(fixture, uart0 + fields)
        self.peripherals_pass(CUT + [(CUT[-1][0], fields.encode())])

    def test_stall_markers_still_reject(self):
        for marker in ("RELAY_STALL tx started=0x1 done=0x0", "DOWNIRQ_STALL ring=0 at=3 pending=1",
                       "SAFE_OWNER_STALL rep=0 arm=1", "FAULT core=0 pc=0x20000141 lr=0x0",
                       "proc1 stalled waiting for the ring", "proc0 fault", "proc0 panicked at x.rs:1"):
            with self.subTest(marker=marker):
                for fixture, uart0 in (("dual-core", EXAMPLE), ("startup-probes", PROBED)):
                    self.rejects(fixture, uart0 + marker + "\n", "fault marker")

    def test_probe_before_platform_init_counts_as_duplicate(self):
        first, *_ = PROBES.splitlines(keepends=True)
        self.rejects("startup-probes", first + PROBED, "found 2")

    def test_client_markers_are_still_required(self):
        for name, text in CONSOLE.items():
            for line in text.splitlines(keepends=True):
                self.rejects("dual-core", EXAMPLE, name, **{name: text.replace(line, "")})


if __name__ == "__main__":
    unittest.main()
