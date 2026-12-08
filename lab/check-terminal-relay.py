#!/usr/bin/env python3
"""Check that a vector owner's unchanged terminal relay stays in ISRAM.

`TerminalRelay::relay` and `VectorOwner::pulse_terminals` are inlined into the `#[isram]`
service loop, which then compares the two terminal epochs and calls the cold
`pulse_new_terminals` only when one changed. In the `.isram` disassembly this check requires:

- an ISRAM function calls `pulse_new_terminals` (the comparison is in an ISRAM loop);
- that function makes no call that leaves ISRAM to the relay's hot code (`status::terminal`,
  `observed_epochs`, `pulse_terminals`, `TerminalRelay::relay`);
- a conditional branch in it guards the call, and from its other edge (epochs equal) a path
  reaches a `wfe` or a branch back to the loop without calling `pulse_new_terminals`,
  `TerminalRelay::count` or any code outside ISRAM (a long-branch thunk or a non-ISRAM address).

The ping baseline probe's per-iteration `Probe::report` is checked the same way as the relay's
hot code: the loop may call only its cold log, not the check itself, outside ISRAM.

    check-terminal-relay.py ELF
"""
import re
import subprocess
import sys

COLD = ("19pulse_new_terminals", "13TerminalRelay5count")
HOT = ("6rp1_rt6status8terminal", "15observed_epochs", "15pulse_terminals", "13TerminalRelay5relay",
       "5Probe6report")
COND = re.compile(r"b(eq|ne|cs|cc|hs|lo|mi|pl|vs|vc|hi|ls|ge|lt|gt|le)|cbn?z")
CALL = re.compile(r"blx?(eq|ne|cs|cc|hs|lo|mi|pl|vs|vc|hi|ls|ge|lt|gt|le)?")


def parse(assembly):
    """Map each ISRAM function to its instructions (address, opcode, target, target symbol)."""
    functions, current = {}, None
    for line in assembly.splitlines():
        header = re.match(r"^([0-9a-f]+) <(.+)>:$", line)
        if header:
            current = functions.setdefault(header[2], [])
            continue
        m = re.match(r"^\s*([0-9a-f]+):\t(\S+)\s*(.*)$", line)
        if m and current is not None:
            target = re.search(r"\b([0-9a-f]+) <([^>+]+)(?:\+0x[0-9a-f]+)?>", m[3])
            current.append((int(m[1], 16), m[2].split(".")[0], int(target[1], 16) if target else None,
                            target[2] if target else None, m[3]))
    return functions


def leaves_isram(functions, symbol):
    return symbol is None or symbol.startswith("__Thumbv7ABSLongThunk") or symbol not in functions


def check(assembly):
    functions = parse(assembly)
    loops = [name for name, body in functions.items() if not name.startswith("__Thumbv7ABSLongThunk")
             and any(CALL.fullmatch(op) and sym and COLD[0] in sym for _, op, _, sym, _ in body)]
    if not loops:
        raise ValueError("no ISRAM function calls pulse_new_terminals: the epoch check is not in ISRAM")
    for name in loops:
        body = functions[name]
        index = {address: i for i, (address, *_) in enumerate(body)}
        for address, op, _, sym, _ in body:
            if CALL.fullmatch(op) and sym and any(h in sym for h in HOT) and leaves_isram(functions, sym):
                raise ValueError(f"{name} calls hot code outside ISRAM at {address:x}: {sym}")

        def first_call(address):
            for _, op, _, sym, _ in body[index[address]:]:
                if CALL.fullmatch(op):
                    return sym
                if op in ("b", "bx", "pop", "ldmia") or COND.fullmatch(op):
                    return None
            return None

        def reaches_wait(start, compare):
            stack, seen = [start], set()
            while stack:
                address = stack.pop()
                if address is None or address in seen or address not in index:
                    continue  # leaves the function: a tail call is not the loop
                seen.add(address)
                i = index[address]
                _, op, target, sym, operands = body[i]
                after = body[i + 1][0] if i + 1 < len(body) else None
                if op == "wfe":
                    return True
                if CALL.fullmatch(op):
                    if not leaves_isram(functions, sym) and not any(c in sym for c in COLD):
                        stack.append(after)
                    continue
                if op == "b" or COND.fullmatch(op):
                    if target is not None and target <= compare and target in index:
                        return True  # back to the loop
                    stack.append(target)
                    if op != "b":
                        stack.append(after)
                    continue
                if op == "bx" or (op in ("pop", "ldmia") and "pc" in operands):
                    continue  # returns: leaves the loop
                stack.append(after)
            return False

        guards = 0
        for i, (address, op, target, _, _) in enumerate(body):
            if not COND.fullmatch(op) or i + 1 >= len(body) or target not in index:
                continue
            after = body[i + 1][0]
            calls = [first_call(edge) for edge in (target, after)]
            pulse = [bool(c and COLD[0] in c) for c in calls]
            if pulse.count(True) != 1:
                continue
            guards += 1
            equal = after if pulse[0] else target
            if not reaches_wait(equal, address):
                raise ValueError(f"{name}: the equal edge of {address:x} leaves ISRAM or pulses")
        if not guards:
            raise ValueError(f"{name}: no epoch comparison guards the pulse_new_terminals call")
    return loops


def main(elf):
    assembly = subprocess.run(["arm-none-eabi-objdump", "-d", "--no-show-raw-insn", "-j", ".isram", elf],
                              check=True, capture_output=True, text=True).stdout
    try:
        loops = check(assembly)
    except ValueError as error:
        print(f"TERMINAL_RELAY_CHECK_FAIL {error}")
        return 1
    print(f"TERMINAL_RELAY_CHECK loops={','.join(loops)} result=PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
