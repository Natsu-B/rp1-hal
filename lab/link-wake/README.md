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
| `0x24` | proc0 command |
| `0x28` | proc1 command |
| `0x2c` | Vector state (0 starting, 1 low and ready, 2 a source check or pulse failed) |
| `0x34` | proc1 completion: the command word's bits 8..32, then what proc1 did in bits 0..8 |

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

**HW · 2026-12-08, one cold boot at `a84e610`.** The cold-boot procedure (store the command
word, ring the core's force) works. At boot the vector state was 1 and UART0 stayed silent.
Command 4 on proc1 raised one `rp1:irq` interrupt and left the vector state 1. Command 1 on
proc1 left it `Stopped` with reason 1, while proc0 kept running and serving SCMI and the vector
state stayed 1. The stop's terminal pulse was not observed, so "proc1's deliberate stop can
publish and pulse" is still HYP, as are the rest of the paragraph above (proc0 terminals,
panic and fault, PCIe down, IRQ53).

**STATIC (Raspberry Pi Linux 6.12.75 source).** What the a186 count can and cannot say.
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

That run's probe never opened `rp1:irq`, and nothing else did. The flat count after the stop is
consistent with the interrupt being left disabled after the test pulse; it does not show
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
python3 lab/link-wake/verify.py <log directory> --bundle <rp1.bundle ID of the deployed set>
```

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
