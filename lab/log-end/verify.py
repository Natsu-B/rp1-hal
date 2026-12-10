#!/usr/bin/env python3
"""Judge one boot of a lab/log-end image from its UART0 capture and two `linux-status` reads.

usage: verify.py VARIANT ROLE UART0 STATUS1 STATUS2

VARIANT is the image's variant (thread-stop, handler-panic, display-fault), ROLE `fix` (the
image under test) or `control` (the same source built before the release, `build-control.sh`).
UART0 is the RP1 log of the boot (with or without the runner's `[time] ` prefixes). STATUS1 and
STATUS2 are the outputs of `linux-status` from the same boot, read at least one second apart
after the capture window (README.md, "Procedure"). The verifier cannot prove that the three
files come from one boot: the epoch check below is a consistency check only, and the procedure
keeps the three files together in that boot's record.

UART0 framing, the only one accepted: the capture's bytes as received, from before power-on.
The boot's bytes start at the `LOG_END_BOOT` marker, which must occur exactly once in the whole
capture (counted on bytes). Before it, on the marker's own line, only one runner prefix (below)
and then a run of NUL bytes may stand: the RP1 UART sends NULs as it comes out of reset (two in
every capture so far), and they cannot end the previous line. Earlier lines (output of the image
that ran before the power cycle) are not judged. From the marker's line on: lines ended by LF
alone (the RP1 log writes no CR; any CR or NUL byte is INVALID). Each line may begin with one runner prefix
`[<time>] ` (`[`, no `]` or LF, `]`, one space), which is removed. The capture ends either
right after the last byte received or with one LF that the capture adds to an unended last line;
only that one LF is dropped. Nothing else is removed or converted: the file is read as bytes,
so other bytes after the control's prefix (a CR, a second LF, a `[junk]` line) make its tail
INVALID.

Witnesses, each required for any verdict but INVALID:
- boot: `LOG_END_BOOT variant=VARIANT epoch=E` and `LOG_END_GO`, once each, in that order; E is
  a positive even number and both status reads show epoch E (the same boot).
- status: every read has one well-formed `RP1_STATUS` line and one well-formed `RP1_CORE` row
  for each core (every field present, numbers where numbers belong). The header's `shm`,
  `pcie` and `scmi` fields must each be one of the forms `linux-status` prints for them (SHM,
  PCIE and SCMI below); their values are not judged.
- holder: one line that begins with the prefix, after LOG_END_GO. No other line holds bytes of
  proc1's message.
- entered and end: in both status reads, proc1 is in the variant's terminal state with its
  reason (thread-stop: Stopped 270; handler-panic: Panicked 0; display-fault: Fault 6). proc1
  reaches that end only after proc0's SysTick saw proc0's main code inside the contested log
  call while proc1 held the log; otherwise it stops with 4 (NO_WITNESS), which is INVALID.
- proc0 alive: proc0 is Running with its beat changed between the reads, or Stopped with
  SURVIVOR_DONE (its log call returned). Stopped with 2 (NO_HOLDER: proc1 never held the log
  within its 1 s, proc0 stopped without logging) is INVALID.

Then, for `fix`, PASS needs all of:
- the prefix line is exactly the prefix (the end left the line cut, and nothing of proc1 follows);
- the next line is exactly `P0-DONE` (proc0's message whole, on a fresh line);
- then `LOG_END_RETURN us=<n> ok=1 entered=1 p1_state=Some(<state>) p1_reason=<reason>` with
  the variant's state and reason and n (the measured log call) at most RETURN_BOUND_US, and
  nothing after it;
- proc0 Stopped with SURVIVOR_DONE in both reads.
Otherwise FAIL (`entered=0` is INVALID: the witness did not hold). For `control`, REPRODUCED
needs the prefix line as the last line of UART0, exactly the prefix (nothing after it but at
most the capture's own line end), and proc0
Running with a changing beat (it runs, its main code waits in the log). If proc0's message came
out, NOT_REPRODUCED; any other tail is INVALID.

INVALID also covers a `panicked`/fault line in UART0. The exit status
is 0 only for PASS and REPRODUCED.
"""
import re
import sys

PREFIX = "P1-PREFIX-0123456789abcdefghijklmnopqrstuv"
SURVIVOR_DONE = 0x600D
NO_HOLDER = 2
NO_WITNESS = 4
# A lab criterion on the measured log call, which ends once the line is in the UART FIFO.
RETURN_BOUND_US = 100_000
ENDS = {
    "thread-stop": ("Stopped", 0x10E),
    "handler-panic": ("Panicked", 0),
    "display-fault": ("Fault", 6),
}
TIME = re.compile(r"^\[[^\]\n]*\] ")
# The forms `linux-status` prints: `ShmState` by Debug, `PcieState` and `ScmiState` by Display.
SHM = r"(?:NotEnabled|Ready|WindowLost|Error\(\d+\))"
PCIE = (r"(?:NotStarted|Initializing|Up|Lost\(monitor2_hi=0x[0-9a-f]{4}\)"
        r"|DetectorOff\((?:arm_fault|spurious_storm|reason=\d+)\)|Unknown\(0x[0-9a-f]{8}\))")
SCMI = r"(?:NotStarted|Serving\(requests=\d+\)|Quarantined|Unknown\(0x[0-9a-f]{8}\))"
STATUS = re.compile(rf"RP1_STATUS epoch=(\d+) shm={SHM} shm_generation=\d+ pcie={PCIE} scmi={SCMI}")
CORE = re.compile(r'RP1_CORE core=([01]) state=([A-Za-z]+) reason=(\d+) line=(\d+) aux=0x([0-9a-f]+) '
                  r'beat=(\d+) file=".*"')
RETURN = re.compile(r"LOG_END_RETURN us=(\d+) ok=([01]) entered=([01]) p1_state=(None|Some\([A-Za-z]+\)) "
                    r"p1_reason=(\d+)")


class Invalid(Exception):
    pass


def require(condition, message):
    if not condition:
        raise Invalid(message)


BOOT_MARKER = b"LOG_END_BOOT"
# What may stand on the marker's line before it: one runner prefix, then the reset's NUL run.
BOOT_LEAD = re.compile(rb"(\[[^\]\n]*\] )?\x00*")


def uart_lines(data):
    """The judged lines of a UART0 capture (bytes, or text for the tests): from the boot marker's
    line on, in the framing above."""
    if isinstance(data, str):
        data = data.encode()
    count = data.count(BOOT_MARKER)
    require(count == 1, f"expected one LOG_END_BOOT in UART0, found {count}")
    marker = data.find(BOOT_MARKER)
    line_start = data.rfind(b"\n", 0, marker) + 1
    lead = BOOT_LEAD.fullmatch(data[line_start:marker])
    require(lead, f"bytes before LOG_END_BOOT on its line: {data[line_start:marker]!r}")
    data = (lead.group(1) or b"") + data[marker:]
    require(b"\r" not in data, "a CR byte in UART0 after LOG_END_BOOT: not the documented capture framing")
    require(b"\x00" not in data, "a NUL byte in UART0 after LOG_END_BOOT: not the documented capture framing")
    lines = data.decode(errors="replace").split("\n")
    # The one LF after the last line, before any prefix is removed.
    if lines[-1] == "":
        lines.pop()
    return [TIME.sub("", line, count=1) for line in lines]


def status(text, name):
    """The epoch and {core: (state, reason, beat)} of one `linux-status` output."""
    rows = [line for line in text.splitlines() if line.startswith("RP1_")]
    headers = [STATUS.fullmatch(line) for line in rows if line.startswith("RP1_STATUS")]
    require(len(headers) == 1 and headers[0], f"{name}: expected one well-formed RP1_STATUS line")
    epoch = int(headers[0].group(1))
    cores = {}
    for line in rows:
        if line.startswith("RP1_CORE"):
            m = CORE.fullmatch(line)
            require(m, f"{name}: malformed core row {line!r}")
            core = int(m.group(1))
            require(core not in cores, f"{name}: core {core} twice")
            cores[core] = (m.group(2), int(m.group(3)), int(m.group(6)))
    require(set(cores) == {0, 1}, f"{name}: cores {sorted(cores)}")
    return epoch, cores


def once(lines, start, name):
    hits = [i for i, line in enumerate(lines) if line.startswith(start)]
    require(len(hits) == 1, f"expected one {name}, found {len(hits)}")
    return hits[0]


def judge(variant, role, uart, status1, status2):
    """(result, detail); result is PASS, FAIL, REPRODUCED, NOT_REPRODUCED or INVALID."""
    try:
        require(variant in ENDS, f"unknown variant {variant}")
        require(role in ("fix", "control"), f"unknown role {role}")
        lines = uart_lines(uart)
        require(not any("panicked" in l or "FAULT" in l for l in lines), "a panic or fault line in UART0")
        boot = once(lines, "LOG_END_BOOT ", "LOG_END_BOOT")
        m = re.fullmatch(rf"LOG_END_BOOT variant={re.escape(variant)} epoch=(\d+)", lines[boot])
        require(m, f"boot line {lines[boot]!r}")
        epoch = int(m.group(1))
        require(epoch > 0 and epoch % 2 == 0, f"boot epoch {epoch} is not a running epoch")
        go = once(lines, "LOG_END_GO", "LOG_END_GO")
        require(go > boot and lines[go] == "LOG_END_GO", f"go line {lines[go]!r}")
        holder = [i for i, l in enumerate(lines) if PREFIX[:10] in l]
        require(len(holder) == 1 and lines[holder[0]].startswith(PREFIX) and holder[0] > go,
                f"expected one line starting with the prefix after LOG_END_GO, found {len(holder)}")
        holder = holder[0]

        epoch1, first = status(status1, "status1")
        epoch2, second = status(status2, "status2")
        require(epoch1 == epoch2 == epoch, f"epochs: boot {epoch}, status {epoch1} and {epoch2}")
        state, reason = ENDS[variant]
        for name, cores in (("status1", first), ("status2", second)):
            require(cores[1][:2] != ("Stopped", NO_WITNESS),
                    f"{name}: proc1 stopped with NO_WITNESS: proc0 was not seen inside its log call")
            require(cores[1][:2] == (state, reason),
                    f"{name}: proc1 {cores[1][0]} {cores[1][1]}, expected {state} {reason}")
        for name, cores in (("status1", first), ("status2", second)):
            require(cores[0][:2] != ("Stopped", NO_HOLDER),
                    f"{name}: proc0 stopped with NO_HOLDER: proc1 was not seen holding the log")
        done = all(c[0][:2] == ("Stopped", SURVIVOR_DONE) for c in (first, second))
        waiting = all(c[0][0] == "Running" for c in (first, second)) and first[0][2] != second[0][2]
        require(done or waiting, f"proc0 {first[0]} then {second[0]}: neither done nor running")

        returned = [i for i, l in enumerate(lines) if l.startswith("LOG_END_RETURN")]
        survivor = [i for i, l in enumerate(lines) if "P0-DONE" in l]
        if role == "control":
            if survivor or returned or done:
                return "NOT_REPRODUCED", "proc0's message came out without the release"
            require(holder == len(lines) - 1 and lines[holder] == PREFIX,
                    "the prefix is not the exact last line of UART0")
            return "REPRODUCED", "proc1 ended holding the log while proc0 waited in it; proc0 runs, its message never came"

        if lines[holder] != PREFIX:
            return "FAIL", f"the cut line holds more than the prefix: {lines[holder]!r}"
        if holder + 1 >= len(lines) or lines[holder + 1] != "P0-DONE":
            return "FAIL", "proc0's message is not the next whole line"
        if len(survivor) != 1 or len(returned) != 1 or returned[0] != holder + 2:
            return "FAIL", "P0-DONE or LOG_END_RETURN missing, repeated or out of order"
        r = RETURN.fullmatch(lines[returned[0]])
        require(r, f"LOG_END_RETURN {lines[returned[0]]!r}")
        us, ok, entered, p1_state, p1_reason = r.groups()
        require(entered == "1", "proc0 was not seen inside its log call")
        if returned[0] != len(lines) - 1:
            return "FAIL", "UART0 continues after LOG_END_RETURN"
        if ok != "1":
            return "FAIL", "proc0's log call returned an error"
        if p1_state != f"Some({state})" or int(p1_reason) != reason:
            return "FAIL", f"proc0 saw proc1 {p1_state} {p1_reason}"
        if int(us) > RETURN_BOUND_US:
            return "FAIL", f"proc0's log call took {us} us"
        if not done:
            return "FAIL", "proc0 did not stop with SURVIVOR_DONE"
        return "PASS", f"proc0's call returned after {us} us"
    except Invalid as error:
        return "INVALID", str(error)


def main(argv):
    if len(argv) != 6:
        print(__doc__.splitlines()[2], file=sys.stderr)
        return 2
    variant, role = argv[1], argv[2]
    with open(argv[3], "rb") as f:
        uart = f.read()
    statuses = [open(path, errors="replace").read() for path in argv[4:6]]
    result, detail = judge(variant, role, uart, *statuses)
    print(f"LOG_END_VERDICT variant={variant} role={role} result={result} detail={detail!r}")
    return 0 if result in ("PASS", "REPRODUCED") else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
