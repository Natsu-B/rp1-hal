#!/usr/bin/env python3
"""Check the hand-placed litmus roles of s1a-premises in a built ELF.

usage: check-roles.py ELF [--objdump-text FILE]

Every `s1p_*` role must (1) start with the same prologue as `s1p_nop` up to and including stamp 0
(`ldr r12, [r7]`), so the phase is measured at the same point in every role, (2) have exactly the
body below between stamp 0 and stamp 1 (`ldr r10, [r7]`), so the accesses under test are the
adjacent instructions the HW-BOUNDS gaps state, (3) sit in ISRAM (0x1000_0000..0x1000_2000), and
(4) have the table branch, the four sled entries and stamp 0 at word-aligned addresses, so every
fine step costs the same fetch (a branch to a 32-bit instruction at an odd halfword costs one more).
Prints ROLES_OK or the first difference and exits 1.
"""
import argparse
import re
import subprocess
import sys

# The bodies between the two stamps (objdump's ip/sl/fp written as r12/r10/r11).
LOOP_SA = ["mov r11,#0", "ldr r10,[r2]", "ldr lr,[r1]", "cmp r10,r5", "beq", "adds r11,r11,#1",
           "cmp r11,r9", "bcc", "str r10,[r0,#48]", "str lr,[r0,#52]", "str r11,[r0,#60]"]
LOOP_AS = ["mov r11,#0", "ldr r10,[r1]", "ldr lr,[r2]", "ldr r6,[r3]", "cmp r10,r4", "beq",
           "adds r11,r11,#1", "cmp r11,r9", "bcc", "str r10,[r0,#48]", "str lr,[r0,#52]",
           "str r6,[r0,#56]", "str r11,[r0,#60]"]
LOOP_EV = ["mov r11,#0", "ldr r10,[r8]", "ldr lr,[r2]", "ldr r6,[r1]", "cmp r10,r4", "beq",
           "adds r11,r11,#1", "cmp r11,r9", "bcs", "wfe", "b", "str r10,[r0,#48]", "str lr,[r0,#52]",
           "str r6,[r0,#56]", "str r11,[r0,#60]"]
BODIES = {
    "s1p_nop": [],
    "s1p_x_mp_sa": ["str r4,[r1]", "dsb sy", "str r5,[r2]"],
    "s1p_x_mp_sa_ctl": ["str r4,[r1]", "str r5,[r2]"],
    "s1p_x_mp_sa_swap": ["str r5,[r2]", "str r4,[r1]"],
    "s1p_x_mp_as": ["str r6,[r3]", "str r5,[r2]", "ldr r10,[r2]", "str r4,[r1]"],
    "s1p_x_mp_as_ctl": ["str r6,[r3]", "str r5,[r2]", "str r4,[r1]"],
    "s1p_x_mp_as_dsb": ["str r6,[r3]", "str r5,[r2]", "dsb sy", "str r4,[r1]"],
    "s1p_x_mp_as_swap": ["str r4,[r1]", "str r6,[r3]", "str r5,[r2]"],
    "s1p_x_mp_af": ["str r5,[r2]", "str r6,[r3]", "ldr r10,[r2]", "str r4,[r1]"],
    "s1p_x_mp_af_ctl": ["str r5,[r2]", "str r6,[r3]", "str r4,[r1]"],
    "s1p_x_mp_af_swap": ["str r4,[r1]", "str r5,[r2]", "str r6,[r3]"],
    "s1p_x_r": ["str r4,[r1]", "dsb sy", "str r5,[r2]", "ldr r10,[r2]", "str r10,[r0,#48]"],
    "s1p_x_r_ctl": ["str r4,[r1]", "str r5,[r2]"],
    "s1p_x_ev": ["str r4,[r1]", "dsb sy", "str r5,[r2]", "ldr r10,[r2]", "str r4,[r8]", "dsb sy", "sev"],
    "s1p_x_ev_ctl": ["str r4,[r1]", "str r5,[r2]", "str r4,[r8]", "sev"],
    "s1p_x_ev_swap": ["str r4,[r8]", "sev", "str r4,[r1]", "str r5,[r2]"],
    "s1p_y_mp_sa": LOOP_SA,
    "s1p_y_mp_as": LOOP_AS,
    "s1p_y_mp_af": ["mov r11,#0", "ldr r10,[r1]", "ldr r6,[r3]", "ldr lr,[r2]", "cmp r10,r4", "beq",
                    "adds r11,r11,#1", "cmp r11,r9", "bcc", "str r10,[r0,#48]", "str lr,[r0,#52]",
                    "str r6,[r0,#56]", "str r11,[r0,#60]"],
    "s1p_y_r": ["str r5,[r2]", "ldr r10,[r2]", "dsb sy", "ldr lr,[r1]", "str r10,[r0,#48]", "str lr,[r0,#52]"],
    "s1p_y_r_ctl": ["str r5,[r2]", "ldr lr,[r1]", "str lr,[r0,#52]"],
    "s1p_y_r_swap": ["ldr lr,[r1]", "str r5,[r2]", "ldr r10,[r2]", "str r10,[r0,#48]", "str lr,[r0,#52]"],
    "s1p_y_r_swap_gap": ["ldr lr,[r1]", "mov r11,#64", "subs r11,r11,#1", "bne", "str r5,[r2]",
                         "ldr r10,[r2]", "str r10,[r0,#48]", "str lr,[r0,#52]"],
    "s1p_y_ev": LOOP_EV,
    # Information only: the reversed order with a gap.
    "s1p_x_mp_sa_swap_g16": ["str r5,[r2]", "mov r11,#16", "subs r11,r11,#1", "bne", "str r4,[r1]"],
    "s1p_x_mp_sa_swap_g64": ["str r5,[r2]", "mov r11,#64", "subs r11,r11,#1", "bne", "str r4,[r1]"],
    "s1p_x_mp_af_swap_g16": ["str r4,[r1]", "mov r11,#16", "subs r11,r11,#1", "bne", "str r5,[r2]", "str r6,[r3]"],
    "s1p_x_mp_af_swap_g64": ["str r4,[r1]", "mov r11,#64", "subs r11,r11,#1", "bne", "str r5,[r2]", "str r6,[r3]"],
    "s1p_y_r_swap_g16": ["ldr lr,[r1]", "mov r11,#16", "subs r11,r11,#1", "bne", "str r5,[r2]",
                         "ldr r10,[r2]", "str r10,[r0,#48]", "str lr,[r0,#52]"],
}
STAMP0, STAMP1 = "ldr r12,[r7]", "ldr r10,[r7]"
ALIASES = {"ip": "r12", "sl": "r10", "fp": "r11"}


def normalize(mnemonic, operands):
    mnemonic = re.sub(r"\.(w|n)$", "", mnemonic)
    operands = re.sub(r"\s*@.*$", "", operands).replace(" ", "")
    operands = re.sub(r",#0\]", "]", operands)
    operands = re.sub(r"\b(ip|sl|fp)\b", lambda m: ALIASES[m[1]], operands)
    if mnemonic.startswith("b") and mnemonic not in ("bic", "bics") and re.fullmatch(r"[0-9a-f]+<.*>", operands):
        return mnemonic
    return f"{mnemonic} {operands}".strip()


def functions(text):
    """{name: (address, [normalized instruction], [address of each])}."""
    out, name = {}, None
    for line in text.splitlines():
        head = re.match(r"^([0-9a-f]{8}) <(s1p_\w+)>:$", line)
        if head:
            name = head[2]
            out[name] = (int(head[1], 16), [], [])
            continue
        if not line.strip():
            name = None
            continue
        insn = re.match(r"^\s*([0-9a-f]+):\s+(\S+)\s*(.*)$", line)
        if name and insn:
            out[name][1].append(normalize(insn[2], insn[3]))
            out[name][2].append(int(insn[1], 16))
    return out


def check(text):
    found = functions(text)
    missing = sorted(set(BODIES) - set(found))
    if missing:
        return f"missing roles {missing}"
    extra = sorted(set(found) - set(BODIES))
    if extra:
        return f"unchecked roles {extra}"
    base = found["s1p_nop"][1]
    if STAMP0 not in base:
        return "s1p_nop: no stamp 0"
    prologue = base[:base.index(STAMP0) + 1]
    for name, (address, insns, addresses) in sorted(found.items()):
        if not 0x1000_0000 <= address < 0x1000_2000:
            return f"{name} at {address:#x} is not in ISRAM"
        if insns[:len(prologue)] != prologue:
            return f"{name}: prologue differs from s1p_nop"
        # The table branch, the three sled instructions and stamp 0: word-aligned.
        tbb = next((i for i, insn in enumerate(insns) if insn.startswith("tbb")), None)
        stamp = len(prologue) - 1
        sled = [i for i in range(tbb or 0, stamp) if insns[i] == "mov r12,r12"] if tbb is not None else []
        if tbb is None or len(sled) != 3:
            return f"{name}: no table branch with a sled of three"
        for i in [tbb, *sled, stamp]:
            if addresses[i] % 4:
                return f"{name}: {insns[i]} at {addresses[i]:#x} is not word-aligned"
        rest = insns[len(prologue):]
        if STAMP1 not in rest:
            return f"{name}: no stamp 1"
        last = len(rest) - 1 - rest[::-1].index(STAMP1)
        if rest[:last] != BODIES[name]:
            return f"{name}: body {rest[:last]} != {BODIES[name]}"
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("elf")
    parser.add_argument("--objdump-text")
    args = parser.parse_args()
    if args.objdump_text:
        text = open(args.objdump_text).read()
    else:
        text = subprocess.run(["arm-none-eabi-objdump", "-d", "--no-show-raw-insn", args.elf],
                              check=True, capture_output=True, text=True).stdout
    error = check(text)
    if error:
        print(f"ROLES_FAIL {error}")
        return 1
    print(f"ROLES_OK roles={len(BODIES)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
