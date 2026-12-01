#!/usr/bin/env python3
"""Compare the code a handler reaches in two firmware ELFs, with addresses normalised.

    handler-identity.py BASE.elf NEW.elf [--root SYMBOL]...

The root (default `__rp1_p0_PROC_MISC`, proc0's IRQ57) and every function it reaches are
compared. A function is reached by a direct branch to another symbol (b, bl, cbz, cbnz) or by
loading its address (a literal-pool word or a movw/movt pair). Each function is disassembled
with arm-none-eabi-objdump and normalised:

- a branch target becomes `<symbol+offset>`, or `<.+offset>` inside the function itself;
- a literal-pool word or a movw/movt pair whose value lies in an allocated section of the image
  becomes `symbol+offset`. An anonymous constant (`.Lanon...`, named after a hash of the
  compilation unit) is named by its size and a hash of its bytes, with the image addresses in
  them normalised the same way; a value outside any symbol becomes the section and a hash of
  the bytes it points at, up to 16 and up to the next symbol (or the offset, in a section
  without contents);
- `@` comments are dropped.

Values outside the image stay as they are: MMIO, the fixed link page (`.link`) and the fixed
scratch above the image, such as the SCMI shared memory. A long-branch thunk keeps its name, so a
call that gains or loses a thunk is a difference. A function of the machine outliner
(`OUTLINED_FUNCTION_<n>`) is named by a hash of its normalised body. `--rename OLD=NEW` replaces
text in the base image's symbol names, for a type that was renamed or gained a parameter on
purpose; each one is printed.

Prints one line per function and the result. Exit status 0 only for `RESULT IDENTICAL`: both
sides reach the same functions and each one is equal after normalising.
"""

import argparse
import difflib
import hashlib
import re
import struct
import subprocess
import sys

OBJDUMP = "arm-none-eabi-objdump"
SHF_ALLOC = 0x2
SHT_NOBITS = 8
# The link page is a fixed ABI area; values in it are constants, not placements.
FIXED_SECTIONS = {".link"}
BRANCH = re.compile(r"^(b|bl|blx|cbz|cbnz)(eq|ne|cs|hs|cc|lo|mi|pl|vs|vc|hi|ls|ge|lt|gt|le|al)?(\.[nw])?$")
TARGET = re.compile(r"\b([0-9a-f]+) <.*>$")
SYMBOL_LINE = re.compile(r"^([0-9a-f]{8}) (.{7}) (\S+)\t([0-9a-f]{8}) (.*)$")
INSN_LINE = re.compile(r"^\s*([0-9a-f]+):\t(.*)$")
OUTLINED = re.compile(r"OUTLINED_FUNCTION_\d+")


class Elf:
    """Sections, function and object symbols, and the disassembly of one ELF."""

    def __init__(self, path):
        self.path = path
        with open(path, "rb") as f:
            data = f.read()
        if data[:4] != b"\x7fELF" or data[4] != 1:
            raise SystemExit(f"{path}: not a 32-bit ELF")
        shoff, = struct.unpack_from("<I", data, 32)
        shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 46)
        headers = [struct.unpack_from("<10I", data, shoff + i * shentsize) for i in range(shnum)]
        strtab = headers[shstrndx]
        names = data[strtab[4] : strtab[4] + strtab[5]]
        self.sections = []
        for name, kind, flags, address, offset, size, *_ in headers:
            label = names[name : names.index(b"\0", name)].decode()
            if flags & SHF_ALLOC and size and label not in FIXED_SECTIONS:
                contents = None if kind == SHT_NOBITS else data[offset : offset + size]
                self.sections.append((label, address, size, contents))
        self.symbols = []
        for line in run([OBJDUMP, "-t", "-C", path]).splitlines():
            m = SYMBOL_LINE.match(line)
            if m and m[2][6] in "FO":
                address, size = int(m[1], 16), int(m[4], 16)
                name = m[5].strip().removeprefix(".hidden ")
                self.symbols.append((address, size, m[2][6], m[2][0] == "g", name))
        self.functions = {}
        for address, size, kind, _, name in sorted(self.symbols):
            if kind == "F" and size:
                key = name
                n = 1
                while key in self.functions and self.functions[key][0] != address & ~1:
                    n += 1
                    key = f"{name}#{n}"
                self.functions[key] = (address & ~1, size)
        self.lines = {}
        for line in run([OBJDUMP, "-d", "-C", "--no-show-raw-insn", path]).splitlines():
            m = INSN_LINE.match(line)
            if m:
                self.lines[int(m[1], 16)] = m[2]
        # The machine outliner numbers its functions in the order it makes them; name each by
        # its normalised body instead.
        outlined = {}
        for name in self.functions:
            if OUTLINED.fullmatch(name):
                text = "\n".join(normalise(self, name)[0])
                outlined[name] = f"OUTLINED[{hashlib.sha1(text.encode()).hexdigest()[:12]}]"
        self.rename(lambda name: OUTLINED.sub(lambda m: outlined.get(m[0], m[0]), name))

    def rename(self, change):
        """Applies `change` to every symbol name."""
        self.symbols = [(a, size, k, g, change(name)) for a, size, k, g, name in self.symbols]
        self.functions = {change(name): f for name, f in self.functions.items()}

    def section(self, value):
        for label, address, size, contents in self.sections:
            if address <= value < address + size:
                return label, address, contents
        return None

    def symbol(self, value, depth=3):
        """The symbol containing `value`: global first, then the shortest name. An anonymous
        constant (`.L...`, named after the compilation unit's hash) is named by its contents,
        with the image addresses in it normalised in turn (`depth` levels)."""
        hits = [
            (not is_global, len(name), name, value - address, address, size)
            for address, size, _, is_global, name in self.symbols
            if address <= value < address + max(size, 1)
        ]
        if not hits:
            return None
        _, _, name, offset, address, size = min(hits)
        if name.startswith(".L"):
            label, _, _ = self.section(address)
            name = f"{label}:anon[{size}:{self.contents(address, address + size, depth)}]"
        return name, offset

    def contents(self, start, end, depth):
        """A hash of the bytes in `start..end`, with each aligned word that is an image address
        normalised (`depth` levels)."""
        _, base, data = self.section(start)
        data = data[start - base : end - base] if data else b""
        out, i = [], 0
        while i < len(data):
            if (start + i) % 4 == 0 and i + 4 <= len(data):
                word = int.from_bytes(data[i : i + 4], "little")
                out.append((self.describe(word, depth - 1) if depth else None) or f"{word:#x}")
                i += 4
            else:
                out.append(f"{data[i]:02x}")
                i += 1
        return hashlib.sha1(" ".join(out).encode()).hexdigest()[:12]

    def describe(self, value, depth=3):
        """`value` as a placement-independent string, or None if it is not in the image."""
        placed = self.section(value)
        if placed is None:
            return None
        thumb = ""
        hit = self.symbol(value, depth)
        if hit is None and value & 1:
            hit, thumb = self.symbol(value & ~1, depth), "|1"
        if hit is not None:
            name, offset = hit
            return f"{name}+{offset:#x}{thumb}"
        label, start, contents = placed
        if contents is None:
            return f"{label}+{value - start:#x}"
        # Up to 16 bytes, ending where the next symbol or the section ends.
        limit = min(value + 16, start + len(contents))
        end = min([limit] + [a for a, *_ in self.symbols if value < a < limit])
        return f"{label}:{self.contents(value, end, depth)}"

    def body(self, name):
        start, size = self.functions[name]
        return [(a, self.lines[a]) for a in sorted(self.lines) if start <= a < start + size]

    def raw(self, name):
        start, size = self.functions[name]
        label, address, contents = self.section(start)
        return contents[start - address : start - address + size] if contents else b""


def run(command):
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout


def normalise(elf, name):
    """The normalised text of a function and the functions it reaches."""
    start, size = elf.functions[name]
    out, callees = [], set()
    movw = {}
    counts = {"branch": 0, "literal": 0, "movw/movt": 0}

    def reached(value):
        hit = elf.symbol(value & ~1)
        if hit and hit[0] in elf.functions and elf.functions[hit[0]][0] == value & ~1:
            callees.add(hit[0])

    for address, text in elf.body(name):
        text = text.split("@", 1)[0].split(";", 1)[0].rstrip()
        parts = text.split(None, 1)
        op, args = (parts + [""])[:2]
        if BRANCH.match(op):
            m = TARGET.search(args)
            if m:
                target = int(m[1], 16)
                if start <= target < start + size:
                    where = f"<.+{target - start:#x}>"
                else:
                    hit = elf.symbol(target)
                    where = f"<{hit[0]}+{hit[1]:#x}>" if hit else f"<{target:#x}>"
                    if hit and hit[0] in elf.functions:
                        callees.add(hit[0])
                args = args[: m.start()] + where + args[m.end() :]
                counts["branch"] += 1
        elif op == ".word":
            value = int(args, 16)
            described = elf.describe(value)
            if described:
                args = described
                counts["literal"] += 1
                reached(value)
        elif op in ("movw", "movt"):
            reg, imm = [x.strip() for x in args.split(",", 1)]
            imm = int(imm.lstrip("#"), 0)
            if op == "movw":
                movw[reg] = (len(out), imm)
            elif reg in movw:
                index, low = movw.pop(reg)
                value = imm << 16 | low
                described = elf.describe(value)
                if described:
                    out[index] = f"movw\t{reg}, #lo({described})"
                    args = f"{reg}, #hi({described})"
                    counts["movw/movt"] += 1
                    reached(value)
        out.append(f"{op}\t{args}".rstrip())
    return out, callees, counts


def reach(elf, roots):
    seen, todo, texts = set(), list(roots), {}
    while todo:
        name = todo.pop()
        if name in seen:
            continue
        seen.add(name)
        if name not in elf.functions:
            texts[name] = None
            continue
        text, callees, counts = normalise(elf, name)
        texts[name] = (text, counts)
        todo.extend(sorted(callees - seen))
    return texts


def compare(base_path, new_path, roots, out=sys.stdout, renames=()):
    """`renames`: (old, new) text replacements in the base image's symbol names, for a type
    whose name changed on purpose."""
    base, new = Elf(base_path), Elf(new_path)
    for old, replacement in renames:
        print(f"RENAME {old} -> {replacement}", file=out)
        base.rename(lambda name, old=old, replacement=replacement: name.replace(old, replacement))
    a, b = reach(base, roots), reach(new, roots)
    different = 0
    raw_identical = 0
    for name in sorted(set(a) | set(b)):
        if a.get(name) is None or b.get(name) is None:
            side = "ONLY_NEW" if a.get(name) is None else "ONLY_BASE"
            if name in roots and a.get(name) is None and b.get(name) is None:
                side = "MISSING"
            print(f"{side} {name}", file=out)
            different += 1
            continue
        (ta, ca), (tb, cb) = a[name], b[name]
        sa, sb = base.functions[name][1], new.functions[name][1]
        where = f"base={base.functions[name][0]:#x} new={new.functions[name][0]:#x} size={sa}/{sb}"
        if ta != tb:
            different += 1
            print(f"DIFFERENT {name} {where}", file=out)
            for line in difflib.unified_diff(ta, tb, "base", "new", lineterm="", n=2):
                print(f"  {line}", file=out)
            continue
        if base.raw(name) == new.raw(name):
            raw_identical += 1
            state = "RAW_IDENTICAL"
        else:
            state = "NORMALISED_IDENTICAL " + " ".join(f"{k}={v}" for k, v in cb.items())
        print(f"SAME {name} {where} {state}", file=out)
    total = len(set(a) | set(b))
    result = "DIFFERENT" if different else "IDENTICAL"
    print(
        f"RESULT {result} functions={total} raw_identical={raw_identical} different={different}",
        file=out,
    )
    return different == 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("base")
    parser.add_argument("new")
    parser.add_argument("--root", action="append", help="default: __rp1_p0_PROC_MISC")
    parser.add_argument(
        "--rename",
        action="append",
        default=[],
        metavar="OLD=NEW",
        help="replace OLD with NEW in the base image's symbol names (printed)",
    )
    args = parser.parse_args()
    roots = args.root or ["__rp1_p0_PROC_MISC"]
    renames = [tuple(r.split("=", 1)) for r in args.rename]
    sys.exit(0 if compare(args.base, args.new, roots, renames=renames) else 1)


if __name__ == "__main__":
    main()
