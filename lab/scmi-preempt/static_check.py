#!/usr/bin/env python3
"""Static checks of the scmi-preempt image that its timing rows depend on.

    static_check.py ELF [--stack-paths EXE]

- Placement: the sampler, the IRQ57 wrapper, the IRQ53 counter, the calibration and the priority 7
  handler in `.isram`; the product's IRQ57 and IRQ53 handlers and the calibration callee in
  `.text.cold` (shared SRAM).
- Call path: the wrapper reaches the product's IRQ57 handler and the calibration reaches its empty
  callee each through exactly one `bl`, placed between two SysTick reads, whose decoded
  destination is a linker thunk; each thunk is a `movw ip / movt ip / bx ip` veneer to its
  callee's address, and the two are the same instructions. So the calibrated stamp pair covers
  the same call and return path as the wrapped span.
- Stack, the sampling chain only: `stack-paths` bounds of the wrapper, the IRQ53 counter, the
  sampler and TIMER_0, and the frames of `main0` and `batch` from their prologues (failing if
  either moves sp anywhere else), against the image's margin and proc0 stack: the platform share
  with the wrappers in place of the product vectors must fit the margin, and the chain from
  `main0` through `batch` into the sampler must fit the stack. Other paths of `batch` (logging,
  with IRQ57 and IRQ53 enabled) are not bounded here.
Exit status 0 when every check passes; each failure prints a FAIL line.
"""
import argparse
from pathlib import Path
import re
import subprocess
import sys

REPO = Path(__file__).resolve().parents[2]
FRAME = 36  # bytes per exception frame (stack-paths README)
ISRAM = ("scmi_preempt::sample", "scmi_preempt::wrapped57", "scmi_preempt::counted53",
         "scmi_preempt::calibrate", "__rp1_p0_TIMER_0")
COLD = ("scmi_preempt::empty_sram", "__rp1_p0_PROC_MISC", "__rp1_p0_PCIE_OUT")
THUNK = "__Thumbv7ABSLongThunk_"


def objdump(elf, *args):
    return subprocess.run(["arm-none-eabi-objdump", *args, str(elf)], check=True,
                          capture_output=True, text=True).stdout


def symbols(elf):
    """{demangled name: (address, section, size, mangled name)} of the function symbols."""
    out = {}
    demangled = objdump(elf, "-t", "-C").splitlines()
    mangled = objdump(elf, "-t").splitlines()
    for d, raw in zip(demangled, mangled):
        m = re.match(r"^([0-9a-f]{8}) .{6}F (\S+)\t([0-9a-f]{8}) (.*)$", d)
        r = re.match(r"^[0-9a-f]{8} .{6}F \S+\t[0-9a-f]{8} (.*)$", raw)
        if m and r:
            out[m[4].strip()] = (int(m[1], 16), m[2], int(m[3], 16), r[1].strip())
    return out


def functions(text):
    """{name: [(address, instruction text)]} of a `objdump -d` listing; the first entry of each
    body is (start address, "") so that an empty body still has its address."""
    out, current = {}, None
    for line in text.splitlines():
        head = re.match(r"^([0-9a-f]{8}) <(.+)>:$", line)
        if head:
            current = out.setdefault(head[2], [(int(head[1], 16), "")])
            continue
        ins = re.match(r"^\s*([0-9a-f]+):\s+(?:[0-9a-f]{4} ?){1,2}\s+(.*)$", line)
        if ins and current is not None:
            current.append((int(ins[1], 16), ins[2].strip()))
    return out


def body(listing, name):
    return [(a, t) for a, t in listing.get(name, [])[1:]]


def calls(instructions):
    """(index, destination address, destination name) of each `bl`."""
    out = []
    for i, (_, text) in enumerate(instructions):
        m = re.match(r"bl\s+([0-9a-f]+)\s+<([^>+]+)>", text)
        if m:
            out.append((i, int(m[1], 16), m[2]))
    return out


def frame(instructions):
    """Bytes the prologue (first 8 instructions) takes: pushes, stmdb sp! and sub sp, #imm."""
    total = 0
    for _, text in instructions[:8]:
        total += stack_growth(text)
    return total


def stack_growth(text):
    regs = re.match(r"(?:push(?:\.w)?|stmdb(?:\.w)?\s+sp!,)\s*\{([^}]*)\}", text)
    if regs:
        return 4 * len(regs[1].split(","))
    sub = re.match(r"sub(?:\.w|w)?\s+sp,\s*(?:sp,\s*)?#(\d+)", text)
    if sub:
        return int(sub[1])
    if re.match(r"(?:sub|add)\S*\s+sp,\s*(?:sp,\s*)?r", text) or re.match(r"mov\S*\s+sp,", text):
        return -1  # a register amount: not bounded here
    return 0


def thunk_target(instructions):
    """The destination of a `movw ip / movt ip / bx ip` veneer, or None for anything else."""
    texts = [t for _, t in instructions]
    if len(texts) != 3 or texts[2] != "bx\tip" and not re.fullmatch(r"bx\s+ip", texts[2]):
        return None
    lo = re.match(r"movw\s+ip,\s*#(\d+)", texts[0])
    hi = re.match(r"movt\s+ip,\s*#(\d+)", texts[1])
    return int(hi[1]) << 16 | int(lo[1]) if lo and hi else None


SYSTICK_CVR = 0xE000_E018


def systick_reads(instructions):
    """Indices of loads from a register that holds SysTick's current value register."""
    low, holding, out = {}, set(), []
    for i, (_, text) in enumerate(instructions):
        if m := re.match(r"movw\s+(\w+),\s*#(\d+)", text):
            low[m[1]] = int(m[2])
            holding.discard(m[1])
        elif m := re.match(r"movt\s+(\w+),\s*#(\d+)", text):
            if (int(m[2]) << 16 | low.get(m[1], -1)) == SYSTICK_CVR:
                holding.add(m[1])
        elif m := re.match(r"ldr(?:\.w)?\s+(\w+),\s*\[(\w+)(?:,\s*#0)?\]$", text):
            if m[2] in holding:
                out.append(i)
            holding.discard(m[1])
        elif m := re.match(r"\w+(?:\.w)?\s+(\w+),", text):
            holding.discard(m[1])
    return out


def check_call_paths(sym, listing):
    """The wrapper and the calibration each call their shared-SRAM callee through one thunk,
    between two SysTick reads, and both thunks are the same veneer to the right destination."""
    failures, shapes = [], {}
    for caller, callee in (("scmi_preempt::wrapped57", "__rp1_p0_PROC_MISC"),
                           ("scmi_preempt::calibrate", "scmi_preempt::empty_sram")):
        if caller not in sym or callee not in sym:
            failures.append(f"call path {caller}: missing symbol {caller if caller not in sym else callee}")
            continue
        instructions = body(listing, sym[caller][3])
        target = sym[callee]
        thunk = THUNK + target[3]
        found = calls(instructions)
        if len(found) != 1 or found[0][2] != thunk:
            failures.append(f"call path {caller}: calls {[c[2] for c in found]}, want one bl to {thunk}")
            continue
        index, destination, _ = found[0]
        if thunk not in listing or destination != listing[thunk][0][0]:
            failures.append(f"call path {caller}: bl to {destination:#x}, {thunk} is not there")
            continue
        veneer = body(listing, thunk)
        goes_to = thunk_target(veneer)
        if goes_to is None:
            failures.append(f"call path {caller}: {thunk} is not a movw/movt/bx ip veneer: {[t for _, t in veneer]}")
            continue
        if goes_to != target[0] | 1:
            failures.append(f"call path {caller}: {thunk} goes to {goes_to:#x}, {callee} is at {target[0]:#x}")
        reads = systick_reads(instructions)
        if not (any(r < index for r in reads) and any(r > index for r in reads)):
            failures.append(f"call path {caller}: the bl is not between two SysTick reads (reads at {reads}, bl at {index})")
        shapes[caller] = [re.sub(r"#\d+.*", "#", t) for _, t in veneer]
    if len(shapes) == 2 and len(set(map(tuple, shapes.values()))) != 1:
        failures.append(f"call path: the two thunks differ: {shapes}")
    return failures


def check_stack(sym, listing, bounds, static):
    """The sampling chain only: main0's and batch's prologue frames, then the sampler (or the
    priority 7 handler that runs it) and the platform share with the lab wrappers in place."""
    failures = []
    h = bounds
    platform = (max(static["h57"], h["wrapped57"]) + static["hfault"]
                + max(static["h53"], h["counted53"]) + static["hhard"] + 4 * FRAME)
    batch = next((k for k in sym if k.startswith("scmi_preempt::batch")), None)
    thread = 0
    for name in ("scmi_preempt::main0", batch):
        if name is None or name not in sym:
            failures.append(f"stack: no {name or 'scmi_preempt::batch'}")
            continue
        instructions = body(listing, sym[name][3])
        if not instructions:
            failures.append(f"stack: no instructions for {name}")
            continue
        later = [t for _, t in instructions[8:] if stack_growth(t)]
        if later or any(stack_growth(t) < 0 for _, t in instructions[:8]):
            failures.append(f"stack: {name} moves sp outside a constant prologue: {later[:3]}")
        thread += frame(instructions)
    user = thread + max(h["sample"], FRAME + h["timer0"])
    line = (f"SCMI_PREEMPT_STACK scope=sampling-chain h57={static['h57']} wrapped57={h['wrapped57']} "
            f"h53={static['h53']} counted53={h['counted53']} s_plat_wrapped={platform} margin={static['margin']} "
            f"thread_frames={thread} sample={h['sample']} timer0={h['timer0']} need={user + platform} "
            f"stack0={static['stack0']}")
    if platform > static["margin"]:
        failures.append(f"stack: platform share with the wrappers {platform} > margin {static['margin']}")
    if user + platform > static["stack0"]:
        failures.append(f"stack: sampling chain {user + platform} > stack0 {static['stack0']}")
    return failures, line


def stack_paths(tool, elf, roots):
    try:
        out = subprocess.run([*tool, str(elf), *sum((["--root", r] for r in roots), [])],
                             stdout=subprocess.PIPE, text=True)
    except OSError as error:
        raise RuntimeError(f"stack-paths: {error}") from error
    bytes_ = {m[1]: int(m[2]) for m in re.finditer(r"^stack root=(\S+) vector=\S+ bytes=(\d+)$", out.stdout, re.M)}
    static = re.search(r"^stack_static=PASS (.*)$", out.stdout, re.M)
    if out.returncode or not static:
        raise RuntimeError(f"stack-paths: {out.stdout.strip().splitlines()[-1:]}")
    fields = dict(re.findall(r"(\w+)=(\d+)", static[1]))
    return bytes_, {k: int(v) for k, v in fields.items()}


ROOTS = {"wrapped57": "scmi_preempt::wrapped57", "counted53": "scmi_preempt::counted53",
         "sample": "scmi_preempt::sample", "timer0": "__rp1_p0_TIMER_0"}


def check(elf, tool):
    failures = []
    sym = symbols(elf)
    for name in ISRAM + COLD:
        want = ".isram" if name in ISRAM else ".text.cold"
        got = sym.get(name)
        if got is None or got[1] != want:
            failures.append(f"placement {name}: {got[1] if got else 'missing'}, want {want}")
    listing = functions(objdump(elf, "-d"))
    failures += check_call_paths(sym, listing)
    missing = [name for name in ROOTS.values() if name not in sym]
    if missing:
        return failures + [f"stack: missing roots {missing}"]
    try:
        found, static = stack_paths(tool, elf, [sym[name][3] for name in ROOTS.values()])
    except RuntimeError as e:
        return failures + [str(e)]
    bounds = {key: found[sym[name][3]] for key, name in ROOTS.items()}
    stack, line = check_stack(sym, listing, bounds, static)
    print(line)
    return failures + stack


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("elf", type=Path)
    parser.add_argument("--stack-paths", help="executable; default: cargo run in this repository")
    args = parser.parse_args()
    tool = [args.stack_paths] if args.stack_paths else [
        "cargo", "run", "--locked", "-q", "--manifest-path", str(REPO / "Cargo.toml"), "-p", "stack-paths", "--"]
    failures = check(args.elf, tool)
    for failure in failures:
        print(f"SCMI_PREEMPT_STATIC FAIL {failure}")
    print(f"SCMI_PREEMPT_STATIC {'FAIL' if failures else 'PASS'}")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
