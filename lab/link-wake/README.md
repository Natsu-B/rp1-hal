# Link-wake delivery fixture

**STATIC · 2026-11-27.** This image uses NOTE v3 with the delivery fixture and the single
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

Commands 1, 2 and 3 select stop, panic and UsageFault. Command 4 asks proc1
for a test pulse without a terminal transition. Proc1 scans terminal SRAM
on entry and after events. A proc0 terminal can wake proc1 even before any
ring is attached. Proc1's deliberate stop can publish and pulse before
parking. A fault or panic in proc1 can leave the vector without an owner.
If PCIe is down, the terminal stays eligible for a later scan after a
doorbell or terminal event. IRQ53 signals loss, and the fixture has no
automatic transition back to Up or dedicated retry event.
Start from a cold boot with old writers and posted accesses drained.

A legacy executable needs the matching schema-2 boot set. With the
`ping-client`, run
`lab/ping/legacy-launch.sh ./ping-client --legacy irq ./old-client`. The launcher
waits for Ready, releases its mappings and then executes the client.

## Startup storage

**STATIC.** V3 clears the exported header and region storage, including
alignment padding, before publishing Ready. The ATU still maps the full
reservation. Schema-2 initialization and the legacy launcher retain the
full clear. DDR store width remains a separate follow-up.

**HW · 2026-11-29.** The default layout's DDR fill took 17.661 ms, about
22.6 ms less than the matched full-reservation fill. Fill time scales with
the exported size. Exporting the whole 1 MiB would put it back near 40 ms,
based on the full-fill measurement. Console output with local IRQs disabled
on the MSI-X CPU remains a Linux-side source of startup delay on both profiles.

## RPC round-trip latency

**HW · 2026-11-29.** Back-to-back, 1,000 RPCs per boot on the dual-core
link-wake lab profile, three cold boots per build. Candidate p50 increased
by about 0.2 µs. The paired credit exemption removed the slow mode.

| Build | p50 range (µs) | Worst p99 (µs) | Worst max (µs) | Over 16 µs per boot |
|---|---:|---:|---:|---:|
| Main `ad7c180` | 12.778–12.796 | 13.333 | 22.204 | 1, 2, 2 |
| PR C `9c30cec` | 12.982–13.000 | 13.370 | 24.167 | 2, 2, 1 |

`lab/ping/rtt-realtime.sh` applies and checks the
[real-time client settings](../../examples/linux-ping/README.md#real-time-rpc-clients-on-cm5).
`ping-client` locks its memory with `RP1_PING_MLOCK=1`. `lab/ping/rtt-observe.sh`
records the scheduler, affinity, memory lock, and events observed around RTTs
above 25 µs. Pass `wake rtt` for ABI v3 and `irq reference` for ABI v2. Set
`RP1_RTT_RT=1` to run either probe under the real-time configuration after
applying the boot and IRQ settings.

For the 1 kHz control and image-load fixture, build `ping-firmware`
with `ping-control` (proc0) or `ping-control-local` (proc1). The plain
`link-wake` build uses its one-second heartbeat on proc0.
