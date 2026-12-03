#!/usr/bin/env python3
"""Judge one cold boot of lab/scmi-relay against the rows of its hardware bounds.

    verify.py BOOT_DIR
    verify.py --ready BOOT_DIR   exit 0 once this boot's UART0 shows the platform up and proc1 serving

BOOT_DIR holds what the runner saved for the boot:

    continuous/       the capture: uart0.raw, timestamps.jsonl and events.jsonl. Only the UART0
                      bytes received after the boot's force-boot ended (`esp_command_end`) are
                      judged: earlier bytes belong to the image before the reboot. Without
                      exactly one such event, with rc 0, the boot fails.
    status-boot.txt   linux-status at multi-user, before any command
    replies-wfe.txt   trace.py replies, batch 1 (proc1's thread in WFE)
    replies-sram.txt  trace.py replies, batch 2 (proc1's thread busy in shared SRAM)
    irq57-window.txt trace.py irq57-window, one sweep before the deliberate holds
    dmesg-base.txt    dmesg after batch 2, before any hold
    f2.txt            trace.py window around ten 20 ms holds of proc1's server line
    f3.txt            trace.py window around one 100 ms hold
    status-f3.txt     linux-status after F3
    f1.txt            trace.py replies after proc1's thread stopped
    status-f1.txt     linux-status after F1
    status-stuck.txt  linux-status after the repeated force (M5-stuck)

Prints `ROW <name> <PASS|FAIL|UNPROVEN|INHERITED_FAIL> <values>` per row and one line
`RELAY_HW result=<FAIL|INHERITED_FAIL> rows=<inherited> unproven=<rows>`. PASS is never printed
for the boot while the inherited row S1-occ exists (design rev 2 §8.1). Exit status 0 only when
no judged row failed or lacked data (UNPROVEN only where the bounds allow it: F3).
"""
import json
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


def lines(source, prefix):
    """The fields of the lines of `source` (a path or a text) that start with `prefix`."""
    if isinstance(source, Path):
        if not source.exists():
            return []
        source = source.read_text(errors="replace")
    return [fields(l) for l in source.splitlines() if l.startswith(prefix)]


ANSI = re.compile(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[ -/]*[0-~]")


def boot_uart(boot):
    """UART0 as received after this boot's force-boot ended, cleaned as console_log.py does,
    or None with the reason. The rule of the V7 verifier: exactly one `esp_command_end` of
    `force-boot`, with rc 0; every byte of uart0.raw has a receive time (the chunks of
    timestamps.jsonl follow each other without a gap or an overlap, and their times do not go
    back); only whole chunks received strictly after the event are judged. Anything else fails
    the boot; there is no fallback to the whole capture."""
    c = boot / "continuous"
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


def one(source, prefix):
    found = lines(source, prefix)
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


def reconciled(c, minimum=0):
    """A COUNTS line in which both sides agree and serve: proc1 copied its counters, proc0's
    relays − (proc1 Request + Duplicate) ∈ {0, 1}, PLAT_SCMI is Serving with proc1's request
    count (u16 saturated) of at least `minimum`, the relay relays, and proc1 saw no unhandled
    IRQ. Returns (ok, text)."""
    m = re.match(r"Serving\((\d+)\)", c.get("plat_scmi", ""))
    relays, req, dup = int(c["relays"]), int(c["p1_requests"]), int(c["p1_duplicates"])
    published = int(m[1]) if m else None
    ok = (c.get("p1_copied") == "1" and 0 <= relays - (req + dup) <= 1 and req >= minimum
          and published == min(req, 65_535) and c.get("relay_state") == "Relaying"
          and c.get("p1_unhandled") == "0")
    return ok, (f"relays={relays} p1_requests={req} p1_duplicates={dup} difference={relays - req - dup} "
                f"plat_scmi={c.get('plat_scmi')} relay_state={c.get('relay_state')} "
                f"p1_unhandled={c.get('p1_unhandled')}")


def judge(boot):
    rows = []

    def row(name, verdict, text):
        rows.append((name, verdict))
        print(f"ROW {name} {verdict} {text}")

    uart, cut = boot_uart(boot)
    if uart is None:
        row("boot", "FAIL", cut)
        print("RELAY_HW result=FAIL rows=- unproven=-")
        return 1
    row("boot", "PASS", cut)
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
    # R1: the relay's span, per peer condition, without the bracket's own minimum. The histogram
    # holds the entries that relayed a request (busy); the maximum is over every entry.
    for n, peer in ((1, "wfe"), (2, "sram")):
        b, h = batches.get((n, 0)), hists.get((n, 0))
        if b is None or h is None or b.get("peer") != peer:
            row(f"R1-{peer}", "FAIL", "no batch")
            continue
        p99, total = percentile(h, BIN[0], 99)
        p99 = None if p99 is None else p99 - stamp0
        worst = int(b["max"]) - stamp0
        busy = int(b["busy"])
        # Missing minimum data is no pass, and no allowance exists here.
        ok = (busy >= R1_MIN_N and total == busy and p99 is not None and p99 <= R1_P99
              and worst <= R1_MAX)
        row(f"R1-{peer}", "PASS" if ok else "FAIL",
            f"busy={busy} histogram={total} p99<={p99} max={worst} "
            f"bounds=busy>={R1_MIN_N},p99<={R1_P99},max<={R1_MAX} (cycles, stamp {stamp0} removed)")
    # The entries without a request, per batch and core: reported (the drain read's purpose).
    for (n, core), b in sorted(batches.items()):
        row(f"empty-batch{n}-core{core}", "REPORT",
            f"entries={b['entries']} busy={b['busy']} empty={int(b['entries']) - int(b['busy'])}")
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
    before2 = [c for c in lines(uart, "RLY_COUNTS ") if c.get("after") == "1"]
    if len(counts) != 1 or len(before2) != 1:
        row("R6", "FAIL", f"{len(counts)} count lines after batch 2, {len(before2)} after batch 1")
    else:
        c = counts[0]
        req = int(c["p1_requests"])
        ok, text = reconciled(c)
        row("R6", "PASS" if ok else "FAIL", text)
        # Linux replies = proc1 requests, over batch 2: every traced reply was served by proc1.
        # The trace stops between its chunks, so proc1 may serve more (printed, not bounded).
        r = one(boot / "replies-sram.txt", "TRACE_REPLIES ")
        served = req - int(before2[0]["p1_requests"])
        traced = int(r["n"]) if r is not None else None
        ok = (traced is not None and served >= traced and before2[0].get("p1_copied") == "1")
        row("R6-linux", "PASS" if ok else "FAIL",
            f"proc1_requests_batch2={served} linux_traced_replies={traced} "
            f"untraced={None if traced is None else served - traced}")
    # R6-boot belongs to the COUNTS command that closes batch 0, before the first RUN_WFE.
    boot_commands = []
    batch0_closed = False
    for line in uart.splitlines():
        if line.startswith("RLY_DONE cmd=0x52420100 "):
            if line != "RLY_DONE cmd=0x52420100 ok=1":
                boot_commands.clear()
            break
        if line.startswith("RLY_COUNTS after=0 "):
            batch0_closed = True
        elif batch0_closed and (line.startswith("RLY_COUNTS after=- ") or line.startswith("RLY_DONE ")):
            boot_commands.append(line)
    else:
        boot_commands.clear()
    if (len(boot_commands) != 2 or not boot_commands[0].startswith("RLY_COUNTS after=- ")
            or boot_commands[1] != "RLY_DONE cmd=0x52420500 ok=1"):
        row("R6-boot", "FAIL", "no single completed COUNTS between batch 0 and first RUN_WFE")
    else:
        ok, text = reconciled(fields(boot_commands[0]), BOOT_REQUESTS)
        row("R6-boot", "PASS" if ok else "FAIL", f"{text} bound p1_requests>={BOOT_REQUESTS}")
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
    # S8: the rising mailbox bit while IRQ57 was active names a specific Linux transfer.
    window = one(uart, "RLY_IRQ57_WINDOW ")
    irq57_trace = boot / "irq57-window.txt"
    trace_summary = one(irq57_trace, "TRACE_IRQ57 ")
    replies = lines(irq57_trace, "TRACE_IRQ57_REPLY ")
    raw_header = window.get("header", "") if window else ""
    header = int(raw_header, 16) if re.fullmatch(r"0x[0-9a-fA-F]{8}", raw_header) else None
    if header is None:
        matched = []
    else:
        key = (str((header >> 10) & 0xff), str(header & 0xff), str((header >> 18) & 0x3ff))
        matched = [x for x in replies if (x.get("protocol"), x.get("message"), x.get("seq")) == key]
    ok = (window and all(window.get(key) == "1" for key in
                         ("opened", "active", "event", "first_match", "reentries"))
          and trace_summary and trace_summary.get("result") == "PASS"
          and trace_summary.get("errors") == "0" and trace_summary.get("n") == str(len(replies))
          and len(matched) == 1 and matched[0].get("status") == "0")
    row("S8-irq57-window", "PASS" if ok else "FAIL",
        f"header={raw_header or '-'} reentries={window.get('reentries') if window else '-'} "
        f"matched_replies={len(matched)} errors={trace_summary.get('errors') if trace_summary else '-'}")

    # F1: proc1's thread stopped; its server keeps answering. The relays proc0 counted around
    # the stop (24 bits, from the COUNTS commands before HALT1 and after the replies) rise by at
    # least the traced replies; PLAT_SCMI's u16 count can saturate and is only printed.
    r = one(boot / "f1.txt", "TRACE_REPLIES ")
    marks = [c for c in lines(uart, "RLY_COUNTS ") if c.get("after") == "-"]
    rise = int(marks[-1]["relays"]) - int(marks[-2]["relays"]) if len(marks) == 3 else None
    published = [scmi_requests(p) if p.exists() else None for p in (status, boot / "status-f1.txt")]
    stopped = (boot / "status-f1.txt").exists() and core_state(boot / "status-f1.txt", 1) == "Stopped"
    ok = (r is not None and r["result"] == "PASS" and int(r["n"]) >= F1_REPLIES and r["errors"] == "0"
          and stopped and rise is not None and rise >= int(r["n"]))
    row("F1", "PASS" if ok else "FAIL",
        f"proc1_stopped={int(stopped)} relays_rise={rise} count_lines={len(marks)} "
        f"plat_scmi_before={published[0]} after={published[1]} "
        f"{'-' if r is None else ' '.join(f'{k}={v}' for k, v in r.items())}")

    # M5-stuck observes quarantine under a repeated force. proc1's thread is stopped;
    # UART and linux-status read the published state, while the relay remains Relaying.
    # The published state alone would pass a server that quarantined without disabling its
    # line, so proc1's own sample must show entries and IRQ1 off.
    stuck = lines(uart, "RLY_COUNTS after=stuck ")
    status = boot / "status-stuck.txt"
    linux = status.exists() and "scmi=Quarantined" in status.read_text(errors="replace")
    samples = lines(uart, "RLY_STUCK ")
    sample = samples[0] if len(samples) == 1 else {}
    entered = sample.get("entries_delta", "").isdigit() and int(sample["entries_delta"]) > 0
    ok = (len(stuck) == 1 and stuck[0].get("plat_scmi", "").startswith("Quarantined")
          and stuck[0].get("relay_state") == "Relaying" and linux
          and entered and sample.get("irq1_enabled") == "0")
    row("M5-stuck", "PASS" if ok else "FAIL",
        f"count_lines={len(stuck)} plat_scmi={stuck[0].get('plat_scmi') if stuck else '-'} "
        f"relay_state={stuck[0].get('relay_state') if stuck else '-'} linux_quarantined={int(linux)} "
        f"stuck_samples={len(samples)} entries_delta={sample.get('entries_delta', '-')} "
        f"irq1_enabled={sample.get('irq1_enabled', '-')}")

    failed = [n for n, v in rows if v == "FAIL"]
    unproven = [n for n, v in rows if v == "UNPROVEN"]
    inherited = sorted({n.split("-batch")[0] for n, v in rows if v == "INHERITED_FAIL"})
    result = "FAIL" if failed else "INHERITED_FAIL"
    print(f"RELAY_HW result={result} rows={','.join(inherited) or '-'} unproven={','.join(unproven) or '-'}"
          + (f" failed={','.join(failed)}" if failed else ""))
    return 1 if failed else 0


def ready(boot):
    """For the runner: 0 once this boot's own UART0 (after the force-boot end) shows the platform
    up and proc1 serving."""
    uart, _ = boot_uart(boot)
    if uart is None:
        return 1
    init, rly = one(uart, "PLAT_INIT "), one(uart, "RLY_READY ")
    return 0 if init and init.get("ok") == "1" and rly and rly.get("p1_start") == "1" else 1


if __name__ == "__main__":
    if sys.argv[1] == "--ready":
        sys.exit(ready(Path(sys.argv[2])))
    sys.exit(judge(Path(sys.argv[1])))
