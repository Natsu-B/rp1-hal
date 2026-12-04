#!/usr/bin/env python3
"""Static check of the scmi-relay-probe image: no store of the probe's own code reaches an
address outside the write set.

usage: static_check.py ELF [--objdump TOOL] [--nm TOOL]

Disassembles the image (arm-none-eabi-objdump) and resolves stores within the bounds of each
ELF function symbol. A missing function size fails the check. The forward data flow tracks
constants (movw / movt, literal loads, adr, add / sub), the stack pointer and frame slots,
and the pointer arguments that all direct callers pass. Each store is then judged by the
function that holds it:

- `w::*` (the write set, README.md): exactly one store each, to its own row's address.
- probe functions (every other function of this crate): only the stack, the crate's own
  statics (`.shared` / `.bss` / `.data`) and the lab COMMAND word (row WS). A store whose
  address the flow cannot resolve fails the check, as does LDREX / STREX.
- product wrappers (`platform_init`, `launch_proc1`, the generated `rp1::` module) and all
  other functions: product code. Their register stores are listed, not judged, except that
  none may store to a shared write-set address (the IO_BANK aliases and proc1's vector
  entries). NVIC rows are core-private: proc0's platform writes its own NVIC at the same
  addresses.

Prints one line per finding and `STATIC_CHECK ... result=PASS` or `result=FAIL`.
"""

import argparse
import re
import struct
import subprocess
import sys
from collections import defaultdict

CRATE = "scmi_relay_probe::"
COMMAND = 0x2000_C028
# Row -> (function, addresses). "vector17" / "vector73" are proc1's entries (from __vectors1).
WRITE_SET = {
    "WA-set": ("w::wa_set", [0x400D_6114]),
    "WA-clr": ("w::wa_clr", [0x400D_7114]),
    "WB-set": ("w::wb_set", [0x400D_2114]),
    "WB-clr": ("w::wb_clr", [0x400D_3114]),
    "WN-icpr0(1)": ("w::wn_icpr0_line1", [0xE000_E280]),
    "WN-icpr0(0)": ("w::wn_icpr0_line0", [0xE000_E280]),
    "WN-ipr1": ("w::wn_ipr1", [0xE000_E401]),
    "WN-iser0": ("w::wn_iser0", [0xE000_E100]),
    "WN-icer0": ("w::wn_icer0", [0xE000_E180]),
    "WV-1": ("w::wv_1", ["vector17"]),
    "WC-icpr1": ("w::wc_icpr1", [0xE000_E284]),
    "WC-ipr57": ("w::wc_ipr57", [0xE000_E439]),
    "WC-iser1": ("w::wc_iser1", [0xE000_E104]),
    "WC-ispr1": ("w::wc_ispr1", [0xE000_E204]),
    "WC-icer1": ("w::wc_icer1", [0xE000_E184]),
    "WV-57": ("w::wv_57", ["vector73"]),
}
PRODUCT_WRAPPERS = ("platform_init", "launch_proc1", "rp1::")
ENTRIES = ("__rp1_proc0_main", "__rp1_proc1_main")
SPECIAL = [
    (0x2000_0000, 0x2000_0340, "vector tables"),
    (0x2000_C000, 0x2001_0000, "link page / fixed scratch"),
    (0x4000_0000, 0x6000_0000, "peripheral"),
    (0xE000_0000, 0x1_0000_0000, "system / core-private"),
]

COND = "eq|ne|cs|cc|hs|lo|mi|pl|vs|vc|hi|ls|ge|lt|gt|le"
REG = re.compile(r"^(r\d+|sp|lr|pc|ip|fp|sl|sb)$")
ALIAS = {"ip": "r12", "fp": "r11", "sl": "r10", "sb": "r9"}
NO_DEST = re.compile(
    rf"^(cmp|cmn|tst|teq|b|b({COND})|bx|cbz|cbnz|dmb|dsb|isb|nop|wfe|wfi|sev|cpsid|cpsie|msr|bkpt|svc|udf|it[te]*|tb[bh])$"
)

UNKNOWN = ("?",)
ANY_STACK = ("sp", None)


def reg(name):
    name = name.strip().rstrip("!")
    return ALIAS.get(name, name)


def imm(text):
    return int(text.strip().lstrip("#"), 0)


def const(v):
    return ("c", v & 0xFFFF_FFFF)


def consts(v):
    """The constants a value may be: one (`c`), a few (`cs`, after a join), or None."""
    if v[0] == "c":
        return {v[1]}
    if v[0] == "cs":
        return set(v[1])
    return None


def from_consts(values):
    values = {x & 0xFFFF_FFFF for x in values}
    if len(values) == 1:
        return ("c", values.pop())
    return ("cs", frozenset(values)) if len(values) <= 8 else UNKNOWN


def add(v, n):
    if v[0] in ("c", "cs"):
        return from_consts(x + n for x in consts(v))
    if v[0] == "sp":
        return ("sp", None if v[1] is None else v[1] + n)
    return UNKNOWN


def is_stack(v):
    return v[0] == "sp"


class Elf:
    """Enough of ELF32 to read bytes of loaded sections."""

    def __init__(self, path):
        self.data = open(path, "rb").read()
        d = self.data
        (shoff,) = struct.unpack_from("<I", d, 0x20)
        shentsize, shnum = struct.unpack_from("<HH", d, 0x2E)
        self.sections = []
        for i in range(shnum):
            _, kind, _, addr, offset, size = struct.unpack_from("<IIIIII", d, shoff + i * shentsize)
            if kind == 1 and addr:
                self.sections.append((addr, offset, size))

    def read(self, address, fmt):
        n = struct.calcsize(fmt)
        for addr, offset, size in self.sections:
            if addr <= address and address + n <= addr + size:
                return struct.unpack_from(fmt, self.data, offset + address - addr)[0]
        return None


class NoElf:
    """No image bytes (tests with a recorded disassembly): literal pools stay unknown."""

    def read(self, address, fmt):
        return None


def functions(disassembly, sizes):
    """Return bounded disassembly by function (including data lines) and any size failures."""
    result, failures, current = {}, [], None
    for line in disassembly.splitlines():
        head = re.match(r"^([0-9a-f]{8}) <(.+)>:$", line)
        if head:
            start, name = int(head[1], 16), head[2]
            size = sizes.get((start, name), 0)
            current = None
            if size:
                current = result.setdefault(name, [])
                end = start + size
            else:
                failures.append(f"MISSING_FUNCTION_SIZE {start:08x} {name}")
            continue
        insn = re.match(r"^\s*([0-9a-f]+):\s+(\S+)\s*(.*)$", line)
        if insn and current is not None:
            address = int(insn[1], 16)
            if start <= address < end:
                operands, _, comment = insn[3].partition("@")
                current.append((address, insn[2], operands.strip(), comment.strip()))
    return result, failures


def split_operands(text):
    parts, depth, word = [], 0, ""
    for ch in text:
        if ch in "[{":
            depth += 1
        if ch in "]}":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append(word.strip())
            word = ""
        else:
            word += ch
    if word.strip():
        parts.append(word.strip())
    return parts


def mnemonic(m):
    return m.split(".")[0]


def reglist(text):
    out = []
    body = re.search(r"\{(.*)\}", text)
    for r in body[1].split(",") if body else []:
        r = reg(r)
        if "-" in r:
            lo, hi = (int(x.strip()[1:]) for x in r.split("-"))
            out += [f"r{n}" for n in range(lo, hi + 1)]
        else:
            out.append(r)
    return out


def meet(a, b):
    if a is None:
        return b
    out = {}
    for k in set(a) | set(b):
        if k == "mem":
            ma, mb = a.get("mem", {}), b.get("mem", {})
            out["mem"] = {o: v for o, v in ma.items() if mb.get(o) == v}
        elif k == "__it":
            out[k] = a.get(k, 0) if a.get(k, 0) == b.get(k, 0) else 0
        else:
            va, vb = a.get(k, UNKNOWN), b.get(k, UNKNOWN)
            if va == vb:
                out[k] = va
            elif is_stack(va) and is_stack(vb):
                out[k] = ANY_STACK
            elif consts(va) is not None and consts(vb) is not None:
                out[k] = from_consts(consts(va) | consts(vb))
            else:
                out[k] = UNKNOWN
    return out


class Function:
    elf = None

    def __init__(self, name, insns):
        self.name = name
        self.insns = [i for i in insns if not i[1].startswith(".")]
        sizes = {".byte": 1, ".short": 2, ".word": 4}
        data = {a: sizes.get(m, 4) for a, m, _, _ in insns if m.startswith(".")}
        self.index = {a: i for i, (a, *_) in enumerate(self.insns)}
        self.succ = defaultdict(list)
        for i, (a, m, ops, _) in enumerate(self.insns):
            mb = mnemonic(m)
            targets = []
            if re.match(rf"^(b|b({COND})|cbz|cbnz)$", mb):
                t = re.search(r"\b([0-9a-f]{8})\b", ops)
                if t:
                    targets.append(int(t[1], 16))
            if mb in ("tbb", "tbh"):
                # The table follows the instruction; objdump prints it as data.
                width, table = (1 if mb == "tbb" else 2), a + 4
                end = table
                while end in data:
                    end += data[end]
                for k in range((end - table) // width):
                    entry = self.elf.read(table + k * width, "<B" if width == 1 else "<H")
                    if entry is not None:
                        targets.append(table + 2 * entry)
            for t in targets:
                if t in self.index:
                    self.succ[i].append(self.index[t])
            stop = mb in ("b", "tbb", "tbh", "udf") or (mb == "bx" and "lr" in ops) or (
                (mb == "pop" or mb.startswith("ldm")) and "pc" in ops
            )
            if not stop and i + 1 < len(self.insns):
                self.succ[i].append(i + 1)

    def run(self, entry_args):
        """Data flow from the entry to a fixed point, then one pass that records the stores and
        call arguments. Code the flow does not reach is analysed with nothing known."""
        start = {"sp": ("sp", 0), "mem": {}}
        start.update(entry_args)
        state_in = {0: start}
        pending = [0]
        self.unreached = 0
        while True:
            while pending:
                i = pending.pop()
                st = {k: (dict(v) if k == "mem" else v) for k, v in state_in[i].items()}
                out = self.step(i, st, {}, defaultdict(list))
                for j in self.succ[i]:
                    merged = meet(state_in.get(j), out)
                    if merged != state_in.get(j):
                        state_in[j] = merged
                        pending.append(j)
            missing = [i for i in range(len(self.insns)) if i not in state_in]
            if not missing:
                break
            self.unreached += 1
            state_in[missing[0]] = {"sp": ANY_STACK, "mem": {}}
            pending.append(missing[0])
        stores, call_args = {}, defaultdict(list)
        for i in range(len(self.insns)):
            st = {k: (dict(v) if k == "mem" else v) for k, v in state_in[i].items()}
            self.step(i, st, stores, call_args)
        return stores, call_args

    def step(self, i, st, stores, call_args):
        a, m, ops, _ = self.insns[i]
        mb = mnemonic(m)
        cond = st.get("__it", 0)
        conditional = isinstance(cond, int) and cond > 0
        if conditional:
            st["__it"] = cond - 1
        parts = split_operands(ops)
        mem = st.setdefault("mem", {})
        new = {}

        def get(r):
            return st.get(reg(r), UNKNOWN)

        def load_slot(base, offset):
            v = get(base)
            if v[0] == "sp" and v[1] is not None:
                return mem.get(v[1] + offset, UNKNOWN)
            return UNKNOWN

        def store_slot(base, offset, value):
            v = get(base)
            if v[0] == "sp" and v[1] is not None:
                if conditional and mem.get(v[1] + offset) != value:
                    mem.pop(v[1] + offset, None)
                else:
                    mem[v[1] + offset] = value
            elif consts(v) is None:
                # A store through an unknown or frame-less pointer may hit any slot.
                mem.clear()

        mo = re.search(r"\[([^\]]*)\](!?)(?:,\s*#(-?\w+))?", ops)
        inner = split_operands(mo[1]) if mo else []
        base = reg(inner[0]) if inner else None
        offset, indexed = 0, False
        if len(inner) > 1:
            if inner[1].startswith("#"):
                offset = imm(inner[1])
            else:
                indexed = True
        post = mo[3] if mo else None
        writeback = bool(mo and mo[2])

        if re.match(r"^it[te]*$", mb):
            st["__it"] = len(mb) - 1
        elif mb == "movw":
            new[reg(parts[0])] = const(imm(parts[1]))
        elif mb == "movt":
            v = get(parts[0])
            low = consts(v)
            new[reg(parts[0])] = (
                from_consts((x & 0xFFFF) | (imm(parts[1]) << 16) for x in low) if low is not None else UNKNOWN
            )
        elif mb in ("mov", "movs") and len(parts) == 2:
            if parts[1].startswith("#"):
                new[reg(parts[0])] = const(imm(parts[1]))
            elif REG.match(parts[1]):
                new[reg(parts[0])] = get(parts[1])
            else:
                new[reg(parts[0])] = UNKNOWN
        elif mb in ("mvn", "mvns") and len(parts) == 2 and parts[1].startswith("#"):
            new[reg(parts[0])] = const(~imm(parts[1]))
        elif mb in ("add", "adds", "addw", "sub", "subs", "subw") and REG.match(parts[0]):
            sign = -1 if mb.startswith("sub") else 1
            dest = reg(parts[0])
            src, other = (dest, parts[1]) if len(parts) == 2 else (reg(parts[1]), parts[2])
            v = st.get(src, UNKNOWN)
            if other.startswith("#"):
                new[dest] = add(v, sign * imm(other))
            elif REG.match(other):
                w = get(other)
                if v[0] == w[0] == "c":
                    new[dest] = const(v[1] + sign * w[1])
                elif sign > 0 and (is_stack(v) or is_stack(w)):
                    new[dest] = ANY_STACK
                else:
                    new[dest] = UNKNOWN
            else:
                new[dest] = UNKNOWN
            if dest == "sp" and not is_stack(new[dest]):
                new[dest] = ANY_STACK
        elif mb == "adr":
            t = re.search(r"#(-?\d+|-?0x[0-9a-f]+)", parts[1])
            new[reg(parts[0])] = const(((a + 4) & ~3) + int(t[1], 0)) if t else UNKNOWN
        elif mb.startswith("ldr") and base == "pc" and not indexed:
            value = self.elf.read(((a + 4) & ~3) + offset, "<I") if mb == "ldr" else None
            new[reg(parts[0])] = const(value) if value is not None else UNKNOWN
            if mb.startswith("ldrd"):
                new[reg(parts[1])] = UNKNOWN
        elif mb.startswith("ldr") and base:
            plain = mb == "ldr" and not post and not indexed
            new[reg(parts[0])] = load_slot(base, offset) if plain else UNKNOWN
            if mb.startswith("ldrd"):
                plain = not post and not indexed
                new[reg(parts[1])] = load_slot(base, offset + 4) if plain else UNKNOWN
        elif mb == "pop" or mb.startswith("ldm"):
            regs = reglist(ops)
            for r in regs:
                new[r] = UNKNOWN
            if mb == "pop" or (parts and reg(parts[0]) == "sp" and parts[0].endswith("!")):
                sp = st.get("sp", ANY_STACK)
                new["sp"] = add(sp, 4 * len(regs)) if is_stack(sp) else ANY_STACK
        elif mb in ("bl", "blx"):
            callee = re.search(r"<(.+)>$", ops)
            if mb == "bl" and callee and "+0x" not in callee[1]:
                # A pointer into this frame is some stack location in the callee's.
                passed = {r: st.get(r, UNKNOWN) for r in ("r0", "r1", "r2", "r3")}
                call_args[callee[1]].append({r: ANY_STACK if is_stack(v) else v for r, v in passed.items()})
            for r in ("r0", "r1", "r2", "r3", "r12", "lr"):
                new[r] = UNKNOWN
        elif mb.startswith("str") or mb.startswith("stm") or mb == "push":
            pass
        elif parts and REG.match(parts[0].rstrip("!")) and not NO_DEST.match(mb):
            new[reg(parts[0])] = UNKNOWN

        # Stores, with the address computed before any write-back.
        if mb == "push" or (mb == "stmdb" and parts and reg(parts[0]) == "sp"):
            regs = reglist(ops)
            sp = st.get("sp", ANY_STACK)
            if sp[0] == "sp" and sp[1] is not None:
                for k, r in enumerate(regs):
                    mem[sp[1] - 4 * len(regs) + 4 * k] = st.get(r, UNKNOWN)
            new["sp"] = add(sp, -4 * len(regs)) if is_stack(sp) else ANY_STACK
            stores[a] = (m, ops, ANY_STACK, 0, "")
        elif mb.startswith("stm"):
            b = reg(parts[0])
            value = get(b)
            store_slot(b, 0, UNKNOWN)
            mem.clear() if is_stack(value) else None
            stores[a] = (m, ops, merge_store(stores.get(a), value), 0, "")
            if parts[0].endswith("!"):
                new[b] = add(value, 4 * len(reglist(ops)))
        elif mb.startswith("str") and base:
            value = get(base)
            note = "indexed" if indexed else ("exclusive" if mb.startswith("strex") else "")
            stores[a] = (m, ops, merge_store(stores.get(a), value), 0 if post else offset, note)
            if indexed:
                if consts(value) is None:
                    mem.clear()
            else:
                store_slot(base, 0 if post else offset, get(parts[0]))
                if mb.startswith("strd"):
                    store_slot(base, (0 if post else offset) + 4, get(parts[1]))
        if base and (writeback or post) and base != "pc":
            new[base] = add(get(base), imm(post) if post else offset)

        for k, v in new.items():
            st[k] = UNKNOWN if conditional and st.get(k, UNKNOWN) != v else v
        return st


def merge_store(previous, value):
    if previous is None or previous[2] == value:
        return value
    if is_stack(previous[2]) and is_stack(value):
        return ANY_STACK
    a, b = consts(previous[2]), consts(value)
    return from_consts(a | b) if a is not None and b is not None else UNKNOWN


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("elf")
    parser.add_argument("--objdump", default="arm-none-eabi-objdump")
    parser.add_argument("--nm", default="arm-none-eabi-nm")
    parser.add_argument("--disassembly", help="recorded `objdump -d -C --no-show-raw-insn` output (tests)")
    parser.add_argument("--symbols", help="recorded `nm -C -S` output (tests)")
    args = parser.parse_args()
    Function.elf = Elf(args.elf) if args.elf != "-" else NoElf()
    if args.disassembly:
        dis, nm = open(args.disassembly).read(), open(args.symbols).read()
    else:
        dis = subprocess.run(
            [args.objdump, "-d", "-C", "--no-show-raw-insn", args.elf], check=True, capture_output=True, text=True
        ).stdout
        nm = subprocess.run([args.nm, "-C", "-S", args.elf], check=True, capture_output=True, text=True).stdout
    symbols, sizes, statics = {}, {}, []
    for line in nm.splitlines():
        f = line.split(None, 3)
        if len(f) == 3 and re.fullmatch(r"[0-9a-f]{8}", f[0]):
            symbols[f[2]] = int(f[0], 16)
        elif len(f) == 4 and re.fullmatch(r"[0-9a-f]{8}", f[1]):
            addr, size, kind, name = int(f[0], 16), int(f[1], 16), f[2], f[3]
            symbols[name] = addr
            sizes[addr, name] = size
            if kind in "dDbB" and name.startswith(CRATE) and not name.startswith(CRATE + "rp1::"):
                statics.append((addr, addr + size, name[len(CRATE):]))
    vectors1 = symbols["__vectors1"]
    rows = {}
    for row, (func, addresses) in WRITE_SET.items():
        rows[row] = (
            func,
            [vectors1 + 4 * 17 if a == "vector17" else vectors1 + 4 * 73 if a == "vector73" else a for a in addresses],
        )
    write_set = defaultdict(set)
    for func, addresses in rows.values():
        for a in addresses:
            write_set[a].add(func)
    shared_rows = {a for a in write_set if a < 0xE000_0000}

    def special(address):
        return next((name for lo, hi, name in SPECIAL if lo <= address < hi), None)

    def static(address):
        return next((name for lo, hi, name in statics if lo <= address < hi), None)

    disassembled, failures = functions(dis, sizes)
    funcs = {name: Function(name, insns) for name, insns in disassembled.items() if insns}

    def own(name):
        return name.lstrip("<").startswith(CRATE) or name in ENTRIES

    def short(name):
        bare = name.lstrip("<")
        return bare[len(CRATE):] if bare.startswith(CRATE) else name

    def kind(name):
        s = short(name)
        if not own(name):
            return "product"
        if s.startswith("w::"):
            return "write-set"
        if any(s.startswith(p) for p in PRODUCT_WRAPPERS):
            return "product-wrapper"
        return "probe"

    # Pointer arguments of probe functions: what all direct callers pass. Iterate until stable.
    args_of = {name: {} for name in funcs}
    results = {}
    for _ in range(10):
        calls = defaultdict(list)
        for name, f in funcs.items():
            stores, call_args = f.run(args_of[name])
            results[name] = stores
            for callee, sets in call_args.items():
                calls[callee] += sets
        changed = False
        for name in funcs:
            sets = calls.get(name)
            new = {}
            if sets and kind(name) in ("probe", "write-set"):
                for r in ("r0", "r1", "r2", "r3"):
                    values = {s[r] for s in sets}
                    if len(values) == 1:
                        new[r] = values.pop()
                    elif all(is_stack(v) for v in values):
                        new[r] = ANY_STACK
            if new != args_of[name]:
                args_of[name] = new
                changed = True
        if not changed:
            break

    lines, found = [], set()
    stores_of = {}

    def judge(k, s, f, target, note, where):
        desc = f"{target:#010x}" + ("+index" if note == "indexed" else "")
        if k == "write-set":
            stores_of[s] = stores_of.get(s, 0) + 1
            if s in write_set.get(target, ()) and note == "":
                names = [r for r, (fn, addrs) in rows.items() if fn == s and target in addrs]
                found.update(names)
                lines.append(f"WRITE_SET {','.join(names)} {desc} {where}")
            else:
                failures.append(f"WRITE_SET_FUNCTION_OTHER_STORE {desc} {where}")
            return
        if k == "probe":
            st = static(target)
            if st and note == "":
                lines.append(f"PROBE_STATIC {st} {desc} {where}")
            elif st and note == "indexed" and static(target) == st:
                # An index from the start of the crate's own static (bounds-checked source).
                lines.append(f"PROBE_STATIC {st}[index] {desc} {where}")
            elif target == COMMAND and note == "":
                lines.append(f"WS COMMAND {desc} {where}")
            else:
                failures.append(f"PROBE_STORE_OUTSIDE_WRITE_SET {desc} ({special(target) or 'other'}) {where}")
            return
        near = note == "indexed" and any(0 <= r - target < 0x400 for r in shared_rows)
        if target in shared_rows or near:
            failures.append(f"PRODUCT_STORE_TO_SHARED_WRITE_SET_ADDRESS {desc} {where}")
        elif special(target):
            lines.append(f"PRODUCT {k} {desc} ({special(target)}) {where}")

    for name, f in sorted(funcs.items()):
        k, s = kind(name), short(name)
        if k in ("probe", "write-set"):
            for a, m, _, _ in f.insns:
                if mnemonic(m).startswith(("ldrex", "strex")):
                    failures.append(f"EXCLUSIVE {a:08x} {s}: {m}")
        for address, (m, ops, base, offset, note) in sorted(results[name].items()):
            where = f"{address:08x} {s}: {m} {ops}"
            if is_stack(base):
                continue
            if consts(base) is None:
                if k in ("probe", "write-set"):
                    failures.append(f"UNRESOLVED {where}")
                continue
            for target in sorted(x + offset for x in consts(base)):
                judge(k, s, f, target, note, where)
        if k in ("probe", "write-set") and f.unreached:
            lines.append(f"NOTE {s}: {f.unreached} code regions not reached from the entry, analysed with nothing known")
        if k == "write-set" and stores_of.get(s, 0) != 1:
            failures.append(f"WRITE_SET_FUNCTION_STORES {s} {stores_of.get(s, 0)}")
    for row in rows:
        if row not in found:
            failures.append(f"ROW_WITHOUT_STORE {row}")
    for name in sorted(funcs):
        if kind(name) == "probe":
            known = {r: v for r, v in args_of[name].items() if v != UNKNOWN}
            lines.append(f"ARGS {short(name)} {known or '-'}")
    for line in lines:
        print(line)
    for failure in failures:
        print("FAIL", failure)
    probe = sorted(short(n) for n in funcs if kind(n) == "probe")
    print("PROBE_FUNCTIONS " + " ".join(probe))
    print(
        f"STATIC_CHECK probe_functions={len(probe)} rows={len(found)}/{len(rows)} failures={len(failures)} "
        f"result={'PASS' if not failures else 'FAIL'}"
    )
    return 0 if not failures else 1


if __name__ == "__main__":
    sys.exit(main())
