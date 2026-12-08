#!/usr/bin/env python3
"""Run on Linux as root: send SCMI messages of one kind per batch and save the fixture's records.

The firmware's first batch covers Linux's clock discovery and runs until this script stops it.
Then, for every mode and stimulus, batches run until the stimulus's message kind has at least
--per-kind records. Each batch also counts Linux's own SCMI transfers with ftrace. Output:
<out>/batches.jsonl, one JSON object per batch, for analyse.py.
"""

import argparse
import json
import mmap
import os
import re
import time
from pathlib import Path

LINK = 0xC000
COMMAND, DESCRIPTOR = LINK + 0x28, LINK + 0x2C
SRAM_BASE, SRAM_SIZE = 0x2000_0000, 0x1_0000
RUN, STOP, FINISH = 0x5350_0100, 0x5350_0200, 0x5350_0300
RUNNING, STOPPED, DONE = 1, 2, 3
MAGIC, VERSION = int.from_bytes(b"SPRE", "little"), 1
# Header word indices, as in src/main.rs.
W_MAGIC, W_VERSION, W_HEADER_WORDS, W_CAPACITY, W_RECORD_WORDS, W_STATE = range(6)
RING_HEADER = 3
MODES = {"thread": 0, "handler": 1, "wrapped": 2}
# SCMI clock protocol messages each stimulus is for.
TARGET = {"rate-get": 6, "config": 7, "rate-set": 5}
CLOCK_PROTOCOL = 0x14
# i2s rates for RATE_SET: each overlay changes the rate from the previous one.
RATES = (25_000_000, 12_500_000, 6_250_000)
# Records the firmware may still push after the collector decided to stop.
SLACK = 16

TRACING = Path("/sys/kernel/tracing")
CLK = Path("/sys/kernel/debug/clk")
OVERLAYS = Path("/sys/kernel/config/device-tree/overlays")
XFER = re.compile(r"scmi_xfer_begin: pt=([0-9a-fA-F]+) msg_id=([0-9a-fA-F]+)")
LOST = re.compile(r"\[LOST (\d+) EVENTS\]")
# PL011 of RP1 UART1 in /proc/tty/driver/ttyAMA (the BAR address of 0x40034000).
UART1_MMIO = "mmio:0x1F00034000"


class Fixture:
    def __init__(self, words):
        self.words = words  # 32-bit accesses to RP1's shared SRAM
        address = words[DESCRIPTOR // 4]
        if not SRAM_BASE <= address < SRAM_BASE + SRAM_SIZE:
            raise RuntimeError(f"no fixture descriptor: {address:#x}")
        self.base = (address - SRAM_BASE) // 4
        if (self.word(W_MAGIC), self.word(W_VERSION)) != (MAGIC, VERSION):
            raise RuntimeError("unexpected fixture layout")
        self.header_words = self.word(W_HEADER_WORDS)
        self.capacity = self.word(W_CAPACITY)
        self.record_words = self.word(W_RECORD_WORDS)
        self.ring = self.base + self.header_words

    def word(self, index):
        return self.words[self.base + index]

    def command(self, value):
        self.words[COMMAND // 4] = value

    def pending(self):
        head, tail = self.words[self.ring], self.words[self.ring + 1]
        return (head - tail) & 0xFFFF_FFFF

    def drain(self):
        """Returns the records and frees the ring."""
        head, tail = self.words[self.ring], self.words[self.ring + 1]
        records = []
        while tail != head:
            slot = self.ring + RING_HEADER + (tail % self.capacity) * self.record_words
            records.append([self.words[slot + i] for i in range(self.record_words)])
            tail = (tail + 1) & 0xFFFF_FFFF
        self.words[self.ring + 1] = tail
        return records

    def wait(self, state, timeout=10.0):
        end = time.monotonic() + timeout
        while self.word(W_STATE) != state:
            if time.monotonic() >= end:
                raise TimeoutError(f"fixture state {self.word(W_STATE)}, waiting for {state}")
            time.sleep(0.001)

    def start(self, mode):
        self.words[self.base + W_STATE] = 0
        self.command(RUN | mode)
        self.wait(RUNNING)

    def stop(self):
        self.command(STOP)
        self.wait(STOPPED)
        header = [self.word(i) for i in range(self.header_words)]
        lost = self.words[self.ring + 2]
        return header, self.drain(), lost


class Trace:
    """Linux's SCMI transfers in a private ftrace instance."""

    def __init__(self):
        if not (TRACING / "events").is_dir():
            os.system("mount -t tracefs tracefs /sys/kernel/tracing")
        self.dir = TRACING / "instances/scmi-preempt"
        if not self.dir.is_dir():
            self.dir.mkdir()
        self.put("tracing_on", "0")
        self.put("buffer_size_kb", "4096")
        self.put("events/scmi/scmi_xfer_begin/enable", "1")

    def put(self, name, text):
        (self.dir / name).write_text(text)

    def begin(self):
        self.put("trace", "")
        self.put("tracing_on", "1")

    def end(self):
        self.put("tracing_on", "0")
        return count((self.dir / "trace").read_text())

    def close(self):
        self.put("events/scmi/scmi_xfer_begin/enable", "0")
        self.dir.rmdir()


def count(text):
    """{"pt:msg": n} of the traced transfers and whether the buffer lost events."""
    counts = {}
    for pt, msg in XFER.findall(text):
        key = f"{int(pt, 16):02x}:{int(msg, 16):02x}"
        counts[key] = counts.get(key, 0) + 1
    return counts, bool(LOST.search(text))


def find_uart1():
    for line in Path("/proc/tty/driver/ttyAMA").read_text().splitlines():
        if UART1_MMIO.lower() in line.lower():
            return f"/dev/ttyAMA{line.split(':')[0].strip()}"
    raise RuntimeError("Linux UART1 not found in /proc/tty/driver/ttyAMA")


class Stimuli:
    def __init__(self, args):
        self.clocks = args.clock
        self.uart = args.uart
        self.dtbo = args.dtbo
        self.rate = 0

    def rate_get(self, clock):
        with open(CLK / clock / "clk_rate") as stream:
            stream.read()

    def config(self):
        # PL011 startup enables uartclk and reads its rate, shutdown disables it.
        fd = os.open(self.uart, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
        os.close(fd)

    def rate_set(self):
        hz = RATES[self.rate % len(RATES)]
        self.rate += 1
        overlay = OVERLAYS / "scmi-preempt-rate"
        overlay.mkdir()
        try:
            (overlay / "dtbo").write_bytes((self.dtbo / f"rate-{hz}.dtbo").read_bytes())
            status = (overlay / "status").read_text().strip()
            now = int((CLK / "i2s" / "clk_rate").read_text())
            if status != "applied" or now != hz:
                raise RuntimeError(f"rate overlay status={status} rate={now}, wanted {hz}")
        finally:
            overlay.rmdir()

    def check_rate_set(self):
        """i2s must have no consumer: the stimulus changes its rate."""
        enable = int((CLK / "i2s" / "clk_enable_count").read_text())
        prepare = int((CLK / "i2s" / "clk_prepare_count").read_text())
        if enable or prepare:
            raise RuntimeError(f"i2s has a consumer: enable={enable} prepare={prepare}")
        if not OVERLAYS.is_dir():
            os.system("mount -t configfs configfs /sys/kernel/config")

    def plan(self, stimuli):
        """(stimulus, clock, action) in measurement order."""
        out = []
        for stimulus in stimuli:
            if stimulus == "rate-get":
                out += [(stimulus, clock, lambda c=clock: self.rate_get(c)) for clock in self.clocks]
            elif stimulus == "config":
                out.append((stimulus, "uart", self.config))
            elif stimulus == "rate-set":
                self.check_rate_set()
                out.append((stimulus, "i2s", self.rate_set))
            else:
                raise ValueError(stimulus)
        return out


def target_records(records, msg):
    want = CLOCK_PROTOCOL << 10 | msg
    return sum(1 for r in records if r[2] & 0x3FFFF == want)


class Run:
    def __init__(self, fixture, trace, out, args):
        self.fixture, self.trace, self.args = fixture, trace, args
        self.file = (out / "batches.jsonl").open("a")
        self.sequence = 0

    def save(self, name, mode, stimulus, clock, actions, header, records, lost, linux, trace_lost):
        entry = {
            "name": name, "mode": mode, "stimulus": stimulus, "clock": clock, "actions": actions,
            "header": header, "records": records, "lost": lost, "linux": linux, "trace_lost": trace_lost,
        }
        self.file.write(json.dumps(entry) + "\n")
        self.file.flush()
        print(f"SCMI_PREEMPT_SAVED name={name} mode={mode} stimulus={stimulus} clock={clock} "
              f"actions={actions} records={len(records)} lost={lost}", flush=True)

    def boot(self):
        header, records, lost = self.fixture.stop()
        self.save("boot", "boot", "boot", "-", 0, header, records, lost, None, False)

    def batch(self, mode, stimulus, clock, action):
        """One batch of at most capacity - SLACK records. Returns the target records."""
        limit = self.fixture.capacity - SLACK
        pace = self.args.pace_us / 1e6
        self.sequence += 1
        self.trace.begin()
        self.fixture.start(MODES[mode])
        actions = 0
        try:
            while actions < self.args.max_actions and self.fixture.pending() < limit:
                action()
                actions += 1
                time.sleep(pace)
            time.sleep(0.002)  # replies of the last action
        finally:
            header, records, lost = self.fixture.stop()
            linux, trace_lost = self.trace.end()
        self.save(f"batch-{self.sequence:04}", mode, stimulus, clock, actions, header, records, lost, linux,
                  trace_lost)
        return target_records(records, TARGET[stimulus])

    def measure(self, modes, plan):
        for mode in modes:
            for stimulus, clock, action in plan:
                total = batches = 0
                while total < self.args.per_kind:
                    got = self.batch(mode, stimulus, clock, action)
                    total += got
                    batches += 1
                    if got == 0 or batches >= self.args.max_batches:
                        break
                verdict = "OK" if total >= self.args.per_kind else "UNREACHED"
                print(f"SCMI_PREEMPT_STIMULUS mode={mode} stimulus={stimulus} clock={clock} "
                      f"records={total} batches={batches} result={verdict}", flush=True)

    def finish(self):
        self.fixture.words[self.fixture.base + W_STATE] = 0
        self.fixture.command(FINISH)
        self.fixture.wait(DONE)
        self.file.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sram", type=lambda v: int(v, 0), help="physical address of RP1's shared SRAM")
    parser.add_argument("out", type=Path, help="new directory for the records")
    parser.add_argument("--dtbo", type=Path, required=True, help="directory with rate-<hz>.dtbo")
    parser.add_argument("--modes", default="thread,handler,wrapped")
    parser.add_argument("--stimuli", default="rate-get,config,rate-set")
    parser.add_argument("--clock", action="append", help="clock for RATE_GET (repeatable; default sys, eth)")
    parser.add_argument("--uart", help="Linux UART1 tty (default: found by its MMIO address)")
    parser.add_argument("--per-kind", type=int, default=1200)
    parser.add_argument("--pace-us", type=int, default=300, help="sleep after each action")
    parser.add_argument("--max-actions", type=int, default=400, help="actions per batch at most")
    parser.add_argument("--max-batches", type=int, default=40, help="batches per mode and stimulus at most")
    args = parser.parse_args()
    args.clock = args.clock or ["sys", "eth"]
    modes = args.modes.split(",")
    stimuli = args.stimuli.split(",")
    if "config" in stimuli and not args.uart:
        args.uart = find_uart1()
    args.out.mkdir(parents=True)
    (args.out / "run.json").write_text(json.dumps({
        "modes": modes, "stimuli": stimuli, "clocks": args.clock, "uart": args.uart,
        "per_kind": args.per_kind, "pace_us": args.pace_us,
    }))

    memory = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
    try:
        with mmap.mmap(memory, SRAM_SIZE, offset=args.sram) as window:
            with memoryview(window) as view, view.cast("I") as words:
                fixture = Fixture(words)
                trace = Trace()
                try:
                    run = Run(fixture, trace, args.out, args)
                    run.boot()
                    run.measure(modes, Stimuli(args).plan(stimuli))
                    run.finish()
                finally:
                    trace.close()
    finally:
        os.close(memory)
    print("SCMI_PREEMPT_COLLECT_END", flush=True)


if __name__ == "__main__":
    main()
