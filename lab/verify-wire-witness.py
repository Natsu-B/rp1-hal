#!/usr/bin/env python3
"""Check one normalized boot transcript in capture order, including client stderr."""
import argparse
import re
from pathlib import Path

from labverify import require

MODES = {
    "normal": ("02044c52", "Error: Note(OtherVersion { found: 516 })"),
    "live-abi-1": ("01044c52", "Error: Abi { firmware: 260 }"),
    "live-abi-3": ("00034c52", "Error: Abi { firmware: 3 }"),
}
R24 = [
    "fixture: Abi { firmware: 260 }",
    "force: Abi { firmware: 260 }",
    "irq: Abi { firmware: 260 }",
    "lab-word: the firmware's status words are RL v260 (wire 4 layout 1), "
    "this rp1-linux reads v516 (wire 4 layout 2): build the firmware and rp1-linux from the same tree",
]
ZERO = "[" + ", ".join(["00000000"] * 16) + "]"
QUIET = ("WITNESS changed=0 first=0x0 old=0x0 new=0x0 "
         "force0=0 force1=0 doorbells=0 requests=0")


def verify(output, mode):
    # One uninterrupted excerpt. Reject unknown lines too, so damaged reports,
    # extra clients and resets cannot silently disappear from the evidence.
    lines = iter(output.splitlines())
    first = next(lines, "")
    r23 = "not-shown"
    if "LAB before clear" in first:
        match = re.fullmatch(
            r"\[rp1boot +\d+\] LAB before clear: (\[(?:[0-9a-f]{8}, ){15}[0-9a-f]{8}\])", first
        )
        require(match, "loader")
        if match[1] != ZERO:
            r23 = "corroborated"
        first = next(lines, "")
    abi, error = MODES[mode]
    require(first == f"WITNESS_START mode={mode} abi={abi} lab={ZERO}", "start")
    require(next(lines, "") == "ARMED", "armed")
    expected = [error] + (R24 if mode == "live-abi-1" else [])
    samples = 0
    for line in lines:
        if line == QUIET:
            samples += 1
        else:
            require(samples, "missing initial sample")
            require(expected and line == expected.pop(0), f"unexpected line {line!r}")
            if not expected:
                samples = 0
    require(not expected, "missing refusal")
    require(samples, "missing final sample")
    return f"mode={mode} changed=0 force0=0 force1=0 doorbells=0 requests=0 R23={r23}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=MODES)
    parser.add_argument("capture", type=Path)
    args = parser.parse_args()
    try:
        result = verify(args.capture.read_text(), args.mode)
    except (ValueError, OSError) as error:
        parser.exit(1, f"VERIFY_WIRE_WITNESS_FAIL {error}\n")
    print(f"VERIFY_WIRE_WITNESS_PASS {result}")


if __name__ == "__main__":
    main()
