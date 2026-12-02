#!/usr/bin/env python3
"""Judge the UART0 lines of one lab/safe-outputs boot against HW-BOUNDS.md.

usage: verify.py UART0_LOG [--image full|owner-panic|owner-fault|monitor-panic|monitor-fault]
       verify.py --boot BOOT_DIR [--image ...] [--done]

With --boot, the UART0 bytes of BOOT_DIR/continuous are judged, only those received after the
boot's force-boot ended (the rule of the V7 and R2b verifiers: one `esp_command_end` of
`force-boot` with rc 0, every byte with a receive time). --done exits 0 once the image's last
line is there (for the runner's wait), without judging.

The bounds are the formulas of docs/safety.md §5 with the M, M' and W this boot measured
(`SAFE_M2`), plus SLACK_US for the observer's sampling. Rows whose design value is UNKNOWN only
report. Prints one `SAFE_VERIFY` line per row kind and `result=PASS|FAIL` last; exit 0 on PASS.
"""
import argparse
import json
import re
import sys
from pathlib import Path
from collections import defaultdict

CLK_HZ = 200_000_000
S_US = 5_000
P_US = 20_000
# One sample of the observer loop, the TIMER read and the log path (µs). HW-BOUNDS §2.
SLACK_US = 50
# A trip, then nothing may raise EN later than this (µs). HW-BOUNDS §3 (collide).
LATE_US = 1_000
STATES = {"Off": 0, "Idle": 1, "Preparing": 2, "Armed": 3, "Exhausted": 4, "Blocked": 5}
REASON_CONDITIONS = 4
RELEASE_ACCESSES = 10
COUNTS = {
    "full": {"START": 1, "PRE": 1, "ARM": 1, "M2": 2, "OLD_DUTY": 20, "OWNER_STALL": 20,
             "MONITOR_STALL": 20, "RELEASE_STOP": 3 * (RELEASE_ACCESSES + 1), "COLLIDE": 50, "END": 1},
}
for kind in ("owner-panic", "owner-fault", "monitor-panic", "monitor-fault"):
    COUNTS[kind] = {"START": 1, "PRE": 1, "ARM": 1, "M2": 1, "END_BEGIN": 1, "END_RESULT": 1}
FAILURE = re.compile(r"panicked|PANIC|HardFault|SAFE_[A-Z_]*FAIL")
LINE = re.compile(r"SAFE_([A-Z0-9_]+)((?: [a-z_]+=\S+)*)\s*$")


def parse(text):
    """[(kind, {key: value})] of the SAFE_ lines, in order."""
    rows = []
    for line in text.splitlines():
        m = LINE.search(line)
        if not m:
            continue
        fields = dict(f.split("=", 1) for f in m.group(2).split())
        rows.append((m.group(1), fields))
    return rows


def num(fields, key):
    value = fields[key]
    if value in ("true", "false"):
        return int(value == "true")
    return int(value)


def us(cycles):
    return cycles * 1_000_000 / CLK_HZ


def since(later, earlier):
    """TIMER words (µs, wrapping at 2^32): later - earlier, negative when before."""
    d = (later - earlier) & 0xFFFF_FFFF
    return d - (1 << 32) if d >= 1 << 31 else d


class Bounds:
    """The time bounds of this boot, from its last SAFE_M2 line."""

    def __init__(self, m2):
        self.m = us(num(m2, "m_max"))
        self.m_prime = us(num(m2, "m_prime_max"))
        self.w = us(max(num(m2, "w_sram_max"), num(m2, "w_isram_max")))
        self.wr = us(num(m2, "wr_max"))

    def owner_stall(self):
        return P_US + 2 * S_US + 2 * self.m + self.w + SLACK_US

    def monitor_stall(self):
        return 4 * S_US + 2 * S_US + 2 * self.m_prime + self.w + SLACK_US

    def end(self):
        return S_US + self.m + self.w + SLACK_US


def judge_row(kind, f, b):
    """A list of why the row fails (empty: it passes)."""
    why = []
    need = lambda ok, text: ok or why.append(text)
    if kind == "START":
        need(num(f, "clk_hz") == CLK_HZ and num(f, "s_us") == S_US and num(f, "p_us") == P_US, "declaration")
    elif kind == "PRE":
        need(num(f, "samples") >= 1000, "samples")
        need(num(f, "en_high") == 0, "EN high before the first arm")
        need(num(f, "out_high") == 0, "PWM pad high before the first arm")
        need(num(f, "state") in (STATES["Blocked"], STATES["Idle"]), "state")
    elif kind == "ARM":
        need(num(f, "armed") == 1, "not armed")
        need(num(f, "en_low") == 0, "EN low while Armed")
        samples = num(f, "samples")
        need(samples >= 1000 and 0.1 * samples <= num(f, "out_with_en") <= 0.9 * samples, "PWM not driven")
        need(num(f, "trip_done") == 1 and num(f, "blocked") == 1, "trip did not block")
        need(num(f, "trip_to_en_low_us") <= b.w + SLACK_US, "EN late after the trip")
    elif kind == "OLD_DUTY":
        need(num(f, "first") != 0 and num(f, "second") > num(f, "first"), "arms")
        need(num(f, "blocked") == 1, "not blocked between the arms")
        need(num(f, "en_high") >= 0.9 * num(f, "samples"), "EN not released")
        need(num(f, "out_with_en") == 0, "old duty at the release")
    elif kind == "OWNER_STALL":
        need(num(f, "arm") != 0 and num(f, "done") == 1, "stimulus")
        need(num(f, "stall_to_en_low_us") <= b.owner_stall(), "EN late")
        need(num(f, "en_high_now") == 0, "EN high after")
        need(num(f, "state") == STATES["Blocked"] and num(f, "state_arm") == num(f, "arm"), "not Blocked")
        need(num(f, "reason") == REASON_CONDITIONS, "reason")
    elif kind == "MONITOR_STALL":
        need(num(f, "arm") != 0, "stimulus")
        need(num(f, "stall_to_en_low_us") <= b.monitor_stall(), "EN late")
        need(num(f, "next_state") == STATES["Blocked"] and num(f, "next_arm") == num(f, "arm"), "B6: not Blocked")
    elif kind == "RELEASE_STOP":
        access = num(f, "access")
        need(num(f, "settled") == 1, "no release")
        need(num(f, "en_high_now") == 0 or access > RELEASE_ACCESSES, "EN high after")
        if access > RELEASE_ACCESSES:
            need(num(f, "stopped_at") == 0 and num(f, "state") == STATES["Armed"], "control did not release")
        else:
            need(num(f, "stopped_at") == access, "stall at another access")
            need(num(f, "state") == STATES["Blocked"], "released after the stall")
            began, ended = num(f, "began"), num(f, "ended")
            fell, rose = num(f, "fell"), num(f, "rose")
            if num(f, "en_rose"):
                if since(rose, began) < 0:
                    # EN rose before the stall: the backstop ends it.
                    need(since(fell, began) <= b.monitor_stall(), "EN late (backstop)")
                else:
                    # EN rose after the stall: m4 ends it within the release window.
                    need(since(fell, ended) <= b.wr + SLACK_US, "EN late (m4)")
    elif kind == "COLLIDE":
        need(num(f, "tripped") == 1, "no trip")
        need(num(f, "late_en_high") == 0, "EN high after the trip")
        need(num(f, "state") == STATES["Blocked"], "not Blocked")
    elif kind == "M2":
        need(num(f, "done") == 1, "no measurement")
        need(num(f, "monitor_ticks") > 0 and num(f, "backstop_ticks") > 0, "ticks")
    elif kind == "END_RESULT":
        need(num(f, "end_to_en_low_us") <= b.end(), "EN late")
        need(num(f, "en_high_now") == 0, "EN high after")
    return why


def verify(text, image="full"):
    """(report lines, passed)."""
    rows = parse(text)
    out = []
    ok = True
    failures = [line for line in text.splitlines() if FAILURE.search(line)]
    if failures and image == "full":
        out.append(f"SAFE_VERIFY failure_lines={len(failures)} first={failures[0]!r}")
        ok = False
    m2 = [f for k, f in rows if k == "M2" and f.get("done") == "true"]
    if not m2:
        out.append("SAFE_VERIFY row=M2 missing: no bounds")
        return out + ["result=FAIL"], False
    bounds = Bounds(m2[-1])
    out.append(
        f"SAFE_VERIFY bounds m_us={bounds.m:.2f} m_prime_us={bounds.m_prime:.2f} w_us={bounds.w:.2f} "
        f"wr_us={bounds.wr:.2f} owner_stall_us={bounds.owner_stall():.0f} monitor_stall_us={bounds.monitor_stall():.0f} end_us={bounds.end():.0f}"
    )
    seen = defaultdict(int)
    failed = defaultdict(list)
    for kind, fields in rows:
        seen[kind] += 1
        try:
            why = judge_row(kind, fields, bounds)
        except (KeyError, ValueError) as e:
            why = [f"malformed ({e})"]
        if why:
            failed[kind].append(f"{'/'.join(why)} [{' '.join(f'{k}={v}' for k, v in fields.items())}]")
    expected = COUNTS[image]
    for kind in sorted(set(expected) | set(seen)):
        n, want = seen[kind], expected.get(kind, 0)
        row_ok = n == want and not failed[kind]
        ok &= row_ok
        out.append(f"SAFE_VERIFY row={kind} n={n} expected={want} failed={len(failed[kind])} pass={int(row_ok)}")
        out.extend(f"SAFE_VERIFY_FAIL row={kind} {reason}" for reason in failed[kind][:5])
    out.append(f"result={'PASS' if ok else 'FAIL'}")
    return out, ok


ANSI = re.compile(rb"\x1b\[[0-9;?]*[A-Za-z]")
LAST = {"full": re.compile(r"^SAFE_END\s*$", re.M)}
for kind in ("owner-panic", "owner-fault", "monitor-panic", "monitor-fault"):
    LAST[kind] = re.compile(r"^SAFE_END_RESULT ", re.M)


def boot_uart(boot):
    """UART0 received after this boot's force-boot ended, or None with the reason. Only whole
    chunks received strictly after the event count; anything unreadable fails the boot."""
    c = Path(boot) / "continuous"
    try:
        events = [json.loads(l) for l in (c / "events.jsonl").read_text().splitlines() if l.strip()]
        stamps = [json.loads(l) for l in (c / "timestamps.jsonl").read_text().splitlines() if l.strip()]
        raw = (c / "uart0.raw").read_bytes()
    except (OSError, ValueError) as error:
        return None, f"capture unreadable: {error}"
    ends = [e for e in events if e.get("kind") == "esp_command_end" and e.get("command") == "force-boot"]
    if len(ends) != 1:
        return None, f"{len(ends)} force-boot end events"
    if ends[0].get("rc") != 0:
        return None, f"force-boot ended with rc {ends[0].get('rc')}"
    chunks = [s for s in stamps if s.get("port") == 0]
    offset, time_ns = 0, 0
    for chunk in chunks:
        try:
            if chunk["offset"] != offset or chunk["bytes"] <= 0 or chunk["monotonic_ns"] < time_ns:
                return None, f"no single receive time for byte {offset}"
        except (KeyError, TypeError):
            return None, f"unreadable chunk at byte {offset}"
        offset += chunk["bytes"]
        time_ns = chunk["monotonic_ns"]
    if offset != len(raw):
        return None, f"no receive time for byte {offset} of {len(raw)}"
    at = round(ends[0]["mono"] * 1e9)
    cut = next((s["offset"] for s in chunks if s["monotonic_ns"] > at), len(raw))
    text = ANSI.sub(b"", raw[cut:]).replace(b"\r", b"").replace(b"\0", b"").decode(errors="replace")
    return text, f"ignored_bytes_before_boot={cut}"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("log", nargs="?")
    ap.add_argument("--boot")
    ap.add_argument("--image", default="full", choices=sorted(COUNTS))
    ap.add_argument("--done", action="store_true")
    a = ap.parse_args()
    if a.boot:
        text, note = boot_uart(a.boot)
        if a.done:
            sys.exit(0 if text is not None and LAST[a.image].search(text) else 1)
        if text is None:
            print(f"SAFE_VERIFY boot unusable: {note}\nresult=FAIL")
            sys.exit(1)
        print(f"SAFE_VERIFY boot {note}")
    else:
        with open(a.log, errors="replace") as f:
            text = f.read()
    lines, ok = verify(text, a.image)
    print("\n".join(lines))
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
