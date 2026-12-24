#!/usr/bin/env python3
"""Judge one boot of lab/client-crash.

usage: verify.py UART0 CONSOLE

UART0 is the firmware's log and CONSOLE the output of `client-crash run`, each cut to the one
boot. It prints one line, `CRASH_VERDICT result=PASS|FAIL|UNDECIDED ...`, and exits 0, 1 or 2.
UNDECIDED means that the run did not produce the case, so it shows nothing either way. The pass
lines and what they leave open are in README.md.
"""
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from labverify import U32, clean, fields, require, strip_printk  # noqa: E402

KILLS = 2_000
BATCH = 4
MAX_LIFE_US = 3_000
# A kill counts as loaded if its client had finished a round: a send if the ring had room, a
# receive, a block write and, for every fourth block, a call.
CALL_EVERY = 4
LOADED = 0.9
# Kills that must have hit each step of a round.
STEPS = ("send", "recv", "block", "call")
STEP_KILLS = 20
# From the kill to the successor's first endpoint. More than this is not "at once".
HANDOVER_P50_US = 1_000
GAP = 2
LINES = ("CRASH_BEGIN", "CRASH_KILLS", "CRASH_LINUX", "CRASH_RP1", "CRASH_REPLAY",
         "CRASH_CONTROL_CLIENT", "CRASH_CONTROL", "CRASH_END")


class Undecided(ValueError):
    pass


def text(path):
    return strip_printk(clean(Path(path).read_bytes()))


def lines(body):
    """{name: fields} of the run's lines, which occur once each and in order. Only the control's
    successor, after CRASH_REPLAY, may report an error."""
    found = []
    for line in body.splitlines():
        at = re.search(r"\bCRASH_[A-Z0-9_]+(?= |$)", line)
        if at is None:
            continue
        if at[0] == "CRASH_ERROR":
            require("CRASH_REPLAY" in [name for name, _ in found], line[at.start():])
            continue
        row = fields(line[at.end():])
        require(at[0] == "CRASH_CONTROL_CLIENT" or not any(value.startswith("-") for value in row.values()),
                f"a negative number: {line[at.start():]}")
        found.append((at[0], row))
    names = [name for name, _ in found]
    require(names == list(LINES), f"expected the lines {' '.join(LINES)}, got {' '.join(names) or 'none'}")
    return {name: {key: value if name == "CRASH_CONTROL_CLIENT" else int(value)
                   for key, value in row.items()} for name, row in found}


def judge(uart0, console):
    boots = re.findall(r"\bPLAT_INIT ok=(\d)", text(uart0))
    require(boots == ["1"], f"expected one PLAT_INIT ok=1, got {boots}")
    row = lines(text(console))
    begin, kills, linux, rp1, replay, control = (row[f"CRASH_{name}"] for name in (
        "BEGIN", "KILLS", "LINUX", "RP1", "REPLAY", "CONTROL"))

    require(begin["epoch"] == 2, f"epoch={begin['epoch']}: not the first start after the loader")
    require(begin["batch"] == BATCH and begin["max_life_us"] == MAX_LIFE_US,
            f"another client: batch={begin['batch']} max_life_us={begin['max_life_us']}")
    require(kills["kills"] == begin["kills"], f"{kills['kills']} of {begin['kills']} kills")
    require(kills["open"] + sum(kills[step] for step in STEPS) == kills["kills"], "the steps do not add up")
    require(kills["loaded"] <= kills["kills"], f"loaded={kills['loaded']}")
    require(kills["handover_p50_us"] <= kills["handover_max_us"], "the median handover is above the longest")

    # RP1's view.
    require(rp1["faults"] == 0 and rp1["kind"] == 0,
            f"RP1 fault kind={rp1['kind']} expected={rp1['expected']} got={rp1['got']} count={rp1['faults']}")
    require(rp1["max_repeat"] <= BATCH, f"max_repeat={rp1['max_repeat']}")
    # Nothing lost and nothing invented, on either way.
    require(rp1["next"] == linux["sent"], f"RP1 has {rp1['next']} of {linux['sent']} messages")
    require(rp1["received"] == linux["sent"] + rp1["repeats"],
            f"received={rp1['received']} sent={linux['sent']} repeats={rp1['repeats']}")
    require(linux["got"] == rp1["received"], f"got={linux['got']} of {rp1['received']} replies")
    # A client repeats a batch only after one that was killed in a send, and misses replies only
    # after ones that were killed in a receive.
    require(rp1["repeats"] <= BATCH * kills["send"], f"repeats={rp1['repeats']} after {kills['send']} kills in a send")
    for name in ("missed", "max_missed"):
        require(linux[name] <= BATCH * kills["recv"], f"{name}={linux[name]} after {kills['recv']} kills in a receive")
    require(rp1["clients"] <= kills["kills"] + 1, f"clients={rp1['clients']}")
    # RP1 knows a client by its first batch, and a round has a block.
    require(rp1["received"] >= BATCH * rp1["clients"], f"received={rp1['received']} from {rp1['clients']} clients")
    require(linux["blocks"] >= kills["loaded"], f"blocks={linux['blocks']} loaded={kills['loaded']}")
    # Only a client that was killed in a call leaves one that Linux does not count, one each, and
    # only such a call can meet its successor's open block.
    left = rp1["calls"] - linux["calls"]
    require(0 <= left <= kills["call"], f"calls: RP1 {rp1['calls']}, Linux {linux['calls']}")
    # Every fourth block has a call, unless its client was killed between the two or in the call.
    due = linux["blocks"] // CALL_EVERY
    require(rp1["calls"] <= due <= linux["calls"] + kills["block"] + kills["call"],
            f"calls: RP1 {rp1['calls']}, Linux {linux['calls']}, for {linux['blocks']} blocks")
    require(rp1["open_blocks"] <= left, f"open_blocks={rp1['open_blocks']} calls left={left}")

    # The control. An old HEAD hides one batch, and RP1 has to see the gap.
    require((replay["head"] - replay["old"]) % U32 == BATCH, f"replay {replay['old']} for {replay['head']}")
    require(control["faults"] >= 1, "RP1 did not catch the replayed HEAD")
    # RP1 looked before the replay, so it saw an index step back instead.
    require(control["kind"] == GAP, f"control fault kind={control['kind']}", Undecided)
    require(control["expected"] == linux["sent"] and control["got"] == linux["sent"] + BATCH,
            f"control expected={control['expected']} got={control['got']} after {linux['sent']}")

    require(kills["kills"] >= KILLS, f"kills={kills['kills']}, need {KILLS}", Undecided)
    require(kills["loaded"] >= LOADED * kills["kills"], f"loaded={kills['loaded']}", Undecided)
    require(rp1["clients"] >= kills["loaded"], f"clients={rp1['clients']} loaded={kills['loaded']}", Undecided)
    # What the loaded clients must have done at least. `clients` above covers the messages.
    checked = linux["got"] - linux["missed"]
    require(checked >= BATCH * kills["loaded"], f"checked={checked} replies, loaded={kills['loaded']}", Undecided)
    require(linux["calls"] >= kills["loaded"] // CALL_EVERY, f"calls={linux['calls']} loaded={kills['loaded']}", Undecided)
    for step in STEPS:
        require(kills[step] >= STEP_KILLS, f"{step}={kills[step]} kills, need {STEP_KILLS}", Undecided)
    require(kills["handover_p50_us"] <= HANDOVER_P50_US, f"handover_p50_us={kills['handover_p50_us']}", Undecided)
    return (f"kills={kills['kills']} loaded={kills['loaded']} sent={linux['sent']} repeats={rp1['repeats']} "
            f"missed={linux['missed']} calls_left={left} handover_p50_us={kills['handover_p50_us']} "
            f"handover_max_us={kills['handover_max_us']} claim=integration")


def main(args):
    if len(args) != 2:
        print(__doc__, file=sys.stderr)
        return 64
    try:
        detail = judge(*args)
    except Undecided as error:
        print(f"CRASH_VERDICT result=UNDECIDED reason={error}")
        return 2
    except KeyError as error:
        print(f"CRASH_VERDICT result=FAIL reason=a line lacks {error}")
        return 1
    except (OSError, ValueError) as error:
        print(f"CRASH_VERDICT result=FAIL reason={error}")
        return 1
    print(f"CRASH_VERDICT result=PASS {detail}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
