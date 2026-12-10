#!/usr/bin/env python3
"""The lab check and `cargo rp1 check`'s safety-path rule agree on real images.

The fixtures under cargo-rp1/tests/fixtures/safety-path hold the sections, symbols and
disassembly of saved release and opt-level "z" images and the expected walk (functions reached,
those not resident). cargo-rp1's `real_images_agree_with_the_lab_check` expects the same.
"""
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import static_check  # noqa: E402

FIXTURES = os.path.join(HERE, "..", "..", "cargo-rp1", "tests", "fixtures", "safety-path")
NOT_RESIDENT = re.compile(r"^(\S+) at 0x[0-9a-f]+ is reached from a root but is not resident$")


def load(path):
    parts = {}
    part = None
    for line in open(path):
        line = line.rstrip("\n")
        if line.startswith("# "):
            part = line[2:]
            parts[part] = []
        else:
            parts[part].append(line)
    return parts


def main():
    names = sorted(n[:-4] for n in os.listdir(FIXTURES) if n.endswith(".txt"))
    assert names, "no fixtures"
    for name in names:
        parts = load(os.path.join(FIXTURES, name + ".txt"))
        sections = [(n, int(s, 16), int(e, 16)) for n, s, e in (l.split() for l in parts["sections"])]
        nm = "\n".join(parts["symbols"])
        dis = static_check.raw_insn("\n".join(parts["disassembly"]))
        errors, _, reached = static_check.check(nm, dis, sections)
        outside = sorted(m.group(1) for e in errors if (m := NOT_RESIDENT.match(e)))
        expect = parts["expect"]
        want_reached = int(next(l.split()[1] for l in expect if l.startswith("reached ")))
        want_outside = sorted(l.split()[1] for l in expect if l.startswith("outside "))
        assert reached == want_reached, (name, reached, want_reached)
        assert outside == want_outside, (name, outside, want_outside)
        print(f"ok {name}: reached={reached} outside={len(outside)}")


if __name__ == "__main__":
    main()
