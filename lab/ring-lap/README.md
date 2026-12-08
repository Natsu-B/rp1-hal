# ring-lap: an overwrite ring read on Linux while the writer laps the reader

**STATIC · no hardware run yet.** Everything below is design, build output and host tests.

The overwrite ring's reader copies a slot and then reads its header again. Before b165294f it
re-read `seq` and then the length word; a writer that stored the new `seq` and the plain length
between those two loads left a copy that mixed two messages and was accepted. The host test
`overwrite_pop_never_returns_a_torn_payload` (rp1-proto) runs every interleaving; this fixture
reads a real ring on Linux while proc1 laps it.

## What runs

- **Writer** (`ring-lap`, this package): proc1 sends message 0, 1, 2, … into `lap`, a depth-2
  overwrite ring of 256-byte messages (`[u32; 64]`), through the product API (`link.lap.send`).
  Half of the sends follow the previous one at once, the others after a pause of 0 to 127 µs,
  so the reader is lapped often and at varying points of its copy. Proc1's SysTick (13 µs)
  preempts the writer and holds it for 0 to 255 iterations of `subs; yield; bne`, which
  stretches a send at varying points between its stores. At 4 to 6 cycles per iteration on the
  Cortex-M3 the longest hold is 5.1 to 7.7 µs at 200 MHz (STATIC, from the instruction timings,
  not measured), so the handler ends within the period. Proc0 starts the platform and logs one line, `PLAT_INIT ok=1 …`.
- **Message**: every word is derived from the sequence number
  (`ping-client/src/bin/ring-lap/payload.rs`, shared with the writer), so a copy that mixes two
  messages names two sequence numbers.
- **Reader** (`ping-client`'s `ring-lap [SECONDS]`, default 60): calls `try_recv` for SECONDS with
  a random busy pause of 0 to 31 µs after each call. Each result is a whole message, a corrupt one,
  `Lost(n)`, empty, or another error (which ends the run). Whole messages must come in order, and
  each gap must equal the losses reported since the previous message. Prints `RING_LAP …` and exits
  non-zero unless all of that held.
- **Control** (`control/`, not in the workspace): the same reader source built against
  rp1-linux and rp1-proto at 9910f651, the commit before the fix. Between the two commits
  `rp1-proto/src/shm/ring.rs` is the only change in either crate, so the receive path is the
  same apart from the re-read. The binaries differ in more than that: `ping-client` enables
  rp1-linux's `test-hooks` (code outside the receive path) and the two have different names. `reread_order.py` checks the
  disassembly of both binaries (CI does this too): `ring-lap` re-reads length word, `dsb`, `seq`;
  `ring-lap-control` re-reads `seq` then the length word. Its line says `reader=ring-lap-control`.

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
`ring-lap 60 > lap.txt`, then optionally `ring-lap-control 60 > control.txt`. Keep the runner's
UART capture (`continuous/`) next to them, then:

```sh
python3 lab/ring-lap/verify.py LOG --bundle ID
```

## What PASS means

`RING_LAP_VERDICT result=PASS` (see `verify.py` for the exact checks):

- the booted bundle and the image's single UART0 line;
- status before and after the reader: PCIe Up, SCMI serving, both cores Running, shared memory Ready;
- every message the fixed reader returned was whole and in order, and every gap was reported as
  `Lost`: no corrupt message, none backwards, none unaccounted for, no error;
- the writer lapped the reader, over a sample of set size: at least 60 s, at least 10,000 whole
  messages, at least 100 `Lost(1)` results, and more messages sent than read. These minima were
  set before any hardware run.

What it does not show:

- A `Lost(1)` arises in two ways, and the reader cannot tell them apart: `try_recv` returns the
  same `Err(Lost(1))` for both, and this fixture adds no product hooks to separate them.
  - The writer took the reader's slot between the reader's check of the head and its last read
    of the slot: the slot shows `BUSY` or the next lap's `seq`, at the header read or at the
    re-read after the copy.
  - Catch-up: the head is three messages ahead of the reader (depth 2 plus one), so the oldest
    message is already gone. The reader skips it: on entry without copying a payload, or after
    a header read or re-read that did not match.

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
