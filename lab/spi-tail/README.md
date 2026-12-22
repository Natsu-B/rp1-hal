# SPI parity and tail timing (`spi-parity`, `spi-tail`)

Build `spi-parity` with `--features spi1` or `spi3` for DW SSI loopback.
Proc1 brackets the SPI status transition with read-only MMIO samples.
`spi-tail` interleaves SPI0, SPI1 and SPI3 in one boot, with IRQ53/57 overlap
stamps. The transcript occupies link offsets [0x1908, 0x3ec0), below the LAB window
(STATIC). After Linux reaches multi-user, run `lab-word write command 0x54495053`
for the second cohort. After
`TAIL_AWAIT_REPEAT`, write `0x52495053` for the 5,000-trial SPI3 repeat.

The [SPI2/SPI5 qualification fixture](../../docs/interrupts.md#4-根拠) uses an
isolated build with the same SPI controller and wait code. The lab patch
bypasses pin routing so the SRL loopback can run with the pads detached.
From the repository root, stage a committed revision with
`lab/spi-tail/stage-detached.sh "$stage"`, using a new directory for
`$stage`. In `$stage/source`, build
`cargo rp1 build --locked -p spi-tail --target thumbv7m-none-eabi --release`
for the unloaded qualification. Add `--features loaded` for the
clock-summary workloads, or `--features phase-sweep` for the qualifying
divider, launch and proc1 sampling sweep. The loaded firmware and verifier
take the launch-to-return interval from `lab/spi-tail/harness/HW-BOUNDS.md`. Verify the staged harness with
`sha256sum --strict -c SHA256SUMS` in `$stage/harness`.
Run `python3 verify.py CAPTURE_DIR [BOOT ...]` for the unloaded payloads or
`python3 verify-loaded.py BOOT_DIR [BOOT_DIR ...]` for the loaded payloads and
SCMI transfers. Run `python3 verify-phase.py BOOT_DIR [BOOT_DIR ...]` on
phase-sweep payloads to check phase coverage. The UART10 transport uses
`dump.py` with `read32.so` built from `read32.c` for the Linux target.

Drain each marker with `python3 dump.py MARKER` and decode the UART packet
with `python3 wire.py CAPTURE MARKER` before sending the next trigger. Send each trigger with
`lab-word write command VALUE` from Linux. For the two loaded triggers, run
`clock-load.sh TRIGGER OUTPUT_DIR` to start SCMI tracing before triggering.

| Build | Wait marker | Trigger |
| --- | --- | --- |
| Both | `SPI25_AWAIT_START` | `0x53495053` |
| Unloaded | `ATTR_AWAIT_LINUX` | `0x54495053` |
| Unloaded | `TAIL_AWAIT_REPEAT` | `0x52495053` |
| Unloaded | `SPI25_AWAIT_PARITY` | `0x50495053` |
| Loaded | `SPI25_AWAIT_DEFAULT` | `0x44495053` |
| Loaded | `SPI25_AWAIT_DEFERRED` | `0x46495053` |

Both variants end at `SPI25_FINISHED`. The loaded build uses the two
clock-summary windows after Linux reaches multi-user.
