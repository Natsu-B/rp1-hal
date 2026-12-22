# Linux shared-memory proof (`shm-firmware`, `shm-linux`)

STATIC: `shm-firmware` uses dual-core UART0 logging, SCMI, and a typed `ping` RPC on GPIO27.
The workload uses reader-local rings, a 1 MiB block and a command block. `shm-linux` checks 1,000,000 messages
in each direction in reject mode, every word of the block in both directions, overwrite
accounting, M3 scalar DDR read latency/read bandwidth/posted-write bandwidth, and the isolated
M3 per-message push/pop cost (commands 7/8, Linux idle on the link page).
Rates include API/loop overhead; M3 writes include a same-window read to drain PCIe writes.

STATIC: the SRAM/DDR micro-profile (command 9) is opt-in. The default firmware and
`shm-linux` omit it; `shm-linux` prints `PROFILE skipped`. Set `SHM_PROFILE=1` when using
`lab/build-shm.sh` to build the focused firmware and matching `sram-profile` client.
Use the focused procedure below for this pair. The full regression verifier requires
the default image's peripheral proofs.
The firmware also has `i2c`, `adc` and `spi` features, all enabled by default for
`lab/check-shm.sh`. Use `--no-default-features` for SHM/ping/SCMI alone, or add
`--features i2c` (or `adc`, `spi`, `sram-profile`, comma-separated) for a focused image.
For example, build a profile-only image with:

```sh
cargo rp1 build -p shm-firmware --target thumbv7m-none-eabi --release \
    --no-default-features --features sram-profile
cargo build -p shm-linux --target aarch64-unknown-linux-musl --release --features sram-profile
```

The `dma` feature (not default) adds the DMA proof (`src/dma_proof.rs`, proc1 declares
`dma = {}` in every profile, so Linux's `rp1_dma` is always disabled in the lab): at boot an
SRAM->SRAM check (`DMA_SRAM ... rc=0x0 bad_bytes=0`, `DMA_SRAM_RATE`, `DMA_SRAM_PASS` on
UART0), and command 16 (`shm-linux dma`, after `shm-linux`): RP1 SRAM -> Linux DDR through
the ATU window and the direct-mapped PCIe space, against CPU posted writes, verified word by
word by Linux and by an RP1 read-back (`DMA_DDR_LINUX`, `DMA_DDR_VERIFY ... bad=0
canary_left=0`, `DMA_DDR_PASS` on UART10). A failed DMA leaves `bulk` fenced (odd sequence)
and Linux refuses to rewrite it. An `shm-linux` killed inside a write section leaves `control`
or `bulk` odd in the same way, and the block does not record which side left it open, so
`shm-linux` refuses both cases. The way out is an RP1 reset: RP1's link start reinitializes the
declared shared blocks (STATIC). The default + `dma` image does not fit (about
3.3 KiB over); use the focused image:

```sh
cargo rp1 build -p shm-firmware --target thumbv7m-none-eabi --release \
    --no-default-features --features dma
```

With it, I2C/ADC/SPI requests are refused (`0xffffffff`) as for any focused image, so the
full `check-shm.sh`/verifier does not apply; check SHM, ping, ring-irq and UART1 directly.

Command 16 also emits `RINGDMA_RAW` for single-block SRAM-to-DDR controls
(channel 1, 768/2304/2112/3072/4032/3960/4080 B, aligned and +8 offsets, 1000 copies each,
width and final data verification), before its existing bulk proof. Each condition poisons
its destination with the complement of the expected words and drains posted writes before
starting its timer, so a condition that writes nothing cannot reuse an earlier success.

STATIC: feature selection removes proof initialization, handlers and driver code from the
linked image. The metadata, note ownership and overlay keep the existing I2C1/ADC/SPI0/pin
reservations in every profile; disabling a proof does not return its resources to Linux.
Peripheral requests for an omitted proof return `0xffffffff` instead of hanging. Focused
images use `shm-linux` directly; the full `check-shm.sh`/verifier still requires all three
peripheral proofs. A profile-enabled client with a default firmware gets a command error;
it must not be reported as a successful profile. A disabled command 9 follows the existing
unknown-command path (`errors=1`); it never touches the bulk scratch or starts SysTick.

STATIC: every image keeps the `host_irq = true` declaration: it is part of the default lab
profile, not a cargo feature of `shm-firmware`, because the declaration (and the `rp1:irq`
overlay node) is metadata that features cannot select. The `events` ring wakes Linux on
`send_slice`. Ping replies use poll.
A firmware built with `sram-profile` logs `p0 sram-profile` on UART0; `verify-shm.py`
fails a run without `--profile` that has this line, and a run with `--profile` that lacks it,
so a firmware/client profile mismatch is caught in both directions.

STATIC size measurement (reference revision `9a41f28`, rustc 1.99.1, release,
`cargo rp1 build` two-stage link):

| Firmware features | SRAM image / 49152 B | Free | ISRAM / 8192 B | DSRAM static |
|---|---:|---:|---:|---:|
| i2c, adc, spi (default) | 38688 | 10464 | 3744 | 96 |
| none (SHM only) | 24040 | 25112 | 2736 | 96 |
| i2c | 29872 | 19280 | 3428 | 96 |
| adc | 28920 | 20232 | 2736 | 96 |
| spi | 30712 | 18440 | 3152 | 96 |
| sram-profile | 28432 | 20720 | 3356 | 736 |
| dma | 39920 | 9232 | 3592 | 96 |

**STATIC (2026-11-29).** At `2ab2887`, the standalone
`dma-parity` profile uses 49,056 of 49,152 B of shared SRAM image space,
leaving 96 B for changes such as the IRQ40 follow-up.

The SRAM image includes ISRAM/DSRAM load copies and linker alignment; ELF file length is
not the SRAM budget. The combined default + `sram-profile` image is outside the build
matrix. For profiling, use the focused `sram-profile` image and client (commands above)
and check `p0 sram-profile`, `PROF_DONE` and `p1 shm cmd=9 ... errors=0` on UART0 and
`PROFILE rp1_us=` before `SHM_PASS` on UART10.

Hardware procedure, not recorded as run: cold-boot the default tuple, run `lab/check-shm.sh`, and require `PROFILE skipped`, `SHM_PASS`, the peripheral replies
and the normal verifier's pass. Also pair a profile client
with a default firmware once and require a non-zero client exit for command 9. Cold-boot
each focused image. Before any `shm-linux` command (SHM still disabled), send peripheral
requests 1/0xadc/0x5b1 one at a time through link+0x3ec8 (clear link+0x3ecc first). Then run
`shm-linux probe-only`, `shm-linux ping`, `shm-linux workload` (with matching
`sram-profile`), and `shm-linux ping` again, and send the same three requests once more.
In both rounds, each request must clear link+0x3ec8 and give the usual reply and UART0 proof
markers for enabled proofs; omitted proofs must reply `0xffffffff`. Verify SCMI
and Linux UART1 still probe, and the owned-node/pin reservations stay the same.

Build with `bash lab/build-shm.sh` and `python3 lab/pack-shm.py`. Locations come from the
environment: `SHM_ARTIFACT_ROOT`, `RP1_LOADER_ROOT`, `RP1_BASE_DTB` (build), and
`SHM_ARTIFACT_ROOT`, `RP1_INITRAMFS`, `RP1_INITRAMFS_HELPER` (pack); see each script header.
The patch is for the PoC chainboot loader (its rp1-hal dev branch): it publishes the fixed
board-table PA and generated DT reservation size over I2C before starting RP1. ELF and merged
DTB remain SHA-256 pinned. This is a dev-loader integration, not the full rp1boot bundle loader.

STATIC memory contract: PA `0x22000000`, minimum 1 MiB (lab: 2 MiB), maximum 16 MiB,
`reserved-memory/no-map`, 64 KiB per-region alignment. The earlier scratch/openamp reservations
remain intact. Loader maximum placements are kernel `0x06000000..0x0e000000`, initramfs
`0x10000000..0x18000000`, scratch `0x1ffe0000..0x20000000`, original/copy DTB below `0x20400000`.
No range intersects even the maximum shared reservation `0x22000000..0x23000000`.
M3 `0x81000000+x` translates through ATU region 0 to PCIe `0x1022000000+x`.

The link-page first 64 bytes hold handoff magic/PA/size (offsets 0/4/8/12), reserved words
(16/20), published generation/status (24/28), and Linux enable request (32).
The allocator starts at `0x200` after the lifecycle words and startup mailbox, skips the SCMI region
`0x17c0..0x18c0` and ends at the LAB window `0x3ec0..0x3f00`.
Linux loads `uio.ko`, then `uio_pdrv_genirq.ko of_id=generic-uio`, and runs `lab/check-shm.sh`.
The checks run `shm-linux probe-only` (whole window before Ready, then publish), `shm-linux ping`,
`shm-linux workload 1000000`, and `shm-linux ping` again, in that order. Standalone `shm-linux`
still starts with the cold-window probe. Ping requests wake proc1 through GPIO27 and Linux
polls for replies. The lab uses its existing 16-byte `Sample` for ping in both directions.
MSI-X vector 29 serves `rp1:irq` when declared. Hwirq58 stays with SCMI's mailbox.
The clients use uncached UIO mappings and aligned word accesses.

STATIC: proc0 uses `rp1::link::enable_on_request` for the startup doorbell. The
optional whole-window probe precedes that transaction. It polls a separate lab request
at link+0x3ed0, maps the declared reservation through the test hook, patterns and reads back
every word, and publishes the result at link+0x3ec4. A normal startup request can arrive
without the lab probe. No client can open endpoints until the header is ready.

STATIC: the lab entry points that skip a protocol step (the ring checks without their
readback, the probe mapping, the stop before park and the delivery fixture profile) exist only
with the `test-hooks` feature of their crate, and rp1-rt's Slot mask timing hook with
`test-hooks-slot-timing`. Only `lab/` manifests enable them; CI rejects them anywhere else.
Each owning core moves its generated `p.link` into `try_open()` to attach its typed fields.
Pending publication returns the token for retry. Window loss or attachment failure ends
the wait. Block writes require the declared writer ownership. Linux `Firmware::open` checks
the loader handoff against the note. `wait_ready` requests SHM and checks the published header
before endpoints can open. Each endpoint holds its own advisory UIO lock. A live PCIe reset
invalidates ATU, so the lab requires a cold boot.
For writer=both the lab command handshake transfers writer ownership; the SeqLock alone does
not arbitrate two writers. Blocks support word sections, so RP1 needs no 1 MiB local copy.

For boot A, run the fresh-window probe before enabling SHM. Use the first `linux-status`
with `shm=Ready` after the SHM check as the generation baseline for the ring IRQ and UART1
workload. At the final status require `shm=Ready` and the same `shm_generation`. The pre-enable
status can show generation 0 because the SHM header has yet to be published (STATIC).

Pass/fail is strict (`lab/check-shm.sh` + `lab/verify-shm.py`): each Linux step has a time
limit, any non-zero exit or wrong I2C reply prints `CHECK_FAIL`, the script ends with
`CHECK_SHM_RESULT=PASS|FAIL` then `DDR_INSPECT_END` and exits non-zero on failure. The host
runs `python3 lab/verify-shm.py --uart0 U0 --uart10 U10 --result OBSERVER_JSON`, which needs
the capture's `"complete": true`, the UART10 markers in order (`WINDOW_PASS`, `SHM_READY`, `SHM_PROBE_RC=0`, first `PING_RTT`
and exit 0, `SHM_PASS`, `SHM_RC=0`, second `PING_RTT` and exit 0, `I2C_REPLY=0x00000001`, `ADC_REPLY=0x00000ADC`, `SPI_REPLY=0x000005B1`, `CHECK_SHM_RESULT=PASS`, `DDR_INSPECT_END`) and on UART0
the three `I2C_PASS` lines and
`I2C_RESULT request=1 Ok` (with `--profile`, also `PROF_DONE` and
`p1 shm cmd=9 ... errors=0`). The ADC is declared on proc1 in `shm-firmware`: proc1 gets its
`Clocks` with `Clocks::wait_from_proc0`, runs the boot burst (`p1 adc init Ok`,
`ADC_P1BOOT ... PASS`) and answers Linux's 0xadc request (`ADC_P1REQ ... PASS`).
`check-shm.sh` issues that request itself, after the ping, SHM and I2C steps (the burst
blocks proc1's ping and command handling for tens of ms, so it must not overlap them), and
fails unless the reply is 0xadc. `verify-shm.py` requires `ADC_REPLY=0x00000ADC` on UART10 (after
`I2C_REPLY`) and on UART0 `ADC_P1BOOT ... PASS`, `ADC_RESULT boot Ok`, `ADC_P1REQ ... PASS` and
`ADC_RESULT request=0xadc Ok`; any `ADC_RESULT ... Err` fails the run. The UART0 boot markers are
in the boot capture, so pass the boot capture and the observer's UART0 log together.
SPI0 is also declared on proc1 (GPIO8 chip select as a plain output, GPIO9/10/11 MISO/MOSI/SCLK;
on the lab board these go to ESP32 inputs only). proc1 runs `spi_proof` at boot and on Linux's
0x5b1 request, which `check-shm.sh` issues after the ADC request: loopback off first (MISO is
pulled down, all zeros expected), then the internal loopback (CTRLR0.SRL) at 1, 10, 25 and
50 MHz with 8-, 12- and 16-bit frames through `SpiDevice`, u8 words on the bus, in-place and a
write/delay/read transaction. Each rate and size logs `SPI_PASS <tag> hz= div= bits= frames= us=
kbps= wire_pct=`. `verify-shm.py` requires `SPI_REPLY=0x000005B1`, `SPI_P1BOOT ... PASS`,
`SPI_RESULT boot Ok`, the 1 MHz and 10 MHz `SPI_PASS P1REQ` lines, `SPI_P1REQ ... PASS` and
`SPI_RESULT request=0x5b1 Ok`; `SPI_RESULT ... Err` and `spi0 init Err` fail the run. Failures
print `Display` codes, not `Debug`: the image is near the 48 KiB shared SRAM limit.
A boot-marker report (`full_success`) is not a pass for this regression. Host tests: `python3 lab/test_verify_shm.py`.

## Interrupt-notified ring (`shm-linux ring-irq`)

Interrupt-notified ring: the `events` ring (`notify = "irq"`, proc1 has `host_irq`) is
streamed by commands 14 (`send_slice` for every batch, which wakes a sleeping reader) and 15
(`push_slice`, which does not). `shm-linux ring-irq [count]` runs burst / paced /
single-message streams with a polling and an IRQ consumer (`RingRx::recv_into(out, timeout)`).
Each run checks every message and prints one `RINGIRQ` line (`missing`, `corrupt`, `check=`).
Notified IRQ runs must be woken by interrupts
(`woken > 0`, `late` at most 1 % of the sleeps); the designated `paced-irq` run must also have
slept (`sleeps > 0`, `woken > 0`), else it is `INCONCLUSIVE` and no `RINGIRQ_PASS` is printed.
In `suppressed-irq` (command 15), the wait reports `NotifyLost` at the 10 ms test
deadline and the data remains readable. Require `pulses=0`, `late > 0` and each wait
within 50 ms, including Linux scheduling. `RINGIRQ_PASS` requires every run to pass.
HW for this procedure is pending.

## Linux UART1 next to the RP1 firmware

Linux keeps UART1 on GPIO 0/1 (`dtoverlay=uart1-pi5`, ttyAMA*) while the firmware owns UART0,
I2C1 and SPI0. `lab/check-uart1.sh` runs on the Linux console with `UART1_NONCE=<hex>` prepended;
`lab/uart1-peer.py` runs on the host at the same time on the adapter wired to GPIO 0/1 (`--port`
or `CM5_UART1_PEER`, no default). Linux writes `RP1SHARE_TX_<nonce>_<i>` lines and the peer
records them; the peer repeats `RP1SHARE_RX_<nonce>` and Linux prints what it read as
`UART1_RX_GOT=`. `python3 lab/verify-shm.py --uart1-host PEER_OUT --uart1-nonce HEX
--uart1-console UART10 [--uart1-result OBSERVER_JSON]` prints `UART1_TX_PASS|FAIL` and
`UART1_RX_PASS|FAIL` (it can run together with the SHM regression arguments). The script also
prints `UART1_DIAG` lines: GPIO 0/1 CTRL/STATUS/PADS, the PL011 baud and control registers and the
driver's tx/rx counters, to tell a wiring or pinmux fault from a script fault. It keeps the port
open while it reads, because closing it shuts the PL011 down and drops received bytes.

HW results belong in the run notes kept outside this repository; build success alone is STATIC evidence.
