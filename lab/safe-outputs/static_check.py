#!/usr/bin/env python3
"""Static check of an image with `[package.metadata.rp1.safety]` (design §3.9 C-1, §5).

usage: static_check.py ELF [--lab]

From each root (the monitor and the backstop `__rp1_p0_SysTick` / `__rp1_p1_SysTick`, and the
terminal hook `__rp1_safety_end`), every function reached through direct branches and calls:

- lies in the resident part (`#[rp1_rt::resident]`: resident ISRAM or resident text); the two
  SysTick handlers in the resident ISRAM;
- has no indirect branch (`blx rN`, `bx rN` other than `bx lr`, a load or move to pc): every
  callee is then one of the reached functions. A conditional branch or call (`b<c>`, and `bl<c>`,
  `blx<c>`, `bx<c>`, `ldr<c> pc` in an IT block) counts as its unconditional form. A linker's
  long-branch thunk (`movw`/`movt` of one address into ip, `bx ip`, from the resident ISRAM to
  resident text) is a direct branch to that address;
- addresses data only in the resident statics (the gate's words, the table, its rows, each core's
  monitor and backstop state, the lab's counters), the link page and above, or registers. An
  address is a `movw`/`movt` (or `mov`/`movt`) pair or a literal word.

The generated table `rp1::safety::TABLE` and its rows `rp1::safety::OUTPUTS` are named statics
in `.shared`, and every address word of the table points into the rows.

With --lab, the lab's two W measurements run from where their names say (`force_in_isram` in
ISRAM, `force_in_shared_sram` in shared SRAM), and its stamp brackets (`time_force`,
`stamp_pair_cost`) run from ISRAM.

Prints `SAFETY_STATIC ok=1 ...` and exits 0, or names what failed and exits 1.
"""
import re
import struct
import subprocess
import sys

ROOTS = ("__rp1_p0_SysTick", "__rp1_p1_SysTick", "__rp1_safety_end")
SYSTICKS = ROOTS[:2]
RESIDENT = (
    ("__rp1_resident_isram", "__rp1_resident_isram_end"),
    ("__rp1_resident_text", "__rp1_resident_text_end"),
)
# The resident statics a handler may address (name suffixes of `nm -C`).
RESIDENT_DATA = (
    "safety::io::WORDS",
    "safety::io::MONITOR",
    "safety::io::BACKSTOP",
    "::rp1::safety::TABLE",
    "::rp1::safety::OUTPUTS",
    "safe_outputs::probe::STATS",
    "safe_outputs::probe::DUE",
    "safe_outputs::probe::ENTRY",
)
FIXED_FLOOR = "__rp1_fixed_scratch_floor"
INSN = re.compile(r"^\s*([0-9a-f]+):\s+(?:[0-9a-f]{4} ?){1,2}\s+(\S+)\s*(.*)$")
CONDITION = r"(?:eq|ne|cs|hs|cc|lo|mi|pl|vs|vc|hi|ls|ge|lt|gt|le|al)"
# A branch mnemonic: its unconditional form, an optional condition (`blne` in an IT block, `bne.w`)
# and an optional width.
BRANCH = re.compile(rf"^(blx|bl|bx|b|cbn?z)({CONDITION})?(\.[nw])?$")
TARGET = re.compile(r"(?:^|[\s,])([0-9a-f]{6,8})\b")
REG = re.compile(r"^(r\d+|sb|sl|fp|ip|lr|sp)\b")
# lld's Thumb range-extension thunk, named after its target.
THUNK = re.compile(r"^__Thumbv7ABSLongThunk_")


def symbols(nm_text):
    """[(name, address, size)] of `nm -S -C` output (size 0 without one). A name can appear
    more than once: the optimizer may split a static into one symbol per field."""
    table = []
    for line in nm_text.splitlines():
        parts = line.split(maxsplit=3)
        try:
            if len(parts) == 4 and len(parts[1]) == 8:
                table.append((parts[3], int(parts[0], 16), int(parts[1], 16)))
            elif len(parts) >= 3:
                address, _, name = line.split(maxsplit=2)
                table.append((name, int(address, 16), 0))
        except ValueError:
            pass
    return table


def instructions(objdump_text):
    """(address, mnemonic, operands) of each instruction or `.word`."""
    for line in objdump_text.splitlines():
        m = INSN.match(line)
        if m:
            yield int(m.group(1), 16), m.group(2), m.group(3).split("@")[0].strip()


def addresses(insns):
    """(at, address) built by `movw`/`mov` then `movt` on one register, and `.word` literals."""
    low = {}
    for at, mnemonic, operands in insns:
        if mnemonic == ".word":
            yield at, int(operands.split()[0], 16)
            continue
        base = re.sub(r"(eq|ne|cs|cc|mi|pl|hi|ls|ge|lt|gt|le)$", "", mnemonic.split(".")[0])
        reg = REG.match(operands)
        imm = re.search(r"#(-?\d+)", operands)
        if base in ("movw", "mov", "movs") and reg and imm:
            low[reg.group(1)] = int(imm.group(1)) & 0xFFFF
        elif base == "movt" and reg and imm:
            yield at, (int(imm.group(1)) & 0xFFFF) << 16 | low.pop(reg.group(1), 0)


def thunk_target(body):
    """The address a long-branch thunk's three instructions jump to, or None if `body` is not
    exactly `movw ip` / `movt ip` / `bx ip`."""
    if [m.split(".")[0] for _, m, _ in body] != ["movw", "movt", "bx"] or body[2][2].strip() != "ip":
        return None
    loaded = list(addresses(body))
    if len(loaded) != 1 or not all(o.startswith("ip,") for _, _, o in body[:2]):
        return None
    return loaded[0][1] & ~1


def unconditional(mnemonic):
    """The mnemonic without its condition and width (`blxne` -> `blx`, `ldrne.w` -> `ldr`)."""
    m = BRANCH.match(mnemonic)
    if m:
        return m.group(1)
    return re.sub(rf"{CONDITION}$", "", mnemonic.split(".")[0])


def direct(mnemonic, operands):
    """A branch or call to an address (with or without a condition); `cbz`/`cbnz` name a
    register first, `bx` and `blx rN` none."""
    base = unconditional(mnemonic) if BRANCH.match(mnemonic) else None
    if base in ("cbz", "cbnz"):
        return True
    return base in ("b", "bl", "blx") and not REG.match(operands)


def indirect(mnemonic, operands):
    base = unconditional(mnemonic)
    if base in ("blx", "bx") and REG.match(operands):
        return not (base == "bx" and operands.startswith("lr"))
    if base in ("ldr", "mov") and re.match(r"pc\b", operands):
        return True
    return False


class Image:
    def __init__(self, nm_text, objdump_text, sections):
        self.entries = symbols(nm_text)
        # The first entry of each name (the roots and range marks are unique).
        self.syms = {}
        for name, address, size in self.entries:
            self.syms.setdefault(name, (address, size))
        self.insns = sorted(instructions(objdump_text))
        # [(name, start, end)] of the ELF's allocated sections.
        self.sections = sections
        self.functions = sorted(
            (a & ~1, a + size & ~1, name)
            for name, a, size in self.entries
            if size and any(start <= a & ~1 < end for _, start, end in self.code_sections())
        )

    def code_sections(self):
        return [s for s in self.sections if s[0] in (".isram", ".text.cold", ".text", ".boot")]

    def ranges(self):
        return [(self.syms[a][0], self.syms[b][0]) for a, b in RESIDENT if a in self.syms and b in self.syms]

    def resident(self, address):
        return any(lo <= address < hi for lo, hi in self.ranges())

    def function_at(self, address):
        for start, end, name in self.functions:
            if start <= address < end:
                return start, end, name
        return None

    def allowed_data(self, address):
        if address >= 0x4000_0000:
            return True
        floor = self.syms.get(FIXED_FLOOR, (0x2000_C000, 0))[0]
        if address >= floor and address < 0x3000_0000:
            return True
        if not any(start <= address < end for _, start, end in self.sections):
            return True
        if self.resident(address):
            return True
        for name, start, size in self.entries:
            if size and start <= address < start + size and name.endswith(RESIDENT_DATA):
                return True
        return False

    def section_of(self, address):
        return next((name for name, start, end in self.sections if start <= address < end), None)


def check(nm_text, objdump_text, sections, read=None, lab=False):
    """(errors, {root: (start, end)}, reached function count). `read(address, size)` returns
    the bytes of the image at an address (for the table)."""
    image = Image(nm_text, objdump_text, sections)
    errors = []
    if len(image.ranges()) != len(RESIDENT):
        errors.append("no resident range symbols")
    isram = image.ranges()[0] if image.ranges() else (0, 0)
    roots = {}
    for name in ROOTS:
        if name not in image.syms:
            # The terminal hook is often inlined into rp1-rt's `finish` (outside the resident
            # part, docs/safety.md §4); the SysTick handlers must exist.
            if name in SYSTICKS:
                errors.append(f"{name} is missing")
            continue
        address, size = image.syms[name]
        address &= ~1
        roots[name] = (address, address + size)
        if name in SYSTICKS and not (isram[0] <= address and address + size <= isram[1]):
            errors.append(f"{name} at {address:#x} is not in the resident ISRAM")
    reached = {}
    todo = list(roots.values())
    while todo:
        start, end = todo.pop()
        if start in reached:
            continue
        reached[start] = end
        if not (image.resident(start) and image.resident(end - 1 if end > start else start)):
            name = (image.function_at(start) or (0, 0, hex(start)))[2]
            errors.append(f"{name} at {start:#x} is reached from a root but is not resident")
        body = [i for i in image.insns if start <= i[0] < end]
        name = (image.function_at(start) or (0, 0, ""))[2]
        if THUNK.match(name):
            target = thunk_target(body)
            if target is None:
                errors.append(f"{name} at {start:#x} is not a movw/movt/bx ip thunk")
            else:
                if not image.resident(target):
                    errors.append(f"{start:#x}: {name} leaves the resident part for {target:#x}")
                callee = image.function_at(target)
                if callee:
                    todo.append(callee[:2])
            continue
        for at, mnemonic, operands in body:
            if indirect(mnemonic, operands):
                errors.append(f"{at:#x}: indirect branch {mnemonic} {operands}")
            if direct(mnemonic, operands):
                m = TARGET.search(operands)
                if not m:
                    continue
                target = int(m.group(1), 16)
                if start <= target < end:
                    continue
                if not image.resident(target):
                    errors.append(f"{at:#x}: {mnemonic} leaves the resident part for {target:#x}")
                callee = image.function_at(target)
                if callee:
                    todo.append(callee[:2])
        for at, address in addresses(body):
            if not image.allowed_data(address):
                errors.append(
                    f"{at:#x}: addresses {address:#x} in {image.section_of(address)}, not a resident static"
                )
    errors += check_table(image, read)
    if lab:
        placed = (("force_in_isram", ".isram"), ("force_in_shared_sram", ".text"), ("time_force", ".isram"),
                  ("stamp_pair_cost", ".isram"))
        for name, section in placed:
            hit = [a for n, a, size in image.entries if n.endswith("::" + name) and size]
            if len(hit) != 1 or image.section_of(hit[0] & ~1) != section:
                errors.append(f"lab: {name} is not one function in {section}")
    return errors, roots, len(reached)


def check_table(image, read):
    """TABLE and OUTPUTS are named statics in `.shared`; the table's address words point into
    the rows."""
    errors = []
    found = {}
    for suffix in ("::rp1::safety::TABLE", "::rp1::safety::OUTPUTS"):
        hits = [(n, a, size) for n, a, size in image.entries if n.endswith(suffix)]
        if len(hits) != 1:
            errors.append(f"expected one {suffix[2:]}, found {[n for n, _, _ in hits]}")
            continue
        (name, address, size), = hits
        if image.section_of(address) != ".shared":
            errors.append(f"{suffix[2:]} at {address:#x} is not in .shared")
        found[suffix] = (address, size)
    if len(found) == 2 and read:
        (table, table_size), (rows, rows_size) = found.values()
        for offset in range(0, table_size - table_size % 4, 4):
            (word,) = struct.unpack("<I", read(table + offset, 4))
            if image.section_of(word) and not rows <= word < rows + max(rows_size, 1):
                errors.append(f"TABLE word {offset} points to {word:#x} in {image.section_of(word)}, not into OUTPUTS")
    return errors


def tool(*args):
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout


def main():
    elf = sys.argv[1]
    lab = "--lab" in sys.argv[2:]
    nm = tool("arm-none-eabi-nm", "-S", "-C", elf)
    sections = []
    for line in tool("arm-none-eabi-objdump", "-h", elf).splitlines():
        parts = line.split()
        if len(parts) >= 7 and parts[0].isdigit() and int(parts[2], 16) and int(parts[3], 16):
            start = int(parts[3], 16)
            sections.append((parts[1], start, start + int(parts[2], 16)))
    dis = tool("arm-none-eabi-objdump", "-d", "-C", "--no-show-raw-insn", elf)
    data = {name: tool("arm-none-eabi-objdump", "-s", "-j", name, elf) for name in (".shared",)}

    def read(address, size):
        raw = b""
        for line in data[".shared"].splitlines():
            parts = line.split()
            if not parts or not re.fullmatch(r"[0-9a-f]{8}", parts[0]):
                continue
            base = int(parts[0], 16)
            chunk = bytes.fromhex("".join(p for p in parts[1:5] if re.fullmatch(r"[0-9a-f]{2,8}", p)))
            if base <= address < base + len(chunk) or raw:
                raw += chunk[max(0, address - base):]
            if len(raw) >= size:
                return raw[:size]
        return raw.ljust(size, b"\0")

    errors, roots, reached = check(nm, raw_insn(dis), sections, read, lab)
    for e in errors:
        print("SAFETY_STATIC_FAIL", e)
    sizes = " ".join(f"{n}={hi - lo}" for n, (lo, hi) in roots.items())
    print(f"SAFETY_STATIC ok={int(not errors)} reached={reached} {sizes}")
    sys.exit(1 if errors else 0)


def raw_insn(text):
    """objdump without raw bytes, rewritten to the form INSN reads (a placeholder opcode)."""
    out = []
    for line in text.splitlines():
        m = re.match(r"^\s*([0-9a-f]+):\s+(\S.*)$", line)
        out.append(f"{m.group(1)}:\t0000 \t{m.group(2)}" if m else line)
    return "\n".join(out)


if __name__ == "__main__":
    main()
