#!/usr/bin/env python3
"""Classify one scmi-relay-probe boot from its UART0 log, or decide from two boots.

usage: classify.py UART0 [--dmesg FILE ...] [--approve-b2 0|1]
       classify.py --decide RESULT1 RESULT2

The first form prints `RELAY_NOTE` lines (why a letter is not OK) and one line
`RELAY_PROBE a=... b1=... b2=... launch_us=... start_us=... b1_proc1=... b0_proc1_bit27=...`.
It exits 1 when the boot is not complete (a, b1 and b2 are then ABORT): a missing end marker
is never a pass. The second form reads the RELAY_PROBE lines of two cold boots and prints
`RELAY_DECISION design=<A|A_UNDECIDED|B|PENDING_B2|NONE> ...` by the rule of HW-BOUNDS.md, and the
`RELAY_LIMIT` line (no positive control for the MSI-X observation), which the first form prints too.
"""

import argparse
import re
import sys
from pathlib import Path

PRELINK = ["P0", "P1", "P2", "PA", "PB1"]
AFTER = ["L0", "LA", "LH", "LB1", "LB2", "L9"]
STAGES = PRELINK + AFTER
PULSES = 3
LH_FORCES = 1000
LH_REQUESTS = 360
LB2_PENDS = 1000
LB2_REQUESTS = 120
SATURATED = 0xFFFF
BIT27 = 1 << 27
LINE0, LINE1, LINE57 = 1 << 0, 1 << 1, 1 << 25
# Compared between the two boots (HW-BOUNDS.md); timing fields are not.
DECIDING = ["a", "b1", "b2", "b1_proc1", "b0_proc1_bit27"]
# "SCMI max-rx-timeout: 30ms" is printed by every boot and is not an error.
SCMI_ERROR = re.compile(r"scmi.*(timed out|error|fail)", re.I)


class Incomplete(Exception):
    pass


def need(ok, text):
    if not ok:
        raise Incomplete(text)


def value(text):
    if re.fullmatch(r"0x[0-9a-f]+", text):
        return int(text, 16)
    if re.fullmatch(r"\d+", text):
        return int(text)
    return text


def fields(line):
    return {k: value(v) for k, v in re.findall(r"(\w+)=(\S+)", line)}


def parse(text):
    """The stage lines of one complete run, after checking order, nonce and marks."""
    lines = re.findall(r"(?:RELAY_[A-Z_]+|PLAT_INIT)[^\r\n]*", text)
    need(lines, "no RELAY line")
    stalls = [x for x in lines if x.startswith("RELAY_STALL")]
    need(not stalls, f"proc1 stopped: {stalls[:1]}")
    start = re.fullmatch(r"RELAY_START nonce=([0-9a-f]{8})", lines[0])
    need(start, "no RELAY_START first")
    nonce = start[1]
    need(sum(x.startswith("RELAY_START ") for x in lines) == 1, "two RELAY_START")
    need(not [x for x in lines if x.startswith("PLAT_INIT ok=0")], "PLAT_INIT ok=0")
    need(sum(x.startswith("PLAT_INIT ok=1") for x in lines) == 1, "no PLAT_INIT ok=1")
    end = [x for x in lines if x.startswith("RELAY_END ")]
    need(len(end) == 1 and lines[-1] == end[0], "no RELAY_END last")
    e = re.fullmatch(r"RELAY_END nonce=([0-9a-f]{8}) requests=(\d+) result=(\w+)", end[0])
    need(e, f"unexpected {end[0]!r}")
    need(e[1] == nonce, "another nonce at the end")
    need(e[3] == "COMPLETE", f"result={e[3]}")
    need(int(e[2]) < SATURATED, "the request count is saturated")
    ready = [x for x in lines if x.startswith("RELAY_READY ")]
    need(ready == [f"RELAY_READY nonce={nonce} state=RUN"], f"ready: {ready}")
    summary = [x for x in lines if x.startswith("RELAY_SUMMARY ")]
    need(len(summary) == 1 and lines[-2] == summary[0], "no RELAY_SUMMARY before the end")
    need(fields(summary[0]).get("abort") == "none", "aborted")
    order = [x.split()[0] + " " + x.split()[1] for x in lines if x.startswith(("RELAY_BEGIN ", "RELAY_DONE "))]
    want = [f"{kind} {stage}" for stage in STAGES for kind in ("RELAY_BEGIN", "RELAY_DONE")]
    need(order == want, f"stage lines {order}")
    position = {x: i for i, x in enumerate(lines)}
    plat = next(i for i, x in enumerate(lines) if x.startswith("PLAT_INIT ok=1"))
    need(position[ready[0]] > plat > max(i for i, x in enumerate(lines) if x.startswith("RELAY_DONE PB1")), "line order around the init")
    stages = {}
    for line in lines:
        if line.startswith("RELAY_DONE "):
            f = fields(line)
            name = line.split()[1]
            need("result" in f and "started" in f and "done" in f, f"fields of {name}")
            need(f["started"] == f["done"], f"an access of proc1 did not return in {name}: started={f['started']:#x} done={f['done']:#x}")
            stages[name] = f
    for name in ("P0", "P1", "P2", "L0", "L9"):
        need(stages[name]["result"] == "OK", f"{name} result={stages[name]['result']}")
    need(not stages["P0"]["monitor2"] & (1 << 20), "warm start")
    return stages


def pulses_clean(p, delivered=PULSES, quick=False):
    """Every check of a pulse stage (amendment rule P2), with `delivered` pulses seen by proc1."""
    ok = (
        p["result"] == "DONE"
        and p["pulses"] == PULSES
        and p["delivered"] == delivered
        and p["intf_set"] == PULSES
        and p["ints_set"] == PULSES
        and p["released"] == PULSES
        and p["p0_leak"] == p["pcie"] == p["msix"] == p["msix_before"] == p["p0_ints"] == p["after"] == 0
        and p["control"] == 0
    )
    if quick:
        ok = ok and p["quick_msix"] == 0 and p["quick_before"] == 0 and p["quick_intf"] == 1
    return ok


def msix(p):
    """The bank's MSI-X source rose while the force was up (INTSTATL, amendment P1)."""
    if p.get("result") == "MSIX":
        return True
    quick = p.get("quick_msix") == 1 and p.get("quick_before") == 0
    return quick or (isinstance(p.get("msix"), int) and p["msix"] > 0 and p.get("msix_before") == 0)


def ran(p):
    return p["result"] not in ("SKIPPED", "STALL")


def nonzero(p, key):
    return isinstance(p.get(key), int) and p[key] > 0


def restored(l0, l9, keys_masks):
    return all(l0[k] & m == l9[k] & m for k, m in keys_masks)


def letter_a(s, linux_errors, notes):
    p0, l0, pa, la, lh, l9 = s["P0"], s["L0"], s["PA"], s["LA"], s["LH"], s["L9"]
    if p0["gate_a"] != 1:
        return "REFUSED"
    if l0["gate_a"] != 1:
        return "REFUSED_AFTER_LINK"
    if "PENDING_BEFORE" in (pa["result"], la["result"]):
        return "PENDING_BEFORE"
    if msix(pa) or msix(la) or nonzero(lh, "msix") or lh["result"] == "MSIX":
        return "MSIX"
    if nonzero(pa, "p0_leak") or nonzero(la, "p0_leak") or nonzero(lh, "p0_leak"):
        return "LEAK"
    if nonzero(pa, "msix_before") or nonzero(la, "msix_before") or nonzero(lh, "msix_before") or la.get("quick_before") == 1:
        notes.append("a: INTSTATL bit 1 was already set before a force; the MSI-X source cannot be observed")
        return "UNPROVEN"
    if pulses_clean(pa, delivered=0) and la["result"] == "SKIPPED" and la["skip"] == "PRELINK":
        return "NO_LINE"
    if not pulses_clean(pa):
        notes.append(f"a: PA not clean (delivered={pa.get('delivered')} result={pa['result']})")
        return "INCONSISTENT"
    if not pulses_clean(la, quick=True):
        notes.append(f"a: LA not clean (delivered={la.get('delivered')} result={la['result']})")
        return "INCONSISTENT"
    handler = (
        lh["result"] in ("HANDLER", "VECTOR_NOT_DEFAULT", "VTOR")
        or lh["entries"] != lh["forces"]
        or lh["empty"] or lh["ipsr_bad"] or lh["self_off"]
    )
    if handler:
        notes.append(f"a: LH result={lh['result']} forces={lh['forces']} entries={lh['entries']} empty={lh['empty']} ipsr_bad={lh['ipsr_bad']}")
        return "HANDLER"
    served = lh["requests_end"] - lh["requests_begin"]
    if lh["result"] == "CAP" or served < LH_REQUESTS or lh["forces"] < LH_FORCES:
        notes.append(f"a: LH under load not shown: {served} of {LH_REQUESTS} SCMI requests, {lh['forces']} forces")
        return "UNPROVEN"
    if lh["result"] != "DONE":
        notes.append(f"a: LH result={lh['result']}")
        return "INCONSISTENT"
    keys = [("b1_p1_inte", ~0), ("b1_p1_intf", ~0), ("b1_p1_ints", ~0), ("p1_iser0", LINE1), ("p1_ispr0", LINE1), ("p1_iabr0", LINE1)]
    if not restored(l0, l9, keys) or l9["gate_a"] != 1:
        notes.append("a: L9 differs from L0 on bank 1 or proc1's line 1")
        return "INCONSISTENT"
    if linux_errors:
        notes.append(f"a: Linux SCMI errors: {linux_errors[:1]}")
        return "INCONSISTENT"
    return "OK"


def letter_b1(s, notes):
    p0, l0, pb, lb, l9 = s["P0"], s["L0"], s["PB1"], s["LB1"], s["L9"]
    if p0["gate_b"] != 1:
        return "REFUSED"
    if l0["gate_b"] != 1:
        notes.append("b1: bank-0 PROC1 bit 27 set after the link; LB1 refused")
        return "REFUSED"
    if "PENDING_BEFORE" in (pb["result"], lb["result"]):
        notes.append("b1: proc1's line 0 was pending before a force")
        return "INCONSISTENT"
    if msix(pb) or msix(lb):
        return "MSIX"
    if nonzero(pb, "p0_leak") or nonzero(lb, "p0_leak"):
        return "LEAK"
    if nonzero(pb, "msix_before") or nonzero(lb, "msix_before") or lb.get("quick_before") == 1:
        notes.append("b1: INTSTATL bit 0 was already set before a force; the MSI-X source cannot be observed")
        return "UNPROVEN"
    if pulses_clean(pb, delivered=0) and lb["result"] == "SKIPPED" and lb["skip"] == "PRELINK":
        return "NO_LINE"
    if not pulses_clean(pb) or not pulses_clean(lb, quick=True):
        notes.append(f"b1: PB1 result={pb['result']} delivered={pb.get('delivered')}, LB1 result={lb['result']} delivered={lb.get('delivered')}")
        return "INCONSISTENT"
    keys = [("b0_p1_inte", BIT27), ("b0_p1_intf", BIT27), ("b0_p1_ints", BIT27), ("p1_iser0", LINE0), ("p1_ispr0", LINE0), ("p1_iabr0", LINE0)]
    if not restored(l0, l9, keys) or l9["gate_b"] != 1:
        notes.append("b1: L9 differs from L0 on bank-0 bit 27 or proc1's line 0")
        return "INCONSISTENT"
    return "OK"


def letter_b2(s, approve, notes):
    lb, l0, l9 = s["LB2"], s["L0"], s["L9"]
    if lb["approved"] != approve:
        notes.append(f"b2: the image ran with approved={lb['approved']}, the campaign file says {approve}")
        return "ABORT"
    if lb["result"] == "NOT_APPROVED":
        return "NOT_APPROVED"
    if lb["result"] == "DIRECT57" or lb["unexpected"]:
        return "DIRECT57"
    if lb["result"] == "NO_ENTRY":
        return "NO_ENTRY"
    if lb["window_requests"] < LB2_REQUESTS:
        notes.append(f"b2: watch window under load not shown: {lb['window_requests']} of {LB2_REQUESTS} SCMI requests")
        return "UNPROVEN"
    ok = lb["result"] == "DONE" and lb["pends"] == lb["entries"] == LB2_PENDS and lb["ipsr_bad"] == 0
    keys = [("p1_iser1", LINE57), ("p1_ispr1", LINE57), ("p1_iabr1", LINE57)]
    if not ok or not restored(l0, l9, keys):
        notes.append(f"b2: LB2 result={lb['result']} pends={lb['pends']} entries={lb['entries']} ipsr_bad={lb['ipsr_bad']}")
        return "INCONSISTENT"
    return "OK"


def classify(text, dmesg=(), approve=0):
    """(notes, result fields) of one boot. Raises nothing: an incomplete boot is ABORT."""
    notes = []
    linux_errors = [line for d in dmesg for line in d.splitlines() if SCMI_ERROR.search(line)]
    pre = {}
    for line in re.findall(r"RELAY_DONE (?:P0|P1) [^\r\n]*", text):
        pre[line.split()[1]] = fields(line)
    out = {"a": "ABORT", "b1": "ABORT", "b2": "ABORT"}
    try:
        stages = parse(text)
        need(not linux_errors, f"Linux SCMI error: {linux_errors[:1]}")
        out["a"] = letter_a(stages, linux_errors, notes)
        out["b1"] = letter_b1(stages, notes)
        out["b2"] = letter_b2(stages, approve, notes)
        complete = True
    except Incomplete as error:
        notes.append(f"incomplete: {error}")
        complete = False
    p0, p1 = pre.get("P0", {}), pre.get("P1", {})
    out["launch_us"] = p1.get("launch_us", "-")
    out["start_us"] = p1.get("start_us", "-")
    if all(isinstance(p0.get(k), int) for k in ("b1_p1_inte", "b1_p1_intf", "b1_p1_ints")):
        out["b1_proc1"] = ",".join(f"{p0[k]:#x}" for k in ("b1_p1_inte", "b1_p1_intf", "b1_p1_ints"))
        out["b0_proc1_bit27"] = int(any(p0[k] & BIT27 for k in ("b0_p1_inte", "b0_p1_intf", "b0_p1_ints")))
    else:
        out["b1_proc1"], out["b0_proc1_bit27"] = "-", "-"
    return notes, out, complete


def line(out):
    keys = ["a", "b1", "b2", "launch_us", "start_us", "b1_proc1", "b0_proc1_bit27"]
    return "RELAY_PROBE " + " ".join(f"{k}={out[k]}" for k in keys)


# `a` values that neither show nor refute relay A (HW-BOUNDS.md): no B decision follows them.
A_NOT_SHOWN = ("UNPROVEN", "INCONSISTENT")
# Printed with every boot and every decision (amendment §1, HW-BOUNDS.md).
LIMIT = (
    "RELAY_LIMIT msix=INTSTATL positive_control=none: the INTSTATL address and meaning are checked "
    "statically only; the bank's PCIE_INTS = 0 is observed separately at every pulse"
)


def decide(texts):
    """RELAY_DECISION from the RELAY_PROBE lines of the campaign's boots (HW-BOUNDS.md)."""
    boots = []
    for text in texts:
        found = re.findall(r"^RELAY_PROBE .*$", text, re.M)
        boots.append(fields(found[-1]) if found else None)
    direct57 = int(any(b and b.get("b2") == "DIRECT57" for b in boots))
    compared = ",".join(DECIDING)
    if len(boots) != 2 or None in boots:
        return f"RELAY_DECISION design=NONE reason=fewer_than_2_boots direct57={direct57} compared={compared}"
    same = all(boots[0].get(k) == boots[1].get(k) for k in DECIDING)
    b = boots[0]
    if not same:
        design, reason = "NONE", "boots_differ"
    elif b["a"] == "OK":
        design, reason = "A", "a=OK"
    elif b["a"] in A_NOT_SHOWN:
        # A was neither shown nor refuted: B is not taken on an observation's failure.
        design, reason = "A_UNDECIDED", f"a={b['a']},new_campaign_needed"
    elif b["b1"] == "OK" and b["b2"] == "OK":
        design, reason = "B", "b1=OK,b2=OK"
    elif b["b1"] == "OK" and b["b2"] == "NOT_APPROVED":
        design, reason = "PENDING_B2", "b1=OK,b2=NOT_APPROVED"
    else:
        design, reason = "NONE", f"a={b['a']},b1={b['b1']},b2={b['b2']}"
    return f"RELAY_DECISION design={design} reason={reason} direct57={direct57} same={int(same)} compared={compared}"


def limit(text):
    """The limit line of one boot, with the INTSTATL words of L0 and L9: a set bit there shows
    that the address reflects a live source (weak), none shows nothing."""
    words = {m[0]: m[1] for m in re.findall(r"RELAY_DONE (L0|L9) .*?intstatl=(0x[0-9a-f]+)", text)}
    return f"{LIMIT}; intstatl_l0={words.get('L0', '-')} intstatl_l9={words.get('L9', '-')}"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("uart", type=Path, nargs="?")
    parser.add_argument("--dmesg", type=Path, action="append", default=[])
    parser.add_argument("--approve-b2", type=int, choices=(0, 1), default=0)
    parser.add_argument("--decide", type=Path, nargs=2)
    args = parser.parse_args()
    if args.decide:
        print(decide([p.read_text(errors="replace") if p.exists() else "" for p in args.decide]))
        print(LIMIT)
        return 0
    if args.uart is None:
        parser.error("UART0 log or --decide")
    dmesg = [p.read_text(errors="replace") for p in args.dmesg]
    text = args.uart.read_text(errors="replace")
    notes, out, complete = classify(text, dmesg, args.approve_b2)
    for note in notes:
        print(f"RELAY_NOTE {note}")
    print(limit(text))
    print(line(out))
    return 0 if complete else 1


if __name__ == "__main__":
    sys.exit(main())
