#!/usr/bin/env python3
"""Static check of an image with `[package.metadata.rp1.safety]` (design §3.9 C-1, §5).

usage: static_check.py ELF

- The monitor and the backstop (`__rp1_p0_SysTick`, `__rp1_p1_SysTick`) are in the resident
  part of ISRAM (`#[rp1_rt::resident(isram)]`).
- Neither branches or calls outside itself except into the resident part: the gate's code is
  inlined into them, so an application reload would leave them whole.
- The generated table (`rp1::safety::TABLE`) is in `.shared`.

Prints `SAFETY_STATIC ok=1 ...` and exits 0, or names what failed and exits 1.
"""
import re
import subprocess
import sys

HANDLERS = ("__rp1_p0_SysTick", "__rp1_p1_SysTick")
BRANCH = re.compile(r"^\s*([0-9a-f]+):\s+(?:[0-9a-f]{4} ?){1,2}\s+((?:bl|blx|b|b[a-z]{2})(?:\.[nw])?)\s+([0-9a-f]+)\b")


def symbols(nm_text):
    """{name: (address, size)} of `nm -S` output, with sections from `nm -A`-less lines."""
    table = {}
    for line in nm_text.splitlines():
        parts = line.split()
        if len(parts) == 4:
            address, size, _, name = parts
            table[name] = (int(address, 16), int(size, 16))
        elif len(parts) == 3:
            address, _, name = parts
            table.setdefault(name, (int(address, 16), 0))
    return table


def branches(objdump_text):
    """(address, mnemonic, target) of every direct branch."""
    for line in objdump_text.splitlines():
        m = BRANCH.match(line)
        if m:
            yield int(m.group(1), 16), m.group(2), int(m.group(3), 16)


def check(nm_text, objdump_text):
    syms = symbols(nm_text)
    errors = []
    ranges = []
    for start, end in (("__rp1_resident_isram", "__rp1_resident_isram_end"), ("__rp1_resident_text", "__rp1_resident_text_end")):
        if start not in syms or end not in syms:
            errors.append(f"no {start}..{end}")
            continue
        ranges.append((syms[start][0], syms[end][0]))
    resident = lambda a: any(lo <= a < hi for lo, hi in ranges)
    handlers = {}
    for name in HANDLERS:
        if name not in syms:
            errors.append(f"{name} is missing")
            continue
        address, size = syms[name]
        address &= ~1
        if not ranges or not (ranges[0][0] <= address and address + size <= ranges[0][1]):
            errors.append(f"{name} at {address:#x} is not in the resident ISRAM")
        handlers[name] = (address, address + size)
    for name, (lo, hi) in handlers.items():
        for at, mnemonic, target in branches(objdump_text):
            if lo <= at < hi and not lo <= target < hi and not resident(target):
                errors.append(f"{name}: {mnemonic} at {at:#x} leaves the resident part for {target:#x}")
    tables = [n for n in syms if re.search(r"::rp1::safety::TABLE$", n)]
    if len(tables) != 1:
        errors.append(f"expected one rp1::safety::TABLE, found {tables}")
    return errors, handlers


def main():
    elf = sys.argv[1]
    nm = subprocess.run(["arm-none-eabi-nm", "-S", "-C", elf], check=True, capture_output=True, text=True).stdout
    sections = subprocess.run(["arm-none-eabi-objdump", "-t", "-C", elf], check=True, capture_output=True, text=True).stdout
    dis = subprocess.run(["arm-none-eabi-objdump", "-d", "--no-show-raw-insn", "-j", ".isram", elf], check=True, capture_output=True, text=True).stdout
    errors, handlers = check(nm, raw_insn(dis))
    if not any(re.search(r"\s\.shared\s.*::rp1::safety::TABLE$", line) for line in sections.splitlines()):
        errors.append("rp1::safety::TABLE is not in .shared")
    for e in errors:
        print("SAFETY_STATIC_FAIL", e)
    sizes = " ".join(f"{n}={hi - lo}" for n, (lo, hi) in handlers.items())
    print(f"SAFETY_STATIC ok={int(not errors)} {sizes}")
    sys.exit(1 if errors else 0)


def raw_insn(text):
    """objdump without raw bytes, rewritten to the form BRANCH reads (a placeholder opcode)."""
    out = []
    for line in text.splitlines():
        m = re.match(r"^\s*([0-9a-f]+):\s+(\S.*)$", line)
        out.append(f"{m.group(1)}:\t0000 \t{m.group(2)}" if m else line)
    return "\n".join(out)


if __name__ == "__main__":
    main()
