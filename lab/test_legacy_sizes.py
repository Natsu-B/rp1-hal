#!/usr/bin/env python3
"""The trial edits and the parsing of legacy-sizes.py. Builds nothing."""
import importlib.util
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest import mock

REPO = Path(__file__).parents[1]
spec = importlib.util.spec_from_file_location("legacy_sizes", REPO / "lab/legacy-sizes.py")
tool = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tool)


def declaration(text):
    return tomllib.loads(text)["package"]["metadata"]["rp1"]


class Trials(unittest.TestCase):
    def test_every_legacy_manifest_is_measured(self):
        measured = {image.manifest for image in tool.IMAGES}
        self.assertEqual(set(tool.legacy_manifests(REPO)), measured)
        self.assertEqual(len(measured), 16)

    def test_migrated_manifests_meet_the_v3_link_rules(self):
        for manifest in tool.legacy_manifests(REPO):
            with self.subTest(manifest):
                before = declaration((REPO / manifest).read_text())
                after = declaration(tool.migrate_manifest((REPO / manifest).read_text()))
                self.assertNotIn("link_wake", after)
                self.assertIn("wait_timer", after["proc0"])
                cores = [after.get(c, {}) for c in ("proc0", "proc1")]
                self.assertEqual(sum(c.get("host_irq", False) for c in cores), 1)
                pin = after["startup_doorbell"]
                self.assertNotIn(pin, [c.get("doorbell") for c in cores])
                self.assertFalse(any(pin in c.get("gpio", []) for c in cores))
                # An alarm has one use.
                alarms = [a for c in cores for a in c.get("timer", [])]
                for core in cores:
                    wait = core.get("wait_timer")
                    if wait:
                        alarms.append(wait if isinstance(wait, str) else wait["alarm"])
                self.assertEqual(len(alarms), len(set(alarms)))
                # The endpoints stay, and the polled ones stay polled.
                for region in before["shm"]:
                    if region["kind"] == "ring":
                        region.setdefault("notify", "poll")
                self.assertEqual(before["shm"], after["shm"])
                # No key is tied to a feature: the link waits in every build.
                self.assertIsInstance(after["proc0"]["wait_timer"], str)

    def test_a_manifest_is_migrated_once(self):
        text = (REPO / "lab/pio-sm-parity/Cargo.toml").read_text()
        with self.assertRaises(ValueError):
            tool.migrate_manifest(tool.migrate_manifest(text))

    def test_the_crate_gets_the_link_wake_feature_once(self):
        for text in (
            'rp1-rt = { path = "../../rp1-rt" }\n',
            'rp1-rt = { path = "../../rp1-rt", default-features = false, features = ["a"] }\n',
        ):
            migrated = tool.migrate_crate(text)
            features = tomllib.loads(migrated)["rp1-rt"]["features"]
            self.assertEqual(features.count("link-wake"), 1)
            self.assertEqual(tool.migrate_crate(migrated), migrated)

    def test_the_startup_call_is_replaced(self):
        text = "rp1::link::enable(&mut sys.pcie, &mut p.TIMER_ALARM1, &mut p.irq.TIMER_1).unwrap();"
        migrated = tool.migrate_source(text)
        self.assertIn("enable_on_request(&mut sys.pcie, &mut p.irq.IO_BANK0,", migrated)
        self.assertNotIn("TIMER", migrated)
        self.assertTrue(migrated.endswith(".unwrap();"))
        self.assertEqual(tool.migrate_source("link::try_enable(pcie)"), "link::try_enable(pcie)")

    def test_every_migrated_image_has_an_edit_or_an_existing_v3_image(self):
        for image in tool.IMAGES:
            # irq-proof needs a port: it uses every alarm.
            if image.v3_args is not None or image.package == "irq-proof":
                continue
            with self.subTest(image.package):
                sources = list((REPO / "lab" / image.package / "src").glob("**/*.rs"))
                edited = [f for f in sources if tool.migrate_source(f.read_text()) != f.read_text()]
                self.assertTrue(edited)
                for file in edited:
                    migrated = tool.migrate_source(file.read_text())
                    self.assertNotIn("link::try_enable", migrated)
                    self.assertNotIn("__map_for_probe", migrated)


class Trial(unittest.TestCase):
    def test_a_relative_work_directory_gives_absolute_elf_paths(self):
        calls = []

        def fake_run(command, cwd=None, **_):
            calls.append((command, cwd))
            out = "STATIC: image 1/49152 B, ISRAM 2/8192 B, DSRAM 3/8192 B (" if "check" in command else ""
            return subprocess.CompletedProcess(command, 0, out, "")

        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(tool.subprocess, "run", fake_run):
            old = os.getcwd()
            os.chdir(tmp)
            try:
                for env in ({}, {"CARGO_TARGET_DIR": "out"}):
                    calls.clear()
                    with mock.patch.dict(os.environ, env):
                        if not env:
                            os.environ.pop("CARGO_TARGET_DIR", None)
                        tool.build(Path("trial"), "fw", ())
                    elfs = [c[0][-1] for c in calls if "check" in c[0] or "stack-paths" in c[0]]
                    self.assertEqual(len(elfs), 2)
                    for elf in elfs:
                        self.assertTrue(Path(elf).is_absolute(), elf)
                        self.assertIn(env.get("CARGO_TARGET_DIR", "target"), Path(elf).parts)
            finally:
                os.chdir(old)

    def test_the_manifest_check_reads_the_clone_that_is_measured(self):
        seen = []
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp) / "work"
            with (
                mock.patch.object(tool, "legacy_manifests", lambda repo: seen.append(Path(repo)) or []),
                mock.patch.object(tool, "IMAGES", []),
                mock.patch.object(tool.subprocess, "run", lambda *a, **k: work.mkdir(exist_ok=True)),
                mock.patch.object(sys, "argv", ["legacy-sizes.py", "--work", str(work)]),
                self.assertRaises(SystemExit),
            ):
                tool.main()
        self.assertEqual(seen, [work])

    def test_ci_legacy_builds_are_all_measured(self):
        ci = (REPO / ".github/workflows/ci.yml").read_text()
        wanted = set()
        for line in ci.splitlines():
            m = re.search(r"crate: ping-firmware,.*features: '?--features ([\w,-]+)'?,.*schema: '2'", line)
            if m and "legacy" in m[1].split(","):
                wanted.add(frozenset(m[1].split(",")))
        self.assertIn(frozenset({"legacy", "ping-test"}), wanted)
        measured = {
            frozenset(i.args[1].split(","))
            for i in tool.IMAGES
            if i.manifest.endswith("profiles/legacy.toml")
        }
        self.assertEqual(wanted, measured)

    def test_the_shm_firmware_trial_waits_for_the_v3_request_only(self):
        text = (REPO / "lab/shm-firmware/src/main.rs").read_text()
        migrated = tool.migrate_source(text)
        self.assertIn("enable_on_request", migrated)
        self.assertNotIn("SHM_REQUEST", migrated)
        self.assertIn("if !attempted {", migrated)


class Parsing(unittest.TestCase):
    CHECK = (
        "STATIC: image 25416/49152 B, ISRAM 2756/8192 B, DSRAM 2880/8192 B "
        "(64 + declared stacks [2816, 2048]), link page 576 B; 0 exclusive instructions checked\n"
    )

    def test_sizes(self):
        sizes = {"image": 25416, "isram": 2756, "dsram": 2880}
        self.assertEqual(tool.parse_check(self.CHECK), sizes)
        self.assertIsNone(tool.parse_check("STATIC: size budget image 1/2 B"))

    def test_the_check_prints_the_parsed_line(self):
        source = (REPO / "cargo-rp1/src/main.rs").read_text()
        self.assertIn("STATIC: image {}/49152 B, ISRAM {}/8192 B, DSRAM {}/8192 B (", source)

    def test_failures_keep_their_reason(self):
        overflow = (
            "rust-lld: error: section '.text' will not fit in region 'SRAM': "
            "overflowed by 100 bytes\n"
            "rust-lld: error: section '.rodata' will not fit in region 'SRAM': "
            "overflowed by 2532 bytes\n"
            "error: could not compile `fw`\n"
        )
        self.assertEqual(tool.parse_failure(overflow), "overflow SRAM +2532 B")
        compiler = "error[E0425]: cannot find `x`\nerror: aborting due to 1 previous error\n"
        self.assertEqual(
            tool.parse_failure(compiler), "not built (2 errors): cannot find `x`"
        )
        refused = "called `Result::unwrap()` on an `Err` value: \"no alarm\"\nerror: build\n"
        self.assertEqual(tool.parse_failure(refused), 'declaration refused: "no alarm"')
        self.assertEqual(tool.parse_failure(""), "failed without an error")

    def test_an_unanalyzed_stack_is_unknown(self):
        self.assertEqual(tool.parse_stack("stack_static=PASS s_plat=564 h57=440"), 564)
        # Above the margin: a failure, but the bound is known.
        self.assertEqual(tool.parse_stack("stack_static=FAIL reason=margin s_plat=800"), 800)
        self.assertEqual(
            tool.parse_stack("stack_static=FAIL reason=indirect at=f+0x1\n"),
            "UNKNOWN (indirect at=f+0x1)",
        )
        self.assertEqual(tool.parse_stack("error"), "UNKNOWN (stack-paths failed)")

    def test_a_row_never_invents_a_size(self):
        image = tool.Image("fw/Cargo.toml", "fw")
        small = {"image": 40000, "isram": 8000, "dsram": 4000, "stack": 564}
        large = dict(small, image=41000, isram=8100, stack="UNKNOWN")
        cells = [c.strip() for c in tool.row(image, small, large).split("|")[1:-1]]
        self.assertEqual(cells[-3:], ["+1000", "+100", "8152 / 92 / 4192"])
        self.assertIn("UNKNOWN", cells)
        self.assertEqual(cells[2], "migrated")
        for before, after in ((small, "overflow SRAM +1 B"), ("overflow SRAM +1 B", "x")):
            cells = [c.strip() for c in tool.row(image, before, after).split("|")[1:-1]]
            self.assertEqual(cells[-3:], ["-", "-", "-"])
            self.assertEqual(len(cells), tool.HEADER.splitlines()[0].count("|") - 1)

    def test_another_image_is_no_migration_cost(self):
        other = next(i for i in tool.IMAGES if i.package == "ping-firmware")
        small = {"image": 40000, "isram": 8000, "dsram": 4000, "stack": 564}
        large = dict(small, image=46856, isram=8100)
        cells = [c.strip() for c in tool.row(other, small, large).split("|")[1:-1]]
        self.assertEqual(cells[2], "another image")
        self.assertEqual(cells[-3:-1], ["(+6856)", "(+100)"])
        image = tool.Image("fw/Cargo.toml", "fw")
        results = [
            (other, small, large),
            (image, small, dict(small, image=40100)),
            (image, small, dict(small, image=40300)),
            (image, small, "overflow SRAM +1 B"),
        ]
        self.assertTrue(
            tool.summary(results).startswith("2 migrated images measured: image +100..+300 B.")
        )
        self.assertEqual(tool.summary(results[:1]), "no migrated image was measured")


if __name__ == "__main__":
    unittest.main()
