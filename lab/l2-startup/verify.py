#!/usr/bin/env python3
"""Judge one row of lab/l2-startup from the text of one boot.

usage: verify.py h1 OWNER UART0 CONSOLE
       verify.py h2 UART0 CONSOLE
       verify.py h5 CONSOLE
       verify.py killed CONSOLE

UART0 is the firmware's log and CONSOLE the output of the Linux commands, each cut to the one
boot. OWNER is the core with the vector: 0 (`l2-startup-poll`) or 1 (`l2-startup-wake`).

It prints one line, `L2_VERDICT row=... result=PASS|FAIL|UNDECIDED ...`, and exits 0, 1 or 2.
UNDECIDED means that the run did not produce the case (for example the client started before the
timeout it should follow), so it shows nothing either way. README.md has the pass lines.
"""
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from labverify import clean, fields, require, strip_printk  # noqa: E402

# `l2-startup join` may return this long after its deadline.
LATE_US = 1_000_000
H5 = [
    ("3", "2", "Restarted", "Restarted"),
    ("4", "2", "Restarted", "Restarted"),
    ("4", "4", "TakeoverUnproven", "Restarted"),
]


class Undecided(ValueError):
    pass


def text(path):
    return strip_printk(clean(Path(path).read_bytes()))


def marked(body, marker):
    """The fields of each line that holds `marker`, from the marker on."""
    return [fields(line[at.start():]) for line in body.splitlines()
            if (at := re.search(rf"\b{re.escape(marker)} (?=\w+=)", line))]


def one(body, marker):
    found = marked(body, marker)
    require(len(found) == 1, f"expected one {marker} line, found {len(found)}")
    return found[0]


def expect(row, name, **want):
    for key, value in want.items():
        require(row.get(key) == value, f"{name} {key}={row.get(key)}, expected {value}")


def boot(uart0):
    expect(one(uart0, "PLAT_INIT"), "PLAT_INIT", ok="1")


def console(path):
    body = text(path)
    error = re.search(r"\bL2_ERROR .*", body)
    require(error is None, error and error[0])
    return body


def generation(result):
    match = re.fullmatch(r"Ok\(([1-9]\d*)\)", result)
    require(match and int(match[1]) % 2 == 0, f"enable result {result}")
    return match[1]


def h1(owner, uart0, console_path):
    require(owner in ("0", "1"), f"owner {owner}")
    log, body = text(uart0), console(console_path)
    boot(log)
    posted, row = one(body, "H1_IGNORED"), one(body, "H1")
    for name, seen in (("H1_IGNORED", posted), ("H1", row)):
        expect(seen, name, owner=owner, status_at_ignore="0", terminal="0")
        require(int(seen["ignored_delta"]) >= 1, f"{name} ignored_delta={seen['ignored_delta']}")
    request = int(posted["request"], 16)
    require(request >> 15 == 0x52518000 >> 15, f"request {request:#x} is not the bad one")
    expect(row, "H1", enable_calls="1", ready="1")
    enable = one(log, "H1")
    expect(enable, "firmware H1", call="1", status="1")
    expect(one(body, "PING_READY"), "PING_READY", mode=("poll", "wake")[int(owner)],
           generation=generation(enable["result"]))
    # The observer did not catch the normal client's own post or arm.
    require(row["first_scan"] == "0", f"first_scan={row['first_scan']}", Undecided)
    require(row["ticket"] != "0", "ticket=0", Undecided)
    require(int(row["ticket"]) % 2 == 1, f"ticket={row['ticket']} is not armed")
    expect(row, "H1", seq=row["ticket"], ack=row["ticket"])
    require(int(row["irq_delta"]) >= 1 and row["irq_us"] != "none", f"irq_delta={row['irq_delta']}")
    require(int(row["irq_us"]) < int(row["deadline_us"]),
            f"irq_us={row['irq_us']}, deadline_us={row['deadline_us']}")
    return (f"owner={owner} ignored_delta={row['ignored_delta']} ticket={row['ticket']} "
            f"irq_us={row['irq_us']} result_generation={generation(enable['result'])}")


def h2(uart0, console_path):
    log, body = text(uart0), console(console_path)
    boot(log)
    calls = marked(log, "H2")
    require([c["call"] for c in calls] == [str(n + 1) for n in range(len(calls))] and calls,
            f"H2 calls {[c.get('call') for c in calls]}")
    *timeouts, last = calls
    for call in timeouts:
        expect(call, f"call {call['call']}", result="Wait(Timeout)", status="0")
    if last["result"].startswith("Wait(Timeout)") and last["status"] == "0":
        raise Undecided("no client reached the image")
    require(last["status"] == "1", f"call {last['call']} status={last['status']}")
    ready = generation(last["result"])
    require(timeouts, "the client started before the first timeout", Undecided)
    require(len(timeouts) == 1, f"the client started after {len(timeouts)} timeouts", Undecided)
    expect(one(body, "PING_READY"), "PING_READY", mode="poll", generation=ready)
    return f"calls={len(calls)} result_generation={ready}"


def h5(console_path):
    body = console(console_path)
    expect(one(body, "PING_READY"), "PING_READY", mode="poll")
    rows, held = marked(body, "H5"), marked(body, "H5_HELD")
    require(len(rows) == len(held) == len(H5), f"{len(rows)} H5 and {len(held)} H5_HELD lines")
    for row, after, (epoch, boot_epoch, fresh, old) in zip(rows, held, H5):
        name = f"epoch={epoch} boot={boot_epoch}"
        expect(row, name, epoch=epoch, boot=boot_epoch, status="1", fresh=fresh, old=old)
        expect(after, f"{name} held", epoch=epoch, boot=boot_epoch, status="1", changed="0")
    expect(one(body, "RP1_STATUS"), "RP1_STATUS", epoch="4", shm="Ready")
    return f"steps={len(rows)}"


def killed(console_path):
    body = console(console_path)
    require(not marked(body, "PING_READY"), "the link was started in this boot")
    expect(one(body, "KILLED_STARTER"), "KILLED_STARTER", owner="1", request="0x0", status="0")
    join = one(body, "JOIN")
    expect(join, "JOIN", owner="1", result="TakeoverUnproven", requests="0x0", request="0x0", status="0")
    deadline, elapsed = int(join["deadline_us"]), int(join["elapsed_us"])
    require(elapsed >= deadline, f"returned {deadline - elapsed} us before the deadline")
    require(elapsed <= deadline + LATE_US, f"returned {elapsed - deadline} us after the deadline")
    return f"deadline_us={deadline} elapsed_us={elapsed}"


ROWS = {"h1": (h1, 3), "h2": (h2, 2), "h5": (h5, 1), "killed": (killed, 1)}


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
