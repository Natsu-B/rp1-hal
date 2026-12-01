#!/usr/bin/env python3
"""Run on Linux as root: select one pio-deadman row and wait for its reply.

usage: command.py LINK_PA ROW [--go FIFO] [--timeout SECONDS]

LINK_PA must be RP1's link page as Linux maps it on this board, 0x1f0040c000 (BAR2 + 0xc000).
Before writing, the script checks the firmware's status ABI word ("RL") in that page, so a
wrong mapping is refused instead of written. It writes only the lab command word (+0x28) and
the reply word (+0x2c). ROW is 1-9 or 255 (end marker). With --go, the script maps and checks
the page first, then waits for a line on FIFO before writing the command, so a host can start
it early and time only the row. Prints `DEADMAN_REPLY row=R pass=P` and exits 0 only for a
passing reply.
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
TAG, DONE = 0x444D_0000, 1 << 31


def check(link, row, words):
    """Why the page must not be written, or None."""
    if link != LINK_PHYS:
        return f"link {link:#x} is not {LINK_PHYS:#x}"
    if COMMAND not in LAB_WORDS or REPLY not in LAB_WORDS:
        return "command or reply outside the lab words"
    if not 0 < row < 256:
        return f"row {row} out of range"
    if words[ABI // 4] & 0xFFFF != ABI_TAG:
        return f"no status ABI tag at +{ABI:#x}: {words[ABI // 4]:#010x}"
    return None


def run(words, row, timeout, go=None):
    if go is not None:
        # Mapped and checked: the host may start timing from here.
        print("DEADMAN_READY", flush=True)
        with open(go) as fifo:
            fifo.readline()
    words[REPLY // 4] = 0
    words[COMMAND // 4] = TAG | row
    end = time.monotonic() + timeout
    while True:
        reply = words[REPLY // 4]
        if reply & DONE and reply & 0xFF == row:
            return (reply >> 16) & 1
        if time.monotonic() > end:
            return None
        time.sleep(0.01)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("link", type=lambda v: int(v, 0))
    parser.add_argument("row", type=lambda v: int(v, 0))
    parser.add_argument("--go")
    parser.add_argument("--timeout", type=float, default=30.0)
    args = parser.parse_args()
    if args.link != LINK_PHYS:
        parser.error(f"link must be {LINK_PHYS:#x}")
    memory = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
    try:
        with mmap.mmap(memory, PAGE, offset=args.link) as window:
            with memoryview(window) as view, view.cast("I") as words:
                refused = check(args.link, args.row, words)
                if refused:
                    print(f"DEADMAN_REPLY row={args.row} pass=refused reason={refused!r}")
                    return 3
                passed = run(words, args.row, args.timeout, args.go)
    finally:
        os.close(memory)
    if passed is None:
        print(f"DEADMAN_REPLY row={args.row} pass=timeout")
        return 2
    print(f"DEADMAN_REPLY row={args.row} pass={passed}")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
