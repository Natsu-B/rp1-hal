#!/usr/bin/env python3
"""The lab check and `cargo rp1 check`'s safety-path rule agree on real images.

The fixtures under cargo-rp1/tests/fixtures/safety-path hold the sections, symbols, table words
and disassembly of saved release and opt-level "z" images and the expected walk (functions
reached, those not resident, the instructions that address data that is not resident, and those
that lower sp outside a prologue). cargo-rp1's `real_images_agree_with_the_lab_check` expects the same.
"""
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import static_check  # noqa: E402

FIXTURES = os.path.join(HERE, "..", "..", "cargo-rp1", "tests", "fixtures", "safety-path")
NOT_RESIDENT = re.compile(r"^(\S+) at 0x[0-9a-f]+ is reached from a root but is not resident$")
LEAVES = re.compile(r"^0x[0-9a-f]+: \S+ leaves the resident part for 0x[0-9a-f]+$")
FRAME = re.compile(r"^0x([0-9a-f]+): .* lowers sp outside a prologue that saves lr first$")
DATA = re.compile(r"^0x([0-9a-f]+): addresses 0x[0-9a-f]+ in (?:\S+|no section), not a resident static$")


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
    # Both checks know the same instructions.
    table = open(os.path.join(HERE, "..", "..", "cargo-rp1", "src", "mnemonic.rs")).read()
    table = table[table.index("const BASES"):]
    assert set(re.findall(r'"(\w+)"', table[:table.index("];")])) == static_check.KNOWN
    names = sorted(n[:-4] for n in os.listdir(FIXTURES) if n.endswith(".txt"))
    assert names, "no fixtures"
    for name in names:
        parts = load(os.path.join(FIXTURES, name + ".txt"))
        sections = [(n, int(s, 16), int(e, 16)) for n, s, e in (l.split() for l in parts["sections"])]
        nm = "\n".join(parts["symbols"])
        dis = static_check.raw_insn("\n".join(parts["disassembly"]))
        table = b"".join(int(word, 16).to_bytes(4, "little") for word in parts["table"])
        base = next(int(l.split()[0], 16) for l in parts["symbols"] if l.endswith("::rp1::safety::TABLE"))
        errors, _, reached = static_check.check(nm, dis, sections, lambda a, size: table[a - base:][:size])
        outside = sorted(m.group(1) for e in errors if (m := NOT_RESIDENT.match(e)))
        data = sorted(int(m.group(1), 16) for e in errors if (m := DATA.match(e)))
        frame = sorted(int(m.group(1), 16) for e in errors if (m := FRAME.match(e)))
        other = [e for e in errors if not any(p.match(e) for p in (NOT_RESIDENT, LEAVES, DATA, FRAME))]
        expect = parts["expect"]
        want_reached = int(next(l.split()[1] for l in expect if l.startswith("reached ")))
        want_outside = sorted(l.split()[1] for l in expect if l.startswith("outside "))
        want_data = sorted(int(l.split()[1], 16) for l in expect if l.startswith("data "))
        want_frame = sorted(int(l.split()[1], 16) for l in expect if l.startswith("frame "))
        assert reached == want_reached, (name, reached, want_reached)
        assert outside == want_outside, (name, outside, want_outside)
        assert data == want_data, (name, data, want_data)
        assert frame == want_frame, (name, frame, want_frame)
        assert not other, (name, other)
        print(f"ok {name}: reached={reached} outside={len(outside)} data={len(data)}")


if __name__ == "__main__":
    main()
