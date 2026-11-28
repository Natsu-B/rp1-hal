#!/usr/bin/env python3
"""Run a UART command without letting inserted printk lines split its markers."""
import re
import subprocess
import sys
import time
import uuid
from pathlib import Path

ANSI = re.compile(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[ -/]*[@-~]")
PRINTK = re.compile(rb"\[\s*\d+\.\d{6}\][^\n]*\n")


def clean(data):
    data = ANSI.sub(b"", data).replace(b"\r", b"").replace(b"\0", b"")
    return PRINTK.sub(b"", data)


def main():
    tools, phase, seconds, command, raw_output = sys.argv[1:]
    uart = Path(phase) / "continuous" / "uart10.raw"
    tag = uuid.uuid4().hex[:8]
    completion = re.compile(rb"^END_" + tag.encode() + rb" rc=\d+\n", re.M)
    start = uart.stat().st_size
    line = f"{command}; echo END_''{tag} rc=$?\n"
    subprocess.run([sys.executable, f"{tools}/rpc.py", phase, "sendraw", line],
                   check=True, capture_output=True)
    deadline = time.monotonic() + float(seconds)
    while True:
        with uart.open("rb") as source:
            source.seek(start)
            data = source.read()
        normalized = clean(data)
        finished = completion.search(normalized)
        if finished or time.monotonic() >= deadline:
            Path(raw_output).write_bytes(data)
            sys.stdout.write(normalized.decode(errors="replace"))
            if not finished:
                sys.exit(f"Timed out waiting for END_{tag}")
            return
        time.sleep(0.2)


if __name__ == "__main__":
    main()
