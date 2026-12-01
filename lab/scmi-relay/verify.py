#!/usr/bin/env python3
"""Judge one cold boot of lab/scmi-relay against the rows of its hardware bounds.

    verify.py BOOT_DIR

BOOT_DIR holds what the runner saved for the boot:

    uart0.clean       proc0's UART0 from reset (RLY_* lines, PLAT_INIT)
    status-boot.txt   linux-status at multi-user, before any command
    replies-wfe.txt   trace.py replies, batch 1 (proc1's thread in WFE)
    replies-sram.txt  trace.py replies, batch 2 (proc1's thread busy in shared SRAM)
    dmesg-base.txt    dmesg after batch 2, before any hold
    f2.txt            trace.py window around ten 20 ms holds of proc1's server line
    f3.txt            trace.py window around one 100 ms hold
    status-f3.txt     linux-status after F3
    f1.txt            trace.py replies after proc1's thread stopped
    status-f1.txt     linux-status after F1

Prints `ROW <name> <PASS|FAIL|UNPROVEN|INHERITED_FAIL> <values>` per row and one line
`RELAY_HW result=<FAIL|INHERITED_FAIL> rows=<inherited> unproven=<rows>`. PASS is never printed
for the boot while the inherited row S1-occ exists (design rev 2 §8.1). Exit status 0 only when
no judged row failed or lacked data (UNPROVEN only where the bounds allow it: F3).
"""
import re
import sys
from pathlib import Path

STAMP_MAX = 60
R1_P99, R1_MAX, R1_MIN_N = 250, 400, 10_000
R2_OCC = 10_000
S1_OCC = 20_000
BOOT_REQUESTS = 56
REPLIES_N, REPLY_MAX_US = 10_000, 5_000
F1_REPLIES = 1_000
F2_HOLDS, F2_MS = 10, 20
F3_MS = 100
BIN = {0: 4, 1: 32}

FIELD = re.compile(r"(\w+)=(\S+)")


def fields(line):
    return dict(FIELD.findall(line))


def lines(path, prefix):
    if not path.exists():
        return []
    return [fields(l) for l in path.read_text(errors="replace").splitlines() if l.startswith(prefix)]


def one(path, prefix):
    found = lines(path, prefix)
    return found[0] if len(found) == 1 else None


def percentile(hist, bin_cycles, q):
    """The upper edge (cycles) of the bin that holds the q-th quantile, and the count."""
    total = sum(hist.values())
    if not total:
        return None, 0
    need = -(-q * total // 100)
    seen = 0
    for b in sorted(hist):
        seen += hist[b]
        if seen >= need:
            return (b + 1) * bin_cycles - 1, total
    raise AssertionError


def histograms(uart):
    out = {}
    for f in lines(uart, "RLY_HIST "):
        counts = {}
        for pair in filter(None, f.get("counts", "").split(",")):
            b, c = pair.split(":")
            counts[int(b)] = int(c)
        out[(int(f["n"]), int(f["core"]))] = counts
    return out


def scmi_requests(path):
    f = one(path, "RP1_STATUS ")
    m = re.search(r"scmi=Serving\(requests=(\d+)\)", path.read_text(errors="replace")) if f else None
    return int(m[1]) if m else None


def core_state(path, core):
    for f in lines(path, "RP1_CORE "):
        if f.get("core") == str(core):
            return f.get("state")
    return None


def judge(boot):
    rows = []

    def row(name, verdict, text):
        rows.append((name, verdict))
        print(f"ROW {name} {verdict} {text}")

    uart = boot / "uart0.clean"
    ready = one(uart, "RLY_READY ")
    init = one(uart, "PLAT_INIT ")
    started = ready is not None and ready.get("p1_start") == "1" and init is not None and init.get("ok") == "1"
    row("start", "PASS" if started else "FAIL",
        f"plat_init={init and init.get('ok')} p1_start={ready and ready.get('p1_start')}")
    if not started:
        print("RELAY_HW result=FAIL rows=- unproven=-")
        return 1
    stamps = [int(ready[k]) for k in ("stamp0_max", "stamp1_max")]
    row("stamps", "PASS" if max(stamps) <= STAMP_MAX else "FAIL",
        f"stamp0={ready['stamp0_min']}..{ready['stamp0_max']} stamp1={ready['stamp1_min']}..{ready['stamp1_max']} bound={STAMP_MAX}")
    stamp0 = int(ready["stamp0_min"])

    boot_requests = scmi_requests(boot / "status-boot.txt")
    row("R7-boot", "PASS" if boot_requests is not None and boot_requests >= BOOT_REQUESTS else "FAIL",
        f"requests_at_multi_user={boot_requests} bound>={BOOT_REQUESTS} served_by=proc1")

    batches = {(int(f["n"]), int(f["core"])): f for f in lines(uart, "RLY_BATCH ")}
    hists = histograms(uart)
    # R1: the relay's span, per peer condition, without the bracket's own minimum.
    for n, peer in ((1, "wfe"), (2, "sram")):
        b, h = batches.get((n, 0)), hists.get((n, 0))
        if b is None or h is None or b.get("peer") != peer:
            row(f"R1-{peer}", "FAIL", "no batch")
            continue
        p99, total = percentile(h, BIN[0], 99)
        p99 = None if p99 is None else p99 - stamp0
        worst = int(b["max"]) - stamp0
        ok = total >= R1_MIN_N and p99 is not None and p99 <= R1_P99 and worst <= R1_MAX
        verdict = "PASS" if ok else ("UNPROVEN" if total < R1_MIN_N else "FAIL")
        if verdict == "UNPROVEN":
            verdict = "FAIL"  # missing minimum data is no pass, and no allowance exists here
        row(f"R1-{peer}", verdict,
            f"n={total} p99<={p99} max={worst} bounds=p99<={R1_P99},max<={R1_MAX} (cycles, stamp {stamp0} removed)")
    # R2 and S1-occ: every batch, raw span sums (the bracket stays in, against the bound).
    seen = sorted({n for n, _ in batches})
    for n in seen:
        b0, b1 = batches.get((n, 0)), batches.get((n, 1))
        if b0 is None or b1 is None:
            row(f"R2-batch{n}", "FAIL", "no batch")
            continue
        occ0 = int(b0["occ_max"])
        lost = int(b0["lost"]) + int(b1["lost"])
        row(f"R2-batch{n}", "PASS" if occ0 <= R2_OCC and lost == 0 else "FAIL",
            f"proc0_occ_max={occ0} at_us={b0['occ_at_us']} lost={lost} bound<={R2_OCC}")
        occ1 = int(b1["occ_max"])
        row(f"S1-occ-batch{n}", "INHERITED_FAIL",
            f"proc1_occ_max={occ1} at_us={b1['occ_at_us']} bound<={S1_OCC} within={int(occ1 <= S1_OCC)} "
            "(named inherited row: reported, never a pass, never a reason to retry)")
    if seen != [0, 1, 2]:
        row("batches", "FAIL", f"batches={seen}")
    # R6: the counts of both sides at the end of batch 2, before any hold.
    counts = [c for c in lines(uart, "RLY_COUNTS ") if c.get("after") == "2"]
    if len(counts) != 1:
        row("R6", "FAIL", f"{len(counts)} count lines after batch 2")
    else:
        c = counts[0]
        m = re.match(r"Serving\((\d+)\)", c.get("plat_scmi", ""))
        relays, req, dup = int(c["relays"]), int(c["p1_requests"]), int(c["p1_duplicates"])
        published = int(m[1]) if m else None
        ok = (c.get("p1_copied") == "1" and 0 <= relays - (req + dup) <= 1
              and published == min(req, 65_535) and c.get("relay_state") == "Relaying"
              and c.get("p1_unhandled") == "0")
        row("R6", "PASS" if ok else "FAIL",
            f"relays={relays} p1_requests={req} p1_duplicates={dup} difference={relays - req - dup} "
            f"plat_scmi={c.get('plat_scmi')} relay_state={c.get('relay_state')} p1_unhandled={c.get('p1_unhandled')}")
    # R7: Linux's replies with no hold, both peers.
    for peer in ("wfe", "sram"):
        r = one(boot / f"replies-{peer}.txt", "TRACE_REPLIES ")
        ok = (r is not None and r.get("result") == "PASS" and int(r["n"]) >= REPLIES_N
              and r["errors"] == "0" and r["max_us"] != "-" and int(r["max_us"]) <= REPLY_MAX_US)
        row(f"R7-{peer}", "PASS" if ok else "FAIL",
            f"{'-' if r is None else ' '.join(f'{k}={v}' for k, v in r.items())} bound n>={REPLIES_N},errors=0,max<={REPLY_MAX_US}us")
    dmesg = (boot / "dmesg-base.txt").read_text(errors="replace") if (boot / "dmesg-base.txt").exists() else None
    # The kernel's SCMI failures (scmi_wait_for_message_response, shmem_tx_prepare); not the
    # `SCMI max-rx-timeout: 30ms` line of every boot.
    timeouts = None if dmesg is None else len(re.findall(
        r"(?i)scmi.*(timed out|failed|error)|timeout waiting for a free tx channel", dmesg))
    row("R7-dmesg", "PASS" if timeouts == 0 else "FAIL", f"scmi_errors_before_holds={timeouts}")
    # F2: ten 20 ms holds, no Linux error, a held request answered after its release.
    holds = [h for h in lines(uart, "RLY_HOLD ") if h.get("ms") == str(F2_MS)]
    w = one(boot / "f2.txt", "TRACE_WINDOW ")
    held_key = next((k for k in (w or {}) if k.startswith("ok_at_least_")), None)
    ok = (len(holds) == F2_HOLDS and all(int(h["held_us"]) >= F2_MS * 1_000 for h in holds)
          and w is not None and w["errors"] == "0" and w["result"] == "DATA"
          and held_key is not None and int(w[held_key]) >= 1)
    row("F2", "PASS" if ok else "FAIL",
        f"holds={len(holds)} window={'-' if w is None else ' '.join(f'{k}={v}' for k, v in w.items())}")
    # F3: one 100 ms hold. The requests in flight time out, the next succeed, Serving after.
    holds = [h for h in lines(uart, "RLY_HOLD ") if h.get("ms") == str(F3_MS)]
    w = one(boot / "f3.txt", "TRACE_WINDOW ")
    status = boot / "status-f3.txt"
    serving = status.exists() and "scmi=Serving(" in status.read_text(errors="replace")
    if w is None or len(holds) != 1 or w["result"] != "DATA":
        row("F3", "FAIL", f"holds={len(holds)} window={w}")
    else:
        errors, timeouts = int(w["errors"]), int(w["timeouts"])
        shape = 1 <= timeouts == errors <= 3 and int(w["ok_after_last_error"]) >= 100 and serving
        if not shape:
            verdict = "FAIL"
        elif w["rate_get_only"] != "1":
            verdict = "UNPROVEN"  # the timed-out requests were not all RATE_GET
        else:
            verdict = "PASS"
        row("F3", verdict, f"holds=1 serving_after={int(serving)} "
            + " ".join(f"{k}={v}" for k, v in w.items()))
    # F1: proc1's thread stopped; its server keeps answering, the count rises.
    r = one(boot / "f1.txt", "TRACE_REPLIES ")
    before = scmi_requests(status) if status.exists() else None
    after = scmi_requests(boot / "status-f1.txt") if (boot / "status-f1.txt").exists() else None
    stopped = (boot / "status-f1.txt").exists() and core_state(boot / "status-f1.txt", 1) == "Stopped"
    rises = before is not None and after is not None and after != before
    ok = (r is not None and r["result"] == "PASS" and int(r["n"]) >= F1_REPLIES and r["errors"] == "0"
          and stopped and rises)
    row("F1", "PASS" if ok else "FAIL",
        f"proc1_stopped={int(stopped)} requests_before={before} after={after} "
        f"{'-' if r is None else ' '.join(f'{k}={v}' for k, v in r.items())}")

    failed = [n for n, v in rows if v == "FAIL"]
    unproven = [n for n, v in rows if v == "UNPROVEN"]
    inherited = sorted({n.split("-batch")[0] for n, v in rows if v == "INHERITED_FAIL"})
    result = "FAIL" if failed else "INHERITED_FAIL"
    print(f"RELAY_HW result={result} rows={','.join(inherited) or '-'} unproven={','.join(unproven) or '-'}"
          + (f" failed={','.join(failed)}" if failed else ""))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(judge(Path(sys.argv[1])))
