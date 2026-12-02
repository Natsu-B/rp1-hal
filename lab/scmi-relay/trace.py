#!/usr/bin/env python3
"""Linux's view of SCMI transfers while lab/scmi-relay runs. On the guest, as root:

    trace.py replies OUT [--chunks N]   N x 100 reads of clk_summary (12 requests each), traced
    trace.py window OUT --seconds S     clk_summary read in a loop for S s, traced; another
                                        process holds proc1's server meanwhile (rows F2, F3)
    trace.py irq57-window OUT          one clk_summary sweep for the active IRQ57 window
    trace.py --verify OUT               the result again, from the saved files (on the host)

Each traced transfer is a pair of the kernel's `scmi_xfer_begin` / `scmi_xfer_end` events with
the protocol, message, sequence and status (`s=`); -110 is a timeout. Prints one result line,
`TRACE_REPLIES ...` or `TRACE_WINDOW ...`, and `TRACE_FAIL` lines.
"""
import argparse
import gzip
import json
import os
import re
import sys
import time
from pathlib import Path

TRACING = Path("/sys/kernel/tracing")
CLOCKS = "/sys/kernel/debug/clk/clk_summary"
SWEEPS = 100  # 12 requests a sweep
LIMIT_US = 28_000  # Linux gives up after this
LINE = re.compile(r"\s(\d+)\.(\d{6}): (scmi_xfer_begin|scmi_xfer_end): (.*)")
# The kernel prints these fields in upper case hex.
XFER = re.compile(
    r"pt=([0-9a-fA-F]+) msg_id=([0-9a-fA-F]+) seq=([0-9a-fA-F]+) transfer_id=([0-9a-fA-F]+) (?:poll|s)=(-?\d+)")
TIMEOUT = -110
CLOCK_PROTOCOL, RATE_GET = 0x14, 0x06


def record(out, mode, run):
    """Traces `run(chunk)` once per chunk into OUT/trace-NN.gz."""
    out.mkdir(parents=True)
    if not os.path.ismount(TRACING):
        os.system("mount -t tracefs tracefs /sys/kernel/tracing")
    instance = TRACING / "instances/scmi-relay"
    instance.mkdir()
    put = lambda name, text: (instance / name).write_text(text)
    chunks = 0
    try:
        put("tracing_on", "0")
        put("trace_clock", "global")
        put("buffer_size_kb", "8192")
        for event in ("scmi/scmi_xfer_begin", "scmi/scmi_xfer_end"):
            put(f"events/{event}/enable", "1")
        while True:
            put("trace", "")
            put("tracing_on", "1")
            more = run(chunks)
            put("tracing_on", "0")
            (out / f"trace-{chunks:02}.gz").write_bytes(gzip.compress((instance / "trace").read_bytes()))
            stats = "".join(p.read_text() for p in sorted(instance.glob("per_cpu/cpu*/stats")))
            (out / f"stats-{chunks:02}").write_text(stats)
            chunks += 1
            if not more:
                break
    finally:
        put("tracing_on", "0")
        instance.rmdir()
    (out / "mode.json").write_text(json.dumps(mode))
    return verify(out)


def sweep():
    with open(CLOCKS, "rb") as stream:
        stream.read()


def transfers(out, failures, strict=False):
    """Every transfer that began and ended in a trace, in order: (begin_us, took_us, pt, msg, s, seq)."""
    done = []
    files = sorted(out.glob("trace-*.gz"))
    for path in files:
        stats = path.with_name(path.name.replace("trace", "stats").replace(".gz", ""))
        lost = re.findall(r"^\s*(?:overrun|commit overrun|dropped events):\s*(\d+)$",
                          stats.read_text() if stats.exists() else "", re.M)
        if not lost or any(map(int, lost)):
            failures.append(f"{path.name}: lost events {lost}")
        active = {}
        for line in gzip.decompress(path.read_bytes()).decode(errors="replace").splitlines():
            match = LINE.search(line)
            if not match:
                continue
            now = int(match[1]) * 1_000_000 + int(match[2])
            fields = XFER.search(match[4])
            if not fields:
                failures.append(f"{path.name}: unreadable {match[4]!r}")
                continue
            key = fields.group(1, 2, 3, 4)
            if match[3] == "scmi_xfer_begin":
                if strict and key in active:
                    failures.append(f"{path.name}: duplicate begin {key}")
                active[key] = now
                continue
            if key not in active:
                if strict:
                    failures.append(f"{path.name}: end without begin {key}")
                continue
            begin = active.pop(key)
            done.append((begin, now - begin, int(fields[1], 16), int(fields[2], 16), int(fields[5]), int(fields[3], 16)))
        if active:
            failures.append(f"{path.name}: {len(active)} transfers without an end")
    return files, done


def verify(out):
    mode = json.loads((out / "mode.json").read_text())
    failures = []
    irq57 = mode["kind"] == "irq57-window"
    files, done = transfers(out, failures, strict=irq57)
    if len(files) != mode["chunks"]:
        failures.append(f"{len(files)} of {mode['chunks']} traces")
    ok = sorted(took for _, took, _, _, s, _ in done if s == 0)
    errors = [(begin, took, pt, msg, s) for begin, took, pt, msg, s, _ in done if s != 0]
    n = len(done)
    if irq57:
        for _, _, pt, msg, status, seq in done:
            print(f"TRACE_IRQ57_REPLY protocol={pt} message={msg} seq={seq} status={status}")
        for failure in failures[:20]:
            print(f"TRACE_FAIL {failure}")
        print(f"TRACE_IRQ57 n={n} errors={len(errors)} result={'FAIL' if failures or errors else 'PASS'}")
        return bool(failures or errors)
    if mode["kind"] == "replies":
        if n < mode["wanted"]:
            failures.append(f"{n} of {mode['wanted']} replies")
        if errors:
            failures.append(f"{len(errors)} failed transfers")
        if ok and ok[-1] > LIMIT_US:
            failures.append(f"reply after {ok[-1]} us")
        if ok:
            print(f"TRACE_LATENCY n={len(ok)} p50_us={ok[len(ok) // 2]} "
                  f"p99_us={ok[-(-99 * len(ok) // 100) - 1]} max_us={ok[-1]}")
        for failure in failures[:20]:
            print(f"TRACE_FAIL {failure}")
        print(f"TRACE_REPLIES n={n} errors={len(errors)} max_us={ok[-1] if ok else '-'} "
              f"result={'FAIL' if failures else 'PASS'}")
        return bool(failures)
    # A window: what failed, of which kind, and whether transfers succeed after the last error.
    kinds = sorted({f"{pt:x}:{msg:x}:{s}" for _, _, pt, msg, s in errors})
    timeouts = sum(s == TIMEOUT for *_, s in errors)
    rate_get_only = all(pt == CLOCK_PROTOCOL and msg == RATE_GET for _, _, pt, msg, _ in errors)
    last = max((begin + took for begin, took, *_ in errors), default=None)
    after = sum(1 for begin, _, _, _, s, _ in done if s == 0 and last is not None and begin > last)
    held = sum(1 for took in ok if took >= mode["held_us"])
    for failure in failures[:20]:
        print(f"TRACE_FAIL {failure}")
    print(f"TRACE_WINDOW n={n} ok={len(ok)} errors={len(errors)} timeouts={timeouts} "
          f"error_kinds={','.join(kinds) or '-'} rate_get_only={int(rate_get_only)} "
          f"ok_after_last_error={after} ok_max_us={ok[-1] if ok else '-'} "
          f"ok_at_least_{mode['held_us']}us={held} result={'FAIL' if failures else 'DATA'}")
    return bool(failures)


def parse(argv=None):
    """The arguments in any order: the runner writes options before and after OUT
    (`replies --chunks 1 OUT`, `window OUT --seconds 4`). With an optional positional before a
    required one, argparse's default parser stops at the first option and refuses OUT after it,
    so the positionals are collected across the options."""
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("mode", nargs="?", choices=("replies", "window", "irq57-window"))
    parser.add_argument("out", type=Path)
    parser.add_argument("--chunks", type=int, default=10)
    parser.add_argument("--seconds", type=float, default=3.0)
    parser.add_argument("--held-us", type=int, default=10_000,
                        help="window: count successful transfers at least this long")
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_intermixed_args(argv)
    if args.verify == (args.mode is not None):
        parser.error("give either replies or window, or --verify")
    return args


def main():
    args = parse()
    if args.verify:
        return verify(args.out)
    if args.mode == "irq57-window":
        def run(_):
            sweep()
            return False
        return record(args.out, {"kind": args.mode, "chunks": 1}, run)
    if args.mode == "replies":
        def run(chunk):
            for _ in range(SWEEPS):
                sweep()
            return chunk + 1 < args.chunks
        mode = {"kind": "replies", "chunks": args.chunks, "wanted": args.chunks * SWEEPS * 10}
        return record(args.out, mode, run)
    end = time.monotonic() + args.seconds

    def run(_):
        while time.monotonic() < end:
            sweep()
        return False
    return record(args.out, {"kind": "window", "chunks": 1, "held_us": args.held_us}, run)


if __name__ == "__main__":
    sys.exit(main())
