#!/usr/bin/env python3
"""Run on Linux as root: select one pio-deadman row and wait for its reply.

usage: command.py LINK_PA ROW [--timeout SECONDS]

LINK_PA is the physical address of RP1's link page as Linux sees it (shared SRAM base plus
the link offset). ROW is 1-9 or 255 (end marker). Prints `DEADMAN_REPLY row=R pass=P` and
exits 0 only for a passing reply.
"""
import argparse
import mmap
import os
import sys
import time

PAGE = 0x1000
COMMAND, REPLY = 0x28, 0x2C
TAG, DONE = 0x444D_0000, 1 << 31


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("link", type=lambda v: int(v, 0))
    parser.add_argument("row", type=lambda v: int(v, 0))
    parser.add_argument("--timeout", type=float, default=30.0)
    args = parser.parse_args()
    if args.link % PAGE or not 0 < args.row < 256:
        parser.error("link must be page aligned and row in 1..255")
    memory = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
    try:
        with mmap.mmap(memory, PAGE, offset=args.link) as window:
            with memoryview(window) as view, view.cast("I") as words:
                words[REPLY // 4] = 0
                words[COMMAND // 4] = TAG | args.row
                end = time.monotonic() + args.timeout
                while True:
                    reply = words[REPLY // 4]
                    if reply & DONE and reply & 0xFF == args.row:
                        break
                    if time.monotonic() > end:
                        print(f"DEADMAN_REPLY row={args.row} pass=timeout")
                        return 2
                    time.sleep(0.01)
    finally:
        os.close(memory)
    passed = (reply >> 16) & 1
    print(f"DEADMAN_REPLY row={args.row} pass={passed}")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
