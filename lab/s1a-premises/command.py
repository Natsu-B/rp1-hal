#!/usr/bin/env python3
"""Run on Linux as root: select one s1a-premises row group and wait for its reply.

usage: command.py ROW [--timeout SECONDS] [--scmi PATH [--trace-out FILE]]

lab-word checks the NOTE and live identity. Each store checks the epoch and ABI again.
Only the LAB command and reply slots are writable here. ROW is 1 (P1 on proc0), 2 (P1 on proc1), 3 (P2), 4 (warm restart) or
255 (end marker).

With --scmi PATH (a clock's debugfs `clk_rate`, one SCMI request per read), the script reads
PATH over and over while the group runs, timing every read, and prints
`S1P_SCMI row=R reads=N errors=E max_ms=M over_30ms=O max_open_ms=A max_read_ms=B` (whole read,
reads above 30 ms, and the two parts: open, and the read call that makes the SCMI request).
Every read above 5 ms is printed at once as `S1P_SCMI_SLOW row=R ms=M open_ms=A read_ms=B
mono=T` (CLOCK_MONOTONIC of the guest), so the console capture's receive time places it
against the UART0 lines. The rate values read are reported as `rate_min=` / `rate_max=`.

With --trace-out FILE, the script records Linux's `scmi_xfer_begin` / `scmi_xfer_end` events
for the duration of the group in its own tracefs instance (clock `mono`, the same clock as the
`mono=` of the slow reads) and writes the trace and the per-CPU buffer statistics to FILE. It prints `S1P_REPLY row=R completed=C flagged=F`
(the firmware ran the group to its end; it flagged something), or `completed=timeout` /
`completed=refused`, and exits 0 only when the group completed (and, with --scmi, at least one
read and no error). Neither field is a verdict: verify.py judges the UART0 lines.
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
    if words[ABI // 4] != ABI_VALUE:
        return f"no status ABI tag at +{ABI:#x}: {words[ABI // 4]:#010x}"
    return None


class Scmi:
    SLOW_S = 0.005

    def __init__(self, path, row):
        self.path, self.row, self.reads, self.errors = path, row, 0, 0
        self.max_s = self.max_open_s = self.max_read_s = 0.0
        self.over_30ms = 0
        self.rate_min, self.rate_max = None, None

    def read(self):
        start = time.monotonic()
        opened = read = start
        try:
            with open(self.path) as f:
                opened = time.monotonic()
                text = f.read()
                read = time.monotonic()
            rate = int(text.strip())
            self.reads += 1
            self.rate_min = rate if self.rate_min is None else min(self.rate_min, rate)
            self.rate_max = rate if self.rate_max is None else max(self.rate_max, rate)
        except (OSError, ValueError):
            self.errors += 1
        total = time.monotonic() - start
        open_s, read_s = max(opened - start, 0.0), max(read - opened, 0.0)
        self.max_s = max(self.max_s, total)
        self.max_open_s = max(self.max_open_s, open_s)
        self.max_read_s = max(self.max_read_s, read_s)
        self.over_30ms += total > 0.030
        if total > self.SLOW_S:
            print(f"S1P_SCMI_SLOW row={self.row} ms={total * 1000:.3f} open_ms={open_s * 1000:.3f}"
                  f" read_ms={read_s * 1000:.3f} mono={start:.6f}", flush=True)


class Trace:
    """Linux's SCMI transfer events in a tracefs instance of this script."""
    BASE = "/sys/kernel/tracing"

    def __init__(self, row):
        self.dir = f"{self.BASE}/instances/s1p-row-{row}"

    def write(self, name, value):
        with open(f"{self.dir}/{name}", "w") as f:
            f.write(value)

    def start(self):
        if not os.path.ismount(self.BASE):
            os.system(f"mount -t tracefs tracefs {self.BASE}")
        os.mkdir(self.dir)
        self.write("tracing_on", "0")
        self.write("trace_clock", "mono")
        self.write("buffer_size_kb", "4096")
        self.write("events/scmi/scmi_xfer_begin/enable", "1")
        self.write("events/scmi/scmi_xfer_end/enable", "1")
        self.write("tracing_on", "1")

    def stop(self, out):
        self.write("tracing_on", "0")
        with open(out, "w") as f:
            with open(f"{self.dir}/trace") as trace:
                f.write(trace.read())
            for cpu in sorted(os.listdir(f"{self.dir}/per_cpu")):
                with open(f"{self.dir}/per_cpu/{cpu}/stats") as stats:
                    f.write(f"# {cpu}\n" + "".join("# " + line for line in stats))
        os.rmdir(self.dir)


def run(words, row, timeout, epoch, scmi):
    for slot, value in ((REPLY, 0), (COMMAND, TAG | row)):
        if (words[16], words[17], words[16]) != (epoch, ABI_VALUE, epoch):
            raise RuntimeError("live firmware changed")
        words[slot // 4] = value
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
    parser.add_argument("row", type=lambda v: int(v, 0))
    parser.add_argument("--timeout", type=float, default=60.0)
    parser.add_argument("--scmi")
    parser.add_argument("--trace-out")
    args = parser.parse_args()
    base, version, epoch = [int(x, 0) for x in subprocess.check_output(["lab-word", "check"], text=True).split()]
    if (base, version) != (0x3EC0, 0x304) or not epoch or epoch & 1:
        parser.error("unexpected lab identity")
    scmi = Scmi(args.scmi, args.row) if args.scmi else None
    trace = Trace(args.row) if args.scmi and args.trace_out else None
    memory = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
    try:
        with mmap.mmap(memory, PAGE, offset=LINK_PHYS) as window:
            with memoryview(window) as view, view.cast("I") as words:
                refused = check(LINK_PHYS, args.row, words)
                if refused:
                    print(f"S1P_REPLY row={args.row} completed=refused reason={refused!r}")
                    return 3
                if trace:
                    trace.start()
                try:
                    reply = run(words, args.row, args.timeout, epoch, scmi)
                finally:
                    if trace:
                        trace.stop(args.trace_out)
    finally:
        os.close(memory)
    ok = reply is not None and reply[0] == 1
    if scmi:
        print(f"S1P_SCMI row={args.row} reads={scmi.reads} errors={scmi.errors}"
              f" max_ms={scmi.max_s * 1000:.3f} over_30ms={scmi.over_30ms}"
              f" max_open_ms={scmi.max_open_s * 1000:.3f} max_read_ms={scmi.max_read_s * 1000:.3f}"
              f" rate_min={scmi.rate_min} rate_max={scmi.rate_max}")
        ok = ok and scmi.reads > 0 and scmi.errors == 0
    if reply is None:
        print(f"S1P_REPLY row={args.row} completed=timeout")
        return 2
    print(f"S1P_REPLY row={args.row} completed={reply[0]} flagged={reply[1]}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
