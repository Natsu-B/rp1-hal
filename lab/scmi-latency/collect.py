#!/usr/bin/env python3
"""Run on Linux: drive the scmi-latency batches and save each one's records."""

import argparse
import json
import mmap
import os
import subprocess
import time
from pathlib import Path

import analyse

LINK = 0xC000
COMMAND, DESCRIPTOR = LINK + 0x3EC8, LINK + 0x3ECC
SRAM_BASE, SRAM_SIZE = 0x2000_0000, 0x1_0000
RUN, STOP, FINISH = 0x534C_0100, 0x534C_0200, 0x534C_0300
RUNNING, STOPPED, DONE = 1, 2, 3
RING_HEADER = 3


CONTROL_DESC = (LINK + 0x3ED4) // 4
CONTROL = (LINK + 0x200) // 4
CONTROL_WORDS = 3


def checked_epoch():
    start, version, epoch = map(lambda x: int(x, 0), subprocess.check_output(["lab-word", "check"], text=True).split())
    if (start, version) != (0x3EC0, 0x104) or not epoch or epoch & 1:
        raise RuntimeError("unexpected lab identity")
    return epoch


class Fixture:
    def __init__(self, words, link, epoch):
        self.words, self.link, self.epoch = words, link, epoch
        self.check_control()
        address = words[DESCRIPTOR // 4]
        if address % 4 or not SRAM_BASE <= address < SRAM_BASE + LINK:
            raise RuntimeError(f"no fixture descriptor: {address:#x}")
        self.base = (address - SRAM_BASE) // 4
        if self.header()[: len(analyse.LAYOUT)] != analyse.LAYOUT:
            raise RuntimeError("unexpected fixture layout")

    def header(self):
        data = [self.words[self.base + i] for i in range(analyse.HEADER_WORDS)]
        data[analyse.STATE] = self.state()
        return data

    def state(self):
        return self.words[CONTROL]

    def check_control(self):
        start, length = self.words[CONTROL_DESC], self.words[CONTROL_DESC + 1]
        if start != 0x200 or length != CONTROL_WORDS * 4:
            raise RuntimeError("invalid fixture control descriptor")

    def store(self, index, value):
        if index != COMMAND // 4:
            self.check_control()
            if not CONTROL <= index < CONTROL + CONTROL_WORDS:
                raise RuntimeError("outside fixture controls")
        e = (LINK + 0x40) // 4
        if (self.words[e], self.words[e + 1], self.words[e]) != (self.epoch, 0x01044C52, self.epoch):
            raise RuntimeError("live firmware changed")
        self.link[index - LINK // 4] = value

    def command(self, value):
        self.store(COMMAND // 4, value)

    def drain(self, offset, width):
        """Returns (records as a flat list, lost) and frees the ring."""
        head, lost = self.words[offset], self.words[offset + 2]
        tail_index = CONTROL + (1 if width == analyse.REQUEST_WORDS else 2)
        tail = self.words[tail_index]
        flat = []
        while tail != head:
            slot = offset + RING_HEADER + (tail % analyse.RECORDS) * width
            flat += [self.words[slot + i] for i in range(width)]
            tail = (tail + 1) & 0xFFFF_FFFF
        self.store(tail_index, tail)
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


def wait(fixture, state, load, timeout=10.0):
    end = time.monotonic() + timeout
    while fixture.state() != state:
        if time.monotonic() >= end:
            fixture.command(STOP)
            raise TimeoutError("the fixture did not finish")
        load()


def pause():
    time.sleep(0.001)


class Run:
    def __init__(self, fixture, out):
        self.fixture, self.out = fixture, out

    def save(self, name=None):
        data = self.fixture.batch()
        batch = analyse.parse(data)
        (self.out / f"{name or f'batch-{batch.sequence:05}'}.bin").write_bytes(data)
        return batch

    def start(self, mode, peer):
        self.fixture.store(CONTROL, 0)
        self.fixture.command(RUN | mode << 4 | peer)

    def boot(self):
        if self.fixture.state() == RUNNING:  # A full ring may have stopped it already.
            self.fixture.command(STOP)
        wait(self.fixture, STOPPED, pause)
        batch = self.save()
        print(f"SCMI_LAT_BOOT requests={len(batch.requests)}", flush=True)
        return batch.condition[1]

    def conditions(self, per_condition):
        for mode in (0, 1):
            for peer in analyse.PEERS:
                total = 0
                while total < per_condition:
                    self.start(mode, peer)
                    wait(self.fixture, STOPPED, sweep)
                    total += len(self.save().requests)
                print(f"SCMI_LAT_CONDITION mode={mode} peer={peer} requests={total}", flush=True)

    def heavy(self, peer, command, repeats):
        """The messages that clock reads do not produce, in the condition of the boot batch."""
        for _ in range(repeats):
            self.start(0, peer)
            subprocess.run(command, shell=True, check=True)
            self.fixture.command(STOP)
            wait(self.fixture, STOPPED, pause)
            self.save()
        print(f"SCMI_LAT_HEAVY peer={peer} repeats={repeats}", flush=True)

    def replies(self, command):
        """Linux's own view of the replies, without a batch."""
        if command:
            subprocess.run(command, shell=True, check=True)
        print("SCMI_LAT_REPLIES", flush=True)

    def finish(self):
        self.fixture.store(CONTROL, 0)
        self.fixture.command(FINISH)
        wait(self.fixture, DONE, pause)
        self.save("final")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sram", type=lambda v: int(v, 0), help="physical address of RP1's shared SRAM")
    parser.add_argument("out", type=Path)
    parser.add_argument("--per-condition", type=int, default=11_000)
    parser.add_argument(
        "--load-command", required=True, help="shell command that makes Linux send RATE_SET and CONFIG_SET"
    )
    parser.add_argument("--load-repeats", type=int, default=4)
    parser.add_argument("--replies-command", help="shell command that traces Linux's transfers")
    args = parser.parse_args()
    args.out.mkdir(parents=True)

    epoch = checked_epoch()
    if args.sram != 0x1F00400000:
        raise RuntimeError("unexpected RP1 SRAM base")
    memory = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
    try:
        with (mmap.mmap(memory, SRAM_SIZE, prot=mmap.PROT_READ, offset=args.sram) as window,
              mmap.mmap(memory, 0x3F00, offset=args.sram + LINK) as page):
            with memoryview(window) as view, view.cast("I") as words, memoryview(page).cast("I") as link:
                run = Run(Fixture(words, link, epoch), args.out)
                boot_peer = run.boot()
                run.conditions(args.per_condition)
                run.heavy(boot_peer, args.load_command, args.load_repeats)
                run.replies(args.replies_command)
                run.finish()
    finally:
        os.close(memory)
    meta = {"load_command": args.load_command, "load_repeats": args.load_repeats, "heavy_peer": boot_peer}
    (args.out / "run.json").write_text(json.dumps(meta))


if __name__ == "__main__":
    main()
