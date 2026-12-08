#!/usr/bin/env python3
"""An event model of the `lap` ring under ring-lap's load, for choosing the reader's pause.

usage: model.py [MAX_PAUSE_US ...]

Prints, per reader setting and per send time, the model's rates and where its `Lost` results
come from. The inputs are the README's figures from the first two hardware runs: a reader call
of 7.4 µs (head read at 2.5 µs, header check at 3.5 µs, re-read after the copy at 4.2 µs) and a
send of 18 or 21 µs (±20 %), bursts of 2 to 16 sends with pauses of 0 to 63 µs plus a 3 µs
wake-up. The positions inside the call and the wake-up are guesses. The reader's decisions
follow `rp1_proto`'s overwrite pop: catch-up when the head is more than the depth ahead, else
the header check and the re-read, then `Lost(1)` or a catch-up when either shows a later send.
"""
import bisect
import random
import sys

DEPTH = 2


def run(max_pause, send, seconds=2.0, seed=1):
    rng = random.Random(seed)
    end = seconds * 1e6
    starts, ends, t = [], [], 0.0
    while t < end:
        for _ in range(2 * (1 + rng.randrange(8))):
            starts.append(t)
            t += send * rng.uniform(0.8, 1.2)
            ends.append(t)
        pause = rng.randrange(64)
        if pause:
            t += pause + 3.0

    def head(at):
        return bisect.bisect_right(ends, at)

    def holds(slot_seq, at):
        """The slot of `slot_seq` still shows it, whole, at time `at`."""
        k = bisect.bisect_right(starts, at) - 1
        if k % DEPTH != slot_seq % DEPTH:
            k -= 1
        return k == slot_seq and ends[k] <= at

    c = dict(calls=0, messages=0, empty=0, entry=0, header=0, reread=0, lost=0, between=0)
    tail, first, last, pending, t = 0, None, None, 0, 0.0

    def lose(n, source):
        nonlocal tail, pending
        tail += n
        c[source] += 1
        c["lost"] += n
        pending += n

    while t < end - 100:
        c["calls"] += 1
        ahead = head(t + 2.5) - tail
        if ahead == 0:
            c["empty"] += 1
        elif ahead > DEPTH:
            lose(ahead - DEPTH, "entry")
        else:
            for at, source in ((t + 3.5, "header"), (t + 4.2, "reread")):
                if not holds(tail, at):
                    now = head(at) - tail
                    lose(now - DEPTH if now > DEPTH else 1, source)
                    break
            else:
                c["messages"] += 1
                first = tail if first is None else first
                if last is not None:
                    c["between"] += pending
                pending, last = 0, tail
                tail += 1
        if first is None:
            pending = 0
        t += 7.4 + rng.uniform(0, max_pause)
    events = c["entry"] + c["header"] + c["reread"]
    span = last - first + 1
    return dict(messages=c["messages"] / seconds, events=events / seconds, lapped=c["between"] / span,
                entry=c["entry"] / max(events, 1), header=c["header"] / max(events, 1),
                reread=c["reread"] / max(events, 1), empty=c["empty"] / c["calls"])


def main():
    settings = [float(a) for a in sys.argv[1:]] or [8, 16, 24, 32, 48]
    for max_pause in settings:
        for send in (18, 21):
            r = run(max_pause, send)
            print(f"MODEL max_pause_us={max_pause:g} send_us={send} messages/s={r['messages']:.0f} "
                  f"lost_events/s={r['events']:.0f} lapped={r['lapped']:.2f} empty={r['empty']:.2f} "
                  f"entry={r['entry']:.2f} header={r['header']:.2f} reread={r['reread']:.3f}")


if __name__ == "__main__":
    main()
