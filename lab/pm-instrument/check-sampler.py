#!/usr/bin/env python3
"""Check the placement and call sites of the P-M calibration edge sampler."""

import re
import subprocess
import sys
from dataclasses import dataclass


@dataclass
class Instruction:
    size: int
    op: str
    args: str
    section: str


def read_elf(elf):
    listing = subprocess.check_output(["arm-none-eabi-objdump", "-t", "-d", "-w", "-C", elf], text=True)
    functions = {}
    instructions = {}
    section = ""
    for line in listing.splitlines():
        match = re.fullmatch(r"([0-9a-f]+)\s+\w\s+F\s+(\S+)\s+([0-9a-f]+) (.+)", line)
        if match:
            address, name, size, symbol = match.groups()
            functions.setdefault(symbol, []).append((int(address, 16), int(size, 16), name))
        if line.startswith("Disassembly of section "):
            section = line.removeprefix("Disassembly of section ").removesuffix(":")
        match = re.fullmatch(r"\s*([0-9a-f]+):\t([0-9a-f ]+)\t(\S+)\s*(.*)", line)
        if match:
            address, encoding, op, args = match.groups()
            size = len(encoding.replace(" ", "")) // 2
            instructions[int(address, 16)] = Instruction(size, op, args.split("@", 1)[0].strip(), section)
    return functions, instructions


def body(instructions, symbol):
    address, size, section = symbol
    end = address + size
    while address < end:
        insn = instructions.get(address)
        if not insn or insn.section != section or address + insn.size > end:
            raise ValueError(f"instruction at {address:#x} is missing or outside ELF section {section}")
        yield address, insn
        address += insn.size


def branch_address(args):
    return int(args.split()[0], 16)


def reaches_sampler(instructions, insn, sampler):
    if insn.op != "bl":
        return False
    target = branch_address(insn.args)
    if target == sampler:
        return True
    # The linker uses an absolute Thumb veneer for calls across the SRAM banks.
    movw, movt, jump = (instructions.get(target + offset) for offset in (0, 4, 8))
    if not (movw and movt and jump and movw.section == movt.section == jump.section):
        return False
    if (movw.op, movt.op, jump.op, jump.args) != ("movw", "movt", "bx", "ip"):
        return False
    if (movw.size, movt.size, jump.size) != (4, 4, 2):
        return False
    low = re.fullmatch(r"ip, #(\d+)", movw.args)
    high = re.fullmatch(r"ip, #(\d+)", movt.args)
    return bool(low and high and (int(high[1]) << 16 | int(low[1])) == (sampler | 1))


def check(elf):
    functions, instructions = read_elf(elf)
    try:
        sampler, = functions["pm_instrument::clock::edge"]
        caller, = functions["pm_instrument::clock::check"]
    except (KeyError, ValueError):
        raise ValueError("expected one clock::edge and one clock::check symbol") from None

    address, size, section = sampler
    if section != ".isram" or not size or not 0x10000000 <= address < address + size <= 0x10002000:
        raise ValueError(f"clock::edge at {address:#x} is outside ISRAM")

    # Check the whole leaf, including the back edge between a carried stamp and the closing stamp.
    code = dict(body(instructions, sampler))
    for pc, insn in code.items():
        op = insn.op.split(".")[0]
        if op in {"cbz", "cbnz"} or re.fullmatch(r"b(eq|ne|cs|cc|mi|pl|vs|vc|hi|ls|ge|lt|gt|le)?", op):
            if branch_address(insn.args.split(",")[-1]) not in code:
                raise ValueError(f"branch at {pc:#x} leaves clock::edge in .isram")
        elif not is_return(insn) and (
            op not in {"push", "pop", "ldr", "str", "strd", "add", "adds", "sub", "subs",
                       "mov", "movs", "movw", "movt", "mvn", "cmp", "yield", "nop"}
            or re.search(r"\b(pc|r15)\b", insn.args)
        ):
            raise ValueError(f"unexpected instruction in clock::edge at {pc:#x}: {insn.op} {insn.args}")
    if not is_return(code[max(code)]):
        raise ValueError("clock::edge can fall through its ELF symbol")

    calls = [pc for pc, insn in body(instructions, caller) if reaches_sampler(instructions, insn, address)]
    if len(calls) != 2:
        raise ValueError(f"expected 2 clock::check calls to the ISRAM sampler, found {len(calls)}")
    print(f"PM_SAMPLER PASS .isram {address:#x}..{address + size:#x}, "
          f"{len(code)} instructions, calls {' '.join(hex(pc) for pc in calls)}")


def is_return(insn):
    return (insn.op == "bx" and insn.args == "lr") or (
        insn.op.split(".")[0] == "pop" and insn.args.endswith("pc}")
    )


if __name__ == "__main__":
    try:
        check(sys.argv[1])
    except (ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"PM_SAMPLER FAIL {error}")
