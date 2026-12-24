#!/usr/bin/env python3
"""Run on Linux as root: select one pio-deadman row and wait for its reply.

usage: command.py ROW [--go FIFO] [--timeout SECONDS]

lab-word checks the NOTE and live identity. Each store checks the epoch and ABI again.
Only the LAB command and reply slots are writable here. ROW is 1-9 or 255 (end marker). With --go, the script maps and checks
the page first, then waits for a line on FIFO before writing the command, so a host can start
it early and time only the row. Prints `DEADMAN_REPLY row=R pass=P` and exits 0 only for a
passing reply.
"""
import argparse
import mmap
import os
import subprocess
import sys
import time

PAGE = 0x3F00
LINK_PHYS = 0x1F_0040_C000
# The lab's words in the link page are 0x3ec0..0x3eff; the status block starts at 0x40.
LAB_WORDS = range(0x3EC0, 0x3F00, 4)
COMMAND, REPLY = 0x3EC8, 0x3ECC
ABI, ABI_VALUE = 0x44, 0x0304_4C52
TAG, DONE = 0x444D_0000, 1 << 31


def check(link, row, words):
    """Why the page must not be written, or None."""
    if link != LINK_PHYS:
        return f"link {link:#x} is not {LINK_PHYS:#x}"
    if COMMAND not in LAB_WORDS or REPLY not in LAB_WORDS:
        return "command or reply outside the lab words"
    if not 0 < row < 256:
        return f"row {row} out of range"
    if words[ABI // 4] != ABI_VALUE:
        return f"no status ABI tag at +{ABI:#x}: {words[ABI // 4]:#010x}"
    return None


def run(words, row, timeout, epoch, go=None):
    if go is not None:
        # Mapped and checked: the host may start timing from here.
        print("DEADMAN_READY", flush=True)
        with open(go) as fifo:
            fifo.readline()
    for slot, value in ((REPLY, 0), (COMMAND, TAG | row)):
        if (words[16], words[17], words[16]) != (epoch, ABI_VALUE, epoch):
            raise RuntimeError("live firmware changed")
        words[slot // 4] = value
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
    parser.add_argument("row", type=lambda v: int(v, 0))
    parser.add_argument("--go")
    parser.add_argument("--timeout", type=float, default=30.0)
    args = parser.parse_args()
    base, version, epoch = [int(x, 0) for x in subprocess.check_output(["lab-word", "check"], text=True).split()]
    if (base, version) != (0x3EC0, 0x304) or not epoch or epoch & 1:
        parser.error("unexpected lab identity")
    memory = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
    try:
        with mmap.mmap(memory, PAGE, offset=LINK_PHYS) as window:
            with memoryview(window) as view, view.cast("I") as words:
                refused = check(LINK_PHYS, args.row, words)
                if refused:
                    print(f"DEADMAN_REPLY row={args.row} pass=refused reason={refused!r}")
                    return 3
                passed = run(words, args.row, args.timeout, epoch, args.go)
    finally:
        os.close(memory)
    if passed is None:
        print(f"DEADMAN_REPLY row={args.row} pass=timeout")
        return 2
    print(f"DEADMAN_REPLY row={args.row} pass={passed}")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
