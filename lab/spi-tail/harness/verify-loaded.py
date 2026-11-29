#!/usr/bin/env python3
"""Score detached SPI2/5 under traced Linux clock-summary traffic."""
import base64
import collections
import gzip
import itertools
import re
import sys
from pathlib import Path

INSTANCES = (2, 5)
TRIALS = 9000


def launch_window():
    bounds = (Path(__file__).parent / "HW-BOUNDS.md").read_text()
    (lo, hi), = re.findall(r"^Launch-to-return window: \[(\d+), (\d+)\) µs$", bounds, re.M)
    return int(lo), int(hi)


def fields(line):
    return dict(token.split("=", 1) for token in line.split()[1:])


def rows(data, tag):
    return [fields(line) for line in data.splitlines() if line.startswith(tag + " ")]


def one(data, tag):
    result = rows(data, tag)
    assert len(result) == 1, (tag, result)
    return result[0]


def number(row, key):
    return int(row[key])


def delta(start, end, key):
    return number(end, key) - number(start, key)


def clock_trace(boot, mode):
    data = (boot / f"{mode}-trace.txt").read_text()
    match, = re.findall(r"^CLOCK_TRACE_BEGIN\n(.*?)^CLOCK_TRACE_END$", data, re.M | re.S)
    # The interactive shell may report the clock job's completion on UART.
    notification = re.compile(r"\[\d+\][+-]?\s+Done\s+taskset -c \d+ .*?/clock-load\.sh.*")
    encoded = "".join(line for line in match.splitlines() if not notification.fullmatch(line))
    raw = gzip.decompress(base64.b64decode(encoded, validate=True))
    (boot / f"{mode}-clock-events.txt").write_bytes(raw)
    assert re.findall(r"^CLOCK_SWEEPS=(\d+)$", data, re.M) == ["100"]
    lost = re.findall(r"^\s*(?:overrun|commit overrun|dropped events):\s*(\d+)$", data, re.M)
    assert lost and not any(map(int, lost)), lost
    active = {}
    latency = []
    for line in raw.decode().splitlines():
        if "scmi_xfer_" not in line:
            continue
        match = re.search(
            r"\s(\d+)\.(\d{6}): scmi_xfer_(begin|end): pt=([\da-f]+) msg_id=([\da-f]+)"
            r" seq=([\da-f]+) transfer_id=([\da-f]+) (poll|s)=(-?\d+)$", line, re.I,
        )
        assert match is not None, line
        seconds, micros, event, protocol, message, sequence, transfer, field, status = match.groups()
        stamp = int(seconds) * 1_000_000 + int(micros)
        key = (protocol, message, sequence, transfer)
        if event == "begin":
            assert field == "poll" and key not in active, line
            active[key] = stamp
        else:
            assert field == "s" and status == "0", line
            elapsed = stamp - active.pop(key)
            assert elapsed >= 0, line
            if (protocol, message) == ("14", "06"):
                latency.append(elapsed)
    assert not active and len(latency) >= 100, (active, len(latency))
    latency.sort()
    print(f"SCMI_REPLY boot={boot.name} mode={mode} n={len(latency)} max_us={latency[-1]}")


def pads(data):
    result = {}
    for line in data.splitlines():
        if not line.startswith("PAD_STATE "):
            continue
        _, window, part, *words = line.split()
        assert len(words) == 54, line
        assert (window, part) not in result, line
        result[window, part] = words
    return result


def witness(data, mode, instance, platform):
    if mode == "deferred":
        pending, = [row for row in rows(data, "LOAD_PENDING") if int(row["instance"]) == instance]
        assert 0 <= number(pending, "trial") < TRIALS and (
            number(pending, "end") - number(pending, "start")
        ) % (1 << 32) <= 600, pending
        return
    samples = {int(row["trial"]): row for row in rows(data, "ATTR_SAMPLE")}
    for row in rows(data, "ATTR_ISR"):
        trial = number(row, "trial")
        if trial % 8 != instance or row["irq"] != "57":
            continue
        sample = samples[trial]
        relative = lambda key, row: (number(row, key) - number(sample, "start")) % (1 << 32)
        assert 0 <= trial // 8 < TRIALS
        assert relative("entered", row) < relative("returned", sample), (sample, row)
        assert 0 <= relative("exited", row) - relative("entered", row) <= platform, row
        assert number(sample, "irq57_count") > 0, sample
        return
    raise AssertionError("no in-scope IRQ57 stamp")


def score(boot, data, mode, core=0):
    begin, end = (one(data, "LOAD_" + edge) for edge in ("BEGIN", "END"))
    entries, requests = (delta(begin, end, key) for key in ("entries", "requests"))
    platform = {int(row["irq"]): row for row in rows(data, "ATTR_PLATFORM")}
    assert set(platform) == {53, 57} and platform[53]["entries"] == "0", platform
    assert begin["mode"] == end["mode"] == mode and end["gap_us"] == "3000", (begin, end)
    if core == 0:
        assert entries >= 100 and requests >= 100, (begin, end)
    else:
        assert entries == requests == 0, (begin, end)
        assert 0 < number(one(data, "LOAD_OBSERVER"), "mask_us") <= 160
    assert delta(begin, end, "duplicates") == delta(begin, end, "spurious") == 0, (begin, end)
    print(f"SCMI_WINDOW boot={boot.name} mode={mode} irq57={entries} requests={requests}")
    inventory = collections.defaultdict(list)
    for row in rows(data, "ATTR_IRQ"):
        inventory[number(row, "irq")].append((row["priority"], row["enabled"]))
    priorities = {21: "4", 24: "4", 27: "4"}
    if core == 0:
        priorities.update({53: "0", 57: "6"})
    assert set(inventory) == set(priorities), inventory
    for irq, priority in priorities.items():
        a, b = inventory[irq]
        assert a[0] == priority and b == (priority, "1"), (irq, a, b)
    registers = rows(data, "TAIL_REG")
    assert sorted(number(row, "instance") for row in registers) == list(INSTANCES), registers
    for row in registers:
        assert number(row, "sys") // number(row, "baud") == number(row, "hz") == 1_000_000, row
        assert row["depth"] == "64" and int(row["ctrlr0"], 16) & (1 << 11), row
    results = rows(data, "LOAD_RESULT")
    assert sorted(number(row, "instance") for row in results) == list(INSTANCES), results
    launches = rows(data, "LOAD_LAUNCH")
    assert sorted(number(row, "instance") for row in launches) == list(INSTANCES), launches
    lo, hi = launch_window()
    good = True
    for row in results:
        instance = number(row, "instance")
        hist = [int(part) for part in row["hist"].split(",")]
        assert len(hist) == 18 and min(hist) >= 0, row
        n, worst = sum(hist), number(row, "max_residual")
        cutoff = (99 * n + 99) // 100
        p99 = next(value for value, count in enumerate(itertools.accumulate(hist))
                   if count >= cutoff)
        valid = (n == TRIALS and hist[min(worst, 17)] > 0 and not any(hist[min(worst, 17) + 1:])
                 and hist[0] == 0 and row["failed"] == "0")
        launch, = [stamp for stamp in launches if number(stamp, "instance") == instance]
        valid &= (number(launch, "lo") == lo and number(launch, "hi") == hi
                  and lo <= number(launch, "min") <= number(launch, "max") < hi
                  and launch["outside"] == "0")
        if mode == "default":
            valid &= p99 <= 8 and worst <= 16 and (number(row, "irq57") > 0) == (core == 0)
        else:
            valid &= (worst <= 3 and row["irq57"] == row["deferred_entries"] == "0"
                      and number(row, "pending") > 0 and 0 < number(row, "scope_max") <= 600)
        try:
            if core == 0:
                witness(data, mode, instance, number(platform[57], "worst_us"))
            else:
                assert not rows(data, "ATTR_ISR")
        except (AssertionError, KeyError, ValueError) as exc:
            print(f"WITNESS_FAIL {exc}")
            valid = False
        print(f"LOAD_GATE boot={boot.name} mode={mode} instance={instance} n={n} p99={p99} "
              f"max={worst} irq57={row['irq57']} pending={row['pending']} "
              f"scope_max={row['scope_max']} failed={row['failed']} {'PASS' if valid else 'FAIL'}")
        good &= valid
    return good


def check(boot, core=None):
    good = True
    payloads = {}
    phases = [("ready", "SPI25_AWAIT_DEFAULT")]
    if core is None:
        phases.extend([("default", "SPI25_AWAIT_DEFERRED"), ("deferred", "SPI25_FINISHED")])
    else:
        phases.append(("default", "SPI25_FINISHED"))
    for mode, terminal in phases:
        try:
            data = (boot / f"{mode}.payload").read_text()
            assert data.splitlines()[-1] == terminal and data.splitlines().count(terminal) == 1
            payloads[mode] = data
            if mode != "ready":
                if core is not None:
                    assert number(one(data, "LOAD_CORE"), "core") == core
                good &= score(boot, data, mode, core or 0)
        except (AssertionError, KeyError, ValueError, StopIteration, OSError) as exc:
            print(f"PAYLOAD_FAIL boot={boot.name} mode={mode} {type(exc).__name__} {exc}")
            good = False
        if mode != "ready":
            try:
                clock_trace(boot, mode)
            except (AssertionError, KeyError, ValueError, OSError) as exc:
                print(f"SCMI_REPLY_FAIL boot={boot.name} mode={mode} {type(exc).__name__} {exc}")
                good = False
    try:
        data = "".join(payloads.values())
        snapshots = pads(data)
        initial = snapshots["window=init", "part=before"]
        bringup, = pads((boot / "bringup.payload").read_text()).values()
        expected = 6 if core is None else 4
        assert len(snapshots) == expected and all(words == initial for words in snapshots.values())
        for pin in (0, 1, 2, 3, 12, 13, 14, 15, 24, 26):
            assert initial[pin] == bringup[pin] and int(initial[pin].split(":")[0], 16) & 31 != 8
        assert one("\n".join(line for line in data.splitlines() if "window=campaign" in line),
                   "PAD_GATE")["equal"] == "1"
        assert (boot / "phase.rc").read_text().strip() == "0"
    except (AssertionError, KeyError, ValueError, OSError) as exc:
        print(f"BOOT_GATE_FAIL boot={boot.name} {type(exc).__name__} {exc}")
        good = False
    return good


if __name__ == "__main__":
    paths = sys.argv[1:]
    core = None
    if paths[:1] == ["--core"]:
        core = int(paths[1])
        paths = paths[2:]
    scores = [check(Path(boot), core) for boot in paths]
    sys.exit(not scores or not all(scores))
