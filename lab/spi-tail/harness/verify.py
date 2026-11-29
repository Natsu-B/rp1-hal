#!/usr/bin/env python3
"""Check both detached SPI routes independently, with common pad and boot gates."""
import collections
import importlib.util
import re
import sys
from pathlib import Path
sys.dont_write_bytecode = True

root = Path(sys.argv[1])
spec = importlib.util.spec_from_file_location("verify_irq", Path(__file__).with_name("verify_irq.py"))
irq_checker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(irq_checker)
instances = (2, 5)
irqs = {19 + n: f"spi{n}" for n in instances}
irq_checker.SWEEP_TABLE = irqs
irq_checker.SWEEP_FORBIDDEN = (40, 50, 51, 59, 60)
mask = (1 << 32) - 1
failed = {n: [] for n in instances}


def record(name, condition, detail, instance=None):
    status = "PASS" if condition else "FAIL"
    print(f"{status} {name} {detail}")
    if not condition:
        for n in instances if instance is None else [instance]:
            failed[n].append(name)


def fields(line):
    return dict(token.split("=", 1) for token in line.split()[1:])


def i(data, key):
    return int(data[key])


def select(lines, tag):
    return [line for line in lines if line.startswith(tag + " ")]


def unique(lines, tag):
    rows = select(lines, tag)
    assert len(rows) == 1, (tag, len(rows))
    return fields(rows[0])


def pad_values(row):
    assert len(row) == 57, row[:3]
    values = [tuple(int(word, 16) for word in v.split(":")) for v in row[3:]]
    assert all(len(value) == 2 for value in values)
    return values


def pads(phases, boot):
    expected = {
        "bringup": ("bringup",),
        "early": ("sweep", "init", "early"),
        "linux": ("linux",),
        "repeat": ("repeat",),
        "parity": ("parity",),
    }
    samples = []
    for phase, windows in expected.items():
        rows = [line.split() for line in select(phases[phase], "PAD_STATE")]
        keys = [(f"window={window}", f"part={part}") for window in windows
                for part in (["before"] if phase == "bringup" else ["before", "after"])]
        assert [tuple(row[1:3]) for row in rows] == keys, (phase, keys)
        samples.extend((key, pad_values(row)) for key, row in zip(keys, rows))
    bringup, first, last = samples[0][1], samples[1][1], samples[-1][1]
    changes = lambda old, new: [(j, a, b) for j, (a, b) in enumerate(zip(old, new)) if a != b]
    print(f"OBS {boot}/bringup/pads changed={changes(bringup, first)}")
    for key, snapshot in samples:
        for n, pins in [(2, [0, 1, 2, 3, 24]), (5, [12, 13, 14, 15, 26])]:
            detached = all(snapshot[pin][0] & 0x1f != 8 for pin in pins)
            differences = [item for item in changes(bringup, snapshot) if item[0] in pins]
            record(f"{boot}/{'/'.join(key)}/spi{n}-pads", detached and not differences,
                   f"detached={int(detached)} changed={differences}", n)
    gate = [fields(line) for line in select(phases["parity"], "PAD_GATE")
            if fields(line)["window"] == "campaign"]
    record(f"{boot}/campaign/pads", first == last and len(gate) == 1 and gate[0]["equal"] == "1",
           f"pads=54 changed={changes(first, last)}")


def sweep(lines, boot):
    begin = unique(lines, "IRQ_SWEEP_BEGIN")
    end = unique(lines, "IRQ_SWEEP_END")
    record(f"{boot}/sweep/nvic", all(i(x, "lines") == 2 and
                                    irq_checker.word_pair(x["iser"]) == 0 for x in (begin, end)),
           f"iser_before={begin['iser']} iser_after={end['iser']}")
    for irq, name in irqs.items():
        obs = [fields(l) for l in select(lines, "IRQ_SWEEP_TRIAL") if i(fields(l), "irq") == irq]
        summary = [fields(l) for l in select(lines, "IRQ_SWEEP") if i(fields(l), "irq") == irq]
        pre = [fields(l) for l in select(lines, "IRQ_SWEEP_PRE") if i(fields(l), "irq") == irq]
        if len(summary) != 1 or len(pre) != 1:
            record(f"{boot}/sweep/{name}", False, f"summary={summary} prep={pre}", irq - 19)
            continue
        errors, data = irq_checker.sweep_line(summary[0], obs)
        expected_pins = [0, 1, 2, 3, 24] if irq == 21 else [12, 13, 14, 15, 26]
        fs = {int(g): int(m, 16) for g, m in (pair.split(":") for pair in pre[0]["fs"].split(","))}
        if list(fs) != expected_pins or 8 in fs.values():
            errors.append(f"unsafe mux {fs}")
        for sample in obs:
            elapsed = i(sample, "us")
            if (sample["stage"] == "wrap1" and elapsed > 100) or (
                    sample["stage"] == "wrap0" and elapsed < 100):
                errors.append(f"settle duration: {sample}")
        record(f"{boot}/sweep/{name}", not errors, f"{data} {errors}", irq - 19)


def timing(lines, phase, boot, core):
    inventory = collections.defaultdict(list)
    platform = {}
    regs = {}
    summaries = {}
    samples = {}
    spans = collections.defaultdict(list)
    errors = set()
    begin = unique(lines, "TAIL_BEGIN")
    end = unique(lines, "TAIL_END")
    tick = i(begin, "tick")
    record(f"{boot}/{phase}/phase", begin["phase"] == end["phase"] == phase and
           0 < (i(end, "tick") - tick) & mask, f"begin={tick} end={end['tick']}")
    for line in lines:
        tag = line.split()[0]
        if tag == "ATTR_PLATFORM":
            f = fields(line)
            platform[i(f, "irq")] = i(f, "worst_us")
        elif tag == "ATTR_IRQ":
            f = fields(line)
            inventory[i(f, "irq")].append((i(f, "priority"), i(f, "enabled")))
        elif tag in ("TAIL_RATE", "TAIL_REG", "TAIL_ERROR"):
            f = fields(line)
            key = i(f, "instance"), i(f, "hz")
            if tag == "TAIL_ERROR":
                errors.add(key)
                print(line)
            else:
                rows = summaries if tag == "TAIL_RATE" else regs
                assert key not in rows, line
                rows[key] = f
        elif tag in ("ATTR_SAMPLE", "ATTR_ISR"):
            f = fields(line)
            key = i(f, "hz"), i(f, "trial")
            if tag == "ATTR_SAMPLE":
                assert key not in samples, line
                samples[key] = f
            else:
                spans[key].append(tuple(i(f, x) for x in ("irq", "entered", "exited")))
    priorities = {21: 4, 24: 4, 27: 4}
    if core == 0:
        priorities.update({53: 0, 57: 6})
    valid = set(inventory) == set(priorities) and set(platform) == {53, 57}
    valid = valid and all(len(inventory[n]) == 2 and all(p == prio for p, _ in inventory[n])
                          and inventory[n][-1][1] == 1 for n, prio in priorities.items())
    record(f"{boot}/{phase}/inventory", valid, str(dict(inventory)))
    record(f"{boot}/{phase}/isr-spans", set(spans) <= set(samples), f"samples={len(samples)}")

    cohorts = collections.defaultdict(list)
    for (hz, trial), f in samples.items():
        n = trial % 8
        assert n in instances and 0 <= trial // 8 < (5000 if phase == "repeat" else 1000)
        start = i(f, "start")
        busy, idle, end = ((i(f, v) - start) & mask for v in ("busy", "idle", "returned"))
        upper = (end - busy + 1) & mask
        credit = 0
        through = busy
        for irq, began, finished in sorted(spans[hz, trial], key=lambda s: (s[1] - start) & mask):
            lo, hi = (began - start) & mask, (finished - start) & mask
            assert irq in platform and 0 <= lo <= hi <= end and hi - lo <= platform[irq]
            credit += max(0, hi - max(lo, through))
            through = max(through, hi)
        for irq in (53, 57):
            assert sum(span[0] == irq for span in spans[hz, trial]) <= i(f, f"irq{irq}_count"), f
        valid = i(f, "busy") != 0 and 0 <= idle - busy <= 6 and busy <= end and not i(f, "overflow")
        passed = valid and upper <= 3 + credit
        assert i(f, "upper") == upper and i(f, "credit") == credit and i(f, "pass") == passed
        cohorts[n, hz].append((upper, credit, passed, sum(span[0] == 57 for span in spans[hz, trial])))

    rates = [1_000_000] if phase == "repeat" else [1_000_000, 100_000]
    trial_count = 5000 if phase == "repeat" else 1000
    expected = {(n, hz) for n in instances for hz in rates}
    record(f"{boot}/{phase}/rows", set(summaries) == expected and set(regs) == expected
           and set(cohorts) <= expected, f"summaries={list(summaries)}")
    for n, hz in sorted(expected):
        summary = summaries.get((n, hz))
        reg = regs.get((n, hz))
        observed = cohorts[n, hz]
        if not summary or not reg:
            record(f"{boot}/{phase}/spi{n}/{hz}", False, f"summary={summary} regs={reg}", n)
            continue
        preempted = [upper for upper, credit, _, _ in observed if credit]
        valid = (
            (n, hz) not in errors and i(summary, "trials") == trial_count
            and 0 <= i(summary, "tails") <= trial_count
            and (hz != 100_000 or i(summary, "tails") == trial_count)
            and i(summary, "failed") == sum(not p for _, _, p, _ in observed) == 0
            and i(summary, "ge17") == sum(upper >= 17 for upper, _, _, _ in observed)
            and i(summary, "preempted") == len(preempted)
            and i(summary, "irq57") == sum(entries for _, _, _, entries in observed)
            and i(summary, "max_residual") == max(
                [i(summary, "max_plain")] + [max(0, upper - credit) for upper, credit, _, _ in observed]
            ) <= 3
            and i(summary, "max_preempted") == max(preempted, default=0)
            and 0 <= i(summary, "max_plain") <= 3
            and (len(preempted) == trial_count or i(summary, "max_plain") > 0)
            and int(reg["ctrlr0"], 16) & (1 << 11)
            and i(reg, "sys") // i(reg, "baud") == hz
        )
        record(f"{boot}/{phase}/spi{n}/{hz}", bool(valid), str(summary), n)


def parity(lines, boot):
    for n in instances:
        rows = [fields(l) for l in select(lines, "SPI25_TIMEOUT") if i(fields(l), "instance") == n]
        rearm = [fields(l) for l in select(lines, "SPI25_REARM_RESULT") if i(fields(l), "instance") == n]
        valid = len(rows) == len(rearm) == 1
        if valid:
            f = rows[0]
            valid = (i(f, "timeout") == i(f, "rearm") == 100
                     and 500 <= i(f, "min_us") <= i(f, "max_us") <= 600
                     and all(i(f, k) == 0 for k in ("outside", "missed_alarm", "tx_irq", "fault", "stray"))
                     and rearm[0]["result"] == "Ok(())")
        record(f"{boot}/parity/spi{n}/deadline-rearm", valid, str(rows), n)
        for hz in (1_000_000, 100_000):
            rows = [fields(l) for l in select(lines, "SPI25_BULK")
                    if (i(fields(l), "instance"), i(fields(l), "hz")) == (n, hz)]
            outcome = [fields(l) for l in select(lines, "SPI25_BULK_RESULT")
                       if (i(fields(l), "instance"), i(fields(l), "hz")) == (n, hz)]
            valid = len(rows) == len(outcome) == 1
            if valid:
                f = rows[0]
                depth = i(f, "depth")
                expected_limit = 100 * (-(1000 // -((depth + 1) // 2)) + 2)
                valid = (i(f, "trials") == 100 and i(f, "frames") == 100_000
                         and 100 <= i(f, "rx_irq") <= i(f, "limit") == expected_limit
                         and all(i(f, k) == 0 for k in ("zero_rx", "fault", "stray"))
                         and outcome[0]["result"] == "Ok(())")
            record(f"{boot}/parity/spi{n}/{hz}", valid, str(rows), n)


terminals = {"bringup": "SPI25_AWAIT_START", "early": "ATTR_AWAIT_LINUX",
             "linux": "TAIL_AWAIT_REPEAT", "repeat": "SPI25_AWAIT_PARITY", "parity": "SPI25_FINISHED"}
labels = sys.argv[2:]
expected_core = None
if labels[:1] == ["--core"]:
    expected_core = int(labels[1])
    labels = labels[2:]
for boot in labels or ["boot1", "boot2"]:
    core = 0
    phases = {}
    for phase, terminal in terminals.items():
        try:
            path = root / boot / f"{phase}.payload"
            lines = path.read_text().splitlines()
            assert lines.count(terminal) == 1 and lines[-1] == terminal, path
            phases[phase] = lines
            if phase == "early":
                if expected_core is not None:
                    core = i(unique(lines, "SPI25_OWNER"), "core")
                    assert core == expected_core, core
                sweep(lines, boot)
            if phase == "parity":
                parity(lines, boot)
            elif phase != "bringup":
                timing(lines, phase, boot, core)
        except (AssertionError, KeyError, ValueError, OSError) as exc:
            record(f"{boot}/{phase}/evidence", False, f"{type(exc).__name__} {exc}")
    try:
        pads(phases, boot)
        rc = (root / boot / "phase.rc").read_text().strip()
        record(f"{boot}/transport", rc == "0", f"phase.rc={rc}")
    except (AssertionError, KeyError, ValueError, OSError) as exc:
        record(f"{boot}/pads/evidence", False, f"{type(exc).__name__} {exc}")
for n, errors in failed.items():
    print(f"SPI25_RESULT instance={n} result={'FAIL' if errors else 'PASS'} gates={','.join(errors)}")
sys.exit(any(failed.values()))
