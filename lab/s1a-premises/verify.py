#!/usr/bin/env python3
"""Judge one boot of the s1a-premises probe against its bounds (decided before data).

usage: verify.py LOG

LOG is the boot's directory: `continuous/` (uart0.raw, timestamps.jsonl, events.jsonl of the
capture), the Linux console outputs `status-before.txt`, `status-after.txt`, `row-1.txt`,
`row-2.txt`, `row-3.txt`, `row-4.txt`, `row-255.txt` (command.py) and `dmesg.txt`.

Only the UART0 bytes received after the boot's one force-boot end event are judged (the
chunks after it, kept whole), exactly as lab/i2c-target/verify-v7.py does; a capture without
that event, with a failed force-boot or with a byte that has no receive time fails.

Three verdicts, each PASS, FAIL or UNPROVEN, then one line
`S1P_VERIFY result=PASS|FAIL|UNPROVEN p1=... p2=... scmi=... end=1`; the result is FAIL if
any verdict is FAIL, PASS if all are PASS, else UNPROVEN. A row without its data is never a
pass. Exit status 0 unless the result is FAIL or the input cannot be read.

- P1: the SysTick rows on both cores (`S1P_TICK_*`), bounds recomputed here.
- SCMI: Linux's SCMI requests kept being answered during the rows.
- P2: the store-order premise, per shape (SA, AS, R, EV) and direction. A shape is FALSIFIED
  when its barrier row saw the later store without the earlier one, PROVEN when its barrier
  row is clean and covered and its control row (barrier omitted) did show the race, UNPROVEN
  when the control never showed it (the probe could not have seen a violation), INVALID when
  the barrier row lost trials, missed its coverage or its detector row (program order
  swapped) saw nothing.
"""
import argparse
import json
import re
import sys
from pathlib import Path

CLK_HZ = 200_000_000
PER_US = CLK_HZ // 1_000_000
# P1 bounds (HW-BOUNDS.md, section P1).
RATE_PERIOD_US = 1_000
RATE_WINDOW_US = 1_000_000
RATE_WINDOW_SLACK_US = 100
JITTER_US = 50
DELAY_MAX_CYC = JITTER_US * PER_US
PREEMPT_DELAY_MAX_CYC = 200
TRIALS = 10
HOLD_US = 10
HOLD_LO = (HOLD_US - 1) * PER_US
HOLD_HI = (HOLD_US + 1) * PER_US + 400
SYSTICK_PRIORITY_BYTE = 2 << 5
SPINNER_IRQ = {0: 26, 1: 27}
# SCMI bounds: the Linux mailbox transport's response timeout (docs/interrupts.md, DOC).
SCMI_MAX_MS = 30.0
SCMI_SATURATED = 65_535
# P2 sizes and coverage bounds.
OFFSETS = 2 * 96 + 1
REPS = 256
P2_TRIALS = OFFSETS * REPS
MP_COVERED_MIN = 1_000
R_CLASS_MIN = 100
SHAPES = {
    # shape: (barrier, control, detector or None)
    "SA": ("MP_SA", "MP_SA_CTL", "MP_SA_SWAP"),
    "AS": ("MP_AS", "MP_AS_CTL", "MP_AS_SWAP"),
    "R": ("R", "R_CTL", "R_SWAP"),
    "EV": ("EV", "EV_CTL", None),
}
INFO_ROWS = ("MP_AS_DSB",)
ROW_NAMES = [name for shape in SHAPES.values() for name in shape if name] + list(INFO_ROWS)
DIRS = ("01", "10")
CLIENT_ROWS = (1, 2, 3, 4)


# As the runner's console_log.py prints uart0.clean (copied from lab/i2c-target/verify-v7.py).
ANSI = re.compile(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[ -/]*[0-~]")


def clean(data):
    return ANSI.sub(b"", data).replace(b"\r", b"").replace(b"\0", b"").decode(errors="replace")


def jsonl(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def booted_uart0(log):
    """The UART0 lines of the booted image: the chunks received after force-boot returned.

    force-boot returns after the power cut and the power-on, so bytes received before that
    are the previous image's, including a line the power cut broke off. A chunk is kept
    whole, so a chunk that also holds older bytes stays in and fails the exact lines.
    """
    run = log / "continuous"
    raw = (run / "uart0.raw").read_bytes()
    reboots = [event for event in jsonl(run / "events.jsonl")
               if event["kind"] == "esp_command_end" and event.get("command") == "force-boot"]
    if len(reboots) != 1:
        raise ValueError(f"uart0.raw: expected one force-boot, found {len(reboots)}")
    if reboots[0]["rc"] != 0:
        raise ValueError(f"uart0.raw: force-boot returned {reboots[0]['rc']}")
    chunks = [chunk for chunk in jsonl(run / "timestamps.jsonl") if chunk["port"] == 0]
    # Every byte has one receive time, and the times do not go back.
    offset, time_ns = 0, 0
    for chunk in chunks:
        if chunk["offset"] != offset or chunk["bytes"] < 0 or chunk["monotonic_ns"] < time_ns:
            raise ValueError(f"uart0.raw: no receive time for byte {offset}")
        offset += chunk["bytes"]
        time_ns = chunk["monotonic_ns"]
    if offset != len(raw):
        raise ValueError(f"uart0.raw: no receive time for byte {offset}")
    reboot_ns = round(reboots[0]["mono"] * 1e9)
    start = next((chunk["offset"] for chunk in chunks if chunk["monotonic_ns"] > reboot_ns), len(raw))
    return clean(raw[start:]).splitlines()


def fields(line):
    return {key: value for key, value in re.findall(r"(\w+)=(\S+)", line)}


def num(f, key):
    return int(f[key], 0)


class Report:
    def __init__(self):
        self.lines = []

    def say(self, text):
        self.lines.append(text)


def one(lines, prefix, report, **match):
    """The one line `prefix ...` whose fields include `match`, or None (reported)."""
    hits = [fields(line) for line in lines if line.startswith(prefix + " ")]
    hits = [f for f in hits if all(f.get(k) == str(v) for k, v in match.items())]
    if len(hits) != 1:
        report.say(f"S1P_DETAIL missing_or_repeated {prefix} {match} found={len(hits)}")
        return None
    return hits[0]


def judge_p1(lines, report):
    """PASS, FAIL or UNPROVEN for the SysTick rows."""
    failed, missing = [], []

    def row(name, f, checks):
        if f is None:
            missing.append(name)
            return
        bad = [label for label, ok in checks if not ok]
        report.say(f"S1P_P1_ROW {name} {'PASS' if not bad else 'FAIL ' + ','.join(bad)}")
        if bad:
            failed.append(name)

    for core in (0, 1):
        irq = SPINNER_IRQ[core]
        f = one(lines, "S1P_TICK_RATE", report, core=core)
        checks = []
        if f:
            n, w = num(f, "count"), num(f, "window_us")
            slack = RATE_PERIOD_US + 2 + w // 20_000
            checks = [
                ("clk_hz", num(f, "clk_hz") == CLK_HZ),
                ("period", num(f, "period_us") == RATE_PERIOD_US),
                ("window", RATE_WINDOW_US <= w <= RATE_WINDOW_US + RATE_WINDOW_SLACK_US),
                ("count", abs(n * RATE_PERIOD_US - w) <= slack),
                ("interval_min", num(f, "int_min_us") >= RATE_PERIOD_US - 1 - JITTER_US),
                ("interval_max", num(f, "int_max_us") <= RATE_PERIOD_US + 1 + JITTER_US),
                ("delay", num(f, "delay_max_cyc") <= DELAY_MAX_CYC),
                ("ipsr", num(f, "ipsr") == 15),
                ("shpr3", num(f, "shpr3") == SYSTICK_PRIORITY_BYTE),
                ("entries", num(f, "entries") >= n),
            ]
        row(f"RATE core={core}", f, checks)
        for prio in range(3, 8):
            f = one(lines, "S1P_TICK_PREEMPT", report, core=core, prio=prio)
            checks = f and [
                ("done", num(f, "done") == TRIALS),
                ("preempted", num(f, "preempted") == TRIALS),
                ("delay", num(f, "delay_max_cyc") <= PREEMPT_DELAY_MAX_CYC),
                ("ipr", num(f, "ipr") == prio << 5),
                ("spinner", num(f, "spin_ipsr") == 16 + irq),
            ]
            row(f"PREEMPT core={core} prio={prio}", f, checks or [])
        for prio in (0, 1):
            f = one(lines, "S1P_TICK_HOLDOFF", report, core=core, prio=prio)
            checks = f and [
                ("done", num(f, "done") == TRIALS),
                ("held", num(f, "held") == TRIALS),
                ("delay_min", num(f, "delay_min_cyc") >= HOLD_LO),
                ("delay_max", num(f, "delay_max_cyc") <= HOLD_HI),
                ("ipr", num(f, "ipr") == prio << 5),
                ("spinner", num(f, "spin_ipsr") == 16 + irq),
            ]
            row(f"HOLDOFF core={core} prio={prio}", f, checks or [])
        f = one(lines, "S1P_TICK_PRIMASK", report, core=core)
        checks = f and [
            ("held", num(f, "held") == TRIALS),
            ("delay_min", num(f, "delay_min_cyc") >= HOLD_LO),
            ("delay_max", num(f, "delay_max_cyc") <= HOLD_HI),
        ]
        row(f"PRIMASK core={core}", f, checks or [])
        f = one(lines, "S1P_TICK_STOP", report, core=core)
        checks = f and [
            ("running", num(f, "before") >= 5),
            ("csr", num(f, "csr") == 0),
            ("extra", num(f, "extra") <= 1),
            ("later", num(f, "later") == 0),
        ]
        row(f"STOP core={core}", f, checks or [])
        f = one(lines, "S1P_TICK_STOP_PENDING", report, core=core)
        checks = f and [("pending", num(f, "pending") == 1), ("ran_once", num(f, "ran") == 1)]
        row(f"STOP_PENDING core={core}", f, checks or [])
    f = one(lines, "S1P_TICK_WARM_CONTROL", report, core=1)
    checks = f and [("pending", num(f, "pending") == 1), ("taken", num(f, "taken") == 1)]
    row("WARM_CONTROL core=1", f, checks or [])
    f = one(lines, "S1P_TICK_WARM", report, core=1)
    checks = f and [
        ("csr", num(f, "csr") == 0),
        ("pending", num(f, "pending") == 0),
        ("at_entry", num(f, "at_entry") == num(f, "before")),
        ("after", num(f, "after") == num(f, "before")),
    ]
    row("WARM core=1", f, checks or [])
    f = one(lines, "S1P_TICK_WARM", report, core=0)
    if f is None or f.get("result") != "NOT_RUN":
        missing.append("WARM core=0 NOT_RUN line")
    else:
        report.say(f"S1P_P1_ROW WARM core=0 NOT_RUN reason={f.get('reason')}")
    if failed:
        report.say("S1P_DETAIL p1_failed " + "; ".join(failed))
        return "FAIL"
    if missing:
        report.say("S1P_DETAIL p1_missing " + "; ".join(missing))
        return "UNPROVEN"
    return "PASS"


def status(path):
    text = path.read_text(errors="replace")
    requests = re.findall(r"^RP1_STATUS .* scmi=Serving\(requests=(\d+)\)$", text, re.M)
    cores = re.findall(r"^RP1_CORE core=(\d) state=(\w+)", text, re.M)
    if len(requests) != 1:
        raise ValueError(f"{path.name}: expected one RP1_STATUS line with Serving")
    return int(requests[0]), dict(cores)


def judge_scmi(log, report):
    try:
        before, _ = status(log / "status-before.txt")
        after, cores = status(log / "status-after.txt")
    except (OSError, ValueError) as error:
        report.say(f"S1P_DETAIL scmi_status {error}")
        return "UNPROVEN"
    reads, bad = 0, []
    for row in CLIENT_ROWS:
        try:
            text = (log / f"row-{row}.txt").read_text(errors="replace")
        except OSError:
            report.say(f"S1P_DETAIL scmi row {row} has no client output")
            return "UNPROVEN"
        hits = re.findall(rf"^S1P_SCMI row={row} reads=(\d+) errors=(\d+) max_ms=([0-9.]+)$", text, re.M)
        if len(hits) != 1:
            report.say(f"S1P_DETAIL scmi row {row} has no S1P_SCMI line")
            return "UNPROVEN"
        n, errors, max_ms = int(hits[0][0]), int(hits[0][1]), float(hits[0][2])
        reads += n
        report.say(f"S1P_SCMI_ROW row={row} reads={n} errors={errors} max_ms={max_ms}")
        if n < 1 or errors or max_ms >= SCMI_MAX_MS:
            bad.append(f"row {row}")
    dmesg = (log / "dmesg.txt").read_text(errors="replace")
    # As the runners' kernel_clean: every boot prints "SCMI max-rx-timeout: 30ms", which is not
    # a timeout; a timed-out transfer prints "timed out in resp".
    timeouts = [line for line in dmesg.splitlines()
                if re.search(r"Kernel panic|Oops:|SError|scmi.*(failed|timed out)", line, re.I)]
    report.say(f"S1P_SCMI requests_before={before} requests_after={after} client_reads={reads}"
               f" dmesg_faults={len(timeouts)} cores={cores}")
    if bad or timeouts or cores != {"0": "Running", "1": "Running"}:
        return "FAIL"
    if before >= SCMI_SATURATED or after >= SCMI_SATURATED:
        report.say("S1P_DETAIL scmi request counter saturated")
        return "UNPROVEN"
    if after - before < reads:
        return "FAIL"
    return "PASS"


def judge_p2(lines, report):
    rows = {}
    for name in ROW_NAMES:
        for d in DIRS:
            rows[name, d] = one(lines, "S1P_ORDER", report, row=name, dir=d)
    if any(f is None for f in rows.values()):
        return "UNPROVEN"
    end = one(lines, "S1P_ORDER_END", report)
    setup = sum(num(f, "setup") for f in rows.values())
    short = [f"{n}/{d}" for (n, d), f in rows.items() if num(f, "trials") != P2_TRIALS]
    for (name, d), f in rows.items():
        report.say(f"S1P_P2_ROW {name} dir={d} viol={f['viol']} first_viol_offset={f['first_viol_offset']}"
                   + "".join(f" {k}={f[k]}" for k in ("covered", "lost", "fo", "fn", "un", "uo", "other") if k in f))
    verdicts = []
    for shape, (barrier, control, detector) in SHAPES.items():
        for d in DIRS:
            b, c = rows[barrier, d], rows[control, d]
            det = rows[detector, d] if detector else None
            if num(b, "viol") > 0:
                state = "FALSIFIED"
            elif barrier.startswith("R"):
                state = "INVALID" if (num(b, "fo") < R_CLASS_MIN or num(b, "un") < R_CLASS_MIN
                                      or num(b, "other") > 0) else None
            else:
                state = "INVALID" if (num(b, "lost") > 0 or num(b, "covered") < MP_COVERED_MIN) else None
            if state is None and det is not None and num(det, "viol") == 0:
                state = "INVALID"
            if state is None and num(b, "trials") != P2_TRIALS:
                state = "INVALID"
            if state is None:
                state = "PROVEN" if num(c, "viol") > 0 else "UNPROVEN"
            verdicts.append(state)
            report.say(f"S1P_P2_SHAPE shape={shape} dir={d} status={state} barrier_viol={b['viol']}"
                       f" control_viol={c['viol']} detector_viol={det['viol'] if det else 'none'}")
    for name in INFO_ROWS:
        for d in DIRS:
            report.say(f"S1P_P2_INFO {name} dir={d} viol={rows[name, d]['viol']} (DSB alone after an APB"
                       " store: not part of the premise)")
    if setup:
        report.say(f"S1P_DETAIL p2_setup_stale={setup} (the trial set-up is MP_AS with readback and DSB)")
        return "FAIL"
    if "FALSIFIED" in verdicts:
        return "FAIL"
    if end is None or end.get("alive") != "1" or short:
        report.say(f"S1P_DETAIL p2_incomplete short={short}")
        return "UNPROVEN"
    if all(v == "PROVEN" for v in verdicts):
        return "PASS"
    return "UNPROVEN"


def verify(log):
    report = Report()
    lines = booted_uart0(log)
    if len([line for line in lines if line.startswith("S1P_START ")]) != 1:
        raise ValueError("uart0.raw: expected one S1P_START after the reboot")
    faults = [line for line in lines
              if re.search(r"S1P_PROC1_TIMEOUT|^S1P_\w+ .*\berror=|\b(?:panic|fault)\b", line, re.I)]
    p1 = judge_p1(lines, report)
    scmi = judge_scmi(log, report)
    p2 = judge_p2(lines, report)
    end = one(lines, "S1P_END", report)
    replies = []
    for row in (*CLIENT_ROWS, 255):
        try:
            text = (log / f"row-{row}.txt").read_text(errors="replace")
        except OSError:
            text = ""
        replies.append(re.search(rf"^S1P_REPLY row={row} pass=(\S+)$", text, re.M))
    if faults:
        report.say("S1P_DETAIL fault_lines " + " | ".join(faults[:5]))
        p1 = "FAIL" if p1 == "PASS" else p1
    if end is None or not all(replies):
        report.say("S1P_DETAIL incomplete: S1P_END or a client reply is missing")
        p1 = "UNPROVEN" if p1 == "PASS" else p1
        p2 = "UNPROVEN" if p2 == "PASS" else p2
    verdicts = (p1, p2, scmi)
    result = "FAIL" if "FAIL" in verdicts else "PASS" if all(v == "PASS" for v in verdicts) else "UNPROVEN"
    report.say(f"S1P_VERIFY result={result} p1={p1} p2={p2} scmi={scmi} end=1")
    return report.lines, result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    args = parser.parse_args()
    try:
        lines, result = verify(args.log)
    except (KeyError, OSError, ValueError) as error:
        print(f"S1P_VERIFY result=FAIL error={error!r} end=1")
        return 1
    print("\n".join(lines))
    return 1 if result == "FAIL" else 0


if __name__ == "__main__":
    sys.exit(main())
