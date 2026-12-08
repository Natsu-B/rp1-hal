#!/usr/bin/env python3
"""Static checks of the scmi-preempt image that its timing rows depend on.

    static_check.py ELF [--stack-paths EXE]

- Placement: the sampler, the IRQ57 wrapper, the IRQ53 counter, the calibration and the priority 7
  handler in `.isram`; the product's IRQ57 and IRQ53 handlers and the calibration callee in
  `.text.cold` (shared SRAM).
- Call path: the wrapper reaches the product's IRQ57 handler and the calibration reaches its empty
  callee each through one `bl` to a linker long-branch thunk of the same instructions, so the
  calibrated stamp pair covers the same call and return path as the wrapped span.
- Stack: `stack-paths` bounds of the wrapper, the IRQ53 counter, the sampler and TIMER_0, and the
  frames of `main0` and `batch` (from their prologues), against the image's margin and proc0
  stack: the platform share with the wrappers in place of the product vectors must fit the
  margin, and the deepest chain of a batch must fit the stack.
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
    """{name: [(address, instruction text)]} of a `objdump -d` listing."""
    out, current = {}, None
    for line in text.splitlines():
        head = re.match(r"^([0-9a-f]{8}) <(.+)>:$", line)
        if head:
            current = out.setdefault(head[2], [])
            continue
        ins = re.match(r"^\s*([0-9a-f]+):\s+(?:[0-9a-f]{4} ?){1,2}\s+(.*)$", line)
        if ins and current is not None:
            current.append((int(ins[1], 16), ins[2].strip()))
    return out


def calls(body):
    return [re.search(r"<([^>+]+)>", text)[1] for _, text in body if re.match(r"bl\s", text)]


def frame(body):
    """Bytes the prologue of a function takes: pushes, stmdb sp! and sub sp, #imm."""
    total = 0
    for _, text in body[:8]:
        regs = re.match(r"(?:push(?:\.w)?|stmdb(?:\.w)?\s+sp!,)\s*\{([^}]*)\}", text)
        if regs:
            total += 4 * len(regs[1].split(","))
        sub = re.match(r"sub(?:\.w|w)?\s+sp,\s*(?:sp,\s*)?#(\d+)", text)
        if sub:
            total += int(sub[1])
    return total


def stack_paths(tool, elf, roots):
    out = subprocess.run([*tool, str(elf), *sum((["--root", r] for r in roots), [])],
                         stdout=subprocess.PIPE, text=True)
    bytes_ = {m[1]: int(m[2]) for m in re.finditer(r"^stack root=(\S+) vector=\S+ bytes=(\d+)$", out.stdout, re.M)}
    static = re.search(r"^stack_static=PASS (.*)$", out.stdout, re.M)
    if out.returncode or not static:
        raise RuntimeError(f"stack-paths: {out.stdout.strip().splitlines()[-1:]}")
    fields = dict(re.findall(r"(\w+)=(\d+)", static[1]))
    return bytes_, {k: int(v) for k, v in fields.items()}


def check(elf, tool):
    failures = []
    sym = symbols(elf)
    for name in ISRAM + COLD:
        want = ".isram" if name in ISRAM else ".text.cold"
        got = sym.get(name)
        if got is None or got[1] != want:
            failures.append(f"placement {name}: {got[1] if got else 'missing'}, want {want}")
    listing = functions(objdump(elf, "-d"))
    thunks = {}
    for caller, callee in (("scmi_preempt::wrapped57", "__rp1_p0_PROC_MISC"),
                           ("scmi_preempt::calibrate", "scmi_preempt::empty_sram")):
        mangled = sym.get(caller, (0, "", 0, caller))[3]
        targets = calls(listing.get(mangled, []))
        long = [t for t in targets if t.startswith(THUNK)]
        target = sym.get(callee, (0, "", 0, callee))[3]
        if long != [THUNK + target] or len(targets) != 1:
            failures.append(f"call path {caller}: calls {targets}, want one bl to {THUNK}{target}")
        else:
            thunks[caller] = [re.sub(r"#\d+.*", "#", t) for _, t in listing.get(long[0], [])]
    if len(thunks) == 2 and len(set(map(tuple, thunks.values()))) != 1:
        failures.append(f"call path: the two thunks differ: {thunks}")
    roots = {name: sym[name][3] for name in ("scmi_preempt::wrapped57", "scmi_preempt::counted53",
                                             "scmi_preempt::sample", "__rp1_p0_TIMER_0") if name in sym}
    try:
        bounds, static = stack_paths(tool, elf, roots.values())
    except RuntimeError as e:
        failures.append(str(e))
        return failures
    h = {name: bounds[mangled] for name, mangled in roots.items()}
    platform = (max(static["h57"], h["scmi_preempt::wrapped57"]) + static["hfault"]
                + max(static["h53"], h["scmi_preempt::counted53"]) + static["hhard"] + 4 * FRAME)
    batch = next((k for k in sym if k.startswith("scmi_preempt::batch")), None)
    thread = (frame(listing.get(sym["scmi_preempt::main0"][3], [])) + frame(listing.get(sym[batch][3], []))
              if batch and "scmi_preempt::main0" in sym else None)
    if thread is None:
        failures.append("stack: no main0 or batch")
        return failures
    user = thread + max(h["scmi_preempt::sample"], FRAME + h["__rp1_p0_TIMER_0"])
    print(f"SCMI_PREEMPT_STACK h57={static['h57']} wrapped57={h['scmi_preempt::wrapped57']} "
          f"h53={static['h53']} counted53={h['scmi_preempt::counted53']} s_plat_wrapped={platform} "
          f"margin={static['margin']} thread_frames={thread} sample={h['scmi_preempt::sample']} "
          f"timer0={h['__rp1_p0_TIMER_0']} need={user + platform} stack0={static['stack0']}")
    if platform > static["margin"]:
        failures.append(f"stack: platform share with the wrappers {platform} > margin {static['margin']}")
    if user + platform > static["stack0"]:
        failures.append(f"stack: batch chain {user + platform} > stack0 {static['stack0']}")
    return failures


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
