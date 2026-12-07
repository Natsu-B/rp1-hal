#!/usr/bin/env python3
"""Stack that the interrupt nesting of a dma-irq-parity image needs, from its ELF.

Each handler is bounded by its deepest call path, where every stack decrease of a function
counts once and returns never count. That needs every path to an instruction, loops included, to
have the same depth, which is checked. Tail calls and linker thunks are calls. Panic paths are
cut: a panic fails the run. A register call must be the DMA handler's waker call or a Thumb
address loaded from a literal pool in straight-line code. Unresolved targets are errors.

The waker call is a register call in the DMA handler whose target is loaded from offset 4
(`wake`) or 8 (`wake_by_ref`) of a base register: the `RawWakerVTable` of the waker the
handler took from its slot. Which vtable that is depends on what the application registered,
not on the handler, so the call may reach that slot of any waker vtable in the image: every
16-byte object of four Thumb code addresses in the image's initialized data sections other
than the vectors (a `RawWakerVTable` is four function pointers, built as a constant). The call
counts the deepest of them, and it is an error when there is none.

Two premises are taken, not proven, so the bound holds for images that meet them:
- that the base register holds a waker's vtable, from the shape of the call;
- that every vtable a registered waker can carry is such a constant in the scanned sections. A
  table built at run time (in `.bss`, or written into initialized data after startup) is not
  seen, and a deeper callback reached through it would be missed while another table supplies
  candidates.
The dma-irq-parity fixture meets both: it registers only wakers from `observe::waker`, whose
`clone` returns the one `static VTABLE: RawWakerVTable` (lab/dma-irq-parity/src/observe.rs),
and the scan finds exactly that table in each image. Another image needs its waker registration
checked the same way, or this call refused.

The waker call may be predicated: a register BLX in the last slot of its IT block, under that slot's
condition, with its slot loaded under the same condition in the same block and only moves of
other argument registers between; its callee counts as if the call were always taken (a call
that returns leaves the depth unchanged on both paths). Other conditional calls, and any
predicated instruction that moves SP, are errors.
`stack-paths` (lab/README.md) does not accept these images: their outlined epilogues raise SP
above the piece's entry.

    stack_bound.py --owner 0 IMAGE...    compare with STACK_NESTING in verify.py

It first checks that IRQ40 is bound to the owner core's generated DMA handler and left to the
default handler on the peer (the product checker does not know which core owns the fixture).
"""
import argparse
import bisect
import os
import re
import struct
import subprocess
import sys

FRAME = 36  # an exception frame and its alignment word
SCMI, PCIE = 16 + 57, 16 + 53
HARDFAULT, FAULTS = 3, (4, 5, 6)
VECTORS, CORE_VECTORS = 80, 512
PANIC = re.compile(r"panic|unwrap_failed|expect_failed|slice\w*_fail|index_fail")
HANDLER = re.compile(r"__rp1_p[01]_DMA$")
DMA = 16 + 40
OUTLINED = "OUTLINED_FUNCTION"
REGISTERS = [f"r{n}" for n in range(10)] + ["sl", "fp", "ip", "sp", "lr", "pc"]
# A branch names its target last, after a register for cbz. Only mangled names hold no separator.
TARGET = re.compile(r"(?:^|, )([0-9a-f]+) <[^ ,>]*>$")
CONDITION = "eq|ne|cs|cc|mi|pl|vs|vc|hi|ls|ge|lt|gt|le"
# The condition of an IT block's "e" slots.
INVERSE = dict(zip(CONDITION.split("|"), "ne eq cc cs pl mi vc vs ls hi lt ge le gt".split()))
DISASSEMBLER = os.environ.get("RP1_OBJDUMP", "arm-none-eabi-objdump")


class Unbounded(Exception):
    pass


def it_slot(code, n):
    """(index of the IT, condition, last) of the IT block that holds instruction n, or None.
    `last`: n is the block's final slot."""
    for back in range(1, 5):
        if n - back < 0:
            return None
        _, op, args = code[n - back]
        if re.fullmatch(r"it[te]{0,3}", op):
            slots = "t" + op[2:]
            if back > len(slots) or args not in INVERSE:
                return None
            return n - back, args if slots[back - 1] == "t" else INVERSE[args], back == len(slots)
    return None


def written(op, args):
    """Registers one instruction may write (a superset: a store's source counts too)."""
    regs = {args.split(",")[0].rstrip("!").strip()}
    if re.match(r"(ldrd|ldrexd|[us]mull|[us]mlal)", op):
        regs.add(args.split(",")[1].strip())
    if re.match(r"(pop|ldm)", op) and "{" in args:
        listed = re.search(r"\{(.*?)\}", args)[1]
        for part in listed.split(","):
            ends = [REGISTERS.index(name.strip()) for name in part.split("-")]
            regs.update(REGISTERS[ends[0]:ends[-1] + 1])
    return regs


def register_count(args):
    count = 0
    for part in re.search(r"\{(.*?)\}", args)[1].split(","):
        ends = [REGISTERS.index(name.strip()) for name in part.split("-")]
        count += ends[-1] - ends[0] + 1
    return count


def immediate(args):
    if not (found := re.search(r"#(\d+)", args)):
        raise Unbounded(f"dynamic stack: {args}")
    return int(found[1])


def stack_change(op, args):
    """Bytes by which one instruction lowers SP. Negative if it raises SP."""
    if re.match(r"(pop|ldm)", op) and "{" in args and re.search(r"\bsp\b", args.split("{", 1)[1]):
        raise Unbounded(f"SP written: {op} {args}")
    if op == "push" or op == "stmdb" and args.startswith("sp!"):
        return 4 * register_count(args)
    if op == "pop" or op in ("ldm", "ldmia") and args.startswith("sp!"):
        return -4 * register_count(args)
    if re.match(r"(sub|add)w?$", op) and re.match(r"sp(,|$)", args):
        return immediate(args) * (1 if op.startswith("sub") else -1)
    if before := re.search(r"\[sp, #(-?\d+)\]!", args):
        return -int(before[1])
    if after := re.search(r"\[sp\], #(-?\d+)", args):
        return -int(after[1])
    if re.match(r"sp(,|!|$)", args) and op not in ("cmp", "tst", "str", "stmia", "stm"):
        raise Unbounded(f"SP written: {op} {args}")
    if op.startswith("msr") and re.match(r"(msp|psp)\b", args, re.I):
        raise Unbounded(f"SP written: {op} {args}")
    return 0


class Function:
    def __init__(self, name):
        self.name, self.frame, self.calls = name, 0, []


class Program:
    """Functions of one disassembly. `symbols` maps an address to (name, size); `waker_tables`
    holds each waker vtable of the image as its four words."""

    def __init__(self, listing, symbols, waker_tables=()):
        self.symbols, self.waker_tables = symbols, list(waker_tables)
        self.code, start = {}, None
        for line in listing.splitlines():
            if header := re.match(r"([0-9a-f]+) <(.*)>:$", line):
                start = int(header[1], 16)
                self.code[start] = (header[2], [])
            elif start is not None and (
                code := re.match(r"\s*([0-9a-f]+):\t(\S+)\s*(.*)$", line)
            ):
                args = re.sub(r"\s*@ .*", "", code[3]).strip()
                op = code[2]
                if not op.startswith("."):
                    op = op.split(".")[0]
                self.code[start][1].append((int(code[1], 16), op, args))
        self.starts = sorted(self.code)
        self.known, self.net, self.cuts, self.wakes = {}, {}, set(), []

    def owner(self, address):
        index = bisect.bisect_right(self.starts, address) - 1
        if index < 0:
            raise Unbounded(f"no code at {address:#x}")
        return self.starts[index]

    def entry(self, address):
        start = self.owner(address)
        if address != start:
            raise Unbounded(f"interior or unknown entry {address:#x} after {self.code[start][0]}")
        return start

    def thunk(self, code):
        """The target of a linker thunk: movw ip, movt ip, bx ip."""
        if [op for _, op, _ in code[:3]] != ["movw", "movt", "bx"] or code[2][2] != "ip":
            return None
        low, high = (immediate(args) for _, _, args in code[:2])
        return (high << 16 | low) & ~1

    def function(self, start):
        if start not in self.known:
            self.analyze(start)
        return self.known[start]

    def outlined_net(self, address):
        """By how much a call to this address leaves SP lower. Only an outlined piece may."""
        start, seen = self.entry(address), set()
        while (target := self.thunk(self.code[start][1])) is not None:
            if start in seen:
                raise Unbounded(f"thunk cycle through {self.code[start][0]}")
            seen.add(start)
            start = self.entry(target)
        if not self.code[start][0].startswith(OUTLINED):
            return 0
        self.function(start)
        return self.net[start]

    def analyze(self, start):
        name, code = self.code[start]
        function = self.known[start] = Function(name)
        self.net[start] = 0
        if (target := self.thunk(code)) is not None:
            function.calls.append(target)
            return
        size = self.symbols.get(start, (name, 0))[1]
        # Padding follows the symbol's extent.
        code = [line for line in code if not size or line[0] < start + size]
        index = {pc: n for n, (pc, _, _) in enumerate(code)}
        depths, returns, table = {}, set(), None

        def reach(pc, depth):
            if pc not in index:
                raise Unbounded(f"{name}: no instruction at {pc:#x}")
            if depths.setdefault(pc, depth) != depth:
                raise Unbounded(f"{name}: depth {depths[pc]} or {depth} at {pc:#x}")
            elif pc not in done:
                pending.append(pc)

        pending, done = [], set()
        reach(start, 0)
        while True:
            if not pending:
                # The targets of a jump table are not decoded. Each has the jump's depth.
                rest = [pc for pc, op, _ in code if pc not in done and not op.startswith(".") and op != "udf"]
                if table is None or not rest:
                    break
                reach(rest[0], table)
            pc = pending.pop()
            if pc in done:
                continue
            done.add(pc)
            depth = depths[pc]
            for kind, where, change in self.flow(function, code, index, pc):
                if kind == "return":
                    returns.add(depth + change)
                elif kind == "table":
                    table = depth
                else:
                    reach(where, depth + change)
        if name.startswith(OUTLINED):
            # An outlined piece must not leave its caller deeper than it found it.
            if len(returns) > 1 or max(returns, default=0) > 0:
                raise Unbounded(f"{name} returns a deeper stack")
            self.net[start] = max(returns, default=0)
        elif returns - {0}:
            raise Unbounded(f"{name} returns with SP moved by {returns}")

    def flow(self, function, code, index, pc):
        """Where control goes after one instruction, with the change of depth."""
        n = index[pc]
        _, op, args = code[n]
        following = code[n + 1][0] if n + 1 < len(code) else None
        slot = it_slot(code, n)
        call = re.fullmatch(rf"blx?({CONDITION}|al)", op)
        # Only a register BLX in the last slot of its IT block, under that slot's condition.
        if call and not (
            op.startswith("blx") and args in REGISTERS and slot and slot[1:] == (call[1], True)
        ):
            raise Unbounded(f"{function.name}: conditional call at {pc:#x}")
        base = re.match(rf"(push|pop|bx|ldr|ldmia|add|sub|blx)({CONDITION})$", op)
        # Inside an IT block every instruction is conditional, whatever its listed name.
        conditional = slot is not None or base and not (op in ("subs", "adds"))
        if base and conditional:
            op = base[1]
        change = stack_change(op, args)
        function.frame += max(change, 0)
        leaves = op == "bx" or (op in ("pop", "ldm", "ldmia") and re.search(r"\bpc\}", args))
        leaves = leaves or op == "ldr" and args.startswith("pc,") and change < 0
        branch = re.match(rf"(b|bl|b({CONDITION})|cbn?z)$", op)
        target = int(found[1], 16) if (found := TARGET.search(args)) else None
        after = []
        if op.startswith(".") or op == "udf":
            return after
        if op in ("ldr", "mov", "add") and args.startswith("pc,") and not leaves:
            raise Unbounded(f"{function.name}: computed jump at {pc:#x}")
        if op == "bx" and args != "lr":
            raise Unbounded(f"{function.name}: jump through a register at {pc:#x}")
        if op == "blx":
            # literal_call accepts only unconditional calls; a conditional one must be the wake.
            literal = self.literal_call(code, n)
            targets = [literal] if literal is not None else self.wake(function, code, n)
            function.calls.extend(targets)
            nets = {self.outlined_net(target) for target in targets}
            if len(nets) > 1:
                raise Unbounded(f"{function.name}: the call at {pc:#x} leaves SP at {sorted(nets)}")
            change += nets.pop()
        if op in ("tbb", "tbh"):
            return [("table", None, 0)]
        if leaves:
            after.append(("return", None, change))
            if not conditional:
                return after
            change = 0
        elif conditional and change:
            raise Unbounded(f"{function.name}: conditional stack at {pc:#x}")
        if branch:
            if target is None:
                raise Unbounded(f"{function.name}: branch without target at {pc:#x}: {args}")
            if op != "bl" and target in index:
                after.append(("next", target, 0))
            else:
                function.calls.append(target)
                name = self.code[self.entry(target)][0]
                if op == "bl":
                    if PANIC.search(name):
                        return after
                    change += self.outlined_net(target)
                else:
                    after.append(("return", None, self.outlined_net(target)))
            if op == "b":
                return after
        if following is None:
            # The end of a function that does not return, or of a listing without one.
            return after
        return [*after, ("next", following, change)]

    def literal_call(self, code, n):
        """Resolve the repeated BLX of a callee-saved literal in a straight-line function."""
        register = code[n][2]
        if register not in REGISTERS[4:12]:
            return None
        # No branch may bypass the load or return to an earlier call with a new value.
        linear = {
            "push", "add", "stmdb", "mov", "ldr", "str", "cmp", "it", "movcs",
            "blx", "strd", "ldmia", "pop", "nop", ".word",
        }
        literal = re.compile(rf"{register}, \[pc, #(\d+)\]$")
        mentioned = re.compile(rf"\b{register}\b")
        pool = None
        for i, (pc, op, args) in enumerate(code):
            if op not in linear:
                return None
            if op == "ldr" and (load := literal.fullmatch(args)):
                if pool is not None or i >= n:
                    return None
                pool = ((pc + 4) & ~3) + int(load[1])
            elif op == "blx":
                # Ordinary Thumb calls preserve this register.
                if pool is None or args != register:
                    return None
            elif op != "pop" and re.search(r"\bpc\b", args):
                return None
            elif pool is not None and i < n:
                if mentioned.search(args) or ("{" in args and "-" in args):
                    return None
        word = next((args for pc, op, args in code if pc == pool and op == ".word"), "")
        if re.fullmatch(r"0x[0-9a-f]+", word) and int(word, 16) & 1:
            return int(word, 16) & ~1
        return None

    def wake(self, function, code, n):
        """The targets of the DMA handler's one call through a register: that slot of every
        waker vtable."""
        pc, _, register = code[n]
        site = f"{function.name}: call through a register at {pc:#x}"
        if not HANDLER.match(function.name) or not self.waker_tables:
            raise Unbounded(site)
        if code[n][1] == "blx":
            at = self.unconditional_load(code, n, register)
        else:
            at = self.predicated_load(code, n, register)
        load = at is not None and re.match(rf"{register}, \[(?:r\d+|sl|fp|ip), #(4|8)\]$", code[at][2])
        if not load:
            raise Unbounded(f"{site} is not a waker table slot")
        # Every way to the call passes the load: no branch or table enters after it.
        for _, op, args in code:
            if op in ("tbb", "tbh"):
                raise Unbounded(f"{site}: a jump table may enter before it")
            if re.match(rf"(b|b(?:{CONDITION})|cbn?z)$", op) and (found := TARGET.search(args)):
                if code[at][0] < int(found[1], 16) <= pc:
                    raise Unbounded(f"{site}: a branch enters between the load and the call")
        self.wakes.append(pc)
        if len(self.wakes) > 1:
            raise Unbounded(f"{site} is a second one")
        slot = int(load[1]) // 4
        return sorted({table[slot] & ~1 for table in self.waker_tables})

    @staticmethod
    def unconditional_load(code, n, register):
        """Index of the load that last wrote `register` before the unconditional call n in
        straight-line code (no branch between), or None if another instruction did."""
        for at in range(n - 1, -1, -1):
            _, op, args = code[at]
            if op.startswith(("b", "cb", "it")) and not op.startswith(("bic", "bfi", "bfc")):
                return None
            if register in written(op, args):
                return at if op == "ldr" and it_slot(code, at) is None else None
        return None

    @staticmethod
    def predicated_load(code, n, register):
        """Index of the load of `register` under the call's own condition in the call's IT
        block, with only moves of other argument registers between them; else None."""
        block, condition, _ = it_slot(code, n)
        for at in range(n - 1, block, -1):
            _, op, args = code[at]
            if it_slot(code, at)[1] != condition:
                return None
            if op == f"ldr{condition}" and args.split(",")[0] == register:
                return at
            move = re.fullmatch(rf"(r[0-3]), (r\d+|sl|fp|ip)", args)
            if op != f"mov{condition}" or not move or move[1] == register:
                return None
        return None

    def depth(self, address, below=()):
        """(bytes, path) of the deepest call path."""
        start = self.entry(address)
        name = self.code[start][0]
        if start in below:
            raise Unbounded(f"recursion through {name}")
        if PANIC.search(name):
            self.cuts.add(name)
            return 0, []
        function = self.function(start)
        deepest = max((self.depth(t, (*below, start)) for t in function.calls), default=(0, []))
        return function.frame + deepest[0], [f"{name}({function.frame})", *deepest[1]]


class Image:
    """The vectors and the disassembly of one ELF32 file."""

    def __init__(self, path):
        data = open(path, "rb").read()
        offset, = struct.unpack_from("<I", data, 32)
        size, count, names = struct.unpack_from("<HHH", data, 46)
        sections = [struct.unpack_from("<10I", data, offset + n * size) for n in range(count)]

        def text(table, at):
            begin = sections[table][4] + at
            return data[begin:data.index(b"\0", begin)].decode()

        symbols = {}
        for _, kind, _, _, at, length, link, _, _, entry in sections:
            for symbol in range(at, at + length, entry) if kind == 2 else ():
                name, value, extent, info = struct.unpack_from("<IIIB", data, symbol)
                label = text(link, name)
                if info & 15 == 2:
                    symbols[value & ~1] = (label, extent)
        at, length = next(s[4:6] for s in sections if text(names, s[0]) == ".vectors")
        if length < CORE_VECTORS + 4 * VECTORS:
            raise Unbounded(f"{path}: no vectors of both cores")
        self.vectors = [
            [vector & ~1 for vector in struct.unpack_from(f"<{VECTORS}I", data, at + core * CORE_VECTORS)]
            for core in (0, 1)
        ]
        listing = subprocess.run(
            [DISASSEMBLER, "-d", "--no-show-raw-insn", path],
            check=True, capture_output=True, text=True,
        ).stdout
        self.waker_tables = waker_tables([
            (text(names, s[0]), s[1], s[2], s[3], s[5], data[s[4]:s[4] + s[5]] if s[1] == PROGBITS else b"")
            for s in sections
        ])
        self.program = Program(listing, symbols, [words for _, words in self.waker_tables])
        self.symbols = symbols

    def levels(self, core):
        """{level: (bytes, path)} of the handlers that can nest on this core."""
        vectors = self.vectors[core]
        depth = self.program.depth
        levels = {
            "hardfault": depth(vectors[HARDFAULT]),
            "fault": max(depth(vectors[n]) for n in FAULTS),
            "device": max(
                depth(vector) for n, vector in enumerate(vectors) if n >= 16 and n not in (SCMI, PCIE)
            ),
        }
        # A core without a handler has the vector of every unused line there.
        unused = max(vectors[16:], key=vectors.count)
        for name, slot in (("scmi", SCMI), ("pcie", PCIE)):
            if vectors[slot] != unused:
                levels[name] = depth(vectors[slot])
        return levels


PROGBITS, ALLOC, EXEC = 1, 2, 4


def waker_tables(sections):
    """[(address, four words)] of every 4-aligned 16 bytes in an initialized data section (not
    the vectors) whose words are Thumb addresses in an executable section. `sections`:
    [(name, type, flags, address, size, contents)]."""
    code = [(address, address + size) for _, _, flags, address, size, _ in sections
            if flags & ALLOC and flags & EXEC]

    def thumb(word):
        return word & 1 and any(lo <= word & ~1 < hi for lo, hi in code)

    found = []
    for name, kind, flags, address, size, contents in sections:
        if kind != PROGBITS or not flags & ALLOC or flags & EXEC or name == ".vectors":
            continue
        start = -address % 4
        if size - start < 16:
            continue
        words = struct.unpack_from(f"<{(size - start) // 4}I", contents, start)
        for n in range(len(words) - 3):
            if all(thumb(word) for word in words[n:n + 4]):
                found.append((address + start + 4 * n, words[n:n + 4]))
    return found


def dma_binding(vectors, symbols, owner):
    """Why the IRQ40 vectors are wrong, or None: the owner core's vector must be its generated
    DMA handler and the peer's the default handler of its unused lines."""
    for core in (0, 1):
        table = vectors[core]
        unused = max(table[16:], key=table.count)
        name = symbols.get(table[DMA], ("?", 0))[0]
        if core == owner and (table[DMA] == unused or name != f"__rp1_p{core}_DMA"):
            return f"core{core} (owner) IRQ40 vector {table[DMA]:#x} <{name}> is not its DMA handler"
        if core != owner and table[DMA] != unused:
            return f"core{core} (peer) IRQ40 vector {table[DMA]:#x} <{name}> is not the default handler"
    return None


def nesting(levels):
    return sum(levels) + FRAME * len(levels)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--owner", type=int, choices=(0, 1), required=True)
    parser.add_argument("images", nargs="+")
    args = parser.parse_args()
    from verify import STACK_NESTING, stack_margin

    bounds = {core: {} for core in (0, 1)}
    for path in args.images:
        image = Image(path)
        if error := dma_binding(image.vectors, image.symbols, args.owner):
            print(f"{path}: {error}")
            return 1
        for core in (0, 1):
            levels = image.levels(core)
            for level, (size, path_) in sorted(levels.items()):
                print(f"{path} core{core} {level}={size} {' > '.join(path_)}")
                bounds[core][level] = max(bounds[core].get(level, 0), size)
        print(f"{path} cut: {' '.join(sorted(image.program.cuts))}")
        print(f"{path} waker vtables: {' '.join(f'{address:#x}' for address, _ in image.waker_tables)}")
    need = tuple(nesting(bounds[core].values()) for core in (args.owner, 1 - args.owner))
    expected = STACK_NESTING[args.owner]
    margin = stack_margin(args.owner)
    print(f"owner core{args.owner}: need owner={need[0]} peer={need[1]}, expected {expected}, UART margin {margin}")
    return need != expected or any(needed > free for needed, free in zip(need, margin))


if __name__ == "__main__":
    sys.exit(main())
