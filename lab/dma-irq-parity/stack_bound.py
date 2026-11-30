#!/usr/bin/env python3
"""Stack that the interrupt nesting of a dma-irq-parity image needs, from its ELF.

Each handler is bounded by its deepest call path, where every stack decrease of a function
counts once and returns never count. Tail calls and linker thunks are calls. Panic paths are
cut: a panic fails the run. Calls through a register can reach the fixture's waker only.
Anything else the tool cannot follow is an error. `stack-paths` (lab/README.md) does not accept
these images: their shared epilogues raise SP above the caller's entry.

    stack_bound.py --owner 0 IMAGE...    compare with STACK_MARGIN in verify.py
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
WAKER = re.compile(r"observe5waker")
REGISTERS = [f"r{n}" for n in range(10)] + ["sl", "fp", "ip", "sp", "lr", "pc"]
# Compare-and-branch operands name the register first. The target is the operand with a symbol,
# and a mangled name holds no comma or space.
TARGET = re.compile(r"(?:^|, )([0-9a-f]+) <[^ ,>]*>$")
DISASSEMBLER = os.environ.get("RP1_OBJDUMP", "arm-none-eabi-objdump")


class Unbounded(Exception):
    pass


def register_count(args):
    count = 0
    for part in re.search(r"\{(.*?)\}", args)[1].split(","):
        ends = [REGISTERS.index(name.strip()) for name in part.split("-")]
        count += ends[-1] - ends[0] + 1
    return count


def immediate(args):
    return int(re.search(r"#(\d+)", args)[1])


class Function:
    def __init__(self, name):
        self.name, self.frame, self.released = name, 0, 0
        self.calls, self.indirect = [], []


class Program:
    """Functions of one disassembly. `symbols` maps an address to (name, size)."""

    def __init__(self, listing, symbols):
        self.symbols = symbols
        self.code, start = {}, None
        for line in listing.splitlines():
            if header := re.match(r"([0-9a-f]+) <(.*)>:$", line):
                start = int(header[1], 16)
                self.code[start] = (header[2], [])
            elif start is not None and (
                code := re.match(r"\s*([0-9a-f]+):\t(\S+)\s*(.*)$", line)
            ):
                self.code[start][1].append((int(code[1], 16), code[2].split(".")[0], code[3].strip()))
        self.starts = sorted(self.code)
        self.known, self.cuts = {}, set()
        for start, (name, _) in self.code.items():
            # An outlined piece must not leave its caller deeper than it found it.
            if name.startswith("OUTLINED_FUNCTION"):
                piece = self.function(start)
                if piece.frame > piece.released:
                    raise Unbounded(f"{name} returns a deeper stack")
        self.wakers = [start for start, (name, _) in self.code.items() if WAKER.search(name)]

    def owner(self, address):
        index = bisect.bisect_right(self.starts, address) - 1
        if index < 0:
            raise Unbounded(f"no code at {address:#x}")
        return self.starts[index]

    def thunk(self, code):
        """The target of a linker thunk: movw ip, movt ip, bx ip."""
        if [op for _, op, _ in code[:3]] != ["movw", "movt", "bx"] or code[2][2] != "ip":
            return None
        low, high = (immediate(args) for _, _, args in code[:2])
        return (high << 16 | low) & ~1

    def function(self, start):
        if start in self.known:
            return self.known[start]
        name, code = self.code[start]
        size = self.symbols.get(start, (name, 0))[1]
        end = start + size if size else max((pc for pc, _, _ in code), default=start) + 2
        function = Function(name)
        self.known[start] = function
        if (target := self.thunk(code)) is not None:
            function.calls.append(target)
            return function
        for pc, op, args in code:
            # Data and padding follow the symbol's extent.
            if pc >= end:
                break
            self.step(function, start, end, pc, op, args)
        return function

    def step(self, function, start, end, pc, op, args):
        writeback = re.search(r"\[sp, #-(\d+)\]!", args)
        if op == "push" or op == "stmdb" and args.startswith("sp!"):
            function.frame += 4 * register_count(args)
        elif op in ("sub", "subw") and args.startswith("sp,"):
            if "#" not in args:
                raise Unbounded(f"{function.name}: dynamic stack at {pc:#x}")
            function.frame += immediate(args)
        elif op in ("str", "strd") and writeback:
            function.frame += int(writeback[1])
        elif op == "pop" or op in ("ldm", "ldmia") and args.startswith("sp!"):
            function.released += 4 * register_count(args)
        elif op in ("add", "addw") and args.startswith("sp,"):
            function.released += immediate(args)
        elif op in ("ldr", "ldrd") and (post := re.search(r"\[sp\], #(\d+)", args)):
            function.released += int(post[1])
        elif op == "mov" and args.startswith("sp,"):
            raise Unbounded(f"{function.name}: SP written at {pc:#x}")
        elif op in ("ldr", "mov", "add") and args.startswith("pc,"):
            raise Unbounded(f"{function.name}: computed jump at {pc:#x}")
        elif op == "blx" or op == "bx" and args != "lr":
            function.indirect.append(pc)
        elif op.startswith(("b", "cb")) and (target := TARGET.search(args)):
            target = int(target[1], 16)
            if op == "bl" or not start <= target < end:
                function.calls.append(target)
        elif re.match(r"(b|bl|b(eq|ne|cs|cc|mi|pl|vs|vc|hi|ls|ge|lt|gt|le)|cbn?z)$", op):
            raise Unbounded(f"{function.name}: branch without target at {pc:#x}: {args}")

    def depth(self, address, below=()):
        """(bytes, path) of the deepest call path."""
        start = self.owner(address)
        name = self.code[start][0]
        if start in below:
            raise Unbounded(f"recursion through {name}")
        if PANIC.search(name):
            self.cuts.add(name)
            return 0, []
        function = self.function(start)
        targets = list(function.calls)
        if function.indirect:
            if not self.wakers:
                raise Unbounded(f"{name}: call through a register at {function.indirect[0]:#x}")
            targets += self.wakers
        deepest = max((self.depth(t, (*below, start)) for t in targets), default=(0, []))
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
                if info & 15 == 2:
                    symbols[value & ~1] = (text(link, name), extent)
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
        self.program = Program(listing, symbols)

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


def nesting(levels):
    return sum(levels) + FRAME * len(levels)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--owner", type=int, choices=(0, 1), required=True)
    parser.add_argument("images", nargs="+")
    args = parser.parse_args()
    from verify import STACK_MARGIN

    bounds = {core: {} for core in (0, 1)}
    for path in args.images:
        image = Image(path)
        for core in (0, 1):
            levels = image.levels(core)
            for level, (size, path_) in sorted(levels.items()):
                print(f"{path} core{core} {level}={size} {' > '.join(path_)}")
                bounds[core][level] = max(bounds[core].get(level, 0), size)
        print(f"{path} cut: {' '.join(sorted(image.program.cuts))}")
    need = tuple(nesting(bounds[core].values()) for core in (args.owner, 1 - args.owner))
    print(f"owner core{args.owner}: need owner={need[0]} peer={need[1]}, verify.py {STACK_MARGIN[args.owner]}")
    return need != STACK_MARGIN[args.owner]


if __name__ == "__main__":
    sys.exit(main())
