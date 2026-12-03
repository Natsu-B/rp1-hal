#!/usr/bin/env python3
"""Require a static platform stack bound (`stack-paths`) of each firmware ELF.

  check-stack-bound.py [--stack-paths EXE] ELF...

Passes when stack-paths bounds the image and S_plat is at most LIMIT, whatever margin the image
declares. Prints the bound and the room left. Exits 1 otherwise; an image without a bound fails.
"""
import argparse
from pathlib import Path
import re
import subprocess
import sys

REPO = Path(__file__).resolve().parent.parent
# rp1-build's PLATFORM_STACK_MARGIN. Raising it is a decision, so it is repeated here.
LIMIT = 768
BOUND_FIELDS = re.compile(r"(?:^|\s)(s_plat|margin)=(\S*)")


class NoBound(Exception):
    pass


def bound(output, code):
    """S_plat from the output of stack-paths and its exit status."""
    lines = output.splitlines()
    static = [line for line in lines if line.startswith("stack_static=")]
    setup = [line for line in lines if line.startswith("stack_fault_setup=")]
    if code != 0 or len(static) != 1 or setup != ["stack_fault_setup=PASS"]:
        raise NoBound("; ".join(setup + static) or f"stack-paths exit {code} without a result")
    fields = BOUND_FIELDS.findall(static[0])
    if (not static[0].startswith("stack_static=PASS s_plat=")
            or sorted(key for key, _ in fields) != ["margin", "s_plat"]
            or any(re.fullmatch(r"[0-9]+", value) is None for _, value in fields)):
        raise NoBound(static[0])
    values = dict(fields)
    s_plat, margin = int(values["s_plat"]), int(values["margin"])
    if s_plat > margin:
        raise NoBound(f"s_plat={s_plat} exceeds the image's margin={margin}")
    if s_plat > LIMIT:
        raise NoBound(f"s_plat={s_plat} exceeds {LIMIT}")
    return s_plat


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--stack-paths", help="executable; default: cargo run in this repository")
    parser.add_argument("elf", nargs="+", type=Path)
    args = parser.parse_args()
    tool = [args.stack_paths] if args.stack_paths else [
        *("cargo", "run", "--locked", "-q", "--manifest-path", str(REPO / "Cargo.toml")),
        *("-p", "stack-paths", "--"),
    ]
    failed = False
    for elf in args.elf:
        done = subprocess.run([*tool, str(elf)], stdout=subprocess.PIPE, text=True)
        try:
            s_plat = bound(done.stdout, done.returncode)
        except NoBound as e:
            failed = True
            print(f"stack bound {elf.name} FAIL: {e}")
        else:
            print(f"stack bound {elf.name} PASS s_plat={s_plat}/{LIMIT} ({LIMIT - s_plat} left)")
    sys.exit(failed)


if __name__ == "__main__":
    main()
