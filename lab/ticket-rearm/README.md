# ticket-rearm: a Linux wait whose ticket is spent without visible data

**HW · 2026-12-09, one cold boot.** PASS, and the control reproduced the bug (below).

An IRQ receive wait on Linux publishes a ticket and sleeps; RP1 spends the ticket when it pulses.
Before the re-arm fix (rp1-link 3119e2fa, rp1-linux 11d4c12b and 51a80af1), a publication whose
data the waiter did not see (an empty batch or `flush()` on an empty ring, or an overwrite `head`
read mid-wrap) spent the ticket, the waiter found the ring empty and slept on, and the next
publication sent no pulse: the wait slept to its deadline with data waiting. The fix has two
halves: RP1's `flush` and `send_slice(&[])` no longer wake for a fully consumed ring, and Linux
arms a fresh ticket when a scan after a wake finds the ring empty under a spent one. Host tests
cover both. This fixture produces the spent ticket on hardware and shows whether the Linux half
works there.

## Result (HW · 2026-12-09)

**What passed:** in every one of 100 rounds the fixed reader's ticket was spent by an empty wake
(`empty_pulsed=1`, on proc1's first attempt), the reader re-armed, and the data's wake pulsed it
(`data_pulsed=1`). Every round printed `sleeps=2 woken=2 rechecks=0 late=0 deadline_checks=0`,
and the data came 20.079 to 20.141 ms after the round's start, against the 20 ms delay.
`TICKET_REARM_VERDICT result=PASS`.

The control (the same reader against rp1-linux at 8b50c957, in the same boot) slept to its
deadline in all 100 rounds: 1000.603 to 1001.049 ms, `woken=1 late=1 deadline_checks=1` and
`data_pulsed=0` in each, so the data's wake found no armed ticket.
`TICKET_REARM_CONTROL result=REPRODUCED slept_to_deadline=100`. In 25 of its rounds proc1's
first empty wake found no ticket yet and the second, 50 µs later, pulsed (`attempts=2`); those
rounds are otherwise the same. So on this hardware the re-arm is what wakes the fixed reader.

**What it does not show:** a spent ticket arising from product code. The spend is forced by a
`test-hooks` lab hook, and after the RP1 half of the fix `flush` and `send_slice(&[])` no longer
publish for a consumed ring; that half rests on the host tests. Nor does it show the overwrite
mid-wrap form of the spend.

## What runs

- **Publisher** (`ticket-rearm`, this package, proc1): per round, on `[round, delay_ms]` from the
  `go` ring (polled every 100 µs), it calls `RingTx::__wake_even_if_consumed` on the empty `up`
  ring every 50 µs until one pulses. That is `flush` without the consumed-ring check, the
  publication that spent the ticket before the fix (a `test-hooks` lab hook; product code cannot
  make it). A pulse means a reader was waiting and its ticket is now spent. Proc1 then waits
  `delay_ms`, pushes the data message, wakes for it the same way and records whether that wake
  pulsed (only a reader that armed a fresh ticket meanwhile can be pulsed), and sends a report.
- **Reader** (`ping-client`'s `ticket-rearm [ROUNDS [DELAY_MS [DEADLINE_MS]]]`, defaults 100, 20
  and 1000): per round it sends `go`, calls `recv` on `up` with the deadline, times it, reads the
  report and prints one `TICKET_REARM_ROUND` line with the `WaitStats` deltas.
- **Control** (`control/`, not in the workspace): the same reader source built against rp1-linux
  at 8b50c957, the last main commit before the re-arm. The other rp1-linux changes between the two
  (an expired direct RPC call times out first; when it reads the clock) are outside the receive path.

Expected, from the code (written before the run, which matched it): the fixed reader is woken by the empty wake, finds
the ring empty under a spent ticket, re-arms and is woken again by the data's pulse about 20 ms
after the round started. The control sleeps on after the empty wake; the data's wake finds no
armed ticket and does not pulse, and the control finds the data in its final scan at the 1 s
deadline.

## What it can and cannot support

- Can: on hardware, when a ticket is spent by a publication the reader cannot see, the Linux
  wait of the fixed rp1-linux arms a fresh ticket, so the next publication wakes it (every round
  of 100, 20 to 70 ms after the start, no deadline scan). With `REPRODUCED`, also that the same
  wait without the re-arm (rp1-linux at 8b50c957) sleeps to its deadline on this hardware, so the
  re-arm is what wakes the fixed reader.
- The spend is forced: proc1 calls a `test-hooks` lab hook that product code cannot reach
  (`rp1-build/tests/test_hooks.rs` checks that it stays behind the feature). It does not show
  that a spent ticket happens with product code, or how often: after the RP1 half of the fix,
  `flush` and `send_slice(&[])` no longer publish for a consumed ring, and the host tests cover
  that half. Nor does it cover the overwrite mid-wrap form of the spend, which needs a race the
  fixture does not control.
- `data_pulsed` is RP1's view of the data's wake; the Linux view is `woken`, `late` and
  `deadline_checks`. The verifier requires both to agree.

## Build

At the commit under test, in the repository root (`CARGO_BUILD_JOBS=2`):

```sh
cargo rp1 build --locked -p ticket-rearm --target thumbv7m-none-eabi --release
cargo rp1 check target/thumbv7m-none-eabi/release/ticket-rearm --hot-exits 0
cargo rp1 check target/thumbv7m-none-eabi/release/ticket-rearm --budget budgets.toml ticket-rearm
cargo build --locked --release --target aarch64-unknown-linux-musl -p ping-client --bin ticket-rearm
cargo build --locked --release --target aarch64-unknown-linux-musl --manifest-path lab/ticket-rearm/control/Cargo.toml
sha256sum target/thumbv7m-none-eabi/release/ticket-rearm \
  target/aarch64-unknown-linux-musl/release/ticket-rearm \
  lab/ticket-rearm/control/target/aarch64-unknown-linux-musl/release/ticket-rearm-control
```

The control fetches this repository at 8b50c957 from GitHub; it is the same reader source built
against that rp1-linux. Without `CARGO_TARGET_DIR`, it builds into `lab/ticket-rearm/control/target`.

## Run

**STATIC.** The pinned control reader accepts only wire-3 firmware. The recorded
same-boot comparison stands for wire 3. On wire 4 run only the fixed reader and
skip the control steps below. There is no wire-4 same-boot control.

1. Deploy the image's boot set on the RealOS path, as for `ring-lap`: the firmware ELF above as
   `RP1_ELF`, and both readers (`ticket-rearm`, `ticket-rearm-control`) in the client directory
   installed in the root. Record `rp1.bundle=` of the staged `cmdline.txt` as the bundle ID.
2. Start the UART captures (`continuous/`) and cold-boot the CM5 (force-boot).
3. In the Linux shell on UART10, as root, the fixed reader first, then the control, in the same
   boot:

   ```sh
   ticket-rearm > rearm.txt; echo rearm exit=$?            # defaults only; about 3 s
   ticket-rearm-control > control.txt; echo control exit=$? # about 100 s
   ```

   End markers: `TICKET_REARM_END reader=ticket-rearm rounds=100` and `rearm exit=0`, then
   `TICKET_REARM_END reader=ticket-rearm-control rounds=100` and `control exit=0`. The control's
   first status line reads `shm=Ready` (the fixed reader opened shared memory).
4. Copy `rearm.txt` and `control.txt` next to `continuous/` in the log directory LOG and run

   ```sh
   python3 lab/ticket-rearm/verify.py LOG --bundle ID
   ```

   It prints `TICKET_REARM_VERDICT result=PASS|FAIL|INCONCLUSIVE` (exit 0, 1, 2) and, with
   `control.txt`, `TICKET_REARM_CONTROL result=REPRODUCED|NOT_REPRODUCED|INVALID`. The expected
   result is `PASS` and `REPRODUCED`.

## What PASS means

The plan and the minima were fixed before any hardware run (`verify.py`): 100 rounds, 20 ms delay,
1 s deadline; in every round the empty wake pulsed (else INCONCLUSIVE: no spent ticket), the
data's wake pulsed, the data came 20 to 70 ms after the round's start, and the wait was woken at
least twice with no deadline scan and no late data. A single round outside that fails the run.
The control is reported on its own line and never makes the verdict pass; `NOT_REPRODUCED` means
the wait without the re-arm did not sleep to its deadline in every round, so the fixed reader's
PASS would not show that the re-arm is what wakes it.

## Host tests

`test_verify.py` (made-up outputs, including the failing and inconclusive cases, and the
control's rounds judged by the fixed reader's rule, which must fail); the hook in
`cargo test -p rp1-link --features test-hooks the_lab_wake`, and its gate in
`cargo test -p rp1-build --test test_hooks`.
