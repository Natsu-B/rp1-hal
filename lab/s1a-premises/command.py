#!/usr/bin/env python3
"""Run on Linux as root: select one s1a-premises row group and wait for its reply.

usage: command.py LINK_PA ROW [--timeout SECONDS] [--scmi PATH]

LINK_PA must be RP1's link page as Linux maps it on this board, 0x1f0040c000 (BAR2 + 0xc000).
Before writing, the script checks the firmware's status ABI word ("RL") in that page, so a
wrong mapping is refused instead of written. It writes only the lab command word (+0x28) and
the reply word (+0x2c). ROW is 1 (P1 on proc0), 2 (P1 on proc1), 3 (P2), 4 (warm restart) or
255 (end marker).

With --scmi PATH (a clock's debugfs `clk_rate`, one SCMI request per read), the script reads
PATH over and over while the group runs, timing every read, and prints
`S1P_SCMI row=R reads=N errors=E max_ms=M`. It prints `S1P_REPLY row=R completed=C flagged=F`
(the firmware ran the group to its end; it flagged something), or `completed=timeout` /
`completed=refused`, and exits 0 only when the group completed (and, with --scmi, at least one
read and no error). Neither field is a verdict: verify.py judges the UART0 lines.
"""
import argparse
import mmap
import os
import sys
import time

PAGE = 0x1000
LINK_PHYS = 0x1F_0040_C000
# The lab's words in the link page are 0x24..0x3f; the status block starts at 0x40.
LAB_WORDS = range(0x24, 0x40, 4)
COMMAND, REPLY = 0x28, 0x2C
ABI, ABI_TAG = 0x44, 0x4C52  # b"RL" little-endian, the low half of the ABI word.
TAG, DONE = 0x5331_0000, 1 << 31
ROWS = (1, 2, 3, 4, 255)


def check(link, row, words):
    """Why the page must not be written, or None."""
    if link != LINK_PHYS:
        return f"link {link:#x} is not {LINK_PHYS:#x}"
    if COMMAND not in LAB_WORDS or REPLY not in LAB_WORDS:
        return "command or reply outside the lab words"
    if row not in ROWS:
        return f"row {row} is not one of {ROWS}"
    if words[ABI // 4] & 0xFFFF != ABI_TAG:
        return f"no status ABI tag at +{ABI:#x}: {words[ABI // 4]:#010x}"
    return None


class Scmi:
    def __init__(self, path):
        self.path, self.reads, self.errors, self.max_s = path, 0, 0, 0.0

    def read(self):
        start = time.monotonic()
        try:
            with open(self.path) as f:
                int(f.read().strip())
            self.reads += 1
        except (OSError, ValueError):
            self.errors += 1
        self.max_s = max(self.max_s, time.monotonic() - start)


def run(words, row, timeout, scmi):
    words[REPLY // 4] = 0
    words[COMMAND // 4] = TAG | row
    end = time.monotonic() + timeout
    while True:
        reply = words[REPLY // 4]
        if reply & DONE and reply & 0xFF == row:
            return (reply >> 16) & 1, (reply >> 17) & 1
        if time.monotonic() > end:
            return None
        if scmi:
            scmi.read()
        time.sleep(0.01)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("link", type=lambda v: int(v, 0))
    parser.add_argument("row", type=lambda v: int(v, 0))
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument("--scmi")
    args = parser.parse_args()
    if args.link != LINK_PHYS:
        parser.error(f"link must be {LINK_PHYS:#x}")
    scmi = Scmi(args.scmi) if args.scmi else None
    memory = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
    try:
        with mmap.mmap(memory, PAGE, offset=args.link) as window:
            with memoryview(window) as view, view.cast("I") as words:
                refused = check(args.link, args.row, words)
                if refused:
                    print(f"S1P_REPLY row={args.row} completed=refused reason={refused!r}")
                    return 3
                reply = run(words, args.row, args.timeout, scmi)
    finally:
        os.close(memory)
    ok = reply is not None and reply[0] == 1
    if scmi:
        print(f"S1P_SCMI row={args.row} reads={scmi.reads} errors={scmi.errors}"
              f" max_ms={scmi.max_s * 1000:.3f}")
        ok = ok and scmi.reads > 0 and scmi.errors == 0
    if reply is None:
        print(f"S1P_REPLY row={args.row} completed=timeout")
        return 2
    print(f"S1P_REPLY row={args.row} completed={reply[0]} flagged={reply[1]}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
