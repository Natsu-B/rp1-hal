#!/usr/bin/env python3
"""Require a static platform stack bound (`stack-paths`) of each firmware ELF.

  check-stack-bound.py [--stack-paths EXE] [--scmi-wrappers PROC0 PROC1] ELF...

Passes when stack-paths bounds the image and S_plat is at most LIMIT, whatever margin the image
declares; when the image's SERVICES record names proc1 as the SCMI serving core, proc1's bound
(`stack_static1`) must pass the same way. Prints the bounds and the room left. Exits 1
otherwise; an image without a bound fails.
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
SERVICES = re.compile(r"^stack_services scmi=proc([01])$")


class NoBound(Exception):
    pass


def within(line):
    """S_plat of a passing `stack_static` or `stack_static1` line within its margin and LIMIT."""
    fields = BOUND_FIELDS.findall(line)
    if (not line.startswith(("stack_static=PASS s_plat=", "stack_static1=PASS s_plat="))
            or sorted(key for key, _ in fields) != ["margin", "s_plat"]
            or any(re.fullmatch(r"[0-9]+", value) is None for _, value in fields)):
        raise NoBound(line)
    values = dict(fields)
    s_plat, margin = int(values["s_plat"]), int(values["margin"])
    if s_plat > margin:
        raise NoBound(f"s_plat={s_plat} exceeds the image's margin={margin}")
    if s_plat > LIMIT:
        raise NoBound(f"s_plat={s_plat} exceeds {LIMIT}")
    return s_plat


def bound(output, code):
    """S_plat of proc0 and, when proc1 serves SCMI, of proc1 (else None), from the output of
    stack-paths and its exit status."""
    lines = output.splitlines()
    static = [line for line in lines if line.startswith("stack_static=")]
    static1 = [line for line in lines if line.startswith("stack_static1=")]
    setup = [line for line in lines if line.startswith("stack_fault_setup=")]
    services = [m[1] for m in map(SERVICES.match, lines) if m]
    if code != 0 or len(static) != 1 or setup != ["stack_fault_setup=PASS"]:
        raise NoBound("; ".join(setup + static + static1) or f"stack-paths exit {code} without a result")
    if len(services) != 1:
        raise NoBound("no single stack_services line")
    if len(static1) != (services[0] == "1"):
        raise NoBound(f"scmi=proc{services[0]} with {len(static1)} stack_static1 lines")
    return within(static[0]), (within(static1[0]) if static1 else None)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--stack-paths", help="executable; default: cargo run in this repository")
    parser.add_argument("--scmi-wrappers", nargs=2, metavar=("PROC0", "PROC1"),
                        help="bound the fixture's two runtime replacements as well")
    parser.add_argument("elf", nargs="+", type=Path)
    args = parser.parse_args()
    tool = [args.stack_paths] if args.stack_paths else [
        *("cargo", "run", "--locked", "-q", "--manifest-path", str(REPO / "Cargo.toml")),
        *("-p", "stack-paths", "--"),
    ]
    if args.scmi_wrappers:
        tool += ["--scmi-wrappers", *args.scmi_wrappers]
    failed = False
    for elf in args.elf:
        done = subprocess.run([*tool, str(elf)], stdout=subprocess.PIPE, text=True)
        try:
            bounds = bound(done.stdout, done.returncode)
        except NoBound as e:
            failed = True
            print(f"stack bound {elf.name} FAIL: {e}")
        else:
            for core, s_plat in enumerate(bounds):
                if s_plat is not None:
                    left = LIMIT - s_plat
                    print(f"stack bound {elf.name} proc{core} PASS s_plat={s_plat}/{LIMIT} ({left} left)")
    sys.exit(failed)


if __name__ == "__main__":
    main()
