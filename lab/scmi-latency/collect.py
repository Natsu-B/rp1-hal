#!/usr/bin/env python3
"""Run on Linux: drive the scmi-latency batches and save each one's records."""

import argparse
import mmap
import os
import subprocess
import time
from pathlib import Path

import analyse

LINK = 0xC000
COMMAND, DESCRIPTOR = LINK + 0x28, LINK + 0x2C
SRAM_BASE, SRAM_SIZE = 0x2000_0000, 0x1_0000
RUN, STOP, FINISH = 0x534C_0100, 0x534C_0200, 0x534C_0300
RUNNING, STOPPED = 1, 2
RING_HEADER = 3


class Fixture:
    def __init__(self, words):
        self.words = words  # 32-bit accesses to RP1's shared SRAM
        address = words[DESCRIPTOR // 4]
        if not SRAM_BASE <= address < SRAM_BASE + SRAM_SIZE:
            raise RuntimeError(f"no fixture descriptor: {address:#x}")
        self.base = (address - SRAM_BASE) // 4
        if self.header()[: len(analyse.LAYOUT)] != analyse.LAYOUT:
            raise RuntimeError("unexpected fixture layout")

    def header(self):
        return [self.words[self.base + i] for i in range(analyse.HEADER_WORDS)]

    def state(self):
        return self.words[self.base + analyse.STATE]

    def command(self, value):
        self.words[COMMAND // 4] = value

    def drain(self, offset, width):
        """Returns (records as a flat list, lost) and frees the ring."""
        head, tail, lost = (self.words[offset + i] for i in range(RING_HEADER))
        flat = []
        while tail != head:
            slot = offset + RING_HEADER + (tail % analyse.RECORDS) * width
            flat += [self.words[slot + i] for i in range(width)]
            tail = (tail + 1) & 0xFFFF_FFFF
        self.words[offset + 1] = tail
        return flat, lost

    def batch(self):
        requests = self.base + analyse.HEADER_WORDS
        alarms = requests + RING_HEADER + analyse.RECORDS * analyse.REQUEST_WORDS
        header = self.header()
        flat57, lost57 = self.drain(requests, analyse.REQUEST_WORDS)
        flat_alarm, lost_alarm = self.drain(alarms, analyse.ALARM_WORDS)
        return analyse.pack(header, flat57, lost57, flat_alarm, lost_alarm)


def sweep():
    with open("/sys/kernel/debug/clk/clk_summary", "rb") as stream:
        if not stream.read():
            raise RuntimeError("empty clock summary")


def wait(fixture, load, timeout=10.0):
    end = time.monotonic() + timeout
    while fixture.state() != STOPPED:
        if time.monotonic() >= end:
            fixture.command(STOP)
            raise TimeoutError("batch did not stop")
        load()


def run(fixture, out, per_condition, load):
    def save():
        data = fixture.batch()
        batch = analyse.parse(data)
        (out / f"batch-{batch.sequence:05}.bin").write_bytes(data)
        return len(batch.requests)

    if fixture.state() == RUNNING:  # The boot batch. It stops alone only when a ring fills.
        fixture.command(STOP)
    wait(fixture, lambda: time.sleep(0.001))
    print(f"SCMI_LAT_BOOT requests={save()}", flush=True)
    for mode in (0, 1):
        for peer in analyse.PEERS:
            total = 0
            while total < per_condition:
                fixture.words[fixture.base + analyse.STATE] = 0
                fixture.command(RUN | mode << 4 | peer)
                wait(fixture, load)
                total += save()
            print(f"SCMI_LAT_CONDITION mode={mode} peer={peer} requests={total}", flush=True)
    fixture.command(FINISH)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sram", type=lambda v: int(v, 0), help="physical address of RP1's shared SRAM")
    parser.add_argument("out", type=Path)
    parser.add_argument("--per-condition", type=int, default=11_000)
    parser.add_argument("--load-command", help="also run this shell command once per sweep")
    args = parser.parse_args()
    args.out.mkdir(parents=True)

    def load():
        sweep()
        if args.load_command:
            subprocess.run(args.load_command, shell=True, check=True)

    memory = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
    try:
        with mmap.mmap(memory, SRAM_SIZE, offset=args.sram) as window:
            with memoryview(window) as view, view.cast("I") as words:
                run(Fixture(words), args.out, args.per_condition, load)
    finally:
        os.close(memory)


if __name__ == "__main__":
    main()
