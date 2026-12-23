#!/usr/bin/env python3
"""Check in the linked aarch64 client what lies between O's last stores and its release.

  cut_order.py BINARY

In `takeover_cut_word` and `takeover_cut_pair` the four instructions must be, in this order and
with nothing between them: read the counter, store it, the store under test, `svc #0`; and
each function has only that one system call. `takeover_burst`, which makes the stores before that
one, and every function it calls must hold no system call and no indirect branch, panics
aside, and it must end in both functions. `OBJDUMP` names the disassembler (default
`llvm-objdump`). Exits zero if all is right.
"""
import os
from pathlib import Path
import re
import subprocess
import sys

BURST = "takeover_burst"
PANIC = re.compile("panicking|unwrap_failed|expect_failed")
STORE = {"takeover_cut_word": "w", "takeover_cut_pair": "x"}


def functions(text):
    """`{name: [instruction]}` of an `objdump -d` listing."""
    out, name = {}, None
    for line in text.splitlines():
        if head := re.fullmatch(r"[0-9a-f]+ <(.+)>:", line):
            name = head[1]
        elif name and (at := re.match(r"\s*[0-9a-f]+:\s+[0-9a-f]{8}\s+(.*)", line)):
            out.setdefault(name, []).append(" ".join(at[1].split("//")[0].split()))
    return out


def burst_problems(found):
    out, reached, left = [], set(), [BURST]
    while left:
        name = left.pop()
        if name in reached:
            continue
        reached.add(name)
        if name in STORE or PANIC.search(name):
            continue
        if not found.get(name):
            out.append(f"{name}: no code")
        for line in found.get(name, []):
            if re.match(r"(svc|blr|br)\b", line):
                out.append(f"{name}: {line}")
            elif at := re.match(r"(?:bl?|b\.\w+|cbn?z|tbn?z)\s.*<([^>+]+)>$", line):
                left.append(at[1])
    return out + [f"{BURST}: never reaches {name}" for name in STORE if name not in reached]


def problems(text):
    found, out = functions(text), []
    for name, width in STORE.items():
        code = found.get(name, [])
        calls = [i for i, line in enumerate(code) if line.startswith("svc")]
        if len(calls) != 1 or calls[0] < 3:
            out.append(f"{name}: {len(calls)} system calls in {len(code)} instructions")
            continue
        end = calls[0]
        want = (r"mrs (x\d+), (?i:cntvct_el0)", r"str (x\d+), \[x\d+\]", rf"str {width}\d+, \[x\d+\]", r"svc #0(x0)?")
        got = [re.fullmatch(pattern, line) for pattern, line in zip(want, code[end - 3:end + 1])]
        if not all(got) or got[0][1] != got[1][1]:
            out.append(f"{name}: {'; '.join(code[end - 3:end + 1])}")
    return out + burst_problems(found)


def main(argv):
    if len(argv) != 1:
        sys.exit("usage: cut_order.py BINARY")
    objdump = os.environ.get("OBJDUMP", "llvm-objdump")
    text = subprocess.run([objdump, "-d", argv[0]], check=True, capture_output=True, text=True).stdout
    found = problems(text)
    for problem in found:
        print(problem)
    print(f"CUT_ORDER binary={Path(argv[0]).name} verdict={'FAIL' if found else 'PASS'}")
    return bool(found)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
