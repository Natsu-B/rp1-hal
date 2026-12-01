#!/usr/bin/env python3
"""Check what the linked reset path writes before it enables interrupts: the configurable-fault
priority (SHPR1), and SysTick stopped (SYST_CSR = 0) and its pending bit cleared (ICSR.PENDSTCLR)
before SysTick gets its priority (SHPR3), so a core restarted without a reset cannot take a
SysTick left running."""
import re
import subprocess
import sys


SYST_CSR = 0xE000E010
ICSR = 0xE000ED04
PENDSTCLR = 1 << 25
SHPR3_SYSTICK = 0xE000ED23
SYSTICK_PRIORITY = 2 << 5


def disassemble(elf, function):
    assembly = subprocess.check_output(
        ["arm-none-eabi-objdump", "--no-show-raw-insn", f"--disassemble={function}", elf],
        text=True,
    )
    instructions = re.findall(r"^\s*[0-9a-f]+:\s+([^\n@]+)", assembly, re.M)
    return [" ".join(insn.split()) for insn in instructions]


def stores(instructions):
    """The stores with known address and value, in program order, from a register model that
    knows only immediates (mov, movw, movt) and forgets a register any other instruction writes."""
    regs, out = {}, []
    for insn in instructions:
        op, _, args = insn.partition(" ")
        args = [a.strip() for a in args.replace("[", "").replace("]", "").split(",")]
        base = op.split(".")[0]
        if base in ("str", "strb") and len(args) >= 2:
            if len(args) > 2 and not args[2].startswith("#"):
                continue  # register offset: address unknown to this model
            offset = int(args[2].lstrip("#"), 0) if len(args) > 2 else 0
            if args[0] in regs and args[1] in regs:
                out.append((base, regs[args[1]] + offset, regs[args[0]]))
            continue
        if base in ("bl", "blx"):
            for r in ("r0", "r1", "r2", "r3", "ip", "lr"):
                regs.pop(r, None)
            continue
        if base in ("movw", "mov", "movs") and args[1].startswith("#"):
            regs[args[0]] = int(args[1].lstrip("#"), 0)
        elif base == "movt" and args[0] in regs:
            regs[args[0]] = (regs[args[0]] & 0xFFFF) | int(args[1].lstrip("#"), 0) << 16
        elif args and args[0] in regs and not base.startswith(("cmp", "it", "dsb", "isb", "b", "push", "pop", "st")):
            regs.pop(args[0])
    return out


def check_systick(elf):
    setup = disassemble(elf, "__rp1_setup_exceptions")
    call = next(i for i, x in enumerate(setup) if x.startswith("bl") and "__rp1_initialize" in x)
    if "cpsie i" in setup[:call] or "cpsie i" not in setup[call:]:
        raise ValueError("__rp1_initialize must run before interrupts are enabled")
    seen = stores(disassemble(elf, "__rp1_initialize"))
    wanted = [("str", SYST_CSR, 0), ("str", ICSR, PENDSTCLR), ("strb", SHPR3_SYSTICK, SYSTICK_PRIORITY)]
    positions = [seen.index(store) if store in seen else -1 for store in wanted]
    if -1 in positions or positions != sorted(positions):
        raise ValueError(f"SysTick must be stopped and unpended before its priority: {seen}")
    print("STARTUP_SYSTICK=PASS")


def check(elf):
    instructions = disassemble(elf, "__rp1_setup_exceptions")
    stores = [f"strb r2, [r1, #{offset}]" for offset in (12, 13, 14)]
    first = instructions.index(stores[0])
    actual = instructions[first - 1 : first + len(stores)]
    if actual != ["movs r2, #32", *stores]:
        raise ValueError(f"SHPR1 must configure all three faults at priority 1: {actual}")
    print("STARTUP_FAULT_PRIORITY=PASS")
    check_systick(elf)


if __name__ == "__main__":
    check(sys.argv[1])
