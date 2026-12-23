#!/usr/bin/env python3
"""Judge one row of lab/l2-startup from the text of one boot.

usage: verify.py h1 OWNER UART0 CONSOLE
       verify.py h2 UART0 CONSOLE
       verify.py h5 CONSOLE
       verify.py killed CONSOLE
       verify.py posted CONSOLE
       verify.py attach CONSOLE

UART0 is the firmware's log and CONSOLE the output of the Linux commands, each cut to the one
boot. OWNER is the core with the vector: 0 (`l2-startup-poll`) or 1 (`l2-startup-wake`).

It prints one line, `L2_VERDICT row=... result=PASS|FAIL|UNDECIDED ...`, and exits 0, 1 or 2.
UNDECIDED means that the run did not produce the case or did not catch the evidence, so it shows
nothing either way. `claim=` in a PASS line names evidence that is weaker than the property: what
it leaves open is in README.md, with the pass lines.
"""
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from labverify import clean, fields, require, strip_printk  # noqa: E402

# The timeout of every client here.
DEADLINE_US = 10_000_000
# `l2-startup join` normally returns within this after its deadline. A later return can be the
# scheduler's doing, so it decides nothing.
LATE_US = 1_000_000
# Per vector owner: the client's mode, the bad request (tag, bit 15, required caps) and the
# request that the normal client posts.
H1 = {"0": ("poll", "0x52518003", "0x5251000b"), "1": ("wake", "0x52518007", "0x5251000f")}
H5 = [
    ("3", "2", "Restarted", "Restarted"),
    ("4", "2", "Restarted", "Restarted"),
    ("4", "4", "TakeoverUnproven", "Restarted"),
]
# A client rings for a posted request within its first poll steps. RP1 then only sets up its
# window, so a later Ready can be another event's doing and decides nothing.
POSTED_US = 1_000_000
# The two directions of row attach, in the order of the run, and the wait that shows RP1 asleep.
ATTACH_SIDES = ("tx", "credit")
QUIET_US = 3_000_000
# RP1 rearms within microseconds of a doorbell, and the client looks every 100 us. The bound is 50
# of those looks and 1/200 of the 1 s heartbeat, which can also wake RP1.
WAKE_US = 5_000


class Undecided(ValueError):
    pass


def text(path):
    return strip_printk(clean(Path(path).read_bytes()))


def markers(body, *names):
    """[(name, fields)] of the lines that hold one of `names`, in the order of the text. A field
    may occur once in a line."""
    out = []
    for line in body.splitlines():
        at = re.search(rf"\b({'|'.join(names)}) (?=\w+=)", line)
        if at:
            keys = re.findall(r"(?<!\S)(\w+)=", line[at.end():])
            require(len(keys) == len(set(keys)), f"{at[1]} repeats a field")
            out.append((at[1], fields(line[at.end():])))
    return out


def sequence(body, *names):
    """The fields of the lines `names`, which occur exactly once each and in this order (a name
    that is listed twice occurs twice)."""
    found = markers(body, *dict.fromkeys(names))
    require([name for name, _ in found] == list(names),
            f"expected the lines {' '.join(names)}, got {' '.join(name for name, _ in found) or 'none'}")
    return [row for _, row in found]


def expect(row, name, **want):
    for key, value in want.items():
        require(row.get(key) == value, f"{name} {key}={row.get(key)}, expected {value}")


def booted(path):
    body = text(path)
    boots = re.findall(r"\bPLAT_INIT ok=(\d)", body)
    require(boots == ["1"], f"expected one PLAT_INIT ok=1, got {boots}")
    return body


def console(path):
    body = text(path)
    error = re.search(r"\bL2_ERROR .*", body)
    require(error is None, error and error[0])
    missed = re.search(r"\bL2_MISSED .*", body)
    require(missed is None, missed and missed[0], Undecided)
    return body


def generation(result):
    match = re.fullmatch(r"Ok\(([1-9]\d*)\)", result)
    require(match and int(match[1]) % 2 == 0, f"start result {result}")
    return match[1]


def started(startup, ready, mode):
    """The generation of the one normal start, from `ping-client`'s two lines."""
    expect(ready, "PING_READY", mode=mode, generation=generation(startup["result"]))
    return ready["generation"]


def h1(owner, uart0, console_path):
    require(owner in H1, f"owner {owner}")
    mode, bad, normal = H1[owner]
    log, body = booted(uart0), console(console_path)
    posted, startup, ready, row = sequence(body, "H1_IGNORED", "PING_STARTUP", "PING_READY", "H1")
    for name, seen in (("H1_IGNORED", posted), ("H1", row)):
        expect(seen, name, owner=owner, status_at_ignore="0", terminal="0")
        require(int(seen["ignored_delta"]) >= 1, f"{name} ignored_delta={seen['ignored_delta']}")
    expect(posted, "H1_IGNORED", request=bad)
    ready_generation = started(startup, ready, mode)
    [enable] = sequence(log, "H1")
    expect(enable, "firmware H1", call="1", result=f"Ok({ready_generation})", status="1")
    expect(row, "H1", enable_calls="1", posted=normal, ready="1")
    # The observer missed the ticket, or the client saw Ready without its interrupt.
    ticket = row["ticket"]
    require(ticket != "0" and row["seq"] == ticket and row["early"] != "none",
            f"ticket={ticket} seq={row['seq']} early={row['early']}", Undecided)
    require(int(ticket) % 2 == 1, f"ticket={ticket} is not armed")
    # Another interrupt since the spawn: the later ones cannot be told apart.
    require(row["early"] == "0", f"early={row['early']}", Undecided)
    require(int(row["irq_delta"]) >= 1 and row["irq_us"] != "none",
            f"no interrupt for ticket {ticket} by the client's deadline")
    # Counted from the spawn, so the client's own deadline is somewhat later.
    require(int(row["irq_us"]) < DEADLINE_US, f"irq_us={row['irq_us']}", Undecided)
    return (f"owner={owner} ignored_delta={row['ignored_delta']} ticket={ticket} ack={row['ack']} "
            f"irq_us={row['irq_us']} generation={ready_generation}")


def h2(uart0, console_path):
    log, body = booted(uart0), console(console_path)
    gate, startup, ready = sequence(body, "H2_GATE", "PING_STARTUP", "PING_READY")
    expect(gate, "H2_GATE", timeouts="1", request="0x0", status="0")
    ready_generation = started(startup, ready, "poll")
    first, second = sequence(log, "H2", "H2")
    expect(first, "firmware H2", call="1", result="Wait(Timeout)", status="0")
    expect(second, "firmware H2", call="2", result=f"Ok({ready_generation})", status="1")
    return f"calls=2 generation={ready_generation}"


def h5(console_path):
    body = console(console_path)
    startup, ready, start, *steps, status = sequence(
        body, "PING_STARTUP", "PING_READY", "H5_START", *["H5", "H5_HELD"] * len(H5), "RP1_STATUS")
    held_generation = started(startup, ready, "poll")
    expect(start, "H5_START", generation=held_generation, changed="0")
    for row, after, (epoch, boot, fresh, old) in zip(steps[::2], steps[1::2], H5):
        name = f"epoch={epoch} boot={boot}"
        expect(row, name, epoch=epoch, boot=boot, status="1", fresh=fresh, old=old)
        expect(after, f"{name} held", epoch=epoch, boot=boot, status="1", changed_step="0",
               changed_fresh="0", changed_old="0", doorbell="0")
    expect(status, "RP1_STATUS", epoch="4", shm="Ready", shm_generation=held_generation)
    return f"steps={len(H5)} generation={held_generation} claim=final-words,latched-doorbell"


def killed(console_path):
    body = console(console_path)
    require(not markers(body, "PING_STARTUP", "PING_READY"), "the link was started in this boot")
    dead, join = sequence(body, "KILLED_STARTER", "JOIN")
    expect(dead, "KILLED_STARTER", owner="1", request="0x0", status="0")
    expect(join, "JOIN", owner_before="1", result="TakeoverUnproven", deadline_us=str(DEADLINE_US),
           requests="0x0", owners="0x1", owner_after="1", request="0x0", status="0")
    elapsed = int(join["elapsed_us"])
    require(elapsed >= DEADLINE_US, f"returned {DEADLINE_US - elapsed} us before the deadline")
    require(elapsed <= DEADLINE_US + LATE_US, f"returned {elapsed - DEADLINE_US} us after the deadline",
            Undecided)
    return f"elapsed_us={elapsed} claim=sampled samples={join['samples']} max_gap_us={join['max_gap_us']}"


def posted(console_path):
    body = console(console_path)
    require(not markers(body, "PING_STARTUP", "PING_READY"), "the link was started in this boot")
    dead, quiet, join = sequence(body, "KILLED_STARTER", "POSTED_QUIET", "JOIN")
    request = dead["request"]
    require(re.fullmatch(r"0x5251[0-9a-f]{4}", request), f"KILLED_STARTER request={request}")
    expect(dead, "KILLED_STARTER", owner="1", status="0")
    expect(quiet, "POSTED_QUIET", request=request, status="0")
    require(int(quiet["quiet_us"]) >= QUIET_US, f"quiet_us={quiet['quiet_us']}")
    result = generation(join["result"])
    expect(join, "JOIN", owner_before="1", deadline_us=str(DEADLINE_US), requests=request,
           owners="0x1", owner_after="1", request=request, status="1")
    elapsed = int(join["elapsed_us"])
    require(elapsed <= POSTED_US, f"Ready after {elapsed} us", Undecided)
    return f"generation={result} elapsed_us={elapsed} request={request}"


def attach(console_path):
    body = console(console_path)
    startup, ready, *steps = sequence(
        body, "PING_STARTUP", "PING_READY", *["ATTACH_DEAD", "ATTACH"] * len(ATTACH_SIDES))
    started(startup, ready, "wake")
    wakes = []
    for dead, row, side in zip(steps[::2], steps[1::2], ATTACH_SIDES):
        ticket = dead["ticket"]
        expect(dead, f"{side} dead", side=side, seq=ticket)
        require(int(ticket) % 2 == 1 and dead["ack"] != ticket, f"{side} ticket={ticket} ack={dead['ack']}")
        require((dead["used"] == "0") == (side == "tx"), f"{side} used={dead['used']}")
        expect(row, side, side=side, ticket=ticket)
        require(int(row["quiet_us"]) >= QUIET_US, f"{side} quiet_us={row['quiet_us']}")
        expect(row, side, woken="1", messages="ok")
        require(int(row["wake_us"]) <= WAKE_US, f"{side} wake_us={row['wake_us']}", Undecided)
        wakes.append(f"{side}_wake_us={row['wake_us']}")
    return " ".join(wakes)


ROWS = {"h1": (h1, 3), "h2": (h2, 2), "h5": (h5, 1), "killed": (killed, 1), "posted": (posted, 1),
        "attach": (attach, 1)}


def main(args):
    if not args or args[0] not in ROWS or len(args) - 1 != ROWS[args[0]][1]:
        print(__doc__, file=sys.stderr)
        return 64
    row = args[0].upper()
    try:
        detail = ROWS[args[0]][0](*args[1:])
    except Undecided as error:
        print(f"L2_VERDICT row={row} result=UNDECIDED reason={error}")
        return 2
    except KeyError as error:
        print(f"L2_VERDICT row={row} result=FAIL reason=a line lacks {error}")
        return 1
    except (OSError, ValueError) as error:
        print(f"L2_VERDICT row={row} result=FAIL reason={error}")
        return 1
    print(f"L2_VERDICT row={row} result=PASS {detail}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
