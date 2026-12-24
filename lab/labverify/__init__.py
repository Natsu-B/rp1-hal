"""Helpers shared by the lab verifiers and their host tests.

It serves the host tests and the verifiers that procedures only run in place in the tree:
`pio-sm-parity/verify.py`, `servo-skeleton/verify.py`, `link-wake/verify.py` and
`ping-firmware/ping-custom-link/verify.py` (which add `lab/` to `sys.path` first) and
`verify-spi-attribution.py`.
A verifier that a hardware procedure copies on its own into a campaign directory deliberately does
not import it, because the package is not copied with it; those keep their own helpers, and
`lab/test_copied_verifiers.py` loads each of them from a directory that holds only the copy.
"""

import contextlib
import json
import importlib.util
from pathlib import Path
import re
import sys

U32 = 1 << 32

# ANSI control sequences: OSC (terminated by BEL or ST), CSI, and other escapes; the same
# expression as the s1a-premises, V7, scmi-relay and pm-instrument verifiers.
ANSI = re.compile(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-?]*[ -/]*[@-~]|\x1b[ -/]*[0-~]")
# A Linux printk header, which can split a UART line in the middle of a field.
PRINTK = re.compile(r"\[ *\d+\.\d+\][ \t]")


def require(condition, message, error=ValueError):
    """Raise `error(message)` when `condition` is false."""
    if not condition:
        raise error(message)


def elapsed32(start, stop):
    """Microseconds (or ticks) from `start` to `stop` on a free-running 32-bit counter."""
    return (stop - start) % U32


def clean(data):
    """Bytes of a raw UART capture as text: ANSI sequences, CR and NUL removed."""
    return ANSI.sub(b"", data).replace(b"\r", b"").replace(b"\0", b"").decode(errors="replace")


def strip_printk(text):
    """`text` without CR and without Linux printk output: a line from a printk header on keeps
    only the part before the header, so a marker that printk interrupted keeps its first half."""
    parts = []
    for line in text.replace("\r", "").splitlines(keepends=True):
        stamp = PRINTK.search(line)
        if stamp is None:
            parts.append(line)
        elif line[:stamp.start()].strip():
            parts.append(line[:stamp.start()])
    return "".join(parts)


def fields(text):
    """The `key=value` pairs of a marker line, as strings; a later key replaces an earlier one."""
    return dict(re.findall(r"(\w+)=(\S+)", text))


def load(path, name=None):
    """Import the script at `path` (which may have a hyphen in its name) as a module.

    While it executes, its own directory comes first on `sys.path`, so a verifier that imports a
    sibling (`from verify import ...`) finds it; `sys.path` is restored afterwards.
    """
    path = Path(path).resolve()
    name = name or path.stem.replace("-", "_")
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    sys.path.insert(0, str(path.parent))
    try:
        spec.loader.exec_module(module)
    finally:
        with contextlib.suppress(ValueError):
            sys.path.remove(str(path.parent))
    return module


# The loader's line naming the bundle it checked; the ID is `rp1.bundle=` of the boot set's
# cmdline.txt.
BUNDLE = re.compile(r"\[rp1boot\s+\d+\] bundle ok: rp1\.bundle=([0-9a-f]{16})\b")


def jsonl(path):
    return [json.loads(line) for line in path.read_text().splitlines() if line.strip()]


def force_boot_end_ns(log):
    """Monotonic ns at which the one force-boot of the runner's capture in `log/continuous`
    returned (`events.jsonl`)."""
    ends = [e for e in jsonl(log / "continuous/events.jsonl")
            if e.get("command") == "force-boot" and e["kind"] == "esp_command_end"]
    require(len(ends) == 1, f"events.jsonl: expected one force-boot, found {len(ends)}")
    return round(ends[0]["mono"] * 1e9)


def timed_lines(log, name, port):
    """[(receive ns, line)] of `log/continuous/<name>.raw`, cleaned, each line timed by the chunk
    that holds its newline (`timestamps.jsonl` entries of `port`). An unterminated last line is
    left out."""
    raw = (log / f"continuous/{name}.raw").read_bytes()
    chunks = [c for c in jsonl(log / "continuous/timestamps.jsonl") if c["port"] == port]
    out, start, offset = [], 0, 0
    for chunk in chunks:
        require(chunk["offset"] == offset, f"{name}.raw: no receive time for byte {offset}")
        offset += chunk["bytes"]
        while (newline := raw.find(b"\n", start, offset)) >= 0:
            out.append((chunk["monotonic_ns"], clean(raw[start:newline])))
            start = newline + 1
    require(offset == len(raw), f"{name}.raw: no receive time for byte {offset}")
    return out


def check_bundle(log, expected, again=False):
    """The UART10 capture after the force-boot names exactly one checked bundle, `expected`. With
    `again` the trial starts the board again: only the first bundle, of the row's boot, counts."""
    require(re.fullmatch(r"[0-9a-f]{16}", expected or ""), f"expected bundle ID {expected!r} is not 16 hex digits")
    end = force_boot_end_ns(log)
    found = [m[1] for at, line in timed_lines(log, "uart10", 1) if at > end
             for m in [BUNDLE.search(line)] if m]
    named = (found[:1] if again else found) == [expected]
    require(named, f"uart10: booted bundle {found or 'none'}, expected {expected}")
