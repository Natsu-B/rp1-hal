# Link-wake delivery fixture

**STATIC · 2026-11-27.** This image uses the NOTE link wake with the delivery fixture and the single
vector owner on proc1. Its build script selects the internal profile for
testing terminal delivery and raw vector pulses. The build and ELF checks run in CI.

```sh
cargo rp1 build --locked -p link-wake-fixture --features firmware --target thumbv7m-none-eabi --release
cargo rp1 check target/thumbv7m-none-eabi/release/link-wake-fixture
```

**HYP · 2026-11-27.** For a future cold-boot delivery test, the fixture's
link SRAM scratch fields are as follows. The host reads the same link window
after each command store, then rings that core's GPIO force (26 on proc0 and
27 on proc1). Allow one outstanding command per core. The host observes a
terminal command through the existing status block.

| Offset | Purpose |
| --- | --- |
| `0x3ec4` | proc0 command |
| `0x3ec8` | proc1 command |
| `0x3ecc` | Vector state (0 starting, 1 low and ready, 2 a source check or pulse failed) |
| `0x3ed4` | proc1 completion: the command word's bits 8..32, then what proc1 did in bits 0..8 |

A command word holds the command in bits 0..8; the host may put a sequence number above it.
Proc1 writes its completion word after the pulse attempt (and, for a stop, before it parks):
1 `pulse_terminals` returned `Ok(true)`, 2 command 4's test pulse returned `Ok`, 3 nothing to
pulse, 4 a check or pulse failed, 5 PCIe was not up.

Commands 1, 2 and 3 select stop, panic and UsageFault. Command 4 asks proc1
for a test pulse without a terminal transition. Proc1 scans terminal SRAM
on entry and after events. A proc0 terminal can wake proc1 even before any
ring is attached. Proc1's deliberate stop can publish and pulse before
parking. A fault or panic in proc1 can leave the vector without an owner.
If PCIe is down, the terminal stays eligible for a later scan after a
doorbell or terminal event. IRQ53 signals loss, and the fixture has no
automatic transition back to Up or dedicated retry event.
Start from a cold boot with old writers and posted accesses drained.

**HW · 2026-12-09, one cold boot at `d259ae5`.** The cold-boot procedure (store the command
word, ring the core's force) works, and proc1's deliberate stop publishes and pulses.
`link-wake-probe 1:4 1:1` with `verify.py`, all eight checks PASS:
- At open, the vector state was 1, both cores ran and no interrupt was pending. UART0 stayed silent.
- Command 4 on proc1 (sequence 1): one interrupt read through UIO and one counted by the kernel,
  and the completion word reported the test pulse sent (outcome 2). The vector state stayed 1.
- Command 1 on proc1 (sequence 2): no stale activity in the quiet window before it, then one
  interrupt read through UIO and one counted by the kernel in its own window. Its completion
  word reported that `pulse_terminals` returned `Ok(true)` (outcome 1). Proc1 was `Stopped`
  with reason 1, while proc0 kept running and serving SCMI and the vector state stayed 1.
- The kernel's `rp1:irq` count rose by 2 over the run, matching the probe.

The first run (HW · 2026-12-08 at `a84e610`, before the probe existed) saw the same states, but
not the stop's interrupt: its scratch probe never opened `rp1:irq` (see below).

Proc0's stop, panic and fault were run as their own plans (HW · 2026-12-09, below). Still HYP:
proc1 panic and fault, PCIe down and IRQ53 (the rest of the paragraph above).

**STATIC (Raspberry Pi Linux 6.12.75 source).** What a count that never enables `rp1:irq` can
and cannot say.
- The RP1 driver (`drivers/mfd/rp1.c`) installs `handle_level_irq` on each child interrupt,
  `rp1:irq` included. Setting the edge type only changes RP1's MSI-X configuration, not that
  flow handler.
- `handle_level_irq` (`kernel/irq/chip.c`) masks and acks on entry. If the interrupt is
  disabled, it sets `IRQS_PENDING` and returns before the interrupt is counted for
  `/proc/interrupts`.
- `uio_pdrv_genirq` disables the interrupt in its handler. It enables it again when user space
  writes a nonzero value to `/dev/uioN`.
- Enabling makes a retained pending interrupt eligible for delivery. Whether the kernel resends
  one it recorded as pending is conditional (`kernel/irq/resend.c`).
- Opening `/dev/uioN` baselines the new file's event count (`drivers/uio/uio.c`). An event the
  kernel published before the open is therefore never reported to that file.

The 2026-12-08 run's scratch probe never opened `rp1:irq`, and nothing else did. Its flat count
after the stop is consistent with the interrupt being left disabled after the test pulse; it does not show
whether the stop pulsed. rp1-linux's own wait path (`notify::listener`) writes 1 when it opens
the node and after every count it reads, and `rp1_linux::fixture::IrqEvents` does the same.

`ping-client`'s `link-wake-probe` holds `rp1:irq` for the whole run. Before each command it
counts a quiet window as stale activity. It sends `sequence << 8 | command` and reports, per
command, its own UIO count, the kernel's `rp1:irq` delta, a count left ready at the deadline and
proc1's completion word. `verify.py` passes the stop pulse (`stop_pulse`) only on the stop's own
row: one interrupt read, one counted by the kernel, and a completion that says
`pulse_terminals` returned `Ok(true)`. Stale activity, a count in flight or a missing completion
make it inconclusive. Totals never stand in for a row.

```sh
link-wake-probe 1:4 1:1          # on the CM5, as root; output to probe.txt
linux-status > status-end.txt
python3 lab/link-wake/verify.py <log directory> --bundle "$(cat <log directory>/expected-bundle.txt)"
```

The runner writes `expected-bundle.txt` at deploy time from `rp1.bundle=` in the cmdline.txt
it staged to TFTP.

### proc0 terminals

The fixture's proc0 also takes commands 1, 2 and 3 (stop, panic, UsageFault). A parked proc0
keeps serving SCMI, so these do not stop the clock provider. A core reaches one terminal state
per boot, so each is its own cold boot, with proc1's test pulse first as on the default plan.
Proc1 delivers proc0's terminal from its terminal scan, not from a command: it writes no
completion word, which stays sequence 1's test pulse. The plans and their minima, fixed before
any run (`verify.py --plan`):

| Plan | Probe | proc0 after the command | Terminal pulse (the command's own row) |
| --- | --- | --- | --- |
| `proc0-stop` | `link-wake-probe 1:4 0:1` | Stopped, reason 1 | one interrupt read, one counted by the kernel |
| `proc0-panic` | `link-wake-probe 1:4 0:2` | Panicked, reason 0 | the same |
| `proc0-fault` | `link-wake-probe 1:4 0:3` | Fault, reason 6 (UsageFault) | the same |

In each, proc1 stays Running with the vector state 1, and `status-end.txt` is exactly the
`RP1_STATUS` line with `pcie=Up scmi=Serving(requests>0)` and both `RP1_CORE` lines in those
states. Stale activity or a count in flight makes the pulse check inconclusive, as on the default
plan. `scmi=Serving` is the status page's word; these rows do not count answered SCMI requests
after the terminal (`lab/fault-inject` does).

Per plan, after a cold boot of the same image:

```sh
link-wake-probe 1:4 0:N > probe.txt          # N = 1, 2 or 3; on the CM5, as root
linux-status > status-end.txt
python3 lab/link-wake/verify.py <log directory> --bundle "$(cat <log directory>/expected-bundle.txt)" \
  --plan proc0-stop                          # proc0-panic for N = 2, proc0-fault for N = 3
```

`LINK_WAKE_RESULT=PASS` (exit 0) is the expected end marker of each.

**HW · 2026-12-09, one cold boot per plan, same image.** All three plans gave
`LINK_WAKE_RESULT=PASS` with all eight checks passing, on the first attempt:

| Plan | proc0 in `status-end.txt` | `rp1:irq` over the run |
| --- | --- | --- |
| `proc0-stop` | `state=Stopped reason=1` | 0 → 2 |
| `proc0-panic` | `state=Panicked reason=0` | 0 → 2 |
| `proc0-fault` | `state=Fault reason=6` | 0 → 2 |

In each, the command's own row read `irq=1 late=0 kernel=1 stale=0` with the vector state 1,
proc1's completion word stayed sequence 1's test pulse (`completion_seq=1 outcome=2`), proc1
stayed `Running` with reason 0, UART0 stayed silent, and `status-end.txt` was exactly the three
lines with `pcie=Up scmi=Serving(…)`. A normal cold boot recovered each.

Not checked: answered SCMI requests after the terminal (the rows read only the status page's
word; `lab/fault-inject` counts them), and PCIe down (PERSTn) with any terminal, which was not run.

## Startup storage

**STATIC.** Startup clears the exported header and region storage, including
alignment padding, before publishing Ready. The ATU still maps the full
reservation.

**HW · 2026-11-29.** The default layout's DDR fill took 17.661 ms, about
22.6 ms less than the matched full-reservation fill. Fill time scales with
the exported size. Exporting the whole 1 MiB would put it back near 40 ms,
based on the full-fill measurement. Console output with local IRQs disabled
on the MSI-X CPU remains a Linux-side source of startup delay on both profiles.

## RPC round-trip latency

**HW · 2026-11-29.** Back-to-back, 1,000 RPCs per boot on the dual-core
link-wake lab profile, three cold boots per build. Candidate p50 increased
by about 0.2 µs. The paired credit exemption removed the slow mode.
[Link RPC round-trip evidence](../../docs/evidence/link-rtt.md) explains the steps in
these distributions: a reply that misses the client's first look is taken about 3.1 µs later.

| Build | p50 range (µs) | Worst p99 (µs) | Worst max (µs) | Over 16 µs per boot |
|---|---:|---:|---:|---:|
| Main `ad7c180` | 12.778–12.796 | 13.333 | 22.204 | 1, 2, 2 |
| PR C `9c30cec` | 12.982–13.000 | 13.370 | 24.167 | 2, 2, 1 |

`lab/ping/rtt-realtime.sh` applies and checks the
[real-time client settings](../../examples/linux-ping/README.md#real-time-rpc-clients-on-cm5).
`ping-client` locks its memory with `RP1_PING_MLOCK=1`. `lab/ping/rtt-observe.sh`
records the scheduler, affinity, memory lock, and events observed around RTTs
above 25 µs. Pass `wake rtt`. Set
`RP1_RTT_RT=1` to run the probe under the real-time configuration after
applying the boot and IRQ settings.

For the 1 kHz control and image-load fixture, build the `ping-control`
(proc0) or `ping-control-local` (proc1) image. The plain `ping-wake`
image uses its one-second heartbeat on proc0.
