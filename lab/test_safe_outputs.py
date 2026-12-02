#!/usr/bin/env python3
"""lab/safe-outputs: static_check.py and verify.py on synthetic and firmware-format text."""
import importlib.util
import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

LAB = Path(__file__).parent / "safe-outputs"


def load(name):
    spec = importlib.util.spec_from_file_location(name, LAB / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


sc = load("static_check")
verify = load("verify")

NM = """10000000 T __rp1_resident_isram
10000000 00000100 T __rp1_p0_SysTick
10000100 00000040 T __rp1_p1_SysTick
10000140 00000020 t count_access
10000160 T __rp1_resident_isram_end
20001000 T __rp1_resident_text
20001000 00000010 t resident_helper
20001100 T __rp1_resident_text_end
20002000 00000010 t app::not_resident
20005000 00000004 r app::CONST
20006000 0000001c d app::rp1::safety::TABLE
20006020 00000018 d app::rp1::safety::OUTPUTS
20006040 00000040 d rp1_hal::safety::io::WORDS
20006080 00000004 d app::OTHER
10002000 00000008 b rp1_hal::safety::io::MONITOR
10002008 00000004 b rp1_hal::safety::io::MONITOR
2000c000 T __rp1_fixed_scratch_floor
"""
SECTIONS = [(".isram", 0x10000000, 0x10000200), (".text.cold", 0x20001000, 0x20001200),
            (".text", 0x20002000, 0x20005000), (".rodata", 0x20005000, 0x20005100),
            (".shared", 0x20006000, 0x20006100), (".bss", 0x10002000, 0x10002100)]


def dis(*lines):
    return "\n".join(f"{a:08x}:\t0000 \t{insn}" for a, insn in lines)


def table_words(*words):
    """`read` of an image whose TABLE holds `words`, then zeros."""
    data = b"".join(w.to_bytes(4, "little") for w in words).ljust(0x1c, b"\0")
    return lambda address, size: data[address - 0x20006000:][:size]


GOOD_TABLE = table_words(0x56050d00, 0x20006020, 3)


class StaticCheck(unittest.TestCase):
    def check(self, text, nm=NM, read=GOOD_TABLE, lab=False):
        errors, _, _ = sc.check(nm, text, SECTIONS, read, lab)
        return errors

    def test_branches_inside_or_into_the_resident_part_pass(self):
        text = dis((0x10000010, "bl\t10000140 <count_access>"), (0x10000020, "beq.n\t10000030 <x>"),
                   (0x10000104, "b.w\t20001000 <resident_helper>"), (0x10000110, "bx\tlr"))
        self.assertEqual(self.check(text), [])
        _, roots, reached = sc.check(NM, text, SECTIONS, GOOD_TABLE)
        self.assertEqual(roots["__rp1_p0_SysTick"], (0x10000000, 0x10000100))
        self.assertEqual(reached, 4)

    def test_a_call_out_of_the_resident_part_fails(self):
        for insn in ("bl\t20002000 <app::not_resident>", "b.w\t20002000 <tail>", "bne.w\t20002000 <x>"):
            errors = self.check(dis((0x10000010, insn)))
            self.assertTrue(any("leaves the resident part" in e for e in errors), insn)
            self.assertTrue(any("app::not_resident at 0x20002000 is reached" in e for e in errors), insn)

    def test_a_call_out_of_a_resident_helper_fails(self):
        text = dis((0x10000010, "bl\t20001000 <resident_helper>"), (0x20001004, "bl\t20002000 <app::not_resident>"))
        errors = self.check(text)
        self.assertTrue(any("0x20001004: bl leaves the resident part" in e for e in errors), errors)

    def test_an_indirect_branch_fails(self):
        for insn in ("blx\tr3", "bx\tr2", "ldr.w\tpc, [r0]", "mov\tpc, r1"):
            errors = self.check(dis((0x10000010, insn)))
            self.assertTrue(any("indirect branch" in e for e in errors), insn)
        # Also in a helper the handler calls.
        errors = self.check(dis((0x10000010, "bl\t10000140 <count_access>"), (0x10000144, "blx\tr0")))
        self.assertTrue(any("0x10000144: indirect branch" in e for e in errors), errors)

    def test_data_outside_the_resident_statics_fails(self):
        for low, high, place in ((0x5000, 0x2000, ".rodata"), (0x6080, 0x2000, ".shared")):
            text = dis((0x10000010, f"movw\tr4, #{low}"), (0x10000014, "ldr\tr0, [r1]"),
                       (0x10000018, f"movt\tr4, #{high}"))
            errors = self.check(text)
            self.assertTrue(any(f"in {place}, not a resident static" in e for e in errors), (place, errors))
        self.assertTrue(self.check(dis((0x10000040, ".word\t0x20005000"))))

    def test_resident_statics_the_link_page_and_registers_pass(self):
        lines = []
        for n, address in enumerate((0x20006040, 0x20006000, 0x10002008, 0x2000c050, 0x400d0064, 0xe000e018)):
            lines += [(0x10000010 + 8 * n, f"movw\tr{n}, #{address & 0xffff}"),
                      (0x10000014 + 8 * n, f"movt\tr{n}, #{address >> 16}")]
        self.assertEqual(self.check(dis(*lines)), [])

    def test_the_table_points_into_its_named_rows(self):
        self.assertEqual(self.check(""), [])
        errors = self.check("", read=table_words(0x56050d00, 0x2000500d, 1))
        self.assertTrue(any("not into OUTPUTS" in e for e in errors), errors)
        errors = self.check("", nm=NM.replace("app::rp1::safety::OUTPUTS", "app::anon"))
        self.assertTrue(any("expected one rp1::safety::OUTPUTS" in e for e in errors), errors)
        errors = self.check("", nm=NM.replace("20006000 0000001c d app::rp1::safety::TABLE", "20005000 0000001c r app::rp1::safety::TABLE"))
        self.assertTrue(any("TABLE at 0x20005000 is not in .shared" in e for e in errors), errors)

    def test_a_handler_outside_the_resident_isram_fails(self):
        errors = self.check("", nm=NM.replace("10000100 00000040 T __rp1_p1_SysTick", "20002000 00000040 T __rp1_p1_SysTick"))
        self.assertTrue(any("__rp1_p1_SysTick at 0x20002000 is not in the resident ISRAM" in e for e in errors))

    def test_missing_pieces_are_named(self):
        errors, _, _ = sc.check("", "", SECTIONS)
        self.assertIn("__rp1_p0_SysTick is missing", errors)
        self.assertNotIn("__rp1_safety_end is missing", errors)
        self.assertTrue(any("TABLE" in e for e in errors))

    def test_the_lab_places_its_force_measurements(self):
        nm = NM + "10000180 00000010 t app::force_in_isram\n20002010 00000010 t app::force_in_shared_sram\n"
        self.assertEqual(self.check("", nm=nm, lab=True), [])
        swapped = nm.replace("10000180 00000010 t app::force_in_isram", "20002020 00000010 t app::force_in_isram")
        errors = self.check("", nm=swapped, lab=True)
        self.assertIn("lab: force_in_isram is not one function in .isram", errors)

    def test_objdump_without_raw_bytes_is_read(self):
        text = sc.raw_insn("10000010:\tbl\t20002000 <out>")
        self.assertEqual(list(sc.instructions(text)), [(0x10000010, "bl", "20002000 <out>")])


def firmware_formats():
    """{kind: format string} of every SAFE_ line the firmware prints (from its source)."""
    formats = {}
    for source in (LAB / "src").glob("*.rs"):
        for fmt in re.findall(r'"(SAFE_[A-Z0-9_]+[^"]*)\\n"', source.read_text()):
            kind = fmt.split()[0][len("SAFE_"):]
            formats.setdefault(kind, fmt)
    return formats


FORMATS = firmware_formats()
# A boot that passes: M = 2 µs, M' = 3 µs, W = 1 µs, W_r = 0.5 µs.
GOOD = {
    "START": dict(clk_hz=200000000, s_us=5000, p_us=20000),
    "PRE": dict(samples=90000, en_high=0, out_high=0, state=1, arm=1),
    "ARM": dict(armed="true", arm=1, to_armed_us=10000, samples=60000, en_low=0, out_with_en=30000,
                trip_done="true", blocked="true", trip_to_en_low_us=3),
    "M2": dict(done="true", w_sram_min=150, w_sram_max=200, w_isram_min=100, w_isram_max=120, wr_max=100,
               releases=120, m_max=400, m_prime_max=600, monitor_ticks=40000, backstop_ticks=40000),
    "OLD_DUTY": dict(first=2, blocked="true", second=3, samples=20000, en_high=19990, out_with_en=0),
    "OWNER_STALL": dict(arm=4, done="true", stall_to_en_low_us=29000, en_high_now=0, state=5, state_arm=4, reason=4),
    "MONITOR_STALL": dict(arm=5, stall_to_en_low_us=28000, state_at_resume=5, next_state=5, next_arm=5),
    "COLLIDE": dict(n=0, delay_us=1, tripped="true", late_en_high=0, state=5, arm=6),
    "END": {},
}


def render(kind, values):
    """The firmware's line for `kind` with `values` in place of its arguments."""
    fmt = FORMATS[kind]
    line = re.sub(r"([a-z_]+)=\{[A-Za-z_]*\}", lambda m: f"{m.group(1)}={values[m.group(1)]}", fmt)
    return re.sub(r"\{\}", lambda m: str(values[re.search(r"([a-z_]+)=$", line[: m.start()]).group(1)]), line)


def release_stop(access, **over):
    v = dict(access=access, settled="true", stopped_at=access, began=1000, ended=201000, en_rose="false",
             rose=0, fell=0, en_high_now=0, state=5, arm=7)
    if access > verify.RELEASE_ACCESSES:
        v.update(stopped_at=0, state=3, en_high_now=1, en_rose="true", rose=500, fell=0)
    elif access >= 4:
        v.update(en_rose="true", rose=900, fell=29000)
    v.update(over)
    return render("RELEASE_STOP", v)


def full_boot(**changes):
    counts = verify.COUNTS["full"]
    lines = ["noise from the platform"]
    order = ["START", "PRE", "ARM", "M2", "OLD_DUTY", "OWNER_STALL", "MONITOR_STALL", "RELEASE_STOP", "COLLIDE", "M2", "END"]
    for kind in order:
        n = 1 if kind == "M2" else counts[kind]
        for i in range(n):
            if kind == "RELEASE_STOP":
                lines.append(release_stop(i // 3 + 1, **changes.get(kind, {})))
            else:
                lines.append(render(kind, {**GOOD[kind], **changes.get(kind, {})}))
    return "\n".join(lines) + "\n"


class Verify(unittest.TestCase):
    def test_every_firmware_line_has_a_format(self):
        for kind in ["START", "PRE", "ARM", "M2", "OLD_DUTY", "OWNER_STALL", "MONITOR_STALL", "RELEASE_STOP",
                     "COLLIDE", "END", "END_BEGIN", "END_RESULT"]:
            self.assertIn(kind, FORMATS)

    def test_a_good_boot_passes(self):
        lines, ok = verify.verify(full_boot())
        self.assertTrue(ok, "\n".join(lines))
        self.assertEqual(lines[-1], "result=PASS")

    def test_each_broken_row_fails(self):
        for change, row in [
            ({"PRE": {"en_high": 1}}, "PRE"),
            ({"ARM": {"trip_to_en_low_us": 52}}, "ARM"),
            ({"OLD_DUTY": {"out_with_en": 1}}, "OLD_DUTY"),
            ({"OWNER_STALL": {"stall_to_en_low_us": 31000}}, "OWNER_STALL"),
            ({"OWNER_STALL": {"reason": 3}}, "OWNER_STALL"),
            ({"MONITOR_STALL": {"next_state": 3}}, "MONITOR_STALL"),
            ({"MONITOR_STALL": {"stall_to_en_low_us": 30100}}, "MONITOR_STALL"),
            ({"RELEASE_STOP": {"state": 3}}, "RELEASE_STOP"),
            ({"COLLIDE": {"late_en_high": 1}}, "COLLIDE"),
        ]:
            lines, ok = verify.verify(full_boot(**change))
            self.assertFalse(ok, change)
            self.assertIn(f"SAFE_VERIFY row={row} ", "\n".join(l for l in lines if "pass=0" in l), change)

    def test_the_stall_bounds_use_this_boots_m_and_w(self):
        # 20 + 10 ms + 2 × 2 µs + 1 µs + 50 µs = 30,055 µs.
        ok_line = full_boot(OWNER_STALL={"stall_to_en_low_us": 30055})
        self.assertTrue(verify.verify(ok_line)[1])
        self.assertFalse(verify.verify(full_boot(OWNER_STALL={"stall_to_en_low_us": 30056}))[1])

    def test_release_stop_judges_the_backstop_and_m4_cases(self):
        good = full_boot()
        # EN rose after the stall and fell later than W_r + slack.
        late_m4 = good.replace(release_stop(2), release_stop(2, en_rose="true", rose=201001, fell=201060))
        self.assertFalse(verify.verify(late_m4)[1])
        in_time = good.replace(release_stop(2), release_stop(2, en_rose="true", rose=201001, fell=201050))
        self.assertTrue(verify.verify(in_time)[1])
        # EN rose before and the backstop forced it too late; TIMER wraps between.
        wrap = good.replace(release_stop(5), release_stop(5, began=0xFFFF_FF00, rose=0xFFFF_FE00, fell=30000))
        self.assertFalse(verify.verify(wrap)[1])

    def test_counts_missing_m2_and_failure_lines_fail(self):
        text = full_boot()
        self.assertFalse(verify.verify(text.replace(render("COLLIDE", GOOD["COLLIDE"]) + "\n", "", 1))[1])
        self.assertFalse(verify.verify(text.replace("SAFE_M2", "SAFE_X2"))[1])
        self.assertFalse(verify.verify(text + "panicked at boom\n")[1])
        self.assertFalse(verify.verify(text.replace("trip_done=true", "trip_done=maybe"))[1])

    def test_a_terminal_image(self):
        lines = [render(k, GOOD[k]) for k in ("START", "PRE", "ARM", "M2")]
        lines.append(render("END_BEGIN", {"kind": "owner_panic", "arm": 2}))
        end = {"kind": "owner_panic", "end_to_en_low_us": 4, "en_high_now": 0, "state": 5}
        good = "\n".join(lines + [render("END_RESULT", end)])
        self.assertTrue(verify.verify(good + "\npanicked\n", "owner-panic")[1])
        late = "\n".join(lines + [render("END_RESULT", {**end, "end_to_en_low_us": 5100})])
        self.assertFalse(verify.verify(late, "owner-panic")[1])
        self.assertFalse(verify.verify(good, "full")[1])


class BootUart(unittest.TestCase):
    def capture(self, chunks, end_mono, rc=0):
        d = Path(tempfile.mkdtemp())
        c = d / "continuous"
        c.mkdir()
        raw, stamps, offset = b"", [], 0
        for ns, text in chunks:
            stamps.append({"port": 0, "offset": offset, "bytes": len(text), "monotonic_ns": ns})
            raw += text
            offset += len(text)
        (c / "uart0.raw").write_bytes(raw)
        (c / "timestamps.jsonl").write_text("\n".join(json.dumps(s) for s in stamps) + "\n")
        (c / "events.jsonl").write_text(json.dumps({"kind": "esp_command_end", "command": "force-boot", "rc": rc, "mono": end_mono}) + "\n")
        return d

    def test_only_bytes_after_the_force_boot_count(self):
        boot = self.capture([(1_000_000_000, b"SAFE_END\n"), (3_000_000_000, b"SAFE_START x\n")], 2.0)
        text, note = verify.boot_uart(boot)
        self.assertEqual(text, "SAFE_START x\n")
        self.assertEqual(note, "ignored_bytes_before_boot=9")

    def test_a_failed_force_boot_or_a_gap_is_unusable(self):
        self.assertIsNone(verify.boot_uart(self.capture([(1, b"x")], 0.0, rc=1))[0])
        boot = self.capture([(1, b"ab")], 0.0)
        (boot / "continuous" / "uart0.raw").write_bytes(b"abc")
        self.assertIsNone(verify.boot_uart(boot)[0])

    def test_the_runner_waits_for_the_last_line_of_its_image(self):
        boot = self.capture([(3_000_000_000, full_boot().encode())], 2.0)
        for image, done in (("full", 0), ("owner-panic", 1)):
            rc = subprocess.run([sys.executable, str(LAB / "verify.py"), "--boot", str(boot), "--image", image, "--done"]).returncode
            self.assertEqual(rc, done, image)
        out = subprocess.run([sys.executable, str(LAB / "verify.py"), "--boot", str(boot)], capture_output=True, text=True)
        self.assertEqual(out.returncode, 0, out.stdout)
        self.assertTrue(out.stdout.endswith("result=PASS\n"))


if __name__ == "__main__":
    unittest.main()
