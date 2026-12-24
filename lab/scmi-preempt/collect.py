#!/usr/bin/env python3
"""Run on Linux as root: send SCMI messages of one kind per batch and save the fixture's records.

The firmware's first batch covers Linux's clock discovery from the first stamp after READY and
runs until the first run of this script stops it. Then, for every mode and stimulus (a stage),
batches run until each target of the stage (a clock, a CONFIG_SET direction) has --per-kind
(RATE_SET: --rate-set-per-kind) successful commands in Linux's trace. That number is also the
reporting minimum: analyse.py reports INCOMPLETE below it.

OUT/run.json is the manifest. A run writes its planned stages and targets before it measures and
records every stage's outcome and the i2s restore on every exit path; OUT/batches.jsonl holds one
JSON object per batch. A later run on the same boot (same firmware nonce) appends to the same OUT
after checking that no batch is missing, so the stimuli can be split over several runs;
--no-finish leaves the fixture waiting for the next run, otherwise a successful run ends it
(FINISH).
"""

import argparse
import errno
import json
import mmap
import os
import subprocess
import re
import time
from pathlib import Path

LINK = 0xC000
COMMAND, DESCRIPTOR = LINK + 0x3EC8, LINK + 0x3ECC
SRAM_BASE, SRAM_SIZE = 0x2000_0000, 0x1_0000
RUN, STOP, FINISH = 0x5350_0100, 0x5350_0200, 0x5350_0300
RUNNING, STOPPED, DONE = 1, 2, 3
MAGIC, VERSION = int.from_bytes(b"SPRE", "little"), 3
# Header word indices, as in src/main.rs.
W_MAGIC, W_VERSION, W_HEADER_WORDS, W_CAPACITY, W_RECORD_WORDS, W_STATE, W_MODE, W_BATCH = range(8)
W_NONCE, W_CLASSES, W_BINS = 10, 27, 28
RING_HEADER = 3
MODES = {"thread": 0, "handler": 1, "wrapped": 2}
CLOCK_PROTOCOL = 0x14
RATE_SET, RATE_GET, CONFIG_SET = 5, 6, 7
# i2s rates for RATE_SET; each cycle picks one that differs from the current rate. The restore
# also needs one for the rate before the first cycle (HW 2026-12: 50 MHz).
RATES = (25_000_000, 12_500_000, 6_250_000)
RESTORABLE = RATES + (50_000_000,)
# Records the firmware may still push after the collector decided to stop.
SLACK = 16
RATE_NODE = "scmi-preempt-rate"
BIND_TIMEOUT = 2.0
REMOVE_TIMEOUT = 1.0

TRACING = Path("/sys/kernel/tracing")
EVENTS = ("scmi/scmi_xfer_begin", "scmi/scmi_xfer_end", "scmi/scmi_msg_dump")
BEGIN = re.compile(r"scmi_xfer_begin: pt=([0-9a-fA-F]+) msg_id=([0-9a-fA-F]+) seq=([0-9a-fA-F]+) transfer_id=([0-9a-fA-F]+)")
END = re.compile(r"scmi_xfer_end: pt=([0-9a-fA-F]+) msg_id=([0-9a-fA-F]+) seq=([0-9a-fA-F]+) transfer_id=([0-9a-fA-F]+) s=(-?\d+)")
DUMP = re.compile(r"scmi_msg_dump: id=(\d+) ch=([0-9a-fA-F]+) pt=([0-9a-fA-F]+) t=(\S+) msg_id=([0-9a-fA-F]+) seq=([0-9a-fA-F]+) s=-?\d+ pyld=([0-9a-fA-F]*)")
LOST = re.compile(r"\[LOST(?: \d+)? EVENTS\]")
ENTRIES = re.compile(r"^# entries-in-buffer/entries-written: (\d+)/(\d+)", re.M)
# PL011 of RP1 UART1 in /proc/tty/driver/ttyAMA (the BAR address of 0x40034000).
UART1_MMIO = "mmio:0x1F00034000"
# Kernel log lines of the overlay cycles: OF refcount errors, and a failed probe of the node
# (6.12: "reg-fixed-voltage scmi-preempt-rate: probe with driver reg-fixed-voltage failed with
# error -12"; older kernels: "probe of scmi-preempt-rate failed with error").
KERNEL_PATTERNS = {"of_leak": re.compile(r"OF: ERROR: memory leak"),
                   "probe_fail": re.compile(RATE_NODE + r": probe with driver \S+ failed|probe of " + RATE_NODE + " failed")}
CLOCK_IDS = {name: i for i, name in enumerate(
    ["uart_apb", "uart", "sys", "slow_sys", "dma", "eth", "eth_tsu", "adc", "pwm0", "pwm1", "audio_out", "i2s"])}


CONTROL_DESC = (LINK + 0x3ED4) // 4
CONTROL = (LINK + 0x200) // 4
CONTROL_WORDS = 2


def checked_epoch():
    start, version, epoch = map(lambda x: int(x, 0), subprocess.check_output(["lab-word", "check"], text=True).split())
    if (start, version) != (0x3EC0, 0x304) or not epoch or epoch & 1:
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
        return self.words[CONTROL if index == W_STATE else self.base + index]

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
        if (self.words[e], self.words[e + 1], self.words[e]) != (self.epoch, 0x03044C52, self.epoch):
            raise RuntimeError("live firmware changed")
        self.link[index - LINK // 4] = value

    def command(self, value):
        self.store(COMMAND // 4, value)

    def pending(self):
        head, tail = self.words[self.ring], self.words[CONTROL + 1]
        return (head - tail) & 0xFFFF_FFFF

    def drain(self):
        """Returns the records and frees the ring."""
        head, tail = self.words[self.ring], self.words[CONTROL + 1]
        records = []
        while tail != head:
            slot = self.ring + RING_HEADER + (tail % self.capacity) * self.record_words
            records.append([self.words[slot + i] for i in range(self.record_words)])
            tail = (tail + 1) & 0xFFFF_FFFF
        self.store(CONTROL + 1, tail)
        return records

    def wait(self, state, timeout=10.0):
        end = time.monotonic() + timeout
        while self.word(W_STATE) != state:
            if time.monotonic() >= end:
                raise TimeoutError(f"fixture state {self.word(W_STATE)}, waiting for {state}")
            time.sleep(0.001)

    def start(self, mode):
        """Returns once the sampler has taken its first stamp (it then reports RUNNING)."""
        self.store(CONTROL, 0)
        self.command(RUN | mode)
        self.wait(RUNNING)

    def stop(self):
        self.command(STOP)
        self.wait(STOPPED)
        header = [self.word(i) for i in range(self.header_words)]
        histogram = [self.words[self.histogram + i] for i in range(self.bins)]
        lost = self.words[self.ring + 2]
        return header, histogram, self.drain(), lost

    def finish(self):
        self.store(CONTROL, 0)
        self.command(FINISH)
        self.wait(DONE)


def transfers(text):
    """Linux's SCMI commands in send order (the order of their CMND dumps), and the events that
    could not be tied together. A command: pt, msg, seq, payload, status, instance, channel and
    `problem` (None, or why its begin, command and end do not belong together)."""
    out, problems = [], []
    pending, by_id = [], {}
    for line in text.splitlines():
        if m := BEGIN.search(line):
            t = {"pt": int(m[1], 16), "msg": int(m[2], 16), "seq": int(m[3], 16), "tid": m[4], "payload": None,
                 "status": None, "instance": None, "ch": None, "problem": None}
            if m[4] in by_id:
                problems.append(f"transfer id {m[4]} reused before its end")
            by_id[m[4]] = t
            pending.append(t)
        elif m := DUMP.search(line):
            if m[4] != "CMND":
                continue
            key = (int(m[3], 16), int(m[5], 16), int(m[6], 16))
            matches = [t for t in pending if (t["pt"], t["msg"], t["seq"]) == key]
            command = {"pt": key[0], "msg": key[1], "seq": key[2], "tid": None, "payload": m[7].lower(),
                       "status": None, "instance": int(m[1]), "ch": int(m[2], 16), "problem": None}
            if len(matches) == 1:
                t = matches[0]
                pending.remove(t)
                t.update(payload=command["payload"], instance=command["instance"], ch=command["ch"])
                out.append(t)
            else:
                command["problem"] = "ambiguous begin" if matches else "command without begin"
                for t in matches:
                    pending.remove(t)
                    t["problem"] = "ambiguous begin"
                out.append(command)
        elif m := END.search(line):
            t = by_id.pop(m[4], None)
            if t is None:
                problems.append(f"end of transfer id {m[4]} without a begin")
            else:
                t["status"] = int(m[5])
                end = (int(m[1], 16), int(m[2], 16), int(m[3], 16))
                if end != (t["pt"], t["msg"], t["seq"]) and t["problem"] is None:
                    t["problem"] = (f"end of transfer id {m[4]} has pt={end[0]:02x} msg={end[1]:02x} seq={end[2]:04x}, "
                                    f"its begin pt={t['pt']:02x} msg={t['msg']:02x} seq={t['seq']:04x}")
    for t in pending:
        problems.append(f"begin pt={t['pt']:02x} msg={t['msg']:02x} seq={t['seq']:04x} without a command")
    for t in out:
        if t["problem"] is None and t["status"] is None:
            t["problem"] = "no end"
    return out, problems


def ours(commands, instance, channel):
    """The commands of the RP1 SCMI instance; one of unknown instance counts as ours. A command of
    that instance on another channel is ours with a problem: nothing on it can be paired."""
    out = []
    for t in commands:
        if t["instance"] not in (instance, None) and not t["problem"]:
            continue
        if t["instance"] == instance and t["ch"] != channel and not t["problem"]:
            t = {**t, "problem": f"channel {t['ch']:#x} of the RP1 instance, not {channel:#x}"}
        out.append(t)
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
    """Linux's SCMI transfers in a private ftrace instance, ordered across CPUs."""

    def __init__(self):
        if not (TRACING / "events").is_dir():
            os.system("mount -t tracefs tracefs /sys/kernel/tracing")
        self.dir = TRACING / "instances/scmi-preempt"
        if not self.dir.is_dir():
            self.dir.mkdir()
        self.put("tracing_on", "0")
        self.put("trace_clock", "global")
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
        """(commands, problems, loss)."""
        self.put("tracing_on", "0")
        text = (self.dir / "trace").read_text()
        overruns = [b - a for a, b in zip(self.before, self.counters())]
        return (*transfers(text), trace_loss(text, overruns))

    def close(self):
        for event in EVENTS:
            self.put(f"events/{event}/enable", "0")
        self.dir.rmdir()


class System:
    """The Linux interfaces the stimuli use. Tests replace it."""

    CLK = Path("/sys/kernel/debug/clk")
    OVERLAYS = Path("/sys/kernel/config/device-tree/overlays")
    LIVE_DT = Path("/sys/firmware/devicetree/base")
    DEVICES = Path("/sys/bus/platform/devices")

    def __init__(self, dtbo_dir=None):
        self.dtbo_dir = dtbo_dir

    def clk_rate(self, clock):
        """Reads the rate; clk-scmi sends RATE_GET for it."""
        return int((self.CLK / clock / "clk_rate").read_text())

    def clk_counts(self, clock):
        return (int((self.CLK / clock / "clk_prepare_count").read_text()),
                int((self.CLK / clock / "clk_enable_count").read_text()))

    def tty_users(self, path):
        target = os.path.realpath(path)
        out = []
        for fd in Path("/proc").glob("[0-9]*/fd/*"):
            try:
                if os.path.realpath(fd) == target and fd.parts[2] != str(os.getpid()):
                    out.append(fd.parts[2])
            except OSError:
                pass
        return out

    def open_close(self, path):
        os.close(os.open(path, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK))

    def dtbo(self, hz):
        path = self.dtbo_dir / f"rate-{hz}.dtbo"
        return path.read_bytes() if path.is_file() else None

    def overlay_apply(self, data):
        if not self.OVERLAYS.is_dir():
            os.system("mount -t configfs configfs /sys/kernel/config")
        overlay = self.OVERLAYS / RATE_NODE
        overlay.mkdir()
        (overlay / "dtbo").write_bytes(data)
        return (overlay / "status").read_text().strip()

    def overlay_remove(self):
        (self.OVERLAYS / RATE_NODE).rmdir()

    def bound(self):
        """The probe registered its regulator, which it does after the assigned rate is set. The
        `driver` link is no proof: the driver core makes it before it calls the probe."""
        return any((self.DEVICES / RATE_NODE / "regulator").glob("regulator.*"))

    def live(self):
        return (self.LIVE_DT / RATE_NODE).exists()

    def kmsg(self):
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


def find_uart1():
    for line in Path("/proc/tty/driver/ttyAMA").read_text().splitlines():
        if UART1_MMIO.lower() in line.lower():
            return f"/dev/ttyAMA{line.split(':')[0].strip()}"
    raise RuntimeError("Linux UART1 not found in /proc/tty/driver/ttyAMA")


def wait_until(condition, timeout):
    end = time.monotonic() + timeout
    while not condition():
        if time.monotonic() >= end:
            return False
        time.sleep(0.001)
    return True


class Stimuli:
    def __init__(self, system, uart=None):
        self.system = system
        self.uart = uart
        self.cycles = 0
        self.initial_rate = self.current = None
        self.kernel_from = None
        self.bind_waits = []

    def rate_get(self, clock):
        self.system.clk_rate(clock)

    def config_check(self):
        """UART1 must have no other user and an unheld clock, so open and close send both votes."""
        user = self.system.tty_users(self.uart)
        counts = self.system.clk_counts("uart")
        if user or counts != (0, 0):
            raise RuntimeError(f"{self.uart}: users {user}, uart clock prepare/enable {counts}")

    def config(self):
        # PL011 startup enables uartclk and reads its rate, shutdown disables it.
        self.system.open_close(self.uart)

    def apply_rate(self, hz):
        """One overlay cycle that sets i2s to `hz`: the driver must bind, the rate must match and
        the node must leave the live device tree after removal."""
        counts = self.system.clk_counts("i2s")
        if counts != (0, 0):
            raise RuntimeError(f"i2s has a consumer: prepare/enable {counts}")
        status = self.system.overlay_apply(self.system.dtbo(hz))
        try:
            # regulator-fixed probes asynchronously. Its regulator exists only after the assigned
            # rate is set; wait for it (no SCMI message), then read.
            start = time.monotonic()
            bound = wait_until(self.system.bound, BIND_TIMEOUT)
            self.bind_waits.append(time.monotonic() - start)
            if not bound:
                raise RuntimeError(f"{RATE_NODE} did not bind within {BIND_TIMEOUT} s (status={status})")
            now = self.system.clk_rate("i2s")
            if status != "applied" or now != hz:
                raise RuntimeError(f"rate overlay status={status} rate={now}, wanted {hz}")
        finally:
            self.system.overlay_remove()
            if not wait_until(lambda: not self.system.live(), REMOVE_TIMEOUT):
                raise RuntimeError(f"{RATE_NODE} still in the live device tree after removal")

    def rate_set_begin(self):
        self.initial_rate = self.current = self.system.clk_rate("i2s")
        if self.initial_rate not in RESTORABLE or self.system.dtbo(self.initial_rate) is None:
            raise RuntimeError(f"no rate-{self.initial_rate}.dtbo to restore i2s")
        self.kernel_from = max((seq for seq, _ in self.system.kmsg()), default=-1)

    def rate_set(self):
        rates = [hz for hz in RATES if hz != self.current]
        hz = rates[self.cycles % len(rates)]
        self.apply_rate(hz)
        self.current = hz
        self.cycles += 1

    def restore(self):
        """Restores the saved i2s rate outside any batch; returns the outcome, never raises."""
        outcome = {"initial": self.initial_rate, "restored": None, "cycles": self.cycles, "ok": False}
        try:
            self.apply_rate(self.initial_rate)
            outcome["restored"] = self.system.clk_rate("i2s")
            outcome["ok"] = outcome["restored"] == self.initial_rate
        except Exception as error:  # recorded in the manifest
            outcome["error"] = str(error)
            try:
                outcome["restored"] = self.system.clk_rate("i2s")
            except Exception:
                pass
        waits = self.bind_waits
        print(f"SCMI_PREEMPT_BIND_WAIT cycles={len(waits)} max_ms={max(waits, default=0) * 1000:.1f} "
              f"timeout_ms={BIND_TIMEOUT * 1000:.0f}", flush=True)
        lines = [text for seq, text in self.system.kmsg() if seq > self.kernel_from]
        outcome["kernel"] = {key: sum(bool(p.search(line)) for line in lines) for key, p in KERNEL_PATTERNS.items()}
        outcome["kernel_lines"] = [line for line in lines if any(p.search(line) for p in KERNEL_PATTERNS.values())]
        for line in outcome["kernel_lines"]:
            print(f"SCMI_PREEMPT_KERNEL_LOG {line}", flush=True)
        return outcome


def targets(stimulus, clock):
    """(kind, clock, direction) a stimulus is run for."""
    if stimulus == "rate-get":
        return [("RATE_GET", clock, "-")]
    if stimulus == "config":
        return [("CONFIG_SET", "uart", "on"), ("CONFIG_SET", "uart", "off")]
    return [("RATE_SET", "i2s", "-")]


def describe(t):
    """(kind, clock id, direction) of a command from Linux's request payload."""
    names = {RATE_SET: "RATE_SET", RATE_GET: "RATE_GET", CONFIG_SET: "CONFIG_SET"}
    if t["pt"] != CLOCK_PROTOCOL or t["msg"] not in names or not t["payload"]:
        return None
    words = [int.from_bytes(bytes.fromhex(t["payload"][i:i + 8]), "little") for i in range(0, len(t["payload"]) - 7, 8)]
    if t["msg"] == RATE_SET:
        return ("RATE_SET", words[1] if len(words) > 1 else None, "-")
    if t["msg"] == CONFIG_SET:
        return ("CONFIG_SET", words[0], "on" if len(words) > 1 and words[1] & 1 else "off")
    return ("RATE_GET", words[0] if words else None, "-")


def successful(trace, target):
    kind, clock, direction = target
    return sum(1 for t in trace if t["status"] == 0 and not t["problem"]
               and describe(t) == (kind, CLOCK_IDS[clock], direction))


class Manifest:
    """OUT/run.json, rewritten whole after every change."""

    def __init__(self, out, nonce):
        self.path = out / "run.json"
        if self.path.exists():
            self.data = json.loads(self.path.read_text())
            if self.data["nonce"] != nonce or self.data.get("finished"):
                raise RuntimeError("OUT belongs to another boot or a finished run")
        else:
            out.mkdir(parents=True, exist_ok=True)
            self.data = {"nonce": nonce, "runs": [], "finished": False, "instance": None, "channel": None}

    def save(self):
        tmp = self.path.with_suffix(".tmp")
        tmp.write_text(json.dumps(self.data))
        tmp.replace(self.path)


def saved_sequences(out):
    path = out / "batches.jsonl"
    if not path.exists():
        return []
    return [json.loads(line)["header"][W_BATCH] for line in path.read_text().splitlines() if line]


class Campaign:
    def __init__(self, fixture, trace, stimuli, args):
        self.fixture, self.trace, self.stimuli, self.args = fixture, trace, stimuli, args
        self.manifest = Manifest(args.out, fixture.nonce)
        self.file = None
        self.instance = self.channel = None

    def save_batch(self, name, mode, stimulus, clock, actions, stopped, linux, problems, loss):
        header, histogram, records, lost = stopped
        entry = {
            "name": name, "mode": mode, "stimulus": stimulus, "clock": clock, "actions": actions,
            "header": header, "histogram": histogram, "records": records, "lost": lost,
            "linux": linux, "trace_problems": problems, "trace_loss": loss,
        }
        self.file.write(json.dumps(entry) + "\n")
        self.file.flush()
        print(f"SCMI_PREEMPT_SAVED name={name} seq={header[W_BATCH]} mode={mode} stimulus={stimulus} "
              f"clock={clock} actions={actions} records={len(records)} lost={lost} "
              f"commands={'-' if linux is None else len(linux)} trace_problems={len(problems or [])} "
              f"trace_loss={loss or '-'}", flush=True)

    def identify(self):
        """The RP1 SCMI instance and its command channel: the ones that carry a RATE_GET of RP1's
        sys clock."""
        self.trace.begin()
        self.stimuli.rate_get("sys")
        commands, _, _ = self.trace.end()
        ids = {(t["instance"], t["ch"]) for t in commands if (t["pt"], t["msg"]) == (CLOCK_PROTOCOL, RATE_GET)
               and t["instance"] is not None}
        if len(ids) != 1:
            raise RuntimeError(f"cannot identify the RP1 SCMI instance and channel: {ids}")
        instance, channel = ids.pop()
        for key, value in (("instance", instance), ("channel", channel)):
            known = self.manifest.data.get(key)
            if known is not None and known != value:
                raise RuntimeError(f"RP1 SCMI {key} {value}, earlier runs {known}")
        self.manifest.data.update(instance=instance, channel=channel)
        self.instance, self.channel = instance, channel

    def batch(self, mode, stimulus, clock, action):
        limit = self.fixture.capacity - SLACK
        self.trace.begin()
        self.fixture.start(MODES[mode])
        actions = 0
        try:
            while actions < self.args.max_actions and self.fixture.pending() < limit:
                action()
                actions += 1
                time.sleep(self.args.pace_us / 1e6)
        finally:
            # Every action returned, so its commands completed; the sampler stops after them.
            stopped = self.fixture.stop()
            commands, problems, loss = self.trace.end()
            linux = ours(commands, self.instance, self.channel)
            self.save_batch(f"batch-{stopped[0][W_BATCH]:04}", mode, stimulus, clock, actions, stopped, linux,
                            problems, loss)
        return linux

    def stage(self, stage, action, check):
        stage["state"] = "running"
        self.manifest.save()
        try:
            if check:
                check()
            want = stage["targets"][0]["n"]
            goals = [(t["kind"], t["clock"], t["dir"]) for t in stage["targets"]]
            got = dict.fromkeys(goals, 0)
            for _ in range(self.args.max_batches):
                linux = self.batch(stage["mode"], stage["stimulus"], stage["clock"], action)
                gained = {g: successful(linux, g) for g in goals}
                for g in goals:
                    got[g] += gained[g]
                if min(got.values()) >= want or not any(gained.values()):
                    break
            stage["commands"] = {"/".join(g): n for g, n in got.items()}
            stage["state"] = "done"
            for (kind, clock, direction), n in got.items():
                print(f"SCMI_PREEMPT_STIMULUS mode={stage['mode']} stimulus={stage['stimulus']} kind={kind} "
                      f"clock={clock} dir={direction} commands={n} want={want} "
                      f"result={'OK' if n >= want else 'UNREACHED'}", flush=True)
        except Exception as error:
            stage["state"], stage["error"] = "failed", f"{type(error).__name__}: {error}"
            raise
        finally:
            self.manifest.save()

    def plan(self):
        stages = []
        for mode in self.args.modes:
            for stimulus in self.args.stimuli:
                clocks = self.args.clock if stimulus == "rate-get" else ["uart" if stimulus == "config" else "i2s"]
                for clock in clocks:
                    want = self.args.rate_set_per_kind if stimulus == "rate-set" else self.args.per_kind
                    stages.append({"mode": mode, "stimulus": stimulus, "clock": clock, "state": "planned",
                                   "targets": [{"stimulus": stimulus, "kind": k, "clock": c, "dir": d, "n": want}
                                               for k, c, d in targets(stimulus, clock)]})
        return stages

    def action(self, stage):
        if stage["stimulus"] == "rate-get":
            return (lambda: self.stimuli.rate_get(stage["clock"])), None
        if stage["stimulus"] == "config":
            return self.stimuli.config, self.stimuli.config_check
        return self.stimuli.rate_set, None

    def run(self):
        data = self.manifest.data
        state = self.fixture.word(W_STATE)
        saved = saved_sequences(self.args.out)
        if state == DONE:
            raise RuntimeError("the fixture has finished")
        boot = state == RUNNING and self.fixture.word(W_BATCH) == 0 and not saved
        if not boot:
            if state != STOPPED:
                raise RuntimeError(f"fixture state {state}")
            if not saved or saved[-1] != self.fixture.word(W_BATCH):
                raise RuntimeError(f"OUT ends at batch {saved[-1] if saved else None}, the fixture at "
                                   f"{self.fixture.word(W_BATCH)}: a batch is missing")
        run = {"args": {k: (str(v) if isinstance(v, Path) else v) for k, v in vars(self.args).items()},
               "stages": self.plan(), "outcome": "running", "needs_restore": "rate-set" in self.args.stimuli,
               "restore": None}
        data["runs"].append(run)
        self.manifest.save()
        self.file = (self.args.out / "batches.jsonl").open("a")
        began = False
        try:
            if boot:
                self.save_batch("boot", "boot", "boot", "-", 0, self.fixture.stop(), None, None, None)
            self.identify()
            if run["needs_restore"]:
                self.stimuli.rate_set_begin()
                began = True
            for stage in run["stages"]:
                self.stage(stage, *self.action(stage))
            run["outcome"] = "ok"
        except Exception as error:
            run["outcome"], run["error"] = "failed", f"{type(error).__name__}: {error}"
            raise
        finally:
            if began:
                run["restore"] = self.stimuli.restore()
                print(f"SCMI_PREEMPT_RESTORE ok={run['restore']['ok']} initial={run['restore']['initial']} "
                      f"restored={run['restore']['restored']}", flush=True)
                if not run["restore"]["ok"] and run["outcome"] == "ok":
                    run["outcome"], run["error"] = "failed", "i2s rate not restored"
            if run["outcome"] == "ok" and not self.args.no_finish:
                self.fixture.finish()
                data["finished"] = True
            self.file.close()
            self.manifest.save()
        if run["outcome"] != "ok":
            raise RuntimeError(run["error"])


def parse(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("sram", type=lambda v: int(v, 0), help="physical address of RP1's shared SRAM")
    parser.add_argument("out", type=Path, help="run directory: new, or one this boot's earlier run left")
    parser.add_argument("--dtbo", type=Path, help="directory with rate-<hz>.dtbo (RATE_SET only)")
    parser.add_argument("--modes", default="thread,handler,wrapped")
    parser.add_argument("--stimuli", default="rate-get,config,rate-set")
    parser.add_argument("--clock", action="append", help="clock for RATE_GET (repeatable; default sys, eth)")
    parser.add_argument("--uart", help="Linux UART1 tty (default: found by its MMIO address)")
    parser.add_argument("--per-kind", type=int, default=1000,
                        help="successful commands per mode and target, also the reporting minimum")
    parser.add_argument("--rate-set-per-kind", type=int, default=300,
                        help="the same for RATE_SET; each one is an overlay apply/remove cycle")
    parser.add_argument("--pace-us", type=int, default=300, help="sleep after each action")
    parser.add_argument("--max-actions", type=int, default=400,
                        help="actions per batch at most (not a total: every mode and stimulus runs its own "
                             "batches; RATE_SET overlay cycles in all are about --rate-set-per-kind per mode, "
                             "capped at --max-actions x --max-batches per mode, plus one restore)")
    parser.add_argument("--max-batches", type=int, default=40, help="batches per stage (mode, stimulus, clock) at most")
    parser.add_argument("--no-finish", action="store_true", help="leave the fixture running for a later run")
    args = parser.parse_args(argv)
    args.clock = args.clock or ["sys", "eth"]
    args.modes = args.modes.split(",")
    args.stimuli = args.stimuli.split(",")
    if "rate-set" in args.stimuli and args.dtbo is None:
        parser.error("rate-set needs --dtbo")
    return args


def main():
    args = parse()
    if "config" in args.stimuli and not args.uart:
        args.uart = find_uart1()
    epoch = checked_epoch()
    if args.sram != 0x1F00400000:
        raise RuntimeError("unexpected RP1 SRAM base")
    memory = os.open("/dev/mem", os.O_RDWR | os.O_SYNC)
    try:
        with (mmap.mmap(memory, SRAM_SIZE, prot=mmap.PROT_READ, offset=args.sram) as window,
              mmap.mmap(memory, 0x3F00, offset=args.sram + LINK) as page):
            with memoryview(window) as view, view.cast("I") as words, memoryview(page).cast("I") as link:
                trace = Trace()
                try:
                    Campaign(Fixture(words, link, epoch), trace, Stimuli(System(args.dtbo), args.uart), args).run()
                finally:
                    trace.close()
    finally:
        os.close(memory)
    print("SCMI_PREEMPT_COLLECT_END", flush=True)


if __name__ == "__main__":
    main()
