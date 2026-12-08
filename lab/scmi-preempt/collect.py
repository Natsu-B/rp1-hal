#!/usr/bin/env python3
"""Run on Linux as root: send SCMI messages of one kind per batch and save the fixture's records.

The firmware's first batch covers Linux's clock discovery and runs until the first run of this
script stops it. Then, for every mode and stimulus, batches run until each target of the
stimulus has --per-kind (RATE_SET: --rate-set-per-kind) successful transfers in Linux's trace.
That count is also the reporting minimum: analyse.py reports INCOMPLETE below it.

A run appends to OUT. A later run on the same boot (same firmware nonce) continues in the same
OUT, so the stimuli can be split over several runs; --no-finish leaves the fixture waiting for
the next run, otherwise the run ends the fixture (FINISH). Output: OUT/run.json and
OUT/batches.jsonl, one JSON object per batch, for analyse.py.
"""

import argparse
import errno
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
MAGIC, VERSION = int.from_bytes(b"SPRE", "little"), 2
# Header word indices, as in src/main.rs.
W_MAGIC, W_VERSION, W_HEADER_WORDS, W_CAPACITY, W_RECORD_WORDS, W_STATE, W_MODE, W_BATCH = range(8)
W_NONCE, W_CLASSES, W_BINS = 10, 27, 28
RING_HEADER = 3
MODES = {"thread": 0, "handler": 1, "wrapped": 2}
CLOCK_PROTOCOL = 0x14
RATE_SET, RATE_GET, CONFIG_SET = 5, 6, 7
# i2s rates for RATE_SET. Consecutive overlays always change the rate.
RATES = (25_000_000, 12_500_000, 6_250_000)
# Records the firmware may still push after the collector decided to stop.
SLACK = 16
RATE_NODE = "scmi-preempt-rate"

TRACING = Path("/sys/kernel/tracing")
CLK = Path("/sys/kernel/debug/clk")
OVERLAYS = Path("/sys/kernel/config/device-tree/overlays")
LIVE_DT = Path("/sys/firmware/devicetree/base")
EVENTS = ("scmi/scmi_xfer_begin", "scmi/scmi_xfer_end", "scmi/scmi_msg_dump")
BEGIN = re.compile(r"scmi_xfer_begin: pt=([0-9a-fA-F]+) msg_id=([0-9a-fA-F]+) seq=([0-9a-fA-F]+) transfer_id=([0-9a-fA-F]+)")
END = re.compile(r"scmi_xfer_end: pt=([0-9a-fA-F]+) msg_id=([0-9a-fA-F]+) seq=([0-9a-fA-F]+) transfer_id=([0-9a-fA-F]+) s=(-?\d+)")
DUMP = re.compile(r"scmi_msg_dump: id=\d+ ch=[0-9a-fA-F]+ pt=([0-9a-fA-F]+) t=(\S+) msg_id=([0-9a-fA-F]+) seq=([0-9a-fA-F]+) s=-?\d+ pyld=([0-9a-fA-F]*)")
LOST = re.compile(r"\[LOST(?: \d+)? EVENTS\]")
ENTRIES = re.compile(r"^# entries-in-buffer/entries-written: (\d+)/(\d+)", re.M)
# PL011 of RP1 UART1 in /proc/tty/driver/ttyAMA (the BAR address of 0x40034000).
UART1_MMIO = "mmio:0x1F00034000"
KERNEL_PATTERNS = {"of_leak": "OF: ERROR: memory leak", "probe_fail": "probe of " + RATE_NODE}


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
        self.bins = self.word(W_CLASSES) * self.word(W_BINS)
        self.histogram = self.base + self.header_words
        self.ring = self.histogram + self.bins
        self.nonce = self.word(W_NONCE)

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
        """Returns once the sampler has taken its first stamp (it then reports RUNNING)."""
        self.words[self.base + W_STATE] = 0
        self.command(RUN | mode)
        self.wait(RUNNING)

    def stop(self):
        self.command(STOP)
        self.wait(STOPPED)
        header = [self.word(i) for i in range(self.header_words)]
        histogram = [self.words[self.histogram + i] for i in range(self.bins)]
        lost = self.words[self.ring + 2]
        return header, histogram, self.drain(), lost


def transfers(text):
    """Linux's transfers in trace order: pt, msg, seq, request payload (hex or None), status."""
    out, open_ = [], {}
    for line in text.splitlines():
        if m := BEGIN.search(line):
            t = {"pt": int(m[1], 16), "msg": int(m[2], 16), "seq": int(m[3], 16), "payload": None, "status": None}
            out.append(t)
            open_[m[4]] = t
        elif m := DUMP.search(line):
            if m[2] != "CMND":
                continue
            key = (int(m[1], 16), int(m[3], 16), int(m[4], 16))
            for t in reversed(out):
                if (t["pt"], t["msg"], t["seq"]) == key and t["payload"] is None:
                    t["payload"] = m[5].lower()
                    break
        elif m := END.search(line):
            t = open_.pop(m[4], None)
            if t is not None:
                t["status"] = int(m[5])
    return out


def trace_loss(text, overruns):
    """Why the trace may be incomplete, or None."""
    if LOST.search(text):
        return "LOST EVENTS marker"
    m = ENTRIES.search(text)
    if m is None:
        return "no entries-in-buffer header"
    if m[1] != m[2]:
        return f"entries-in-buffer/entries-written {m[1]}/{m[2]}"
    if any(overruns):
        return f"per-CPU overrun or dropped events {overruns}"
    return None


class Trace:
    """Linux's SCMI transfers in a private ftrace instance."""

    def __init__(self):
        if not (TRACING / "events").is_dir():
            os.system("mount -t tracefs tracefs /sys/kernel/tracing")
        self.dir = TRACING / "instances/scmi-preempt"
        if not self.dir.is_dir():
            self.dir.mkdir()
        self.put("tracing_on", "0")
        self.put("buffer_size_kb", "8192")
        for event in EVENTS:
            self.put(f"events/{event}/enable", "1")

    def put(self, name, text):
        (self.dir / name).write_text(text)

    def counters(self):
        """Per-CPU overrun and dropped-event counts."""
        out = []
        for stats in sorted(self.dir.glob("per_cpu/cpu*/stats")):
            fields = dict(re.findall(r"^([a-z ]+): (\d+)", stats.read_text(), re.M))
            out.append(int(fields.get("overrun", 0)) + int(fields.get("dropped events", 0)))
        return out

    def begin(self):
        self.put("trace", "")
        self.before = self.counters()
        self.put("tracing_on", "1")

    def end(self):
        self.put("tracing_on", "0")
        text = (self.dir / "trace").read_text()
        overruns = [b - a for a, b in zip(self.before, self.counters())]
        return transfers(text), trace_loss(text, overruns)

    def close(self):
        for event in EVENTS:
            self.put(f"events/{event}/enable", "0")
        self.dir.rmdir()


def kmsg():
    """(sequence, text) of the kernel log records."""
    out = []
    fd = os.open("/dev/kmsg", os.O_RDONLY | os.O_NONBLOCK)
    try:
        while True:
            try:
                record = os.read(fd, 8192).decode(errors="replace")
            except OSError as error:
                if error.errno == errno.EAGAIN:
                    break
                if error.errno == errno.EPIPE:  # overwritten while reading
                    continue
                raise
            head, _, text = record.partition(";")
            out.append((int(head.split(",")[1]), text.strip()))
    finally:
        os.close(fd)
    return out


def kernel_log_since(sequence):
    lines = [text for seq, text in kmsg() if seq > sequence]
    counts = {key: sum(pattern in line for line in lines) for key, pattern in KERNEL_PATTERNS.items()}
    return counts, [line for line in lines if any(p in line for p in KERNEL_PATTERNS.values())]


def find_uart1():
    for line in Path("/proc/tty/driver/ttyAMA").read_text().splitlines():
        if UART1_MMIO.lower() in line.lower():
            return f"/dev/ttyAMA{line.split(':')[0].strip()}"
    raise RuntimeError("Linux UART1 not found in /proc/tty/driver/ttyAMA")


def users(path):
    """PIDs with `path` open."""
    target = os.path.realpath(path)
    out = []
    for fd in Path("/proc").glob("[0-9]*/fd/*"):
        try:
            if os.path.realpath(fd) == target:
                out.append(fd.parts[2])
        except OSError:
            pass
    return out


def clk_counts(clock):
    return (int((CLK / clock / "clk_prepare_count").read_text()),
            int((CLK / clock / "clk_enable_count").read_text()))


class Stimuli:
    def __init__(self, args):
        self.args = args
        self.rate_index = 0
        self.initial_rate = None
        self.kernel_from = None

    def rate_get(self, clock):
        with open(CLK / clock / "clk_rate") as stream:
            stream.read()

    def config_check(self):
        """UART1 must have no other user and an unheld clock, so open and close send both votes."""
        user = [pid for pid in users(self.args.uart) if pid != str(os.getpid())]
        counts = clk_counts("uart")
        if user or counts != (0, 0):
            raise RuntimeError(f"{self.args.uart}: users {user}, uart clock prepare/enable {counts}")

    def config(self):
        # PL011 startup enables uartclk and reads its rate, shutdown disables it.
        fd = os.open(self.args.uart, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
        os.close(fd)

    def apply_rate(self, hz):
        """One overlay cycle that sets i2s to `hz`; checks the result and the node's removal."""
        counts = clk_counts("i2s")
        if counts != (0, 0):
            raise RuntimeError(f"i2s has a consumer: prepare/enable {counts}")
        overlay = OVERLAYS / RATE_NODE
        overlay.mkdir()
        try:
            (overlay / "dtbo").write_bytes((self.args.dtbo / f"rate-{hz}.dtbo").read_bytes())
            status = (overlay / "status").read_text().strip()
            # regulator-fixed probes asynchronously and its assigned rate is set in the platform
            # probe, before the driver binds. Wait for the binding (no SCMI message), then read.
            bound = Path(f"/sys/bus/platform/devices/{RATE_NODE}/driver")
            end = time.monotonic() + 2.0
            while not bound.exists() and time.monotonic() < end:
                time.sleep(0.001)
            now = int((CLK / "i2s" / "clk_rate").read_text())
            if status != "applied" or now != hz:
                raise RuntimeError(f"rate overlay status={status} rate={now}, wanted {hz}")
        finally:
            overlay.rmdir()
        end = time.monotonic() + 1.0
        while (LIVE_DT / RATE_NODE).exists():
            if time.monotonic() >= end:
                raise RuntimeError(f"{RATE_NODE} still in the live device tree after removal")
            time.sleep(0.001)

    def rate_set_begin(self):
        if not OVERLAYS.is_dir():
            os.system("mount -t configfs configfs /sys/kernel/config")
        self.initial_rate = int((CLK / "i2s" / "clk_rate").read_text())
        if not (self.args.dtbo / f"rate-{self.initial_rate}.dtbo").is_file():
            raise RuntimeError(f"no rate-{self.initial_rate}.dtbo to restore i2s")
        self.rates = [hz for hz in RATES if hz != self.initial_rate]
        self.kernel_from = max((seq for seq, _ in kmsg()), default=-1)

    def rate_set(self):
        self.apply_rate(self.rates[self.rate_index % len(self.rates)])
        self.rate_index += 1

    def rate_set_end(self):
        """Restores the saved i2s rate (outside any batch) and reports the kernel log."""
        self.apply_rate(self.initial_rate)
        restored = int((CLK / "i2s" / "clk_rate").read_text())
        counts, lines = kernel_log_since(self.kernel_from)
        for line in lines:
            print(f"SCMI_PREEMPT_KERNEL_LOG {line}", flush=True)
        return {"initial": self.initial_rate, "restored": restored, "cycles": self.rate_index,
                "kernel": counts, "kernel_lines": lines}


def targets(stimulus, clock):
    """(kind, clock, direction) a stimulus is run for."""
    if stimulus == "rate-get":
        return [("RATE_GET", clock, "-")]
    if stimulus == "config":
        return [("CONFIG_SET", "uart", "on"), ("CONFIG_SET", "uart", "off")]
    return [("RATE_SET", "i2s", "-")]


def describe(t):
    """(kind, clock id, direction) of a transfer from Linux's request payload."""
    names = {RATE_SET: "RATE_SET", RATE_GET: "RATE_GET", CONFIG_SET: "CONFIG_SET"}
    if t["pt"] != CLOCK_PROTOCOL or t["msg"] not in names or not t["payload"]:
        return None
    words = [int.from_bytes(bytes.fromhex(t["payload"][i:i + 8]), "little") for i in range(0, len(t["payload"]) - 7, 8)]
    if t["msg"] == RATE_SET:
        return ("RATE_SET", words[1] if len(words) > 1 else None, "-")
    if t["msg"] == CONFIG_SET:
        return ("CONFIG_SET", words[0], "on" if len(words) > 1 and words[1] & 1 else "off")
    return ("RATE_GET", words[0] if words else None, "-")


CLOCK_IDS = {name: i for i, name in enumerate(
    ["uart_apb", "uart", "sys", "slow_sys", "dma", "eth", "eth_tsu", "adc", "pwm0", "pwm1", "audio_out", "i2s"])}


def successful(trace, target):
    kind, clock, direction = target
    return sum(1 for t in trace if t["status"] == 0 and describe(t) == (kind, CLOCK_IDS[clock], direction))


class Run:
    def __init__(self, fixture, trace, out, args):
        self.fixture, self.trace, self.args = fixture, trace, args
        self.file = (out / "batches.jsonl").open("a")
        self.targets = []

    def save(self, name, mode, stimulus, clock, actions, stopped, linux, loss):
        header, histogram, records, lost = stopped
        entry = {
            "name": name, "mode": mode, "stimulus": stimulus, "clock": clock, "actions": actions,
            "header": header, "histogram": histogram, "records": records, "lost": lost,
            "linux": linux, "trace_loss": loss,
        }
        self.file.write(json.dumps(entry) + "\n")
        self.file.flush()
        print(f"SCMI_PREEMPT_SAVED name={name} seq={header[W_BATCH]} mode={mode} stimulus={stimulus} "
              f"clock={clock} actions={actions} records={len(records)} lost={lost} "
              f"transfers={'-' if linux is None else len(linux)} trace_loss={loss or '-'}", flush=True)

    def boot(self):
        self.save("boot", "boot", "boot", "-", 0, self.fixture.stop(), None, None)

    def batch(self, mode, stimulus, clock, action):
        limit = self.fixture.capacity - SLACK
        pace = self.args.pace_us / 1e6
        self.trace.begin()
        self.fixture.start(MODES[mode])
        actions = 0
        try:
            while actions < self.args.max_actions and self.fixture.pending() < limit:
                action()
                actions += 1
                time.sleep(pace)
        finally:
            # Every action returned, so its transfers completed; the sampler stops after them.
            stopped = self.fixture.stop()
            linux, loss = self.trace.end()
            sequence = stopped[0][W_BATCH]
            self.save(f"batch-{sequence:04}", mode, stimulus, clock, actions, stopped, linux, loss)
        return linux

    def measure(self, modes, plan):
        for mode in modes:
            for stimulus, clock, action in plan:
                want = self.args.rate_set_per_kind if stimulus == "rate-set" else self.args.per_kind
                goals = targets(stimulus, clock)
                got = dict.fromkeys(goals, 0)
                for _ in range(self.args.max_batches):
                    linux = self.batch(mode, stimulus, clock, action)
                    gained = {g: successful(linux, g) for g in goals}
                    for g in goals:
                        got[g] += gained[g]
                    if min(got.values()) >= want or not any(gained.values()):
                        break
                for (kind, clk, direction), n in got.items():
                    self.targets.append({"mode": mode, "stimulus": stimulus, "kind": kind, "clock": clk,
                                         "dir": direction, "n": want})
                    verdict = "OK" if n >= want else "UNREACHED"
                    print(f"SCMI_PREEMPT_STIMULUS mode={mode} stimulus={stimulus} kind={kind} clock={clk} "
                          f"dir={direction} transfers={n} want={want} result={verdict}", flush=True)

    def finish(self):
        self.fixture.words[self.fixture.base + W_STATE] = 0
        self.fixture.command(FINISH)
        self.fixture.wait(DONE)


def plan(stimuli, args, helper):
    out = []
    for stimulus in stimuli:
        if stimulus == "rate-get":
            out += [(stimulus, clock, lambda c=clock: helper.rate_get(c)) for clock in args.clock]
        elif stimulus == "config":
            helper.config_check()
            out.append((stimulus, "uart", helper.config))
        elif stimulus == "rate-set":
            out.append((stimulus, "i2s", helper.rate_set))
        else:
            raise ValueError(stimulus)
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("sram", type=lambda v: int(v, 0), help="physical address of RP1's shared SRAM")
    parser.add_argument("out", type=Path, help="run directory: new, or one this boot's earlier run left")
    parser.add_argument("--dtbo", type=Path, help="directory with rate-<hz>.dtbo (RATE_SET only)")
    parser.add_argument("--modes", default="thread,handler,wrapped")
    parser.add_argument("--stimuli", default="rate-get,config,rate-set")
    parser.add_argument("--clock", action="append", help="clock for RATE_GET (repeatable; default sys, eth)")
    parser.add_argument("--uart", help="Linux UART1 tty (default: found by its MMIO address)")
    parser.add_argument("--per-kind", type=int, default=1000,
                        help="successful transfers per mode and target, also the reporting minimum")
    parser.add_argument("--rate-set-per-kind", type=int, default=300,
                        help="the same for RATE_SET; each one is an overlay apply/remove cycle")
    parser.add_argument("--pace-us", type=int, default=300, help="sleep after each action")
    parser.add_argument("--max-actions", type=int, default=400, help="actions per batch at most")
    parser.add_argument("--max-batches", type=int, default=40, help="batches per mode and stimulus at most")
    parser.add_argument("--no-finish", action="store_true", help="leave the fixture running for a later run")
    args = parser.parse_args()
    args.clock = args.clock or ["sys", "eth"]
    modes = args.modes.split(",")
    stimuli = args.stimuli.split(",")
    if "config" in stimuli and not args.uart:
        args.uart = find_uart1()
    if "rate-set" in stimuli and args.dtbo is None:
        parser.error("rate-set needs --dtbo")

    memory = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
    try:
        with mmap.mmap(memory, SRAM_SIZE, offset=args.sram) as window:
            with memoryview(window) as view, view.cast("I") as words:
                fixture = Fixture(words)
                meta_path = args.out / "run.json"
                if meta_path.exists():
                    meta = json.loads(meta_path.read_text())
                    if meta["nonce"] != fixture.nonce or meta.get("finished"):
                        raise RuntimeError("OUT belongs to another boot or a finished run")
                else:
                    args.out.mkdir(parents=True)
                    meta = {"nonce": fixture.nonce, "runs": [], "targets": [], "finished": False}
                state = fixture.word(W_STATE)
                if state == DONE:
                    raise RuntimeError("the fixture has finished")
                run_meta = {"modes": modes, "stimuli": stimuli, "clocks": args.clock, "uart": args.uart,
                            "per_kind": args.per_kind, "rate_set_per_kind": args.rate_set_per_kind,
                            "pace_us": args.pace_us}
                trace = Trace()
                helper = Stimuli(args)
                run = Run(fixture, trace, args.out, args)
                try:
                    if state == RUNNING and fixture.word(W_BATCH) == 0:
                        run.boot()
                    elif state != STOPPED:
                        raise RuntimeError(f"fixture state {state}")
                    if "rate-set" in stimuli:
                        helper.rate_set_begin()
                    try:
                        run.measure(modes, plan(stimuli, args, helper))
                    finally:
                        if "rate-set" in stimuli:
                            run_meta["rate_set"] = helper.rate_set_end()
                    if not args.no_finish:
                        run.finish()
                        meta["finished"] = True
                finally:
                    run.file.close()
                    trace.close()
                    meta["runs"].append(run_meta)
                    meta["targets"] += run.targets
                    meta_path.write_text(json.dumps(meta))
    finally:
        os.close(memory)
    print("SCMI_PREEMPT_COLLECT_END", flush=True)


if __name__ == "__main__":
    main()
