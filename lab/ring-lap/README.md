# ring-lap: an overwrite ring read on Linux while the writer laps the reader

The overwrite ring's reader copies a slot and then reads its header again. Before b165294f it
re-read `seq` and then the length word; a writer that stored the new `seq` and the plain length
between those two loads left a copy that mixed two messages and was accepted. The host test
`overwrite_pop_never_returns_a_torn_payload` (rp1-proto) runs every interleaving; this fixture
reads a real ring on Linux while proc1 laps it.

## Result (HW · 2026-12-09)

**What passed:** the fixed reader returned only whole, in-order, fully accounted messages
while the writer lapped it heavily. `RING_LAP_VERDICT result=PASS` at the default pause (32 µs,
60 s): 1,320,981 whole messages, 1,083,365 `Lost` results, 46 % of the writer's span lost. It ran
five times, at pauses of 24, 32 and 48 µs, for 60 s and 300 s, and read 20.6 million whole messages
around 10.4 million `Lost` results. None was corrupt, backwards or unaccounted for.

**What it does not show:** that the fix is needed or that it works on this hardware. The
control, the reader before the fix, read 18.3 million whole messages around 8.3 million `Lost`
results in three runs (`RING_LAP_CONTROL result=NOT_REPRODUCED`), and none was torn. The race the
fix closes did not happen here, so the hardware run does not demonstrate the fix; the fix rests
on the host interleaving test.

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
  scheduler's granularity. `max_pause_us=` is in its `RING_LAP` line. Each result is a whole
  message, a corrupt one, `Lost(n)`, empty, or another error (which ends the run). Whole messages must come in order, and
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

Two earlier loads lapped the reader too little (HW · 2026-12-09). The first writer ran at about
8,400 messages/s because the SysTick hold took nearly all of proc1; 0.4 % of its messages were
lost to laps. The bursty writer (this one) runs at 40,500 messages/s, but a reader pausing 0 to
7 µs kept up with it: 10 `Lost` results in 60 s, which failed the minima. From those two runs
(STATIC arithmetic on the counts) a reader call costs about 7.4 µs and a send about 20 to 21 µs,
so the reader is lapped only when a call plus its pause takes longer than a send: the reader's
pause decides the lapping, hence MAX_PAUSE_US.

### Measured per setting (HW · 2026-12-09)

The writer ran at 40,500 messages/s in every run. Lapped share is (accounted − messages) /
writer_span.

| MAX_PAUSE_US | runs (fixed reader, control) | whole msg/s | `Lost` results/s | lapped share | empty calls |
|---|---|---|---|---|---|
| 24 | 60 s and 300 s; 300 s | 34,800–35,100 | 5,400–5,700 | 0.13–0.14 | 20–21 % |
| 32 (default) | 60 s and 300 s; 60 s and 300 s | 21,200–22,000 | 18,100–18,800 | 0.46–0.48 | 9–10 % |
| 48 | 60 s; — | 6,900 | 26,600 | 0.83 | 2 % |

- 24 µs does not meet the 25 % share: the fixed reader's verdict would fail and the control
  would be `NOT_EXERCISED`.
- 32 µs meets every minimum: the share by about 0.2, the counts many times over.
- 48 µs is lapped hardest; a quarter of its `Lost` results skip more than one message.
- The fixed reader and the control gave the same rates at each setting.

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

**STATIC.** The pinned control reader accepts only wire-3 firmware. The recorded
same-boot comparison stands for wire 3. On wire 4 run only the fixed reader and
skip the control steps below. There is no wire-4 same-boot control.

One cold boot of the image's boot set (RealOS path, as for `servo-skeleton`). In the Linux shell:
`ring-lap 60 > lap.txt`, then optionally `ring-lap-control 60 > control.txt` in the same boot (a
second reader in one boot works, HW · 2026-12-09). The second argument sets MAX_PAUSE_US, for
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

The minima were set before the bursty writer first ran on hardware and have not changed since:
1,000 whole messages and 1,000 `Lost` results per second, and a 25 % lapped share, far above the
first load's 0.4 %. The second load failed them; the default setting met them (table above).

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
message format in `cargo test -p ping-client --bin ring-lap`.
