"""Lab link-page addresses are listed and all lab mmap calls cover at least the link page."""
import ast
import re
import subprocess
from pathlib import Path

# Literal link-page addresses. Linux writes only LAB words, declared regions and the fixture
# buffers named by a descriptor, so a new address needs a reason here. Named constants
# (`rp1_proto::lab::slot`, `rp1_proto::link`) need none.
ADDRESS = re.compile(
    r"0x(?:2000_?|1f_?0040_?)[c-f][0-9a-f]{3}\b|LINK_START(?:\s+as\s+\w+)?\s*\+\s*0x[0-9a-f_]+", re.I
)
ALLOWED = {
    # Result words that RP1 writes and Linux only reads.
    "lab/edge-observer/src/main.rs": {"0x2000_c400"},
    "lab/gpio-link-scan/src/main.rs": {"0x2000_c400"},
    "lab/spi-tail/src/capture.rs": {"LINK_START + 0x1900"},
    # The page base of tools that check the ABI and epoch before each store or only read.
    "lab/irq-priority/clock-load.py": {"0x1F0040C000"},
    "lab/pio-deadman/command.py": {"0x1F_0040_C000"},
    "lab/s1a-premises/command.py": {"0x1F_0040_C000"},
    "lab/spi-tail/harness/dump.py": {"0x1F0040C000"},
    # The loader, before RP1 starts.
    "lab/loader-handoff.patch": {"0x2000_c000", "0x2000_c004", "0x2000_c008", "0x2000_c00c"},
    # SCMI shared memory in an instruction-count model.
    "lab/scmi-latency/count.py": {"0x2000d7c0"},
    # Image checks.
    "lab/safe-outputs/static_check.py": {"0x2000_C000"},
    "lab/scmi-relay-probe/static_check.py": {"0x2000_C000", "0x2000_FEC8"},
}
found = {}
for name in subprocess.run(
    ["git", "ls-files", "lab"], check=True, capture_output=True, text=True
).stdout.splitlines():
    path = Path(name)
    if path.suffix not in {".rs", ".py", ".sh", ".c", ".patch"}:
        continue
    if path.name.startswith("test_") or "tests" in path.parts:
        continue
    if addresses := set(ADDRESS.findall(path.read_text())):
        found[name] = addresses
for name in sorted(found.keys() | ALLOWED.keys()):
    if (got := found.get(name, set())) != (want := ALLOWED.get(name, set())):
        raise SystemExit(f"{name}: link-page addresses {sorted(got)}, allowed {sorted(want)}")

mmap_calls = 0
for path in Path("lab").rglob("*.py"):
    tree = ast.parse(path.read_text(), filename=str(path))
    constants = {}
    for node in tree.body:
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name):
                    constants[target.id] = node.value
                elif isinstance(target, ast.Tuple) and isinstance(node.value, ast.Tuple):
                    for key, value in zip(target.elts, node.value.elts):
                        if isinstance(key, ast.Name):
                            constants[key.id] = value
    for call in ast.walk(tree):
        if not isinstance(call, ast.Call):
            continue
        name = getattr(call.func, "attr", getattr(call.func, "id", None))
        if name == "mmap":
            mmap_calls += 1
            size = call.args[1]
            if isinstance(size, ast.Name):
                size = constants.get(size.id)
            if not isinstance(size, ast.Constant) or size.value < 0x3F00:
                raise SystemExit(f"{path}:{call.lineno}: check link mapping length")
        if name == "add_argument":
            for arg in call.args:
                if isinstance(arg, ast.Constant) and isinstance(arg.value, str) and arg.value.lstrip("-").replace("-", "_") in {
                    "link", "link_pa", "link_phys", "address", "link_address"
                }:
                    raise SystemExit(f"{path}:{call.lineno}: use a slot name")
if mmap_calls == 0:
    raise SystemExit("no lab mmap call seen: the check no longer covers anything")
