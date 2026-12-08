#!/usr/bin/env python3
"""Report the order in which an aarch64 reader binary re-reads an overwrite slot after the copy.

usage: reread_order.py BINARY LEN {word-then-seq,seq-then-word}

Looks in `llvm-objdump -d` output for the re-read of `RingRx::pop` (rp1-proto): a `dsb sy`, then
the two 32-bit loads of the slot header from one base register, `seq` at offset K and the length
word at K+4, followed within four instructions by the comparison of the length with LEN (the
message size in bytes, 256 for ring-lap). Prints

    REREAD_ORDER binary=NAME word_then_seq=N seq_then_word=M

`word_then_seq` counts `dsb; ldr [K+4]; dsb; ldr [K]` (the order since b165294f) and
`seq_then_word` counts `dsb; ldr [K]; ldr [K+4]` (the order before). Exits zero when the
expected order is found and the other is not: `word-then-seq` for `ring-lap`, `seq-then-word`
for `ring-lap-control`. `OBJDUMP` names the disassembler (default `llvm-objdump`).
"""
import os
import re
import subprocess
import sys
from pathlib import Path

LOAD = re.compile(r"ldr\s+w\d+, \[(x\d+)(?:, #(0x[0-9a-f]+))?\]$")


def instructions(text):
    """The mnemonic and operands of each disassembled instruction, addresses and comments cut."""
    out = []
    for line in text.splitlines():
        parts = line.split("\t")
        if len(parts) < 2 or not parts[0].strip().endswith(":"):
            continue
        out.append(" ".join(p.strip() for p in parts[1:3] if p.strip()).split(" //")[0])
    return out


def load(text):
    m = LOAD.match(text)
    return (m[1], int(m[2] or "0", 16)) if m else None


def count(ins, length):
    compare = re.compile(rf"cmp\s+w\d+, #0x{length:x}$")

    def checked(i):
        return any(compare.match(x) for x in ins[i:i + 4])

    word_seq = seq_word = 0
    for i in range(len(ins) - 4):
        if not ins[i].startswith("dsb sy"):
            continue
        a, b, c = load(ins[i + 1]), ins[i + 2], load(ins[i + 3])
        if a and b.startswith("dsb sy") and c and a[0] == c[0] and a[1] == c[1] + 4 and checked(i + 4):
            word_seq += 1
        b = load(b)
        if a and b and a[0] == b[0] and b[1] == a[1] + 4 and checked(i + 3):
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
