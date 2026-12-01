#!/usr/bin/env python3
"""Compare the code a handler reaches in two firmware ELFs, with addresses normalised.

    handler-identity.py BASE.elf NEW.elf [--root SYMBOL]... [--rename OLD=NEW]...
                        [--allow-location-lines]

The roots (default proc0's platform handlers: `__rp1_p0_PROC_MISC`, IRQ57, and
`__rp1_p0_PCIE_OUT`, IRQ53) and every function they reach are compared. A function is reached by
a direct branch (b, bl, cbz, cbnz), by loading its address (a literal-pool word or a movw/movt
pair), or through a constant that holds its address (a table of function pointers in a named or
anonymous object, followed to the depth below). Branch targets and loaded addresses are looked up
by address, so two functions with the same demangled name stay apart (the second is `name#2`).
Each function is disassembled with arm-none-eabi-objdump and normalised:

- a branch target becomes `<function+offset>`, or `<.+offset>` inside the function itself;
- a literal-pool word or a movw/movt pair whose value lies in an allocated section of the image
  becomes `symbol+offset`. A named object with contents (rodata, `.data` initial values,
  `.shared`) is followed by `{=hash}` of all its bytes. An anonymous constant (`.Lanon...`, named
  after a hash of the compilation unit) is named by its size and a hash of its bytes; a 16-byte
  constant shaped like a `core::panic::Location` is named `Location(file:line:column)`. In both
  hashes each aligned word that is an image address is normalised the same way, three levels
  deep. A value outside any symbol becomes the section and a hash of the bytes it points at, up
  to 16 and up to the next symbol (or the offset, in a section without contents): the size of
  an unnamed table is not in the ELF, and more bytes would take in unrelated constants;
- `@` comments are dropped.

What is compared, then: the code of every reached function, named data by its whole contents,
anonymous constants by their whole contents, and unnamed data by its first 16 bytes. A
`.bss` object has no contents and is compared by name and offset only. Vector tables are not
followed: the roots are given by name.

Values outside the image stay as they are: MMIO, the fixed link page (`.link`) and the fixed
scratch above the image, such as the SCMI shared memory. A long-branch thunk keeps its name, so a
call that gains or loses a thunk is a difference. A function of the machine outliner
(`OUTLINED_FUNCTION_<n>`) is named by a hash of its normalised body. `--rename OLD=NEW` replaces
text in the base image's symbol names, for a type that was renamed or gained a parameter on
purpose; each one is printed. `--allow-location-lines` accepts a function whose only difference is
the line number of a `Location` (code moved within a source file); the allowance and every
such function, with its difference, are printed.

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
DEFAULT_ROOTS = ["__rp1_p0_PROC_MISC", "__rp1_p0_PCIE_OUT"]
LOCATION = re.compile(r"Location\(([^():]+):(\d+):(\d+)\)")


class Elf:
    """Sections, function and object symbols, and the disassembly of one ELF. With `mask_lines`,
    the line of every `Location` reads `*`."""

    def __init__(self, path, mask_lines=False):
        self.path = path
        self.mask_lines = mask_lines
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
        self.index()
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

    def index(self):
        """Function keys by start address: the global name first, then the shortest one."""
        best = {}
        globals_ = {(a & ~1, n) for a, _, k, g, n in self.symbols if k == "F" and g}
        for key, (address, _) in self.functions.items():
            name = key.split("#", 1)[0]
            rank = ((address, name) not in globals_, len(key), key)
            if address not in best or rank < best[address][0]:
                best[address] = (rank, key)
        self.by_address = {address: key for address, (_, key) in best.items()}
        self.ranges = sorted((a, a + size, key) for key, (a, size) in self.functions.items()
                             if self.by_address[a] == key)

    def rename(self, change):
        """Applies `change` to every symbol name."""
        self.symbols = [(a, size, k, g, change(name)) for a, size, k, g, name in self.symbols]
        self.functions = {change(name): f for name, f in self.functions.items()}
        self.index()

    def section(self, value):
        for label, address, size, contents in self.sections:
            if address <= value < address + size:
                return label, address, contents
        return None

    def function(self, value):
        """The function key and offset of a code address, by address."""
        for start, end, key in self.ranges:
            if start <= value < end:
                return key, value - start
        return None

    def symbol(self, value, depth=3, found=None):
        """The symbol containing `value`: a function by address, else an object, global first,
        then the shortest name. A named object with contents gets `{=hash}` of its bytes. An
        anonymous constant (`.L...`, named after the compilation unit's hash) is named by its
        contents, with the image addresses in it normalised in turn (`depth` levels). Functions
        whose addresses the hashed bytes hold are added to `found`."""
        hit = self.function(value)
        if hit:
            return hit
        hits = [
            (not is_global, len(name), name, value - address, address, size)
            for address, size, kind, is_global, name in self.symbols
            if kind == "O" and address <= value < address + max(size, 1)
        ]
        if not hits:
            return None
        _, _, name, offset, address, size = min(hits)
        label, _, data = self.section(address)
        if name.startswith(".L"):
            location = self.location(address, size)
            if location:
                return location, offset
            name = f"{label}:anon[{size}:{self.contents(address, address + size, depth, found)}]"
        elif data is not None and size:
            name = f"{name}{{={self.contents(address, address + size, depth, found)}}}"
        return name, offset

    def location(self, address, size):
        """`Location(file:line:column)` if the 16 bytes at `address` are a `core::panic::Location`:
        a pointer to a `.rs` file name, its length, the line and the column."""
        if size != 16:
            return None
        _, base, data = self.section(address)
        if data is None:
            return None
        pointer, length, line, column = struct.unpack_from("<4I", data, address - base)
        placed = self.section(pointer)
        if placed is None or placed[2] is None or not 0 < length < 4096:
            return None
        text = placed[2][pointer - placed[1] : pointer - placed[1] + length]
        try:
            file = text.decode()
        except UnicodeDecodeError:
            return None
        if not file.endswith(".rs") or len(text) != length or "(" in file or ":" in file:
            return None
        return f"Location({file}:{'*' if self.mask_lines else line}:{column})"

    def contents(self, start, end, depth, found=None):
        """A hash of the bytes in `start..end`, with each aligned word that is an image address
        normalised (`depth` levels). Other bytes are hashed one by one, so the same bytes at
        another alignment (a string that moved by a byte) hash the same."""
        _, base, data = self.section(start)
        data = data[start - base : end - base] if data else b""
        out, i = [], 0
        while i < len(data):
            if (start + i) % 4 == 0 and i + 4 <= len(data):
                word = int.from_bytes(data[i : i + 4], "little")
                described = self.describe(word, depth - 1, found) if depth else None
                if described:
                    out.append(described)
                    i += 4
                    continue
            out.append(f"{data[i]:02x}")
            i += 1
        return hashlib.sha1(" ".join(out).encode()).hexdigest()[:12]

    def describe(self, value, depth=3, found=None):
        """`value` as a placement-independent string, or None if it is not in the image. A value
        that is the start of a function (with or without the Thumb bit) adds it to `found`."""
        placed = self.section(value)
        if placed is None:
            return None
        thumb = ""
        key = self.by_address.get(value & ~1)
        if key is not None:
            if found is not None:
                found.add(key)
            return f"{key}+0x0{'|1' if value & 1 else ''}"
        hit = self.symbol(value, depth, found)
        if hit is None and value & 1:
            hit, thumb = self.symbol(value & ~1, depth, found), "|1"
        if hit is not None:
            name, offset = hit
            return f"{name}+{offset:#x}{thumb}"
        label, start, contents = placed
        if contents is None:
            return f"{label}+{value - start:#x}"
        # Up to 16 bytes, ending where the next symbol or the section ends.
        limit = min(value + 16, start + len(contents))
        end = min([limit] + [a for a, *_ in self.symbols if value < a < limit])
        return f"{label}:{self.contents(value, end, depth, found)}"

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
                    hit = elf.function(target)
                    if hit:
                        callees.add(hit[0])
                    else:
                        hit = elf.symbol(target)
                    where = f"<{hit[0]}+{hit[1]:#x}>" if hit else f"<{target:#x}>"
                args = args[: m.start()] + where + args[m.end() :]
                counts["branch"] += 1
        elif op == ".word":
            value = int(args, 16)
            described = elf.describe(value, found=callees)
            if described:
                args = described
                counts["literal"] += 1
        elif op in ("movw", "movt"):
            reg, imm = [x.strip() for x in args.split(",", 1)]
            imm = int(imm.lstrip("#"), 0)
            if op == "movw":
                movw[reg] = (len(out), imm)
            elif reg in movw:
                index, low = movw.pop(reg)
                value = imm << 16 | low
                described = elf.describe(value, found=callees)
                if described:
                    out[index] = f"movw\t{reg}, #lo({described})"
                    args = f"{reg}, #hi({described})"
                    counts["movw/movt"] += 1
        out.append(f"{op}\t{args}".rstrip())
    callees.discard(name)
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


def compare(base_path, new_path, roots=DEFAULT_ROOTS, out=sys.stdout, renames=(),
            allow_location_lines=False):
    """`renames`: (old, new) text replacements in the base image's symbol names, for a type
    whose name changed on purpose. `allow_location_lines`: a function that differs only in the
    line of a `Location` counts as the same, and is printed."""
    def load(path, mask=False):
        elf = Elf(path, mask)
        if path == base_path:
            for old, replacement in renames:
                elf.rename(lambda name, old=old, replacement=replacement: name.replace(old, replacement))
        return elf

    for old, replacement in renames:
        print(f"RENAME {old} -> {replacement}", file=out)
    if allow_location_lines:
        print("ALLOW location lines: a function whose only difference is the line of a "
              "core::panic::Location is SAME, and each one is printed with its difference", file=out)
    base, new = load(base_path), load(new_path)
    a, b = reach(base, roots), reach(new, roots)
    masked = None
    different = 0
    raw_identical = 0
    allowed = 0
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
            if allow_location_lines:
                masked = masked or (load(base_path, True), load(new_path, True))
                if normalise(masked[0], name)[0] == normalise(masked[1], name)[0]:
                    allowed += 1
                    print(f"SAME {name} {where} LOCATION_LINES_ONLY", file=out)
                    for line in difflib.unified_diff(ta, tb, "base", "new", lineterm="", n=0):
                        print(f"  {line}", file=out)
                    continue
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
    lines = f" location_lines_only={allowed}" if allow_location_lines else ""
    print(
        f"RESULT {result} functions={total} raw_identical={raw_identical} different={different}{lines}",
        file=out,
    )
    return different == 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("base")
    parser.add_argument("new")
    parser.add_argument("--root", action="append", help=f"default: {' '.join(DEFAULT_ROOTS)}")
    parser.add_argument(
        "--rename",
        action="append",
        default=[],
        metavar="OLD=NEW",
        help="replace OLD with NEW in the base image's symbol names (printed)",
    )
    parser.add_argument(
        "--allow-location-lines",
        action="store_true",
        help="accept differences only in the line of a core::panic::Location (printed)",
    )
    args = parser.parse_args()
    roots = args.root or DEFAULT_ROOTS
    renames = [tuple(r.split("=", 1)) for r in args.rename]
    same = compare(args.base, args.new, roots, renames=renames,
                   allow_location_lines=args.allow_location_lines)
    sys.exit(0 if same else 1)


if __name__ == "__main__":
    main()
