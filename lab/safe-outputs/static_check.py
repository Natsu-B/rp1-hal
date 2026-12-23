#!/usr/bin/env python3
"""Static check of an image with `[package.metadata.rp1.safety]` (design §3.9 C-1, §5).

usage: static_check.py ELF [--lab]

The rules are those of docs/safety.md §4 and `cargo rp1 check` (cargo-rp1/src/safety_path.rs),
implemented apart from it, except that the vectors are not read. From each root (the monitor and the backstop `__rp1_p0_SysTick` /
`__rp1_p1_SysTick`, and the terminal hook `__rp1_safety_end`), every function reached through
direct branches, calls and long-branch thunks:

- lies in the resident part, the two SysTick handlers in the resident ISRAM, and shares no bytes
  with a symbol of another extent. It is entered at its start;
- runs only into instructions: a branch lands on one, and nothing falls into data or off the end;
- has no indirect branch, no `svc`, `bkpt` or `udf`, and no instruction the check does not know.
  It returns with the lr it was entered with: see `frame_errors`;
- has only table branches whose every entry lands on an instruction of the function. A last
  zero byte of a `tbb` table counts as an entry, so an odd table is refused;
- addresses data only in the resident statics, the link page and above, or registers, not in
  core-local memory or the image's part of shared SRAM that is in no section either. An
  address is a `movw`/`movt` pair, a `mov` immediate or a literal word: see `addresses`. The
  bytes that a load or store reaches at an offset from it count too: see `accesses`.

`rp1::safety::TABLE` and `rp1::safety::OUTPUTS` are one named static each, of one path, wholly in
`.shared`. The table's words that address the image point into the rows, and one does.

With --lab, the lab's two W measurements run from where their names say (`force_in_isram` in
ISRAM, `force_in_shared_sram` in shared SRAM), and its stamp brackets (`time_force`,
`stamp_pair_cost`) run from ISRAM.

Prints `SAFETY_STATIC ok=1 ...` and exits 0, or names what failed and exits 1.
"""
import re
import struct
import subprocess
import sys

ROOTS = ("__rp1_p0_SysTick", "__rp1_p1_SysTick", "__rp1_safety_end")
SYSTICKS = ROOTS[:2]
RESIDENT = (
    ("__rp1_resident_isram", "__rp1_resident_isram_end"),
    ("__rp1_resident_text", "__rp1_resident_text_end"),
)
# The resident statics a handler may address besides the table and its rows (`nm -C`), with
# their section.
RESIDENT_DATA = {
    "rp1_hal::safety::io::WORDS": ".shared",
    "rp1_hal::safety::io::MONITOR": ".bss",
    "rp1_hal::safety::io::BACKSTOP": ".bss",
    "safe_outputs::probe::STATS": ".shared",
    "safe_outputs::probe::DUE": ".bss",
    "safe_outputs::probe::ENTRY": ".bss",
    "lease_lab::probe::TICKS": ".bss",
}
FIXED_FLOOR = "__rp1_fixed_scratch_floor"
# ISRAM and DSRAM, the memory of each core.
LOCAL_MEMORY = (0x1000_0000, 0x1000_4000)
INSN = re.compile(r"^\s*([0-9a-f]+):\s+(?:[0-9a-f]{4} ?){1,2}\s+(\S+)\s*(.*)$")
CONDITION = r"(?:eq|ne|cs|hs|cc|lo|mi|pl|vs|vc|hi|ls|ge|lt|gt|le)"
# The instructions the check knows, without condition and width (cargo-rp1/src/mnemonic.rs has the
# same). None of them followed by a condition spells another one.
KNOWN = frozenset("""
    b bl blx bx cbz cbnz tbb tbh adc adcs add adds addw adr and ands asr asrs bfc bfi bic bics clz
    cmn cmp eor eors lsl lsls lsr lsrs mla mls mov movs movt movw mul muls mvn mvns neg negs orn
    orns orr orrs rbit rev rev16 revsh ror rors rrx rrxs rsb rsbs sbc sbcs sbfx sdiv smlal smull
    ssat sub subs subw sxtab sxtah sxtb sxth teq tst ubfx udiv umlal umull usat uxtab uxtah uxtb
    uxth ldm ldmdb ldmea ldmfd ldmia ldr ldrb ldrbt ldrd ldrex ldrexb ldrexd ldrexh ldrh ldrht ldrsb
    ldrsbt ldrsh ldrsht ldrt pld pli pop push stm stmdb stmea stmfd stmia str strb strbt strd strex
    strexb strexd strexh strh strht strt bkpt clrex cpsid cpsie dbg dmb dsb isb mrs msr nop sev svc
    udf wfe wfi yield
""".split())
TARGET = re.compile(r"(?:^|[\s,])([0-9a-f]{6,8})\b")
REG = re.compile(r"^(r\d+|sb|sl|fp|ip|lr|sp)\b")
# lld's Thumb range-extension thunk, named after its target.
THUNK = re.compile(r"^__Thumbv7ABSLongThunk_")


def symbols(nm_text):
    """[(name, address, size)] of `nm -S -C` output (size 0 without one). A name can appear
    more than once: the optimizer may split a static into one symbol per field. An absolute symbol
    is in no section: it gets size 0."""
    table = []
    for line in nm_text.splitlines():
        parts = line.split(maxsplit=3)
        try:
            if len(parts) == 4 and len(parts[1]) == 8:
                size = 0 if parts[2] in "Aa" else int(parts[1], 16)
                table.append((parts[3], int(parts[0], 16), size))
            elif len(parts) >= 3:
                address, _, name = line.split(maxsplit=2)
                table.append((name, int(address, 16), 0))
        except ValueError:
            pass
    return table


def instructions(objdump_text):
    """(address, mnemonic, operands) of each instruction or `.word`."""
    for line in objdump_text.splitlines():
        m = INSN.match(line)
        if m:
            yield int(m.group(1), 16), m.group(2), m.group(3).split("@")[0].strip()


def split(mnemonic):
    """(base, condition) of a mnemonic without its width: `movtne.w` -> ("movt", "ne")."""
    base = unconditional(mnemonic)
    return base, mnemonic.split(".")[0][len(base):]


def names(operands):
    """The registers an instruction names (not those in a target's symbol)."""
    operands = operands.split("<")[0]
    regs = {REGISTER_NAMES[n] for n in re.findall(r"\b(?:r\d+|sb|sl|fp|ip|sp|lr|pc)\b", operands)}
    return regs | (register_list(operands) or set())


def immediate(mnemonic, operands):
    """(register, value) of a move of an immediate."""
    m = re.fullmatch(r"(\w+), #(\d+)", operands)
    if m and split(mnemonic)[0] in ("mov", "movs", "movw", "movt"):
        return REGISTER_NAMES[m.group(1)], int(m.group(2))
    return None


def transfers(mnemonic, operands):
    """Whether control may leave the straight line here (calls included)."""
    return split(mnemonic)[0] in ("b", "bl", "blx", "bx", "cbz", "cbnz", "tbb", "tbh") or PC in names(operands.replace("[pc", ""))


def addresses(body, targets=(), in_image=lambda high: True):
    """(at, register, address or None) of every address the code builds (register None for a literal
    word): `mov` immediates, literal words,
    and each `movt` with the low half the nearest line before it that names the register sets.
    That line must be a move of an immediate with the same condition, with no call, branch or
    branch target in between (directly before, if conditional). None if it is not, for a high
    half where the image has a section."""
    for n, (at, mnemonic, operands) in enumerate(body):
        if mnemonic == ".word":
            yield at, None, int(operands.split()[0], 16)
            continue
        move = immediate(mnemonic, operands)
        if not move:
            if split(mnemonic)[0] == "movt":
                yield at, None, None
            continue
        register, value = move
        base, condition = split(mnemonic)
        if base != "movt":
            yield at, register, value
            continue
        k = n - 1
        clean = at not in targets
        while k >= 0 and clean and register not in names(body[k][2]) and not transfers(*body[k][1:]):
            clean = body[k][0] not in targets and not condition
            k -= 1
        low = immediate(*body[k][1:]) if k >= 0 and clean else None
        if low and split(body[k][1])[0] != "movt" and split(body[k][1])[1] == condition:
            yield at, register, value << 16 | low[1] & 0xFFFF
        elif in_image(value):
            yield at, register, None


def access(mnemonic, operands, register):
    """(offset, bytes) that a load or store reaches from `register`, None if it uses another base or
    an index register."""
    base = unconditional(mnemonic)
    if not base.startswith(("ld", "st")):
        return None
    if base.startswith(("ldm", "stm")):
        if REGISTER_NAMES.get(re.match(r"\w*", operands).group()) != register:
            return None
        size = 4 * len(register_list(operands) or ())
        return (-size if base in ("ldmdb", "ldmea", "stmdb", "stmfd") else 0), size
    m = re.search(r"\[(\w+)(?:, #(-?\d+))?\]", operands)
    if not m or REGISTER_NAMES.get(m.group(1)) != register:
        return None
    width = re.fullmatch(r"(?:ldrs?|str|ldrex|strex)([bhd]?)t?", base)
    return int(m.group(2) or 0), {"b": 1, "h": 2, "d": 8}.get(width.group(1) if width else "", 4)


def writes(mnemonic, operands):
    """The registers an instruction writes. A call writes those the callee need not keep."""
    base = unconditional(mnemonic)
    if base in ("bl", "blx"):
        return {0, 1, 2, 3, 12, 14}
    if base in ("cmp", "cmn", "tst", "teq", "cbz", "cbnz", "bx", "push"):
        return set()
    listed = base == "pop" or base.startswith(("ldm", "stm"))
    regs = [REGISTER_NAMES.get(name.strip()) for name in operands.split("{")[0].split(",")]
    if listed:
        written = set() if base.startswith("stm") else set(register_list(operands) or ())
    elif base.startswith("st") and not base.startswith("strex"):
        written = set()
    else:
        two = base in ("ldrd", "ldrexd", "smlal", "smull", "umlal", "umull")
        written = set(regs[:2 if two else 1])
    m = re.search(r"\[(\w+)[^\]]*\](?:!|,)", operands) or listed and re.match(r"(\w+)!", operands)
    if m:
        written.add(REGISTER_NAMES[m.group(1)])
    return written


def accesses(body, at, register, address):
    """(at, address, bytes) of the loads and stores through `register`, on every way from the
    instruction at `at`, which leaves `address` in it, up to the next write of the register."""
    index = {line[0]: n for n, line in enumerate(body)}

    def following(n):
        at, mnemonic, operands = body[n]
        base, condition = split(mnemonic)
        ways = []
        if base in ("tbb", "tbh"):
            ways = table_targets(body, n) or []
        elif direct(mnemonic, operands) and base not in ("bl", "blx") and (t := TARGET.search(operands)):
            ways = [int(t.group(1), 16)]
        ends = base in ("b", "bx", "udf", "tbb", "tbh") or stack_change(mnemonic, operands) and PC in names(operands)
        if (condition or not ends) and n + 1 < len(body):
            ways.append(body[n + 1][0])
        return [index[to] for to in ways if to in index]

    todo, seen = following(index[at]), set()
    while todo:
        n = todo.pop()
        if n in seen or not known(body[n][1]):
            continue
        seen.add(n)
        at, mnemonic, operands = body[n]
        reached = access(mnemonic, operands, register)
        if reached:
            yield at, address + reached[0] & 0xFFFF_FFFF, reached[1]
        if split(mnemonic)[1] or register not in writes(mnemonic, operands):
            todo += following(n)


def thunk_target(body):
    """The address a long-branch thunk's three instructions jump to, or None if `body` is not
    exactly `movw ip` / `movt ip` / `bx ip` to a Thumb address."""
    if [m.split(".")[0] for _, m, _ in body] != ["movw", "movt", "bx"] or body[2][2].strip() != "ip":
        return None
    low, high = (immediate(m, o) for _, m, o in body[:2])
    if not low or not high or low[0] != 12 or high[0] != 12 or not low[1] & 1:
        return None
    return (high[1] << 16 | low[1]) & ~1


def unconditional(mnemonic):
    """The mnemonic without its condition and width (`blxne` -> `blx`, `ldrne.w` -> `ldr`)."""
    mnemonic = mnemonic if mnemonic.startswith(".") else mnemonic.split(".")[0]
    base = re.sub(rf"{CONDITION}$", "", mnemonic)
    return base if mnemonic not in KNOWN and base in KNOWN else mnemonic


def known(mnemonic):
    base = unconditional(mnemonic)
    return base in KNOWN or bool(re.fullmatch(r"it[te]{0,3}", base))


def readable(mnemonic, operands):
    """Whether the check knows the mnemonic and the form of the operands."""
    operands = operands.split("<")[0]
    return (known(mnemonic) or mnemonic in (".word", ".short", ".byte")) and not (
        re.search("[;^]", operands) or "{" in operands and register_list(operands) is None
        or split(mnemonic)[0] in ("mov", "movs", "movw", "movt") and ", #" in operands and not immediate(mnemonic, operands))


def direct(mnemonic, operands):
    """A branch or call to an address (with or without a condition); `cbz`/`cbnz` name a
    register first, `bx` and `blx rN` none."""
    base = unconditional(mnemonic)
    if base in ("cbz", "cbnz"):
        return True
    return base in ("b", "bl", "blx") and not REG.match(operands)


# Register list order of `push`/`pop` (objdump's names for r9 to r12 included).
REGISTER_NAMES = {**{f"r{n}": n for n in range(13)}, "sb": 9, "sl": 10, "fp": 11, "ip": 12,
                  "sp": 13, "lr": 14, "pc": 15}


def register_list(operands):
    """The registers of a `{...}` list (ranges expanded), or None if there is none to read."""
    m = re.search(r"\{(.*?)\}", operands)
    if not m:
        return None
    regs = set()
    for part in m.group(1).split(","):
        ends = [REGISTER_NAMES.get(name.strip()) for name in part.split("-")]
        if None in ends:
            return None
        regs.update(range(ends[0], ends[-1] + 1))
    return frozenset(regs)


LR, PC, SP = 14, 15, 13


def stack_change(mnemonic, operands):
    """(bytes, registers) by which an instruction moves sp down (negative: up) and the registers
    it saves or restores there, None if it does not write sp, or False if it cannot be read."""
    base = unconditional(mnemonic)
    if base in ("push", "pop") or operands.startswith("sp!,"):
        regs = register_list(operands)
        if not regs or base not in ("push", "stmdb", "stmfd", "pop", "ldm", "ldmia", "ldmfd"):
            return False
        return (4 if base in ("push", "stmdb", "stmfd") else -4) * len(regs), regs
    m = re.fullmatch(r"(\w+), \[sp, #-4\]!", operands)
    if base == "str" and m:
        return 4, {REGISTER_NAMES[m.group(1)]}
    m = re.fullmatch(r"(\w+), \[sp\], #4", operands)
    if base == "ldr" and m:
        return -4, {REGISTER_NAMES[m.group(1)]}
    m = re.fullmatch(r"sp, (?:sp, )?#(\d+)", operands)
    if base in ("sub", "subw", "add", "addw") and m:
        return int(m.group(1)) * (1 if base.startswith("sub") else -1), set()
    writes = re.match(r"sp\b", operands) and base not in ("cmp", "cmn", "tst", "teq") and not base.startswith("st")
    if writes or re.search(r"\[sp[^\]]*\]!|\[sp\],", operands) or base == "msr" and re.search("SP|CONTROL", operands.upper()):
        return False
    return None


def on_stack(operands):
    """Whether an instruction names memory at sp."""
    return "[sp" in operands or operands.startswith("sp,")


def frame_errors(body, start, end, targets):
    """The function returns, and tail calls, with the lr it was entered with. It may leave lr and
    sp alone. Otherwise:

    - every instruction that lowers sp is in the prologue: before any branch, call or branch
      target, the first one a save of lr, and none that raises sp between them;
    - before each exit the instructions that raise sp, in one straight line, undo the whole
      frame, and the last one loads pc (the exit) or lr (directly before it);
    - a store through sp stays in the frame, below the saved lr. This also holds without a frame.
      Stores through other registers are not followed.
    """
    errors = []
    changes = [stack_change(m, o) for _, m, o in body]
    for n, change in enumerate(changes):
        if change is False:
            errors.append(f"{body[n][0]:#x}: {body[n][1]} {body[n][2]} changes sp in an unknown way")
    if errors:
        return errors
    conditional = [bool(split(m)[1]) for _, m, _ in body]
    exits = []
    for n, (at, m, o) in enumerate(body):
        base = unconditional(m)
        leaves = direct(m, o) and base not in ("bl", "blx") and (t := TARGET.search(o)) \
            and not start <= int(t.group(1), 16) < end
        if base == "bx" and o == "lr" or leaves or changes[n] and PC in changes[n][1]:
            exits.append(n)
    lowers = [n for n, c in enumerate(changes) if c and c[0] > 0]
    raises = {n for n, c in enumerate(changes) if c and c[0] < 0}
    size = sum(changes[n][0] for n in lowers)
    last, limit = -1, size
    if lowers:
        last = lowers[-1]
        saves = [n for n in lowers if changes[n][1] & {LR, PC}]
        straight = not any(at in targets for at, _, _ in body[:last + 1]) and not any(
            conditional[n] or transfers(*body[n][1:]) for n in range(last + 1))
        early = any(LR in names(o) or on_stack(o) and n not in lowers
                    for n, (_, _, o) in enumerate(body[:last]) if n != lowers[0])
        raised = any(n < last for n in raises)
        if not straight or early or raised or saves not in ([], lowers[:1]):
            return [f"{body[last][0]:#x}: {body[last][1]} {body[last][2]} lowers sp outside a prologue that saves lr first"]
        limit = size - 4 if saves else size
    for at, m, o in body[last + 1:]:
        if not unconditional(m).startswith("st") or not on_stack(o):
            continue
        k = re.search(r"\[sp(?:, #(\d+))?\]$", o)
        width = {"strb": 1, "strh": 2, "strd": 8, "strexd": 8}.get(unconditional(m), 4)
        if not k or int(k.group(1) or 0) + width > limit:
            errors.append(f"{at:#x}: {m} {o} may overwrite the saved lr or the caller's stack")
    touched = any(LR in names(o) and not (unconditional(m) == "bx" and o == "lr") or unconditional(m) in ("bl", "blx")
                  for _, m, o in body)
    for n in exits:
        at, m, o = body[n]
        pops = n in raises
        if not lowers and not touched and not pops:
            continue
        k, undone, used = n if pops else n - 1, 0, []
        clean = pops or at not in targets
        while k >= 0 and clean and undone < size:
            alone = k == n or not conditional[n] and not (conditional[k] and k in raises)
            if k != n and (transfers(*body[k][1:]) or on_stack(body[k][2]) and k not in raises) or not alone:
                break
            if k in raises:
                undone -= changes[k][0]
                used.append(k)
            if undone < size:
                clean = body[k][0] not in targets
            k -= 1
        restored = used and used[0] == (n if pops else n - 1) and (pops or LR in changes[used[0]][1])
        saved = lowers and LR in changes[lowers[0]][1]
        raises -= set(used)
        if undone != size or not lowers or not (restored and saved) and (pops or touched):
            errors.append(f"{at:#x}: {m} {o} leaves without restoring the saved lr and sp")
    errors += [f"{body[n][0]:#x}: {body[n][1]} {body[n][2]} raises sp away from an exit" for n in sorted(raises)]
    return errors


def indirect(mnemonic, operands):
    """A branch to an address the code computes: through a register, a table, or a write of pc
    other than a load from the stack (`frame_errors`)."""
    base = unconditional(mnemonic)
    if base in ("blx", "bx") and REG.match(operands):
        return not (base == "bx" and operands.startswith("lr"))
    if stack_change(mnemonic, operands):
        return False
    if base in ("ldm", "ldmia", "ldmdb", "ldmfd", "ldmea", "pop"):
        regs = register_list(operands)
        return bool(regs) and REGISTER_NAMES["pc"] in regs
    return bool(re.match(r"pc\b", operands)) and base not in ("cmp", "cmn", "tst", "teq", "str", "strd", "push")


def table_targets(body, n):
    """The targets of the table branch `body[n]`, from the data the listing shows after it, or
    None if there is none."""
    at, mnemonic, base = body[n]
    data = b""
    for address, m, operands in body[n + 1:]:
        if not m.startswith("."):
            break
        size = {".word": 4, ".short": 2, ".byte": 1}.get(m)
        if size is None or address != at + 4 + len(data):
            return None
        data += b"".join(int(v, 16).to_bytes(size, "little") for v in re.findall(r"0x[0-9a-f]+", operands))
    width = 1 if unconditional(mnemonic) == "tbb" else 2
    if not data or len(data) % width or not base.startswith("[pc,"):
        return None
    return [at + 4 + 2 * int.from_bytes(data[i:i + width], "little") for i in range(0, len(data), width)]


class Image:
    def __init__(self, nm_text, objdump_text, sections):
        self.entries = symbols(nm_text)
        # The first entry of each name (the roots and range marks are unique).
        self.syms = {}
        for name, address, size in self.entries:
            self.syms.setdefault(name, (address, size))
        self.insns = sorted(instructions(objdump_text))
        # [(name, start, end)] of the ELF's allocated sections.
        self.sections = sections
        # The generated table and its rows: one static each, of one path, wholly in `.shared`.
        self.table_errors, self.table = [], []
        for suffix in ("rp1::safety::TABLE", "rp1::safety::OUTPUTS"):
            hits = [e for e in self.entries if e[0].endswith("::" + suffix) and e[2]]
            if len(hits) != 1:
                self.table_errors.append(f"expected one {suffix}, found {[n for n, _, _ in hits]}")
            elif {self.section_of(hits[0][1]), self.section_of(hits[0][1] + hits[0][2] - 1)} != {".shared"}:
                self.table_errors.append(f"{suffix} at {hits[0][1]:#x} is not in .shared")
            else:
                self.table += hits
        if len(self.table) == 2:
            (table, a, n), (rows, b, m) = self.table
            if table.rsplit("::", 1)[0] != rows.rsplit("::", 1)[0] or a < b + m and b < a + n:
                self.table_errors.append(f"{table} and {rows} are not two statics of one module")
        if self.table_errors:
            self.table = []
        self.functions = sorted(
            (a & ~1, a + size & ~1, name)
            for name, a, size in self.entries
            if size and any(start <= a & ~1 < end for _, start, end in self.code_sections())
        )

    def code_sections(self):
        return [s for s in self.sections if s[0] in (".isram", ".text.cold", ".text", ".boot")]

    def ranges(self):
        return [(self.syms[a][0], self.syms[b][0]) for a, b in RESIDENT if a in self.syms and b in self.syms]

    def resident(self, address):
        return any(lo <= address < hi for lo, hi in self.ranges())

    def function_at(self, address):
        for start, end, name in self.functions:
            if start <= address < end:
                return start, end, name
        return None

    def sharing(self, start, end):
        """The functions of another extent that share bytes with start..end."""
        return [name for a, b, name in self.functions if a < end and start < b and (a, b) != (start, end)]

    def in_image(self, high):
        """Whether a section has an address with this high half."""
        return any(start >> 16 <= high <= end - 1 >> 16 for _, start, end in self.sections if start < 0x4000_0000)

    def allowed_data(self, address):
        if address >= 0x4000_0000:
            return True
        floor = self.syms.get(FIXED_FLOOR, (0x2000_C000, 0))[0]
        if address >= floor and address < 0x3000_0000:
            return True
        if self.section_of(address) is None:
            return not (LOCAL_MEMORY[0] <= address < LOCAL_MEMORY[1] or 0x2000_0000 <= address < floor)
        if self.resident(address):
            return True
        for name, start, size in self.entries:
            if size and start <= address < start + size and (
                    (name, start, size) in self.table or name in RESIDENT_DATA
                    and self.section_of(start) == self.section_of(start + size - 1) == RESIDENT_DATA[name]):
                return True
        return False

    def section_of(self, address):
        return next((name for name, start, end in self.sections if start <= address < end), None)


def check(nm_text, objdump_text, sections, read=None, lab=False):
    """(errors, {root: (start, end)}, reached function count). `read(address, size)` returns
    the bytes of the image at an address (for the table)."""
    image = Image(nm_text, objdump_text, sections)
    errors = []
    if len(image.ranges()) != len(RESIDENT):
        errors.append("no resident range symbols")
    isram = image.ranges()[0] if image.ranges() else (0, 0)
    roots = {}
    for name in ROOTS:
        if name not in image.syms:
            # The terminal hook is often inlined into rp1-rt's `finish` (outside the resident
            # part, docs/safety.md §4); the SysTick handlers must exist.
            if name in SYSTICKS:
                errors.append(f"{name} is missing")
            continue
        address, size = image.syms[name]
        address &= ~1
        roots[name] = (address, address + size)
        if name in SYSTICKS and not (isram[0] <= address and address + size <= isram[1]):
            errors.append(f"{name} at {address:#x} is not in the resident ISRAM")
    reached = {}
    todo = list(roots.values())
    while todo:
        start, end = todo.pop()
        if start in reached:
            continue
        reached[start] = end
        if not (image.resident(start) and image.resident(end - 1 if end > start else start)):
            name = (image.function_at(start) or (0, 0, hex(start)))[2]
            errors.append(f"{name} at {start:#x} is reached from a root but is not resident")
        body = [i for i in image.insns if start <= i[0] < end]
        name = (image.function_at(start) or (0, 0, ""))[2]
        for other in image.sharing(start, end):
            errors.append(f"{start:#x}: {name} shares bytes with {other}")
        if THUNK.match(name):
            target = thunk_target(body)
            if target is None:
                errors.append(f"{name} at {start:#x} is not a movw/movt/bx ip thunk")
            else:
                if not image.resident(target):
                    errors.append(f"{start:#x}: {name} leaves the resident part for {target:#x}")
                callee = image.function_at(target)
                if callee and callee[0] == target:
                    todo.append(callee[:2])
                elif callee:
                    errors.append(f"{start:#x}: {name} jumps to {target:#x}, inside {callee[2]}")
                else:
                    errors.append(f"{start:#x}: {name} jumps to {target:#x}, which is in no sized function")
            continue
        starts = {at for at, m, _ in body if known(m)}
        errors += [f"{at:#x}: {m} {o} cannot be read" for at, m, o in body if not readable(m, o)]
        errors += [f"{a[0]:#x}: two instructions in the listing" for a, b in zip(body, body[1:]) if a[0] == b[0]]
        targets = {int(t.group(1), 16) for _, m, o in body if direct(m, o) and (t := TARGET.search(o))}
        table_data = set()
        if start not in starts:
            errors.append(f"{start:#x}: {name} has no instruction at its start")
        for n, (at, mnemonic, operands) in enumerate(body):
            if unconditional(mnemonic) in ("tbb", "tbh"):
                found = table_targets(body, n)
                if found is None:
                    errors.append(f"{at:#x}: table branch {mnemonic} without a readable table")
                    continue
                targets.update(found)
                for target in found:
                    if target not in starts:
                        errors.append(f"{at:#x}: table branch {mnemonic} to {target:#x}, not an instruction of the function")
                for address, m, _ in body[n + 1:]:
                    if not m.startswith("."):
                        break
                    table_data.add(address)
        errors += frame_errors(body, start, end, targets)
        words = {at for at, m, _ in body if m == ".word"} - table_data
        literals = {}
        falls = True
        for n, (at, mnemonic, operands) in enumerate(body):
            base, condition = split(mnemonic)
            if at not in starts:
                continue
            # Alignment after an unconditional exit is not run.
            falls = (falls or at in targets) and bool(condition or not (
                base in ("b", "bx", "udf", "tbb", "tbh") or PC in names(operands) and stack_change(mnemonic, operands)))
            following = body[n + 1][0] if n + 1 < len(body) else end
            if falls and following not in starts:
                errors.append(f"{at:#x}: {mnemonic} {operands} runs into {following:#x}, not an instruction of the function")
            if (PC in names(operands) or base == "adr") and base not in ("tbb", "tbh") and not stack_change(mnemonic, operands):
                m = re.fullmatch(r"(\w+), \[pc(?:, #(-?\d+))?\]", operands)
                word = (at + 4 & ~3) + int(m.group(2) or 0) if m and base == "ldr" else None
                if word in words:
                    literals[at] = REGISTER_NAMES.get(m.group(1)), word
                else:
                    errors.append(f"{at:#x}: {mnemonic} {operands} reads pc other than to load a literal of the function")
            if indirect(mnemonic, operands):
                errors.append(f"{at:#x}: indirect branch {mnemonic} {operands}")
            if base in ("svc", "bkpt", "udf"):
                errors.append(f"{at:#x}: {mnemonic} {operands} raises an exception")
            if direct(mnemonic, operands):
                m = TARGET.search(operands)
                if not m:
                    errors.append(f"{at:#x}: branch without a readable target {mnemonic} {operands}")
                    continue
                target = int(m.group(1), 16)
                if start <= target < end:
                    if target not in starts:
                        errors.append(f"{at:#x}: {mnemonic} to {target:#x}, not an instruction of the function")
                    continue
                if not image.resident(target):
                    errors.append(f"{at:#x}: {mnemonic} leaves the resident part for {target:#x}")
                callee = image.function_at(target)
                if callee and callee[0] != target:
                    errors.append(f"{at:#x}: {mnemonic} to {target:#x}, inside {callee[2]}")
                if callee:
                    todo.append(callee[:2])
                else:
                    errors.append(f"{at:#x}: {mnemonic} to {target:#x}, which is in no sized function")
        code = [i for i in body if i[0] not in table_data]
        built = list(addresses(code, targets, image.in_image))
        values = {at: address for at, _, address in built}
        built += [(at, register, values[word]) for at, (register, word) in literals.items()]
        for at, register, address in built:
            if address is None:
                errors.append(f"{at:#x}: movt of an image address without a movw directly on the way to it")
            elif not image.allowed_data(address):
                if at not in literals:
                    errors.append(
                        f"{at:#x}: addresses {address:#x} in {image.section_of(address) or 'no section'}, not a resident static"
                    )
            elif register is not None:
                for use, first, size in accesses(body, at, register, address):
                    bad = next((a for a in range(first, first + size) if not image.allowed_data(a)), None)
                    if bad is not None:
                        errors.append(
                            f"{use:#x}: addresses {bad:#x} in {image.section_of(bad) or 'no section'}, not a resident static"
                        )
    errors += check_table(image, read)
    if lab:
        placed = (("force_in_isram", ".isram"), ("force_in_shared_sram", ".text"), ("time_force", ".isram"),
                  ("stamp_pair_cost", ".isram"))
        for name, section in placed:
            hit = [a for n, a, size in image.entries if n.endswith("::" + name) and size]
            if len(hit) != 1 or image.section_of(hit[0] & ~1) != section:
                errors.append(f"lab: {name} is not one function in {section}")
    return errors, roots, len(reached)


def check_table(image, read):
    """The table and its rows are placed (`Image`), and the table's address words point into the
    rows, at least one of them."""
    errors = list(image.table_errors)
    if image.table and read:
        (_, table, table_size), (_, rows, rows_size) = image.table
        words = [struct.unpack("<I", read(table + o, 4))[0] for o in range(0, table_size - table_size % 4, 4)]
        for n, word in enumerate(words):
            if image.section_of(word) and not rows <= word < rows + rows_size:
                errors.append(f"TABLE word {4 * n} points to {word:#x} in {image.section_of(word)}, not into OUTPUTS")
        if not any(rows <= word < rows + rows_size for word in words):
            errors.append("no word of TABLE points into OUTPUTS")
    return errors


def tool(*args):
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout


def main():
    elf = sys.argv[1]
    lab = "--lab" in sys.argv[2:]
    nm = tool("arm-none-eabi-nm", "-S", "-C", elf)
    sections = []
    for line in tool("arm-none-eabi-objdump", "-h", elf).splitlines():
        parts = line.split()
        if len(parts) >= 7 and parts[0].isdigit() and int(parts[2], 16) and int(parts[3], 16):
            start = int(parts[3], 16)
            sections.append((parts[1], start, start + int(parts[2], 16)))
    dis = tool("arm-none-eabi-objdump", "-d", "-C", "--disassemble-zeroes", "--no-show-raw-insn", "-M", "force-thumb", elf)
    data = {name: tool("arm-none-eabi-objdump", "-s", "-j", name, elf) for name in (".shared",)}

    def read(address, size):
        raw = b""
        for line in data[".shared"].splitlines():
            parts = line.split()
            if not parts or not re.fullmatch(r"[0-9a-f]{8}", parts[0]):
                continue
            base = int(parts[0], 16)
            chunk = bytes.fromhex("".join(p for p in parts[1:5] if re.fullmatch(r"[0-9a-f]{2,8}", p)))
            if base <= address < base + len(chunk) or raw:
                raw += chunk[max(0, address - base):]
            if len(raw) >= size:
                return raw[:size]
        return raw.ljust(size, b"\0")

    errors, roots, reached = check(nm, raw_insn(dis), sections, read, lab)
    for e in errors:
        print("SAFETY_STATIC_FAIL", e)
    sizes = " ".join(f"{n}={hi - lo}" for n, (lo, hi) in roots.items())
    print(f"SAFETY_STATIC ok={int(not errors)} reached={reached} {sizes}")
    sys.exit(1 if errors else 0)


def raw_insn(text):
    """objdump without raw bytes, rewritten to the form INSN reads (a placeholder opcode)."""
    out = []
    for line in text.splitlines():
        m = re.match(r"^\s*([0-9a-f]+):\s+(\S.*)$", line)
        out.append(f"{m.group(1)}:\t0000 \t{m.group(2)}" if m else line)
    return "\n".join(out)


if __name__ == "__main__":
    main()
