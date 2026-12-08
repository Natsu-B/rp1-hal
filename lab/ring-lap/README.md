# ring-lap: an overwrite ring read on Linux while the writer laps the reader

**STATIC · this version has not run on hardware.** Everything below is design, estimates, build
output and host tests.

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
- **Reader** (`ping-client`'s `ring-lap [SECONDS]`, default 60): calls `try_recv` for SECONDS with
  a random busy pause of 0 to 7 µs after each call. Each result is a whole message, a corrupt one,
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

The first hardware run (HW 2026-12-09, at 28e6c9a3) had a writer that paused after half of its
sends and a SysTick hold of up to 1,023 iterations every 13 µs, which took nearly all of proc1.
The writer managed about 8,400 messages/s, 80 % of the reader's calls found the ring empty and
only about 0.4 % of the messages were lost to laps. The control showed no torn message in
3.0 million whole messages.

How the old reader tears, worked out from the stores and loads (STATIC reasoning, timings HYP):

- The writer stores `BUSY`, the 64 payload words, then `seq` right after the last payload word
  (no barrier between them), a barrier, then the plain length.
- The reader loads 32 payload doublewords over PCIe, each a round trip, then a barrier, `seq` and
  the length word. Its copy takes far longer than the writer's stores.
- A torn copy needs the writer to start overwriting the reader's slot late in the copy, so that
  the words the reader still has to load are new, and its `seq` store must land between the
  reader's two final loads. A writer that runs freely finishes its payload and `seq` long before
  the reader finishes the copy, and the re-read sees the new `seq`. So it also needs the writer
  held after it passed the reader and before its `seq` store: a SysTick hold of the right length.
- The slot must not have been overwritten earlier in the same copy: otherwise `seq` is already
  new at the re-read.

Hence the load:

- **Bursts** make the writer run ahead of the reader by more than the depth, so laps are common.
- **Pauses of 0 to 63 µs**, of the order of one copy, let the reader finish copies between bursts
  and make the next burst's first overwrite of the reader's slot fall at varying points of a
  copy, including its end. Bursts alone would overwrite each slot every two sends, early in
  every copy.
- **SysTick every 7 µs, holds of 0 to 3.8 µs**: about half of the sends (a send's payload stores
  take about 3 µs, see below) contain a hold somewhere, of varying length, at about a quarter of
  proc1's time.
- **Reader pauses of 0 to 7 µs** vary where the reader's copies start relative to the writer's
  sends without leaving the reader far behind.

### Estimated rates (from instruction counts; not measured)

- One send (`fill` plus `RingTx::push`, overwrite path), from the disassembly: `fill` is 6
  instructions per word and the payload copy 8 instructions per word, about 7 and 10 cycles with
  the taken branch, for 64 words: about 450 + 640 cycles, plus about 40 cycles and three barriers.
  About 1,130 cycles, 5.7 µs at 200 MHz, not counting stalls of the stores to shared SRAM
  (unknown). SysTick takes about a quarter of proc1 (on average 64 iterations of 5 cycles plus
  entry and return, about 360 of every 1,400 cycles), so about 7.7 µs per send.
- A burst averages 9 sends, about 69 µs, then a pause averaging 31.5 µs plus the timer wake-up
  (unknown): about 9 messages per 100 µs, roughly 90,000 messages/s.
- The reader's copy of one message took about 30 µs in the first run (60 s less the empty calls
  and pauses, over the whole messages; a rough estimate). It can read at most about 33,000
  messages/s, and in practice about one per burst and pause: roughly 10,000 whole messages/s,
  with about 90 % of the writer's messages lost to laps.
- Lost results: about two per burst (one after a copy that the burst interrupted, then catch-ups),
  roughly 20,000/s. Roughly half of them should come after an interrupted copy and half from
  copy-free catch-up on entry; this split is a guess, and the reader cannot measure it (see
  below).

These numbers are estimates. Shared-SRAM store stalls or a slower timer wake-up lower the writer's
rate; a faster or slower PCIe read moves the reader's.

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
second reader in one boot works, HW 2026-12-09). Keep the runner's UART capture (`continuous/`)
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

The minima were set for this load before it ran on hardware, a factor of about ten below the
estimates above (1,000 whole messages and 1,000 `Lost` results per second against about 10,000
and 20,000), because the estimates rest on unmeasured store and wake-up times. The 25 % lapped
share is far above the first run's 0.4 % and far below the estimated 90 %: a run that meets it
was lapped much harder than the first one. They are not to be changed after a run.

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
