"""All lab mmap calls cover at least the link page. Reject unverified lengths."""
import ast
from pathlib import Path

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
