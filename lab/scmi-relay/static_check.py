#!/usr/bin/env python3
"""Placement of the relay and of proc1's server in a firmware built with rp1-hal's
`unstable-scmi-proc1` (lab/scmi-relay):

- proc0's IRQ57 handler `__rp1_p0_PROC_MISC` is the relay, in `.isram` inside the resident ISRAM
  range, and that range is at most 128 bytes (design R5: the common ISRAM image grows by at most
  128 B, since both cores load it);
- proc1's IO_BANK1 handler `__rp1_p1_IO_BANK1` is the server, in the resident `.text.cold` range;
- the vector tables hold them: proc0's IRQ57 and proc1's IRQ1 (rp1-rt link.x: two 80-word
  tables at 0x2000_0000 and 0x2000_0200).

    static_check.py ELF
"""
import re
import struct
import subprocess
import sys

R5_BYTES = 128
TABLES = {0: 0x2000_0000, 1: 0x2000_0200}


def symbols(elf):
    out = {}
    for line in subprocess.run(["arm-none-eabi-objdump", "-t", elf], check=True,
                               capture_output=True, text=True).stdout.splitlines():
        m = re.match(r"^([0-9a-f]{8}) (.{7}) (\S+)\t([0-9a-f]{8}) (.*)$", line)
        if m:
            out[m[5].strip()] = (int(m[1], 16), m[3], int(m[4], 16))
    return out


def vector(elf, core, irq):
    data = open(elf, "rb").read()
    shoff, = struct.unpack_from("<I", data, 32)
    shentsize, shnum, shstrndx = struct.unpack_from("<HHH", data, 46)
    headers = [struct.unpack_from("<10I", data, shoff + i * shentsize) for i in range(shnum)]
    want = TABLES[core] + (16 + irq) * 4
    for _, kind, _, address, offset, size, *_ in headers:
        if kind == 1 and address <= want < address + size:
            return struct.unpack_from("<I", data, offset + want - address)[0] & ~1
    raise SystemExit("no vector table")


def main(elf):
    s = symbols(elf)
    failures = []
    relay, server = s.get("__rp1_p0_PROC_MISC"), s.get("__rp1_p1_IO_BANK1")
    start, end = s["__rp1_resident_isram"][0], s["__rp1_resident_isram_end"][0]
    text_start, text_end = s["__rp1_resident_text"][0], s["__rp1_resident_text_end"][0]
    if relay is None or relay[1] != ".isram" or not start <= relay[0] < end:
        failures.append(f"relay {relay} not in the resident ISRAM range {start:#x}..{end:#x}")
    if end - start > R5_BYTES:
        failures.append(f"resident ISRAM {end - start} B > {R5_BYTES} B")
    if server is None or not text_start <= server[0] < text_end:
        failures.append(f"server {server} not in the resident text range")
    for core, irq, symbol in ((0, 57, relay), (1, 1, server)):
        if symbol is None or vector(elf, core, irq) != symbol[0] & ~1:
            failures.append(f"proc{core} IRQ{irq} vector is not {symbol}")
    for f in failures:
        print(f"STATIC_CHECK_FAIL {f}")
    print(f"STATIC_CHECK resident_isram={end - start} relay={relay and relay[2]} "
          f"result={'FAIL' if failures else 'PASS'}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
