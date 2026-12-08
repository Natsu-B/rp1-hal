#!/usr/bin/env python3
"""Report the order in which an aarch64 reader binary re-reads an overwrite slot after the copy.

usage: reread_order.py BINARY LEN {word-then-seq,seq-then-word}

Looks in `llvm-objdump -d` output for the re-read of `RingRx::pop` (rp1-proto) at the exit of
the payload copy: a backward conditional branch (the copy loop's last test), a `dsb sy`, then the
two 32-bit loads of the slot header from one base register, `seq` at offset K and the length word
at K+4, followed within four instructions by a comparison of the register the length word was
loaded into with LEN (the message size in bytes, 256 for ring-lap). Prints

    REREAD_ORDER binary=NAME word_then_seq=N seq_then_word=M

`word_then_seq` counts `dsb; ldr [K+4]; dsb; ldr [K]` (the order since b165294f) and
`seq_then_word` counts `dsb; ldr [K]; ldr [K+4]` (the order before). Exits zero when the
expected order is found and the other is not: `word-then-seq` for `ring-lap`, `seq-then-word`
for `ring-lap-control`. `OBJDUMP` names the disassembler (default `llvm-objdump`).

Limits: the pattern is matched over the whole binary, not inside one function, and assumes the
compiler keeps the copy loop's exit branch right before the `dsb`. A build that inlines the
copy differently can show 0 and 0; the script then fails rather than guess.
"""
import os
import re
import subprocess
import sys
from pathlib import Path

LOAD = re.compile(r"ldr\s+(w\d+), \[(x\d+)(?:, #(0x[0-9a-f]+))?\]$")
BRANCH = re.compile(r"b\.\w+\s+0x([0-9a-f]+)")


def instructions(text):
    """`(address, mnemonic and operands)` of each disassembled instruction, comments cut."""
    out = []
    for line in text.splitlines():
        m = re.match(r"\s*([0-9a-f]+):\s*\t(.*)", line)
        if m:
            parts = m[2].split("\t")
            out.append((int(m[1], 16), " ".join(p.strip() for p in parts[:2] if p.strip()).split(" //")[0]))
    return out


def load(text):
    """`(destination, base, offset)` of a 32-bit load with an immediate offset."""
    m = LOAD.match(text)
    return (m[1], m[2], int(m[3] or "0", 16)) if m else None


def count(ins, length):
    def compares(i, register):
        return any(re.fullmatch(rf"cmp\s+{register}, #0x{length:x}", x) for _, x in ins[i:i + 4])

    def loop_exit(i):
        m = BRANCH.match(ins[i][1])
        return m is not None and int(m[1], 16) < ins[i][0]

    word_seq = seq_word = 0
    for i in range(1, len(ins) - 4):
        if not (ins[i][1].startswith("dsb sy") and loop_exit(i - 1)):
            continue
        a, b, c = load(ins[i + 1][1]), ins[i + 2][1], load(ins[i + 3][1])
        if a and b.startswith("dsb sy") and c and a[1] == c[1] and a[2] == c[2] + 4 and compares(i + 4, a[0]):
            word_seq += 1
        b = load(b)
        if a and b and a[1] == b[1] and b[2] == a[2] + 4 and compares(i + 3, b[0]):
            seq_word += 1
    return word_seq, seq_word


def main():
    if len(sys.argv) != 4 or sys.argv[3] not in ("word-then-seq", "seq-then-word"):
        print(__doc__, file=sys.stderr)
        return 2
    binary, length, expected = Path(sys.argv[1]), int(sys.argv[2], 0), sys.argv[3]
    objdump = os.environ.get("OBJDUMP", "llvm-objdump")
    text = subprocess.run([objdump, "-d", "--no-show-raw-insn", str(binary)],
                          capture_output=True, text=True, check=True).stdout
    word_seq, seq_word = count(instructions(text), length)
    print(f"REREAD_ORDER binary={binary.name} word_then_seq={word_seq} seq_then_word={seq_word}")
    found = (word_seq > 0, seq_word > 0)
    return 0 if found == ((True, False) if expected == "word-then-seq" else (False, True)) else 1


if __name__ == "__main__":
    sys.exit(main())
