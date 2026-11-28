#!/usr/bin/env python3
"""Drain the proc0 transcript from rp1:link over Linux UART10."""
import base64
import ctypes
import hashlib
import mmap
import subprocess
import sys
import time
from pathlib import Path

LINK = 0x1F0040C000
OFFSET = 0x1900
LIMIT = 0x3F00 - OFFSET - 8
TIMER_RAWL = 0x1F000AC028

reader = ctypes.CDLL(str(Path(__file__).with_name("read32.so")))
reader.rp1_read32.argtypes = (ctypes.c_void_p,)
reader.rp1_read32.restype = ctypes.c_uint32
libc = ctypes.CDLL(None, use_errno=True)
libc.mmap.argtypes = (ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int64)
libc.mmap.restype = ctypes.c_void_p
libc.munmap.argtypes = (ctypes.c_void_p, ctypes.c_size_t)
libc.munmap.restype = ctypes.c_int

links = [p for p in Path("/sys/class/uio").glob("uio*") if (p / "name").read_text().strip() == "rp1:link"]
assert len(links) == 1, links
uio = links[0]
resource = uio / "maps/map0"
assert int((resource / "addr").read_text(), 0) == LINK
assert int((resource / "offset").read_text(), 0) == 0
assert int((resource / "size").read_text(), 0) == 0x4000

operation = sys.argv[1]
with (Path("/dev") / uio.name).open("rb", buffering=0) as mem:
    base = libc.mmap(None, 0x4000, mmap.PROT_READ, mmap.MAP_SHARED, mem.fileno(), 0)
    if base == ctypes.c_void_p(-1).value:
        raise OSError(ctypes.get_errno(), "map link")
    def read32(offset):
        return reader.rp1_read32(base + offset)

    try:
        magic, abi, pcie = (read32(i) for i in (0, 0x44, 0x48))
        assert magic == 0x48315052
        if operation == "--probe":
            probe = [read32(i) for i in (OFFSET, OFFSET + 4, OFFSET + 8, OFFSET + 12)]
            print(f"SPI25_TRANSPORT_PROBE magic={magic:08x} abi={abi:08x} pcie={pcie:08x} scratch={probe}")
            sys.exit(0)
        assert abi == 0x00034C52 and pcie & 0xFF == 2
        marker = (operation + "\n").encode()
        deadline = time.monotonic() + 80
        data = b""
        while True:
            size, lost = read32(OFFSET), read32(OFFSET + 4)
            if size <= LIMIT:
                data = b"".join(read32(i).to_bytes(4, "little") for i in range(OFFSET + 8, OFFSET + 8 + size, 4))[:size]
                if marker in data:
                    break
            if time.monotonic() >= deadline:
                print("SPI25_CAPTURE_TIMEOUT", file=sys.stderr)
                break
            time.sleep(0.05)
        print(f"SPI25_WIRE_BEGIN size={size} lost={lost} sha256={hashlib.sha256(data).hexdigest()}", flush=True)
        print(base64.encodebytes(data).decode("ascii"), end="", flush=True)
        print("SPI25_WIRE_END", flush=True)
    finally:
        libc.munmap(base, 0x4000)

try:
    ticks = int(subprocess.check_output(["busybox", "devmem", hex(TIMER_RAWL), "32"]), 16)
    with open("/proc/uptime") as uptime:
        print(f"SPI25_ANCHOR tick={ticks} uptime_s={uptime.read().split()[0]}", flush=True)
except (OSError, subprocess.CalledProcessError, ValueError) as error:
    print(f"SPI25_ANCHOR_ERROR {error}", flush=True)
sys.exit(0 if size <= LIMIT and marker in data and not lost else 1)
