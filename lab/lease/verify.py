#!/usr/bin/env python3
"""Judge the lease rows of one boot (README.md) from RP1's UART0, the Linux client's output and
the ESP32's record of EN.

usage: verify.py life LOG --bundle ID [--rows ROW,...]
       verify.py stop LOG --bundle ID --core owner|monitor
       verify.py end LOG --bundle ID --how HOW
       verify.py control LOG --bundle ID
       verify.py classes FILE...

LOG holds `continuous/` (the runner's UART0 and UART10 captures with the force-boot events, as for
`v7/verify.py`), and per row of `lease run` its output `<row>.txt` and the ESP32's `obs_status` and
`obs_read` pages `esp32-<row>.txt` (`obs_arm N pulse34 2048` before the row, `obs_stop N` after
it). For `end` the client's lines come on the console (UART10), and `esp32.txt` holds the record
from before the client's start to after the next firmware's `LEASE_READY`, or 60 s after a stop
that starts none. ID is `rp1.bundle=` of the staged cmdline.txt. `classes` adds up saved output of
`end`.

Fixed before any run (µs): L = 100,000, S = 5,000, M = 1,000 (from the SysTick's due time to the
later of the `LEASE` load and EN's first SAFE store), SLACK = 50. TOL = 2 is the resolution of a
difference of two 1 µs stamps.

Every trip RP1 printed must be complete (counts, `sum`, no missed trip), hold consecutive ticks
and agree with the client on arm, reason and time. Then:

- M: no tick of the ring later than M (FAIL); the largest M and W are printed.
- Expired: with `feed` the last tick that loaded a new feed of the arm, L < at - feed and FORCE's
  start - feed <= L + S + M; FORCE's start <= L + 2S + 2M after the last landing. A landing lies
  between two looks of proc1: past the bound even if it landed at the second look is FAIL, only
  if at the first is UNDECIDED.
- Disarm: FORCE's start <= S + M after the cancel's landing.
- EN and PWM at the pads: proc1 sampled them at least every SLACK and saw EN low by the end of
  FORCE + SLACK. PWM ran while EN was high (not in `stop-arming`, whose client is stopped before its
  first set-point) and was never high after (at least 1,000 samples).
- ESP32: one pulse of EN per release, in order, as wide as proc1 saw it within 20 µs + 200 ppm.
- No release that no client asked for: the releases of the boot are numbered without a gap, one
  per trial, and in `stop-arming` the client got `refused` although RP1 offered the next arm.
- `kill`: at least 5 last landings in each fifth of S. `hog-short`: the arm held over a gap of 0.4 L
  or more; `hog-long`: it expired in a gap longer than L + 2S + 2M. Trials with another gap do not count;
  at least 20 of each must.
- `records`: 10^6 reads, 10^4 of them of a record in replacement, 10^4 distinct trips, none mixed; the wrong order must
  show 100 mixed records, else the row cannot decide (INVALID).
- `control`: without a lease, EN and PWM still run 5 s after the client's death. If they do not, the
  rows that end a client show nothing (INVALID).
- `stop`: the owner's end gives a trip record (Conditions or PinAudit) and one pulse, which ended
  between the last tick that found the owner running and the end of FORCE. After the monitor's end
  EN is seen low within SLACK, not before it, and Linux reads the record of no or an older arm. The
  client gets `PeerDown` naming the core that stopped.
- `end`: EN high for a second or more before the end, else INVALID. Class a: UART0 has the trip, and
  the bounds above apply. Class b, only for `reboot` and `poweroff`: the client disarmed. Class c: RP1
  ended without a report, so EN's fall says nothing about the lease (UNDECIDED). In every class EN
  shows one pulse, so it never rose again until the next firmware's release. The ESP32's record
  goes on past the next firmware's start where there is one (all but `panic-0`), and for `panic-0`,
  `poweroff` and `poweroff-f` at least 60 s past EN's fall. In `panic-0` nothing resets the board in
  that time, else INVALID: it shows the lease's end last while RP1 runs on beside a dead Linux.

Prints one `LEASE_VERDICT` line per row: PASS (exit 0), FAIL (1), INVALID (2) or UNDECIDED (3); the
exit status is the first of FAIL, INVALID, UNDECIDED that a row has.
"""
import argparse
from collections import Counter
from pathlib import Path
import re
import sys

LAB = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(LAB))
import labverify  # noqa: E402

v7 = labverify.load(LAB / "v7/verify.py", "v7_verify")
safe_outputs = labverify.load(LAB / "safe-outputs/verify.py", "safe_outputs_verify")

L, S, M, SLACK, TOL = 100_000, 5_000, 1_000, 50, 2
CYCLES = 200  # per µs
TICKS, LANDINGS = 64, 32
PWM_PERIOD = 10_000
AFTER = 1_000
ESP_TOL_NS, ESP_PPM = 20_000, 200
EXPIRED, DISARM, LATCH, CONDITIONS, PIN_AUDIT = 1, 2, 3, 4, 6
ARMED, BLOCKED = 3, 5
TRIP_CODES = {"kill": EXPIRED, "pause": EXPIRED, "disarm": DISARM, "interrupt": EXPIRED, "stop-arming": EXPIRED,
              "trip": LATCH, "hog-short": EXPIRED, "hog-long": EXPIRED}
ENDS = {"kill": "killed", "pause": "lost", "disarm": "disarmed", "interrupt": "killed", "stop-arming": "refused",
        "trip": "lost", "hog-short": "killed", "hog-long": "lost"}
COUNTS = {"kill": 100, "pause": 20, "disarm": 20, "interrupt": 10, "stop-arming": 10, "trip": 20,
          "hog-short": 25, "hog-long": 25}
COUNTED = 20  # hog trials whose gap counts
LIFE = (*COUNTS, "records")
HOW = ("panic-0", "panic-5", "reboot", "reboot-f", "poweroff", "poweroff-f")
DISARMS = ("reboot", "poweroff")  # ends that stop the client by a signal first
QUIET_S = 60  # EN's record after its fall, for the ends that start no firmware by themselves
EXITS = {"PASS": 0, "FAIL": 1, "INVALID": 2, "UNDECIDED": 3}
ORDER = ("FAIL", "INVALID", "UNDECIDED", "PASS")


class Verdict(Exception):
    def __init__(self, result, reason):
        super().__init__(reason)
        self.result = result


def need(ok, reason):
    if not ok:
        raise Verdict("INVALID", reason)


def hold(ok, reason):
    if not ok:
        raise Verdict("FAIL", reason)


def since(start, stop):
    """Signed µs from `start` to `stop`, two TIMER low words."""
    return ((stop - start + (1 << 31)) & 0xffff_ffff) - (1 << 31)


def fields(line, tag, keys):
    """The fields of one record: exactly `keys`, in order."""
    parts = line.split()
    need(parts and parts[0] == tag, f"expected {tag}, got {line[:70]!r}")
    found = [part.partition("=") for part in parts[1:]]
    need([f[0] for f in found] == list(keys) and all(f[2] for f in found), f"malformed {line[:90]!r}")
    return {f[0]: f[2] for f in found}


def number(text, base=10):
    need(re.fullmatch("[0-9a-f]+" if base == 16 else "[0-9]+", text), f"not a number: {text!r}")
    return int(text, base)


class Trip:
    """One `LEASE_TRIP` … `LEASE_DONE` block."""

    def __init__(self, lines):
        head = fields(lines[0], "LEASE_TRIP",
                      ("arm", "record", "reason", "low", "high", "missed", "ticks", "landings"))
        head = {key: number(value) for key, value in head.items()}
        self.arm, self.reason = head["arm"], head["reason"]
        self.at = head["high"] << 32 | head["low"]
        ticks, lands = head["ticks"], head["landings"]
        need(ticks <= TICKS and lands <= LANDINGS and len(lines) == ticks + lands + 3, f"arm {self.arm}: lines missing")
        self.ticks = [self.row(line, "LEASE_TICK", 7, 5) for line in lines[1:1 + ticks]]
        self.lands = [self.row(line, "LEASE_LAND", 3, 2) for line in lines[1 + ticks:-2]]
        episode = fields(lines[-2], "LEASE_EPISODE",
                         ("n", "arm", "rise", "fall", "edges", "after", "after_high", "gap"))
        pairs = {key: [number(v) for v in episode[key].split(",")] for key in ("rise", "fall")}
        need(all(len(pair) == 2 for pair in pairs.values()), f"arm {self.arm}: malformed episode")
        self.episode = {key: pairs.get(key) or number(value) for key, value in episode.items()}
        done = fields(lines[-1], "LEASE_DONE", ("arm", "sum"))
        total = sum(head.values()) + sum(map(sum, self.ticks)) + sum(map(sum, self.lands))
        total += sum(sum(v) if isinstance(v, list) else v for v in self.episode.values())
        need(number(done["arm"]) == self.arm and number(done["sum"]) == total % (1 << 32),
             f"arm {self.arm}: the records do not add up")
        need(head["missed"] == 0, f"arm {self.arm}: a trip came during a report")
        hold(head["record"] == self.arm, f"arm {self.arm}: TRIP_ARM names arm {head['record']}")

    @staticmethod
    def row(line, tag, count, hex_from):
        parts = line.split()
        need(len(parts) == count + 1 and parts[0] == tag, f"malformed {line[:90]!r}")
        return tuple(number(p, 16 if i >= hex_from else 10) for i, p in enumerate(parts[1:]))


class Judged:
    """What one trip showed: `m`, `w` µs, `phase` of the last landing in S (0..1), `open`: a landing
    bound its bracket could not decide."""


def judge_trip(trip, reason, pads=True, driven=True):
    out = Judged()
    arm, ticks = trip.arm, trip.ticks
    where = f"arm {arm}"
    hold(trip.reason in ([reason] if isinstance(reason, int) else reason), f"{where}: reason {trip.reason}, want {reason}")
    need(len(ticks) >= L // S + 3, f"{where}: {len(ticks)} ticks recorded")
    at, entry, _, forced, stored, _, state = ticks[-1]
    hold(ticks[-2][6] == arm << 4 | ARMED and state == arm << 4 | BLOCKED,
         f"{where}: states {ticks[-2][6]:x}, {state:x} around the trip")
    # The monitor reads its clock right after the probe's stamp.
    hold(0 <= since(at, trip.at & 0xffff_ffff) <= 20, f"{where}: the record's time is not the trip's")
    need(forced and stored >= forced >= entry, f"{where}: no FORCE in the trip's tick")
    late = [max(t[1], t[2], t[3]) / CYCLES for t in ticks]
    out.m = max(late)
    hold(out.m <= M, f"{where}: a tick took {out.m:.1f} us > M")
    for a, b in zip(ticks, ticks[1:]):
        hold(abs(since(a[0], b[0]) - S) <= M, f"{where}: {since(a[0], b[0])} us between two ticks")
    force = at + (forced - entry) / CYCLES
    out.w = (stored - forced) / CYCLES
    if trip.reason == EXPIRED:
        fed = [b for a, b in zip(ticks, ticks[1:]) if a[5] != b[5] and b[5] >> 4 == arm and b[5] & 0xf]
        need(fed, f"{where}: no feed in the recorded ticks")
        feed_at, word = fed[-1][0], fed[-1][5]
        idle = since(feed_at, at)
        out.idle = idle + force - at
        hold(idle > L - TOL, f"{where}: expired {idle} us after its last feed")
        hold(out.idle <= L + S + M + TOL, f"{where}: FORCE {out.idle:.1f} us after its last feed")
        landing(trip, out, word, force, L + 2 * S + 2 * M)
    elif trip.reason == DISARM:
        landing(trip, out, arm << 4, force, S + M)
    if pads:
        judge_pads(trip, force + out.w, driven)
    out.forced = force + out.w
    return out


def landing(trip, out, word, force, bound):
    """The last landing of `word` before FORCE: FORCE's start is within `bound` of it."""
    where = f"arm {trip.arm}"
    found = [land for land in trip.lands if land[2] == word and since(land[0], int(force)) > 0]
    need(found, f"{where}: proc1 did not see {word:x} land")
    before, after, _ = found[-1]
    # A later word of this arm that a tick should have read is not one.
    unread = [land for land in trip.lands
              if land[2] >> 4 == trip.arm and since(after, land[0]) > 0 and since(land[1], int(force)) > S + M]
    hold(not unread, f"{where}: {len(unread)} words landed and no tick read them")
    frac = force - int(force)
    longest, shortest = since(before, int(force)) + frac, since(after, int(force)) + frac
    out.landed = longest
    hold(shortest <= bound + TOL, f"{where}: FORCE {shortest:.1f} us after the last landing > {bound}")
    out.open = longest > bound + TOL
    at, entry = trip.ticks[0][:2]
    middle = before + since(before, after) // 2 & 0xffff_ffff
    out.phase = (since(at, middle) + entry / CYCLES) % S / S


def judge_pads(trip, forced, driven):
    where, e = f"arm {trip.arm}", trip.episode
    need(e["arm"] == trip.arm, f"{where}: proc1 saw a release of arm {e['arm']}")
    width = since(e["rise"][1], e["fall"][0])
    need(width > 0, f"{where}: EN's edges {e['rise']}, {e['fall']}")
    need(e["gap"] <= SLACK, f"{where}: proc1 did not look at the pads for {e['gap']} us")
    hold(since(int(forced), e["fall"][1]) <= SLACK, f"{where}: EN seen low {since(int(forced), e['fall'][1])} us after FORCE")
    # The first set-point may come up to a feed period after the release.
    if driven and width > 5 * PWM_PERIOD:
        hold(e["edges"] >= width // PWM_PERIOD - 3, f"{where}: {e['edges']} PWM edges in {width} us")
    need(e["after"] >= AFTER, f"{where}: {e['after']} samples after EN fell")
    hold(e["after_high"] == 0, f"{where}: PWM high after EN fell")


def trips(lines):
    """[(index of its first line, Trip)] of a UART0 text."""
    out, start = [], None
    for index, line in enumerate(lines):
        if line.startswith("LEASE_TRIP "):
            need(start is None, "a report inside a report")
            start = index
        elif line.startswith("LEASE_DONE "):
            need(start is not None, "LEASE_DONE without LEASE_TRIP")
            out.append((start, Trip([x for x in lines[start:index + 1] if x.startswith("LEASE_")])))
            start = None
    need(start is None, "the last report is cut off")
    return out


# ---- the client and the ESP32 ------------------------------------------------------------------


def client(path, row, count):
    """The trials of one `lease run`, read once, strictly."""
    text = path.read_text(errors="replace")
    need(text.endswith("\n"), f"{path.name}: cut off")
    lines = [line for line in text.splitlines() if line.startswith("LEASE_")]
    errors = [line for line in lines if line.startswith("LEASE_ERROR")]
    need(not errors, f"{path.name}: {errors[:1]}")
    need(len(lines) == count + 2, f"{path.name}: {len(lines)} records, want {count + 2}")
    for line, tag in ((lines[0], "LEASE_PLAN"), (lines[-1], "LEASE_END")):
        need(fields(line, tag, ("row", "count")) == {"row": row, "count": str(count)}, f"{path.name}: {line}")
    keys = ["row", "n", "arm", "end"]
    if row == "stop-arming":
        keys += ["next"]
    elif row != "control":
        keys += (["gap", "held"] if row.startswith("hog-") else []) + ["left"]
    keys += [] if row.startswith("stop-") and row != "stop-arming" else ["trip", "reason", "at"]
    if row == "control":
        keys = ["row", "n", "end"]
    out = []
    for n, line in enumerate(lines[1:-1], 1):
        if row in ("stop-owner", "stop-monitor"):
            # `trip=error:…` has no more fields.
            trial = dict(part.partition("=")[::2] for part in line.split()[1:])
            need(all(key in trial for key in (*keys, "trip")), f"malformed {line!r}")
        else:
            trial = fields(line, "LEASE_TRIAL", keys)
        need(trial["row"] == row and trial["n"] == str(n), f"{path.name}: {line}")
        out.append({k: int(v) if v.isdigit() else v for k, v in trial.items()})
    return out


def esp32(path):
    text = path.read_text(errors="replace")
    pulses, why = safe_outputs.esp_pulses(text)
    need(why is None, f"{path.name}: {why}")
    return pulses


def match_width(arm, width, rise, fall):
    """The ESP32's pulse of `width` ns rose and fell in these two brackets of RP1 (µs)."""
    low, high = since(rise[1], fall[0]) * 1000, since(rise[0], fall[1]) * 1000
    slack = ESP_TOL_NS + width * ESP_PPM / 1e6
    hold(low - slack <= width <= high + slack,
         f"arm {arm}: EN high {width / 1000:.0f} us at the ESP32, {low // 1000}..{high // 1000} at RP1")


def match_pulses(pulses, judged):
    need(len(judged) > 0, "no trip")
    hold(len(pulses) == len(judged), f"the ESP32 saw {len(pulses)} pulses of EN for {len(judged)} releases")
    for (_, width), trip in zip(pulses, judged):
        match_width(trip.arm, width, trip.episode["rise"], trip.episode["fall"])


def peer_down(end, core):
    hold(re.match(rf"PeerDown\(Terminal{{core:{core},", str(end)), f"the client ended {end}, not by core {core}'s end")


def booted(line):
    """RP1's firmware started. At power-on, noise of the line comes right before the text."""
    return "PLAT_INIT ok=" in line


# ---- the rows ----------------------------------------------------------------------------------


def uart0(log, bundle, image, again=False):
    labverify.check_bundle(log, bundle, again)
    lines = v7.booted_uart0(log)
    starts = [i for i, line in enumerate(lines) if booted(line)]
    need(starts and "PLAT_INIT ok=1 " in lines[starts[0]], "uart0: no PLAT_INIT ok=1")
    first = lines[starts[0]:starts[1]] if len(starts) > 1 else lines[starts[0]:]
    need([x for x in first if x.startswith("LEASE_READY")] == [f"LEASE_READY image={image}"],
         f"uart0: not one LEASE_READY image={image}")
    return first, len(starts)


def summary(judged):
    text = f"trips={len(judged)} m_us={max(j.m for j in judged):.1f} w_us={max(j.w for j in judged):.1f}"
    if landed := [j.landed for j in judged if hasattr(j, "landed")]:
        text += f" landed_us={max(landed):.0f}"
    if idle := [j.idle for j in judged if hasattr(j, "idle")]:
        text += f" idle_us={min(idle):.0f}..{max(idle):.0f}"
    return text


def life_row(log, row, reports):
    count = COUNTS[row]
    trials = client(log / f"{row}.txt", row, count)
    judged, found, counted = [], [], 0
    for trial in trials:
        arm = trial["arm"]
        need(arm in reports, f"RP1 reported no trip of arm {arm}")
        trip = reports[arm]
        need(trial["end"] == ENDS[row] or row.startswith("hog-"), f"arm {arm}: the client ended {trial['end']}")
        hold((trial["trip"], trial["reason"], trial["at"]) == (arm, trip.reason, trip.at),
             f"arm {arm}: Linux read trip {trial['trip']} {trial['reason']} {trial['at']}")
        judged.append(judge_trip(trip, TRIP_CODES[row], driven=row != "stop-arming"))
        found.append(trip)
        if row == "stop-arming":
            need(trial["next"] == 1, f"arm {arm}: RP1 did not offer the next arm while the client was stopped")
        else:
            hold(trial["left"] == 1, f"arm {arm}: still Armed after the end")
        if row == "hog-short" and 0.4 * L <= trial["gap"] <= L - S - M:
            hold(trial["held"] == 1, f"arm {arm}: lost in a gap of {trial['gap']} us")
            counted += 1
        # The feed before the gap may count from S + M after its landing, and a tick expires the arm at most
        # S + M after the deadline.
        if row == "hog-long" and trial["gap"] > L + 2 * (S + M):
            hold(trial["held"] == 0 and trial["end"] == "lost", f"arm {arm}: held over a gap of {trial['gap']} us")
            counted += 1
    match_pulses(esp32(log / f"esp32-{row}.txt"), found)
    text = summary(judged)
    if unsure := sum(getattr(j, "open", False) for j in judged):
        raise Verdict("UNDECIDED", f"{unsure} landings within one look of the bound")
    if row == "kill":
        fifths = Counter(min(int(j.phase * 5), 4) for j in judged)
        text += " fifths=" + ",".join(str(fifths[i]) for i in range(5))
        if min(fifths[i] for i in range(5)) < 5:
            raise Verdict("UNDECIDED", f"a fifth of S has fewer than 5 landings: {text}")
    if row.startswith("hog-"):
        text += f" counted={counted}"
        if counted < COUNTED:
            raise Verdict("UNDECIDED", f"{counted} trials count, want {COUNTED}")
    return text


def records_row(log):
    lines = [x for x in (log / "records.txt").read_text(errors="replace").splitlines() if x.startswith("LEASE_")]
    need(len(lines) == 2, f"records.txt: {len(lines)} records")
    rows = [fields(x, "LEASE_RECORDS", ("order", "reads", "distinct", "incomplete", "mixed")) for x in lines]
    need([r["order"] for r in rows] == ["rp1", "arm-last"], "records.txt: orders")
    good, bad = [{k: number(v) for k, v in r.items() if k != "order"} for r in rows]
    hold(good["mixed"] == 0, f"{good['mixed']} mixed records")
    need(bad["mixed"] >= 100, f"the wrong order showed {bad['mixed']} mixed records")
    if good["reads"] < 10**6 or min(good["incomplete"], good["distinct"]) < 10**4:
        raise Verdict("UNDECIDED", " ".join(f"{k}={good[k]}" for k in ("reads", "distinct", "incomplete")))
    return " ".join(f"{k}={v}" for k, v in good.items()) + f" control_mixed={bad['mixed']}"


def verdict(row, judge):
    try:
        result, text = "PASS", judge()
    except Verdict as error:
        result, text = error.result, f"reason: {error}"
    except (KeyError, OSError, ValueError, IndexError) as error:
        result, text = "INVALID", f"reason: {type(error).__name__} {error}"
    print(f"LEASE_VERDICT row={row} result={result} {text}")
    return result


def life(args):
    rows = args.rows.split(",") if args.rows else LIFE
    if unknown := set(rows) - set(LIFE):
        raise SystemExit(f"unknown rows {sorted(unknown)}")
    try:
        lines, boots = uart0(args.log, args.bundle, "lease")
        need(boots == 1, "RP1 started again")
        blocks = [trip for _, trip in trips(lines)]
    except (Verdict, OSError, ValueError, KeyError) as error:
        print(f"LEASE_VERDICT row=boot result={getattr(error, 'result', 'INVALID')} reason: {error}")
        return [getattr(error, "result", "INVALID")]

    def releases():
        """Every release of the boot belongs to one trial."""
        asked = [t["arm"] for row in rows if row != "records" for t in client(args.log / f"{row}.txt", row, COUNTS[row])]
        numbers = [trip.episode["n"] for trip in blocks]
        hold(numbers == list(range(1, len(blocks) + 1)), f"releases {numbers[:9]}… are not numbered 1..{len(blocks)}")
        hold(sorted(asked) == [trip.arm for trip in blocks], f"{len(blocks)} releases for {len(asked)} asked arms")
        return f"releases={len(blocks)}"
    reports = {trip.arm: trip for trip in blocks}
    results = [verdict("releases", releases)]
    for row in rows:
        results.append(verdict(row, (lambda: records_row(args.log)) if row == "records"
                               else lambda row=row: life_row(args.log, row, reports)))
    return results


def stop(args):
    row = f"stop-{args.core}"

    def judge():
        lines, _ = uart0(args.log, args.bundle, "lease")
        [trial] = client(args.log / f"{row}.txt", row, 1)
        arm, blocks = trial["arm"], [trip for _, trip in trips(lines)]
        peer_down(trial["end"], 1 if args.core == "owner" else 0)
        pulses = esp32(args.log / f"esp32-{row}.txt")
        hold(len(pulses) == 1, f"the ESP32 saw {len(pulses)} pulses of EN")
        if args.core == "owner":
            need([trip.arm for trip in blocks] == [arm], f"RP1 reported {len(blocks)} trips")
            # proc1, which watched the pads, is the core that stopped: it saw EN rise only. Its end
            # forces, after the last tick that found it running, and the trip's tick forces again.
            judged = judge_trip(blocks[0], (CONDITIONS, PIN_AUDIT), pads=False)
            e = blocks[0].episode
            need(e["arm"] == arm, f"proc1 saw a release of arm {e['arm']}")
            match_width(arm, pulses[0][1], e["rise"], (blocks[0].ticks[-2][0], int(judged.forced) + SLACK))
            hold((trial["trip"], trial.get("reason")) == (arm, blocks[0].reason), f"Linux read trip {trial['trip']}")
            return f"{summary([judged])} reason={blocks[0].reason} client={trial['end']}"
        need(not blocks, "RP1 reported a trip after its monitor stopped")
        [orphan] = [line for line in lines if line.startswith("LEASE_ORPHAN ")]
        f = fields(orphan, "LEASE_ORPHAN", ("n", "arm", "stopped", "rise", "fall", "after", "after_high"))
        need((number(f["n"]), number(f["arm"])) == (1, arm), orphan)
        fell = since(number(f["stopped"]), number(f["fall"].split(",")[1]))
        hold(0 <= fell <= SLACK, f"EN seen low {fell} us after the monitor's end")
        need(number(f["after"]) >= AFTER, orphan)
        hold(number(f["after_high"]) == 0, "PWM high after EN fell")
        need(isinstance(trial["trip"], int), f"Linux read no trip record: {trial['trip']}")
        hold(trial["trip"] != arm, f"Linux reports a trip of arm {arm}")
        return f"fell_us={fell} trip={trial['trip']} client={trial['end']}"
    return [verdict(row, judge)]


def end_capture(log, how, armed_ns, width_ns, starts, resets):
    """The ESP32's record of EN goes on for long enough after its fall: `obs_stop` came QUIET_S after
    it, and after the next firmware's start. EN rose before the client's line of `armed_ns` came.
    `resets`: when the bootloader started."""
    events = [e for e in labverify.jsonl(log / "continuous/events.jsonl") if "command" in e]
    arms = [e["mono"] for e in events if e["kind"] == "esp_command_end" and e["command"].startswith("obs_arm ")]
    stops = [e["mono"] for e in events if e["kind"] == "esp_command_start" and e["command"].startswith("obs_stop ")]
    need(len(arms) == len(stops) == 1, f"events.jsonl: {len(arms)} obs_arm, {len(stops)} obs_stop, want one each")
    need(arms[0] * 1e9 < armed_ns, "the ESP32's record began after the client's arm")
    fell = (armed_ns + width_ns) / 1e9
    if how == "panic-0":
        early = [at / 1e9 - fell for at in resets if fell < at / 1e9 < stops[0]]
        need(not early, f"the board was reset {min(early, default=0):.1f} s after EN fell: was its watchdog off?")
    else:
        need(len(starts) > 1, "no next firmware started")
        need(stops[0] * 1e9 > starts[1], "the ESP32's record ended before the next firmware's start")
    if how.startswith(("panic-0", "poweroff")):
        after = stops[0] - fell
        need(after >= QUIET_S, f"the ESP32's record ends {after:.1f} s after EN fell, want {QUIET_S}")


def end(args):
    row = f"end-{args.how}"

    def judge():
        lines, boots = uart0(args.log, args.bundle, "lease", again=True)
        ended = labverify.force_boot_end_ns(args.log)
        console = [(at, line) for at, line in labverify.timed_lines(args.log, "uart10", 1) if at > ended]
        starts = [at for at, line in labverify.timed_lines(args.log, "uart0", 0)
                  if at > ended and booted(line)]
        resets = [at for at, line in console if "RPi: BOOTSYS" in line]
        holds = [(at, int(m[1])) for at, line in console for m in [re.search(r"LEASE_HOLD armed=(\d+)", line)] if m]
        armed = [arm for _, arm in holds]
        need(len(armed) == 1, f"the console shows {len(armed)} arms")
        text = (args.log / "esp32.txt").read_text(errors="replace")
        pulses, why = safe_outputs.esp_pulses(text)
        # High at the capture's end is not a broken capture here: the outputs never ended.
        hold(why is None or not why.startswith("EN high at the end"), "EN still high at the end")
        need(why is None, f"esp32.txt: {why}")
        need(pulses and pulses[0][1] >= 1e9, "EN was not high for a second before the end")
        hold(len(pulses) == 1, f"EN rose again: {len(pulses)} pulses")
        # The record may have ended by its own time limit.
        need(safe_outputs.OBS_STATUS.findall(text)[0][1] == "0", "the ESP32's record expired")
        end_capture(args.log, args.how, holds[0][0], pulses[0][1], starts, resets)
        blocks = [trip for _, trip in trips(lines)] if any("LEASE_DONE" in x for x in lines) else []
        if not blocks:
            raise Verdict("UNDECIDED", "class=c: RP1 ended without a report, the lease was not seen to end")
        need([trip.arm for trip in blocks] == armed, f"RP1 reported arms {[t.arm for t in blocks]}")
        trip = blocks[0]
        judged = judge_trip(trip, (EXPIRED, DISARM) if args.how in DISARMS else EXPIRED)
        match_pulses(pulses, blocks)
        if getattr(judged, "open", False):
            raise Verdict("UNDECIDED", "class=a: the last landing is within one look of the bound")
        return f"class={'a' if trip.reason == EXPIRED else 'b'} {summary([judged])} boots={boots}"
    return [verdict(row, judge)]


def control(args):
    def judge():
        lines, _ = uart0(args.log, args.bundle, "control")
        trials = client(args.log / "control.txt", "control", 5)
        rows = [fields(x, "LEASE_CONTROL", ("quiet_us", "enabled", "edges", "releases"))
                for x in lines if x.startswith("LEASE_CONTROL ")]
        need(len(rows) == len(trials), f"{len(rows)} looks for {len(trials)} clients")
        for r in rows:
            r = {k: number(v) for k, v in r.items()}
            need(r["quiet_us"] >= 5_000_000 and r["enabled"] == 1 and r["edges"] >= 95 and r["releases"] == 1,
                 f"the outputs ended without a lease: {r}")
        text = (args.log / "esp32-control.txt").read_text(errors="replace")
        status = safe_outputs.OBS_STATUS.findall(text)
        need(len(status) == 1 and status[0][:5] == ("0", "0", "1", "0", "0"),
             f"obs_status active, expired, count, dropped, saturated: {[s[:5] for s in status]}")
        edges = safe_outputs.EDGE.findall(text)
        need([high for _, high, _ in edges] == ["1"], f"the ESP32 saw {len(edges)} edges of EN")
        return f"clients={len(rows)}"
    return [verdict("control", judge)]


def classes(args):
    """Add up the `end` lines: the bound is claimed for a way to end only with 3 trials of class a."""
    counts = {}
    for path in args.files:
        for m in re.finditer(r"^LEASE_VERDICT row=end-(\S+) result=(\w+)(.*)$", path.read_text(), re.M):
            cls = re.search(r"class=([abc])", m[3])
            counts.setdefault(m[1], Counter())[cls[1] if cls and m[2] != "FAIL" else m[2]] += 1
    results = []
    for how in HOW:
        seen = counts.get(how, Counter())
        result = ("FAIL" if seen["FAIL"] else "INVALID" if seen["INVALID"] or not seen
                  else "PASS" if seen["a"] >= 3 else "UNDECIDED")
        results.append(result)
        print(f"LEASE_CLASSES how={how} result={result} a={seen['a']} b={seen['b']} c={seen['c']} "
              f"invalid={seen['INVALID']} fail={seen['FAIL']}")
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(required=True)
    for name, judge in (("life", life), ("stop", stop), ("end", end), ("control", control)):
        sub = commands.add_parser(name)
        sub.set_defaults(judge=judge)
        sub.add_argument("log", type=Path)
        sub.add_argument("--bundle", required=True)
        if name == "life":
            sub.add_argument("--rows")
        if name == "stop":
            sub.add_argument("--core", required=True, choices=("owner", "monitor"))
        if name == "end":
            sub.add_argument("--how", required=True, choices=HOW)
    sub = commands.add_parser("classes")
    sub.set_defaults(judge=classes)
    sub.add_argument("files", type=Path, nargs="+")
    args = parser.parse_args()
    results = args.judge(args)
    return EXITS[next(r for r in ORDER if r in results)]


if __name__ == "__main__":
    sys.exit(main())
