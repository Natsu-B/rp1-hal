#!/usr/bin/env python3
"""Host tests of the lease verifier on made-up boots, with details of real captures where named. The
capture comes from `test_verify_first_runs.py`. Each kind of check has a change that it refuses."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).parent
sys.path.insert(0, str(HERE.parent))
import labverify  # noqa: E402

first = labverify.load(HERE.parent / "test_verify_first_runs.py", "first_runs")
VERIFY = HERE / "verify.py"
v = labverify.load(VERIFY, "lease_verify")
BUNDLE = "0123456789abcdef"
READY = "PLAT_INIT ok=1 plat\nLEASE_READY image=lease\n"
# UART0 at RP1's two starts of a `poweroff` boot (HW 2026-12-24): after a force-boot and at power-on.
FORCED_START, POWER_ON = "\0\0", 'm]\ufffdU\x15]_\ufffdP\ufffdu6\ufffdw\x7f\x7fO\x7f\ufffd|\ufffd"\ufffd\x07o\ufffd}\ufffdu'
FED, ENTRY, READ, FORCED, STORED = 7, 200, 900, 1_400, 1_800


class Report:
    """One arm of a made-up boot: released for `width` µs, its last feed `phase` µs after the tick
    before the one that read it, then `reason`."""

    def __init__(self, n, arm, start, reason=v.EXPIRED, width=200_000, phase=1_000, idle=105_000):
        self.n, self.arm, self.reason, self.width = n, arm, reason, width
        self.start, self.phase, self.idle = start, phase, idle
        self.missed, self.drop, self.sum = 0, 0, 0
        self.end = start + 70 * v.S  # the tick that ends the arm
        self.build()

    def build(self):
        arm, end = self.arm, self.end
        feed = end - self.idle
        self.ticks, self.lands = [], []
        last = arm << 4 | FED
        for i in range(v.TICKS):
            at = end - (v.TICKS - 1 - i) * v.S
            word = last if at >= feed else arm << 4 | FED - 1
            if self.reason == v.DISARM and at == end:
                word = arm << 4
            released = at >= end - self.width
            state = arm << 4 | (v.BLOCKED if at == end else v.ARMED if released else 2)
            safe = at == end or not released
            self.ticks.append([at, ENTRY, READ, FORCED if safe else 0, STORED if safe else 0, word, state])
        self.lands.append([feed - v.S - 20_000, feed - v.S - 19_990, arm << 4 | FED - 1])
        self.lands.append([feed - v.S + self.phase - 5, feed - v.S + self.phase + 5, last])
        if self.reason == v.DISARM:
            self.lands.append([end - v.S + self.phase, end - v.S + self.phase + 10, arm << 4])
        rise = end - self.width
        self.episode = dict(n=self.n, arm=arm, rise=[rise, rise + 8], fall=[end + 2, end + 10],
                            edges=self.width // v.PWM_PERIOD - 1, after=30_000, after_high=0, gap=20)
        self.trip = [arm, arm, self.reason, end + 1, 0]

    def text(self):
        arm, record, reason, low, high = self.trip
        head = [arm, record, reason, low, high, self.missed, len(self.ticks), len(self.lands)]
        e = self.episode
        total = sum(head) + sum(map(sum, self.ticks)) + sum(map(sum, self.lands))
        total += sum(sum(x) if isinstance(x, list) else x for x in e.values()) + self.sum
        names = ("arm", "record", "reason", "low", "high", "missed", "ticks", "landings")
        lines = ["LEASE_TRIP " + " ".join(f"{k}={x}" for k, x in zip(names, head))]
        lines += ["LEASE_TICK " + " ".join(map(str, t[:5])) + f" {t[5]:x} {t[6]:x}" for t in self.ticks]
        lines += [f"LEASE_LAND {a} {b} {w:x}" for a, b, w in self.lands]
        lines.append("LEASE_EPISODE " + " ".join(
            f"{k}={','.join(map(str, x)) if isinstance(x, list) else x}" for k, x in e.items()))
        lines.append(f"LEASE_DONE arm={arm} sum={total % (1 << 32)}")
        return "\n".join(lines[:1] + lines[1 + self.drop:]) + "\n"


def esp(pulses, tail=(), status=""):
    """`obs_status` and `obs_read` of `pulses`, [(rise µs, width µs)], and lone edges `tail`;
    `status` (`dropped=1`) replaces that field."""
    edges = [(at, high) for rise, width in pulses for at, high in ((rise, 1), (rise + width, 0))] + list(tail)
    n = len(edges)
    head = f"obs nonce=1 active=0 expired=0 count={n} dropped=0 saturated=0 pcnt={n},{n},0\n"
    if status:
        head = head.replace(status.split("=")[0] + "=0", status)
    return (head + "".join(f"edge {at * 80 % (1 << 32)} 34 {high} {at % (1 << 32)}\n" for at, high in edges))


def pulse(report):
    e = report.episode
    return e["rise"][1], e["fall"][0] - e["rise"][1]


class Life:
    """A boot with every row of `life`."""

    def __init__(self, rows=v.COUNTS):
        self.rows, self.records, n, start = {}, records(), 0, 10_000_000
        for row in rows:
            self.rows[row] = []
            for i in range(v.COUNTS[row]):
                n += 1
                width = 90_000 if row == "stop-arming" else 200_000
                r = Report(n, 2 * n, start, v.TRIP_CODES[row], width, phase=250 + i % 5 * 1_000)
                if row == "stop-arming":
                    r.episode["edges"] = 0  # the client was stopped before its first set-point
                start += 2_000_000
                extra = {}
                if row.startswith("hog-"):
                    extra = dict(gap=60_000 if row == "hog-short" else 210_000, held=int(row == "hog-short"))
                if row == "stop-arming":
                    extra = dict(next=1)
                else:
                    extra["left"] = 1
                self.rows[row].append((r, dict(end=v.ENDS[row], **extra)))

    def reports(self):
        return [r for row in self.rows.values() for r, _ in row]

    def client(self, row):
        out = [f"LEASE_PLAN row={row} count={len(self.rows[row])}"]
        for n, (r, extra) in enumerate(self.rows[row], 1):
            at = r.trip[4] << 32 | r.trip[3]
            linux = {k: extra.get(k, x) for k, x in dict(trip=r.arm, reason=r.trip[2], at=at).items()}
            fields = dict(row=row, n=n, arm=r.arm) | {k: x for k, x in extra.items() if k not in linux} | linux
            out.append("LEASE_TRIAL " + " ".join(f"{k}={x}" for k, x in fields.items()))
        return "\n".join(out + [f"LEASE_END row={row} count={len(self.rows[row])}"]) + "\n"

    def files(self):
        out = {f"{row}.txt": self.client(row) for row in self.rows}
        out.update({f"esp32-{row}.txt": esp([pulse(r) for r, _ in rows]) for row, rows in self.rows.items()})
        return out | {"records.txt": self.records}

    def uart0(self):
        return READY + "".join(r.text() for r in self.reports())


def records(reads=1_200_000, incomplete=20_000, mixed=0, control=500, distinct=30_000):
    return (f"LEASE_RECORDS order=rp1 reads={reads} distinct={distinct} incomplete={incomplete} mixed={mixed}\n"
            f"LEASE_RECORDS order=arm-last reads=9 distinct=9 incomplete=9 mixed={control}\n")


def judge(command, uart0, files, *args, uart10="", events=(), later=()):
    with tempfile.TemporaryDirectory() as directory:
        log = Path(directory)
        first.capture(log, "", uart0, bundle=BUNDLE)
        if uart10:
            append_uart10(log, uart10)
        for at, text in later:
            append_uart10(log, text, at)
        with (log / "continuous/events.jsonl").open("a") as out:
            out.writelines(json.dumps(event) + "\n" for event in events)
        for name, text in files.items():
            (log / name).write_text(text)
        result = subprocess.run([sys.executable, str(VERIFY), command, str(log), "--bundle", BUNDLE, *args],
                                capture_output=True, text=True, timeout=120)
    return result.returncode, result.stdout + result.stderr


def append_uart10(log, text, at=None):
    """`text` came with the last line of the capture, or `at` seconds."""
    raw = log / "continuous/uart10.raw"
    offset = len(raw.read_bytes())
    with raw.open("ab") as out:
        out.write(text.encode())
    stamps = log / "continuous/timestamps.jsonl"
    last = int(at * 1e9) if at else max(c["monotonic_ns"] for c in labverify.jsonl(stamps))
    with stamps.open("a") as out:
        out.write(json.dumps({"port": 1, "offset": offset, "bytes": len(text), "monotonic_ns": last}) + "\n")


class Case(unittest.TestCase):
    def verdict(self, out, row, result, reason=""):
        line = next((x for x in out.splitlines() if x.startswith(f"LEASE_VERDICT row={row} ")), out)
        self.assertIn(f"result={result} ", line, out)
        self.assertIn(reason, line)


class LifeRows(Case):
    def one(self, row, change=None, files=None):
        """The verdict lines of a boot with `row` alone, after `change` of the boot."""
        boot = Life([row] if row != "records" else [])
        if change:
            change(boot)
        texts = boot.files()
        if files:
            files(texts)
        return judge("life", boot.uart0(), texts, "--rows", row)

    def refuse(self, row, result, reason, change=None, files=None, line=None):
        code, out = self.one(row, change, files)
        self.verdict(out, line or row, result, reason)
        self.assertEqual(code, v.EXITS[result], out)

    def trial(self, row, result, reason, change, line=None):
        """`change` of the third trial's (report, client fields)."""
        self.refuse(row, result, reason, lambda boot: change(*boot.rows[row][2]), line=line)

    def test_a_whole_boot_passes(self):
        boot = Life()
        code, out = judge("life", boot.uart0(), boot.files())
        self.assertEqual(code, 0, out)
        self.assertEqual(out.count("result=PASS"), len(v.LIFE) + 1, out)
        self.verdict(out, "kill", "PASS", "fifths=20,20,20,20,20")

    def test_expiry_bounds(self):
        def feed(us, landing):
            def change(r, _):
                r.idle = us
                r.build()
                r.lands[-1][:2] = [r.end + 7 - landing, r.end + 7 - landing + 10]
            return change
        self.trial("kill", "FAIL", "after its last feed", feed(95_000, 97_000))
        self.trial("kill", "FAIL", "after its last feed", feed(110_000, 111_500))
        # FORCE starts 6 µs after the tick's entry.
        self.trial("kill", "FAIL", "after the last landing", feed(105_000, 112_100))
        self.trial("kill", "UNDECIDED", "within one look", feed(105_000, 112_005))

    def test_disarm_bound(self):
        def change(r, _):
            r.lands[-1][:2] = [r.end - 6_100, r.end - 6_090]
        self.trial("disarm", "FAIL", "after the last landing", change)

    def test_reasons(self):
        def change(r, _):
            r.trip[2] = v.CONDITIONS
        self.trial("kill", "FAIL", "reason 4", change)
        self.trial("kill", "FAIL", "Linux read trip", lambda r, t: t.update(reason=2))
        self.trial("trip", "FAIL", "Linux read trip", lambda r, t: t.update(at=5))
        self.trial("kill", "FAIL", "still Armed", lambda r, t: t.update(left=0))
        self.trial("pause", "INVALID", "the client ended", lambda r, t: t.update(end="killed"))

    def test_ticks(self):
        def late(r, _):
            r.ticks[30][2] = 1_001 * v.CYCLES
        self.trial("kill", "FAIL", "> M", late)

        def gone(r, _):
            del r.ticks[30]
        self.trial("kill", "FAIL", "between two ticks", gone)

        def state(r, _):
            r.ticks[-1][6] = r.arm << 4 | v.ARMED
        self.trial("kill", "FAIL", "around the trip", state)

        def unread(r, _):
            r.lands.append([r.end - 30_000, r.end - 29_990, r.arm << 4 | 9])
        self.trial("kill", "FAIL", "no tick read them", unread)

        def unseen(r, _):
            r.lands.pop()
        self.trial("kill", "INVALID", "did not see", unseen)

    def test_a_report_must_be_whole(self):
        for change, reason in ((lambda r, _: setattr(r, "drop", 1), "lines missing"),
                               (lambda r, _: setattr(r, "sum", 1), "do not add up"),
                               (lambda r, _: setattr(r, "missed", 1), "during a report")):
            self.trial("kill", "INVALID", reason, change, line="boot")

    def test_pads(self):
        def episode(**fields):
            return lambda r, _: r.episode.update(fields)
        self.trial("kill", "FAIL", "PWM high after", episode(after_high=1))
        self.trial("kill", "FAIL", "PWM edges", episode(edges=2))
        self.trial("kill", "INVALID", "samples after", episode(after=10))

        def slow(r, _):
            r.episode["fall"] = [r.end + 200, r.end + 210]
        self.trial("kill", "FAIL", "us after FORCE", slow)

        def stalled(r, _):
            # The last look that saw EN high is early, the first that saw it low is late.
            r.episode["fall"] = [r.end + 2, r.end + 200]
        self.trial("kill", "FAIL", "seen low", stalled)
        self.trial("kill", "INVALID", "did not look", episode(gap=51))

    def test_a_client_stopped_while_arming_drives_no_pwm(self):
        code, out = self.one("stop-arming")
        self.assertEqual(code, 0, out)
        self.trial("stop-arming", "FAIL", "PWM high after", lambda r, _: r.episode.update(after_high=1))

    def test_no_release_without_a_trial(self):
        def twice(boot):
            last = boot.rows["stop-arming"][-1][0]
            extra = Report(last.n + 1, last.arm + 1, last.start + 1_000_000)
            boot.reports = lambda: [r for r, _ in boot.rows["stop-arming"]] + [extra]
        self.refuse("stop-arming", "FAIL", "11 releases for 10", twice, line="releases")

        def unprinted(r, _):
            r.episode["n"] = 9
        self.trial("stop-arming", "FAIL", "not numbered", unprinted, line="releases")
        self.trial("stop-arming", "INVALID", "client ended", lambda r, t: t.update(end="lost"))
        self.trial("stop-arming", "INVALID", "did not offer", lambda r, t: t.update(next=0))

    def test_esp32(self):
        def extra(texts):
            boot = Life(["kill"])
            texts["esp32-kill.txt"] = esp([pulse(r) for r in boot.reports()] + [(900_000_000, 3)])
        self.refuse("kill", "FAIL", "101 pulses", files=extra)

        def wide(texts):
            boot = Life(["kill"])
            pulses = [pulse(r) for r in boot.reports()]
            pulses[4] = (pulses[4][0], pulses[4][1] + 90)
            texts["esp32-kill.txt"] = esp(pulses)
        self.refuse("kill", "FAIL", "at the ESP32", files=wide)
        self.refuse("kill", "INVALID", "obs status", files=lambda t: t.update({"esp32-kill.txt": ""}))

    def test_phases_and_counts(self):
        def one_phase(boot):
            for r, _ in boot.rows["kill"]:
                r.phase = 1_250
                r.build()
        self.refuse("kill", "UNDECIDED", "a fifth of S", one_phase)

        def gaps(row, gap):
            def change(boot):
                for _, t in boot.rows[row][:6]:
                    t["gap"] = gap
            return change
        self.refuse("hog-short", "UNDECIDED", "19 trials count", gaps("hog-short", 20_000))
        self.refuse("hog-long", "UNDECIDED", "19 trials count", gaps("hog-long", 90_000))
        self.trial("hog-short", "FAIL", "lost in a gap", lambda r, t: t.update(held=0, end="lost"))
        self.trial("hog-long", "FAIL", "held over a gap", lambda r, t: t.update(held=1, end="killed"))

    def test_records(self):
        for text, result, reason in ((records(mixed=1), "FAIL", "1 mixed"),
                                     (records(control=99), "INVALID", "wrong order"),
                                     (records(reads=10), "UNDECIDED", "reads=10"),
                                     (records(distinct=9_999), "UNDECIDED", "distinct=9999"),
                                     (records(incomplete=10), "UNDECIDED", "incomplete=10")):
            self.refuse("records", result, reason, lambda boot, text=text: setattr(boot, "records", text))

    def test_the_client_output_is_whole(self):
        self.refuse("kill", "INVALID", "cut off", files=lambda t: t.update({"kill.txt": t["kill.txt"][:-1]}))
        self.refuse("kill", "INVALID", "LEASE_ERROR",
                    files=lambda t: t.update({"kill.txt": t["kill.txt"] + "LEASE_ERROR x\n"}))

    def test_the_other_image_is_refused(self):
        boot = Life(["trip"])
        code, out = judge("life", boot.uart0().replace("image=lease", "image=control"), boot.files(), "--rows", "trip")
        self.assertEqual(code, 2)
        self.verdict(out, "boot", "INVALID", "image=lease")


class Stops(Case):
    @staticmethod
    def core(core):
        return f"PeerDown(Terminal{{core:{core},state:Stopped,reason:7}})"

    def owner(self, reason=v.CONDITIONS, trip=None, end=None, pulses=1, longer=0):
        end = end or self.core(1)
        r = Report(1, 2, 10_000_000, reason)
        rise, width = pulse(r)
        r.episode.update(fall=[0, 0], after=0, edges=0)
        text = (f"LEASE_PLAN row=stop-owner count=1\nLEASE_TRIAL row=stop-owner n=1 arm=2 end={end} left=1 "
                f"trip={trip or 2} reason={reason} at={r.end + 1}\nLEASE_END row=stop-owner count=1\n")
        files = {"stop-owner.txt": text, "esp32-stop-owner.txt": esp([(rise + i * 10**6, width + longer) for i in range(pulses)])}
        return judge("stop", READY + r.text(), files, "--core", "owner")[1]

    def monitor(self, fall=20, after_high=0, trip="trip=0 reason=0 at=0", end=None):
        end = end or self.core(0)
        text = (f"LEASE_PLAN row=stop-monitor count=1\nLEASE_TRIAL row=stop-monitor n=1 arm=2 end={end} left=0 "
                f"{trip}\nLEASE_END row=stop-monitor count=1\n")
        orphan = (f"LEASE_ORPHAN n=1 arm=2 stopped=5000 rise=100 fall={5000 + fall},{5010 + fall} after=90000 "
                  f"after_high={after_high}\n")
        files = {"stop-monitor.txt": text, "esp32-stop-monitor.txt": esp([(100, 4_920)])}
        return judge("stop", READY + orphan, files, "--core", "monitor")[1]

    def test_owner(self):
        self.verdict(self.owner(), "stop-owner", "PASS", "reason=4")
        self.verdict(self.owner(v.PIN_AUDIT), "stop-owner", "PASS", "reason=6")
        self.verdict(self.owner(v.EXPIRED), "stop-owner", "FAIL", "reason 1")
        self.verdict(self.owner(trip=1), "stop-owner", "FAIL", "Linux read trip")
        self.verdict(self.owner(end="lost"), "stop-owner", "FAIL", "client ended")
        self.verdict(self.owner(pulses=2), "stop-owner", "FAIL", "2 pulses")
        self.verdict(self.owner(end=self.core(0)), "stop-owner", "FAIL", "core 1's end")
        self.verdict(self.owner(end="PeerDown(LinkDown)"), "stop-owner", "FAIL", "core 1's end")
        # The owner may have stopped right after the last tick that found it running.
        self.verdict(self.owner(longer=-v.S), "stop-owner", "PASS")
        self.verdict(self.owner(longer=-v.S - 100), "stop-owner", "FAIL", "at the ESP32")
        self.verdict(self.owner(longer=200), "stop-owner", "FAIL", "at the ESP32")

    def test_monitor(self):
        self.verdict(self.monitor(), "stop-monitor", "PASS", "fell_us=30")
        self.verdict(self.monitor(trip="trip=1 reason=1 at=9"), "stop-monitor", "PASS")
        self.verdict(self.monitor(trip="trip=error:Busy"), "stop-monitor", "INVALID", "no trip record")
        self.verdict(self.monitor(fall=45), "stop-monitor", "FAIL", "55 us after")
        self.verdict(self.monitor(fall=-100), "stop-monitor", "FAIL", "-90 us after")
        self.verdict(self.monitor(end=self.core(1)), "stop-monitor", "FAIL", "core 0's end")
        self.verdict(self.monitor(after_high=1), "stop-monitor", "FAIL", "PWM high")
        self.verdict(self.monitor(trip="trip=2 reason=4 at=9"), "stop-monitor", "FAIL", "reports a trip")
        self.verdict(self.monitor(end="lost"), "stop-monitor", "FAIL", "client ended")


class Ends(Case):
    def end(self, how="panic-5", reason=v.EXPIRED, report=True, width=2_000_000, more=(), armed="2", next_boot=True,
            tail=(), stop=200, start=1, status="", booted=BUNDLE, reset=None, noise=("", "")):
        """`start`, `stop`: when the ESP32's record began and ended; `reset`: when the bootloader
        started. The client's line comes at 42 s (`capture`), so EN fell by 44 s. `noise` comes right
        before each start of RP1, `booted` is the bundle of the next boot."""
        r = Report(1, 2, 10_000_000, reason, width)
        text = noise[0] + READY + (r.text() if report else "") + (noise[1] + READY if next_boot else "")
        events = [dict(mono=at, kind=f"esp_command_{edge}", command=command) for command, at in
                  (("obs_arm 1 pulse34 2048", start), ("obs_stop 1", stop)) for edge in ("start", "end")]
        code, out = judge("end", text, {"esp32.txt": esp([pulse(r), *more], tail, status)}, "--how", how,
                          uart10=f"LEASE_HOLD armed={armed}\n" if armed else "nothing\n", events=events,
                          later=[(reset, "  0.81 RPi: BOOTSYS release VERSION:9cd61c53\n")] * (reset is not None)
                          + [(210, f"[rp1boot     263] bundle ok: rp1.bundle={booted} (3 elements)\n")] * next_boot)
        return out, code

    def check(self, result, text, **kw):
        out, code = self.end(**kw)
        self.verdict(out, f"end-{kw.get('how', 'panic-5')}", result, text)
        self.assertEqual(code, v.EXITS[result])
        return out

    def test_classes(self):
        self.check("PASS", "class=a")
        self.check("UNDECIDED", "class=c", report=False)
        self.check("PASS", "class=a", how="panic-0", next_boot=False)
        for how in v.HOW:
            if how in ("reboot", "poweroff"):
                self.check("PASS", "class=b", how=how, reason=v.DISARM)
            else:
                self.check("FAIL", "reason 2", how=how, reason=v.DISARM)

    def test_the_next_boot_is_not_judged(self):
        """The loader names a bundle at each boot; the row's own is the first."""
        self.check("PASS", "class=a", booted="f" * 16)
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory)
            first.capture(log, "", READY, bundle="f" * 16)
            append_uart10(log, f"[rp1boot     263] bundle ok: rp1.bundle={BUNDLE} (3 elements)\n")
            with self.assertRaisesRegex(ValueError, "booted bundle"):
                labverify.check_bundle(log, BUNDLE, again=True)

    def test_a_start_behind_noise_counts(self):
        for how in ("poweroff", "poweroff-f"):
            self.assertIn("boots=2", self.check("PASS", "class=a", how=how, noise=(FORCED_START, POWER_ON)))

    def test_panic_0_needs_a_board_that_is_not_reset(self):
        self.check("PASS", "class=a", how="panic-0", next_boot=False, reset=110, stop=105)
        # As on the bench with the watchdog on (HW 2026-12-24).
        self.check("INVALID", "reset 12.2 s after EN fell", how="panic-0", reset=56.2)
        self.check("PASS", "class=a", how="panic-5", reset=50)

    def test_the_record_covers_the_time_after_the_fall(self):
        for how in ("panic-0", "poweroff", "poweroff-f"):
            self.check("PASS", "class=a", how=how, stop=105)
            self.check("INVALID", "after EN fell", how=how, stop=103)
        self.check("PASS", "class=a", how="reboot", stop=60)
        self.check("INVALID", "before the next", how="reboot", stop=40)
        self.check("INVALID", "began after", start=60)
        self.check("INVALID", "expired", status="expired=1")
        self.check("INVALID", "dropped=1", status="dropped=1")
        # No start of the next firmware: a poweroff whose operator never powered on.
        for how in ("panic-5", "reboot", "reboot-f", "poweroff", "poweroff-f"):
            self.check("INVALID", "no next firmware", how=how, next_boot=False)

    def test_en_never_rises_again(self):
        self.check("FAIL", "EN rose again", more=[(90_000_000, 4)])
        self.check("FAIL", "EN rose again", more=[(90_000_000, 4)], report=False)
        self.check("FAIL", "still high", tail=[(90_000_000, 1)])

    def test_an_unarmed_trial_decides_nothing(self):
        self.check("INVALID", "not high for a second", width=300_000)
        self.check("INVALID", "0 arms", armed="")
        self.check("INVALID", "reported arms", armed="3")

    def test_counts_by_way(self):
        good = "".join(self.end(how="reboot-f")[0] for _ in range(3))
        mixed = self.end(how="reboot")[0] * 2 + self.end(how="reboot", report=False)[0]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "ends"
            path.write_text(good + mixed)
            out = subprocess.run([sys.executable, str(VERIFY), "classes", str(path)], capture_output=True, text=True)
        self.assertIn("how=reboot-f result=PASS a=3 b=0 c=0", out.stdout)
        self.assertIn("how=reboot result=UNDECIDED a=2 b=0 c=1", out.stdout)
        self.assertIn("how=poweroff result=INVALID a=0", out.stdout)
        self.assertEqual(out.returncode, 2)


class Control(Case):
    def out(self, enabled=1, edges=100, releases=1, tail=((5, 1),), status=""):
        looks = f"LEASE_CONTROL quiet_us=6000100 enabled={enabled} edges={edges} releases={releases}\n" * 5
        text = "LEASE_PLAN row=control count=5\n" + "".join(
            f"LEASE_TRIAL row=control n={n} end=killed\n" for n in range(1, 6)) + "LEASE_END row=control count=5\n"
        files = {"control.txt": text, "esp32-control.txt": esp([], tail, status)}
        return judge("control", READY.replace("=lease", "=control") + looks, files)[1]

    def test_control(self):
        self.verdict(self.out(), "control", "PASS")
        for change in (dict(enabled=0), dict(edges=3), dict(releases=2), dict(tail=((5, 1), (90, 0))),
                       dict(status="dropped=2"), dict(status="saturated=1"), dict(status="expired=1")):
            self.verdict(self.out(**change), "control", "INVALID")


if __name__ == "__main__":
    unittest.main()
