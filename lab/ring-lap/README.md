# ring-lap: an overwrite ring read on Linux while the writer laps the reader

**STATIC · not passed on hardware.** Everything below is design, estimates, build output and host
tests, except the measurements marked HW.

The overwrite ring's reader copies a slot and then reads its header again. Before b165294f it
re-read `seq` and then the length word; a writer that stored the new `seq` and the plain length
between those two loads left a copy that mixed two messages and was accepted. The host test
`overwrite_pop_never_returns_a_torn_payload` (rp1-proto) runs every interleaving; this fixture
reads a real ring on Linux while proc1 laps it.

## What runs

- **Writer** (`ring-lap`, this package): proc1 sends message 0, 1, 2, … into `lap`, a depth-2
  overwrite ring of 256-byte messages (`[u32; 64]`), through the product API (`link.lap.send`).
  It sends in bursts of 2 to 16 back-to-back messages (1 to 8 times the depth), each burst
  followed by a pause of 0 to 63 µs. Proc1's SysTick (7 µs) preempts the writer and holds it for
  0 to 127 iterations of `subs; yield; bne`, which stretches a send at varying points between its
  stores. At 4 to 6 cycles per iteration on the Cortex-M3 the longest hold is 2.5 to 3.8 µs at
  200 MHz, so the handler ends within the period. Proc0 starts the platform and logs one line,
  `PLAT_INIT ok=1 …`.
- **Message**: every word is derived from the sequence number
  (`ping-client/src/bin/ring-lap/payload.rs`, shared with the writer), so a copy that mixes two
  messages names two sequence numbers.
- **Reader** (`ping-client`'s `ring-lap [SECONDS [MAX_PAUSE_US]]`, defaults 60 and 32): calls
  `try_recv` for SECONDS with a random busy pause after each call, uniform from 0 to MAX_PAUSE_US
  in steps of 1 ns. It spins on the monotonic clock: a sleep would round the pause up to the
  scheduler's granularity. `max_pause_us=` is in its `RING_LAP` line. Each result is a whole message, a corrupt one,
  `Lost(n)`, empty, or another error (which ends the run). Whole messages must come in order, and
  each gap must equal the losses reported since the previous message. Prints `RING_LAP …` and exits
  non-zero unless all of that held.
- **Control** (`control/`, not in the workspace): the same reader source built against
  rp1-linux and rp1-proto at 9910f651, the commit before the fix. Between the two commits
  `rp1-proto/src/shm/ring.rs` is the only change in either crate, so the receive path is the
  same apart from the re-read. The binaries differ in more than that: `ping-client` enables
  rp1-linux's `test-hooks` (code outside the receive path) and the two have different names.
  `reread_order.py` checks the disassembly of both binaries (CI does this too): `ring-lap`
  re-reads length word, `dsb`, `seq`; `ring-lap-control` re-reads `seq` then the length word.
  Its line says `reader=ring-lap-control`.

## Why this load

How the old reader tears, worked out from the stores and loads (STATIC reasoning):

- The writer stores `BUSY`, the 64 payload words, then `seq` right after the last payload word
  (no barrier between them), a barrier, then the plain length.
- The reader reads the head, checks the slot's header, copies 32 doublewords, then a barrier,
  `seq` and the length word.
- A torn copy needs the writer to be overwriting the reader's slot while the reader copies it,
  with its `seq` store landing between the reader's two final loads. So the reader must be
  exactly at the depth behind the writer, with the writer mid-send in its slot, when it copies;
  the SysTick holds stretch a send so that its `seq` store comes at varying times.

### Measured (HW · 2026-12-09, two cold boots)

| run | writer | reader pause | reader calls/s | empty | whole msg/s | Lost events/s |
|---|---|---|---|---|---|---|
| 28e6c9a3 | half the sends paused 0–127 µs; SysTick hold up to 1,023 iterations every 13 µs | 0–31 µs | 43,500 | 81 % | 8,340 | 37 |
| 56391cf9 | bursts of 2–16, pauses 0–63 µs; hold up to 127 every 7 µs | 0–7 µs | 90,100 | 55 % | 40,470 | 0.2 |
| 56391cf9, 300 s | as above | 0–7 µs | 89,000 | — | 40,480 | 0.3 |

Neither load lapped the reader enough: the first lost 0.4 % of the writer's messages, the
second about 0.001 %, and the second failed the minima (10 `Lost` results in 60 s, 99 in 300 s).
Both controls returned no corrupt message: 3.0 million whole messages with the first load,
12.6 million with the second.

### Derived from those two runs (STATIC arithmetic on HW counts)

- **Reader call:** 60 s minus the pauses (calls × mean pause) is the time spent in calls. With
  two runs, two equations in the cost of an empty call and of a call that returned a message or
  `Lost` give about 7.4 µs and 7.9 µs. The copy itself costs about 0.5 µs; most of a call is
  fixed cost.
- **Writer send:** 40,470 messages/s is 24.7 µs per message. A burst averages 9 sends and a pause
  31.5 µs plus a timer wake-up time w (unknown, not measured): 9 × send + 31.5 + w = 222 µs, so a
  send takes 21.2 µs less w/9, about 20 to 21 µs for w up to 10 µs. That is about three times
  the instruction count's estimate (5.7 µs, 7.7 µs with SysTick); the stores to shared memory are
  presumably slower than counted (HYP).
- So the reader is about three times as fast as the writer within a burst. It is lapped only
  when its call plus its pause takes longer than a send, so the reader's pause decides it.

### The pause setting (estimates from a model; not measured)

`model.py` is a small event model of the ring: the head and slot per send, and the reader's head
read, header check and re-read at fixed points of a 7.4 µs call (the points are guesses). It
reproduces the second run: about 90,000 calls/s, about half empty and almost no `Lost` at a
pause of 0 to 8 µs. For sends of 18 and 21 µs and a pause uniform from 0 to MAX_PAUSE_US it
gives:

| MAX_PAUSE_US | whole msg/s | Lost events/s | span lost | Lost on entry (catch-up) | Lost at header check | Lost at re-read |
|---|---|---|---|---|---|---|
| 16 | 38–39k | 2–7k | 4–15 % | 0–1 % | 80–87 % | 13–20 % |
| 24 | 20–29k | 12–25k | 29–56 % | 7–31 % | 66–87 % | 3–6 % |
| **32 (default)** | 10–14k | 24–31k | 64–79 % | 41–61 % | 38–58 % | 1–2 % |
| 48 | 3–4k | 27–28k | 89–92 % | 72–80 % | 20–27 % | 0.5 % |

- At 16 µs the mean call plus pause (15.4 µs) is below a send, and the reader is mostly level
  with the writer. Around 24 to 32 µs it is about one send long: the reader keeps falling to
  the depth behind and catching up, which is the state the race needs. Above that it is mostly
  more than the depth behind and loses messages on entry without copying.
- "Lost at re-read" is the copy that the writer overtook, the closest the reader comes to the
  tear window. The model puts it at 350 to 900 per second from 16 to 32 µs.
- The reader cannot tell these sources apart: all are the same `Err(Lost(n))`, and the columns
  exist only in the model.
- The default, 32 µs, meets the minima below with a wide margin across the send times above;
  24 µs is nearer the most re-read losses but meets the 25 % span share only narrowly if sends
  are slower than 21 µs.

The writer's pauses stay as they were: the measured send time depends on them, and the model
with pauses of 0 to 15 µs only moves the same curve towards smaller reader pauses.

## Build

```sh
cargo rp1 build --locked -p ring-lap --target thumbv7m-none-eabi --release
cargo rp1 check target/thumbv7m-none-eabi/release/ring-lap --hot-exits 0
cargo rp1 check target/thumbv7m-none-eabi/release/ring-lap --budget budgets.toml ring-lap
cargo build --locked --release --target aarch64-unknown-linux-musl -p ping-client --bin ring-lap
cargo build --locked --release --target aarch64-unknown-linux-musl --manifest-path lab/ring-lap/control/Cargo.toml
python3 lab/ring-lap/reread_order.py <dir>/ring-lap 256 word-then-seq
python3 lab/ring-lap/reread_order.py <dir>/ring-lap-control 256 seq-then-word
```

The control fetches this repository at 9910f651 from GitHub. Without `CARGO_TARGET_DIR`, it builds
into `lab/ring-lap/control/target`.

## Run

One cold boot of the image's boot set (RealOS path, as for `servo-skeleton`). In the Linux shell:
`ring-lap 60 > lap.txt`, then optionally `ring-lap-control 60 > control.txt` in the same boot (a
second reader in one boot works, HW 2026-12-09). The second argument sets MAX_PAUSE_US, for
example `ring-lap 60 24`, so one boot can try several settings without a rebuild; the verifier
reads `lap.txt` and `control.txt` only. Keep the runner's UART capture (`continuous/`)
next to them, then:

```sh
python3 lab/ring-lap/verify.py LOG --bundle ID
```

Expect in the second reader of a boot:

- `RING_LAP_STATUS phase=before shm=Ready`: the first reader already opened shared memory. The
  first reader of a boot starts with `shm=NotEnabled`. The verifier accepts both.
- A first `Lost(n)` with a large `n`: the messages the writer sent between the first reader's exit
  and the second's open. It comes before the second reader's first whole message, so it is in
  `lost` and `lost_events` but outside `writer_span` and `accounted`.

## What PASS means

`RING_LAP_VERDICT result=PASS` (see `verify.py` for the exact checks):

- the booted bundle and the image's single UART0 line;
- status before and after the reader: PCIe Up, SCMI serving, both cores Running, shared memory Ready;
- every message the fixed reader returned was whole and in order, and every gap was reported as
  `Lost`: no corrupt message, none backwards, none unaccounted for, no error;
- the writer lapped the reader, over a sample of set size: at least 60 s, at least 60,000 whole
  messages, at least 60,000 `Lost` results of which at least 100 are `Lost(1)`, and at least 25 %
  of the writer's span lost (losses between whole messages over the span).

The minima were set before the bursty writer first ran on hardware and have not changed since;
that run failed them (10 `Lost` results). They ask for 1,000 whole messages and 1,000 `Lost`
results per second, and a 25 % lapped share, far above the first run's 0.4 %. The model above
puts the default setting about ten times above the counts and well above the share. They are
not to be changed after a run.

What it does not show:

- A `Lost(n)` arises in two ways, and the reader cannot tell them apart: `try_recv` returns the
  same `Err(Lost(n))` for both, and this fixture adds no product hooks to separate them.
  - The writer took the reader's slot between the reader's check of the head and its last read
    of the slot: the slot shows `BUSY` or the next lap's `seq`, at the header read or at the
    re-read after the copy (`Lost(1)`; more when the head has moved further by then).
  - Catch-up: the head is more than two messages (the depth) ahead of the reader, so the oldest
    messages are already gone. The reader skips them: on entry without copying a payload, or
    after a header read or re-read that did not match. Three ahead gives `Lost(1)`.

  So the minima show that the writer lapped the reader and how large the sample was. They do
  not show that any copy was interrupted, let alone that a taking fell between the final two
  loads, the window the fix closes; nothing the reader can see shows that.
- It covers one copy shape. On hardware the writer always stores 32-bit words (thumbv7m) and the
  reader on Linux always loads 64-bit words (aarch64). The host test covers the other widths.
- A run with no corrupt message is a sample, not a proof that the race cannot happen.

The control is reported on its own line and never makes the verdict pass.
`RING_LAP_CONTROL result=REPRODUCED` means the pre-fix reader returned a corrupt message on this
hardware. `NOT_REPRODUCED` means it was exercised as above with no corrupt message: the race was not
reproduced on hardware, and the fixed reader's PASS then says nothing about the fix that the host
test does not. The other results are `NOT_EXERCISED` and `INVALID`.

## Host tests

`test_verify.py` (verifier and `reread_order.py`, made-up outputs); the reader's counting and
message format in `cargo test -p ping-client --bin ring-lap`. `python3 lab/ring-lap/model.py
[MAX_PAUSE_US …]` prints the model's table.
