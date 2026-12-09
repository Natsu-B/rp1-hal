# lab

Experiment and acceptance fixtures for rp1-hal. Nothing here is product code: the library
crates do not depend on these packages. Each fixture is a firmware image (or a Linux client, host
tool or script) together with the verifier that judges its UART or Linux output. Claims carry the
evidence class used in the rest of the repository: **HW** (measured on a CM5), **STATIC** (code,
build or host tests), **DOC** (datasheet or Linux source) and **HYP** (hypothesis). A fixture's
`HW-BOUNDS.md`, where present, holds the bounds and procedure its verifier applies; a fixture's
`README.md` holds its notes and measurement records.

## Index

Firmware is built with `cargo rp1 build -p <package> --target thumbv7m-none-eabi --release`
plus the features or `--bin` named. Verifier and host-test paths are relative to `lab/`. **Evidence** cites
the latest record of a hardware result in this repository, with its date, scope and whether it
was counted against frozen bounds or a diagnostic. "Recorded outside the repository" means the
runs are kept in the run notes only, so this index claims no verdict for them.

| Directory | What it proves | Firmware build | Verifier | Host test | Evidence |
|---|---|---|---|---|---|
| `adc-parity` | ADC FIFO delivery, deadlines, nonblocking start and sample, one-shot recovery on the internal sensor | default | `verify-adc-parity.py` | `test_verify_adc_parity.py` | HW 2026-11-28, IRQ52 parity during Linux startup on proc0 ([ADC hardware](../docs/adc.md#hardware)); later runs recorded outside the repository |
| `dma-parity` | All-channel single-block DMA, bounded cancellation and controller recovery | default | `verify-dma.py` | `test_verify_dma.py` | recorded outside the repository |
| `dma-irq-default` | The generated DMA IRQ handler through an ordinary declaration | default, `proc0` | — (size rows in [DMA evidence](../docs/evidence/dma.md#linked-footprint-of-the-dma-mode-api)) | — | STATIC (CI build and size) |
| `dma-irq-parity` | Counted DMA completion delivery on one core with a read-only observer on the other | profile `dma-irq-lab`; `proc0`, `recovery` (diagnostics: `diagnostic`, `register-diagnostic`) | `dma-irq-parity/verify.py`, `dma-irq-parity/stack_bound.py` | `test_verify_dma_irq.py`, `test_dma_irq_stack.py` | HW 2026-12-01, counted, two cold boots of each of the four images ([D-IRQ](../docs/evidence/dma.md#irq40-delivery-campaigns-d-irq)) |
| `edge-observer` | Bounded GPIO, PWM0, timer alarm and SPI0 stimuli for an ESP32 observer | default | `edge-observer/observe.py` | `edge-observer/test_observe.py` | [README](edge-observer/README.md); runs recorded outside the repository |
| `esp32-i2c-peer` | ESP32 firmware: the I²C peer and GPIO reader of the bench | (ESP32) | — | — | bench tool, [README](esp32-i2c-peer/README.md) |
| `fault-inject` | Fault injection with a Linux-side collector on the real OS boot set | `--bin fault-inject --features firmware` | `verify-fault.py`, `fault-campaign.sh` | `test_verify_fault.py`, `test_fault_campaign.sh` | STATIC; no hardware run recorded; [README](fault-inject/README.md) |
| `gpio-link-scan` | One CM5 bank 0 pin at a time, observed by an input-only receiver | default | see [README](gpio-link-scan/README.md) | — | [README](gpio-link-scan/README.md); runs recorded outside the repository |
| `i2c-parity` | I²C controller parity: I2C1 with the ESP32 peer, I2C2/I2C3 on the loopback jumpers | default (I2C1), `i2c0`, `i2c2`, `i2c3` | `verify-i2c-parity.py` | `test_verify_i2c_parity.py` | HW 2026-11, I2C0/2/3 no-target NACK and re-arm ([I2C](../docs/i2c.md)); [README](i2c-parity/README.md) |
| `i2c-target` | Two-core I²C2/I²C3 target on the open-drain bench bus | default | `i2c-target/verify.py` | `test_verify_i2c_target.py` | HW 2026-11-29, two cold boots, I²C2 on proc0 and I²C3 on proc1 ([target mode](../docs/i2c.md#target-mode)); bounds in `i2c-target/HW-BOUNDS.md` |
| `irq-priority` | Startup exception priorities; stamped control IRQs and proc0 device waits during a Linux clock sweep | default | `irq-priority/check-startup.py` (CI, linked image) | `test_check_startup.py` | STATIC (CI); hardware runs recorded outside the repository |
| `irq-proof` | Local interrupt routing, the IRQ rings and the notification proofs | default, `proc0-link`, `local-i2c` | `verify-irq.py` | `test_verify_irq.py` | HW 2026-11-26, one cold boot of an earlier image; the later thread-mode checks are pending ([README](irq-proof/README.md)) |
| `irq-sweep` | Which NVIC pending bit each block's interrupt output raises | default | `verify-irq.py --sweep` | `test_verify_irq.py` | HW 2026-11-15, two boots: all 9 lines routed ([README](irq-sweep/README.md)) |
| `link-wake` | Link-wake terminal delivery and raw vector pulses with the vector owner on proc1 | `--features firmware` | `link-wake/verify.py` (client: `ping-client`'s `link-wake-probe`) | `test_verify_first_runs.py` | HW 2026-11-29 (startup storage, RTT); delivery fixture HW 2026-12-09 at `d259ae5`, one cold boot: vector state, proc1's test pulse, and proc1's stop with its terminal pulse, each attributed to its own command with the firmware's completion word. Proc0 stop, panic and fault (`--plan proc0-*`): HW · 2026-12-09, one cold boot each, PASS (Stopped 1, Panicked 0, Fault 6, one terminal pulse each, proc1 kept running). Proc1 panic/fault, PCIe down and IRQ53 HYP ([README](link-wake/README.md)) |
| `motor-irq-baseline` | Timer and RPC latency baselines for motor control | default | `verify-v7-baselines.py` | `test_verify_v7_baselines.py` | HW 2026-11-30, counted rows within their bounds ([README](motor-irq-baseline/README.md)) |
| `ping`, `ping-firmware`, `ping-client` | Startup probes, the ping RPC and delayed replies; `ping` holds the shared command words | one package per image in `ping-firmware/<image>` (`-p ping-startup-probes` is the V7 `startup-probes` image; `ping-wake`, `ping-control`, `ping-control-local`, `ping-wait-api`, `ping-gpio-link`, `ping-custom-link`, `ping-poll`, `ping-baseline-irq`, `ping-baseline-poll`) | `v7/verify.py`, `verify-ping.py`, `ping-firmware/ping-custom-link/verify.py` | `test_verify_v7.py`, `test_verify_ping.py`, `test_verify_first_runs.py` | recorded outside the repository; [V7 gate procedure](v7/README.md). `ping-custom-link`: HW 2026-12-09 at `d259ae5`, one cold boot judged by its `verify.py`: booted bundle matched (`ping-baseline-irq` prints the same lines), startup lines, IRQ-mode ready and RTT, `linux-ping` RPC and channel echo, 18 one-second heartbeat steps after the client opened; its custom GPIO24 doorbell hook and TerminalRelay delivery were not exercised (STATIC) |
| `pio-deadman` | PIO dead-man output with a pulse sampler on the GPIO13↔23 loopback | default | `pio-deadman/verify.py` | `test_verify_deadman.py`, `test_deadman_rows.sh` | recorded outside the repository |
| `pio-dma-parity` | One-beat PIO DMA and graceful disable: `transfer` (both directions on SM0–3, cancellation and reuse) and `quarantine` (abort with payload outstanding) without pin stimuli; `tx-probe` (raw register trace around suspend and abort); `tx-campaign` (GPIO12 driven by TX DMA, watched on GPIO22 by proc0, through disconnect and restart); `tx-matrix` (cancel and reuse across sizes and FIFO layouts, pad isolated, read back through the PIO output latch) | `--bin transfer`, `quarantine`, `tx-probe`, `tx-campaign`, `tx-matrix` | `pio-dma-parity/verify.py`, `pio-dma-parity/verify-tx.py` | `test_verify_pio_dma.py` | HW 2026-11-29, Gate D and TX matrices, two cold boots each ([Gate D](../docs/evidence/dma.md#gate-d-hw-2026-11-29)) |
| `pio-irq-parity` | PIO FIFO IRQ delivery and timing on the CM5 loopbacks (Gate C) | default, `proc0` | `pio-irq-parity/verify.py` | `test_verify_pio_irq.py` | HW 2026-11-28, Gate C on proc1, two cold boots idle and loaded; HW 2026-11-30 diagnostic for both owners ([PIO](../docs/pio.md)) |
| `pio-parity` | PIO ownership (Gate A) and a motion-control program (Gate E) | default, `motion`, `motion-pwm` | `pio-parity/verify.py`, `pio-parity/verify-motion.py` | `test_verify_pio_gate_a.py`, `test_verify_pio_motion.py` | motion: HW 2026-11-30, idle and loaded captures ([motion-control examples](../docs/pio.md#motion-control-examples)); Gate A recorded outside the repository |
| `pio-sm-parity` | PIO state-machine edges sampled against the independent 1 MHz timer (Gate B) | default | `pio-sm-parity/verify.py` | `test_verify_pio_sm.py` | recorded outside the repository |
| `pm-instrument` | TIMER and SysTick entry timing on both cores | default | `pm-instrument/verify.py` | `test_pm_instrument.py`, `test_pm_sampler.py`, `test_pm_calibration.sh` | [README](pm-instrument/README.md); runs recorded outside the repository |
| `pwm-loopback` | PWM0 on the GPIO12→22 and GPIO13→23 loopbacks; reload waits | default, `motor-api`, `reload-test`, `reload-swapped` | `verify-pwm.py`, `verify-motor-api.py`, `pwm-loopback/verify-reload.py` | `test_verify_pwm.py`, `test_verify_motor_api.py`, `test_verify_pwm_reload.py` | HW 2026-11-05, PWM0 loopback ([results](../docs/pwm.md#pwm0-loopback-results-hw-2026-11-05)); reload HW 2026-11-30, two cold boots per owner ([reload wait](../docs/pwm.md#reload-wait)) |
| `realos` | Boot sets for the stock Raspberry Pi OS kernel with an NFS root | (scripts) | `realos/check-realos.sh`, `realos/check-linux-devices.sh` | `test_realos_backup.sh`, `test_standalone_initramfs.py` | HW 2026-11-25 ([README](realos/README.md)) |
| `ring-lap` | An overwrite ring read on Linux while proc1 laps the reader: every message returned is whole and in order, and every gap is reported as `Lost`; `control/` builds the same reader before the re-read fix | default | `ring-lap/verify.py` (client: `ping-client`'s `ring-lap`; control `ring-lap-control`), `ring-lap/reread_order.py` | `ring-lap/test_verify.py` | HW · 2026-12-09: PASS under heavy lapping; the control before the fix did not tear either, so this does not demonstrate the fix; [README](ring-lap/README.md) |
| `ticket-rearm` | A Linux IRQ receive wait whose ticket proc1 spends with an empty wake (a `test-hooks` lab hook), then data 20 ms later: the fixed reader re-arms and is woken by the data; `control/` builds the same reader before the re-arm fix, which should sleep to its 1 s deadline | default | `ticket-rearm/verify.py` (client: `ping-client`'s `ticket-rearm`; control `ticket-rearm-control`) | `ticket-rearm/test_verify.py` | HW · 2026-12-09: PASS, the fixed reader re-armed and was woken by the data in 100 of 100 rounds (about 20 ms); the control before the fix slept to its 1 s deadline in 100 of 100 (`REPRODUCED`). The spend is lab-forced; a spend from product code is not shown; [README](ticket-rearm/README.md) |
| `s1a-premises` | Two hardware premises of the safety outputs: SysTick timing and APB store order | default | `s1a-premises/verify.py`, `s1a-premises/check-roles.py` | `test_verify_s1a_premises.py`, `test_check_s1p_roles.py` | HW 2026-11-25 preflight only (`s1a-premises/HW-BOUNDS.md`) |
| `safe-outputs` | The safety outputs without a lease on the bench | default, `end-*` | `safe-outputs/verify.py`, `safe-outputs/static_check.py` | `test_safe_outputs.py` | HW 2026-12-04, counted, one cold boot per image ([safety §7](../docs/safety.md#7-試験)); bounds in `safe-outputs/HW-BOUNDS.md` |
| `safe-outputs-early` | An arm requested before `platform::prepare` | default | `safe-outputs/verify.py` | `test_safe_outputs.py` | HW 2026-12-04, with the `safe-outputs` campaign ([safety §7](../docs/safety.md#7-試験)) |
| `scmi-latency` | IRQ57 and a priority 2 alarm on proc0 while Linux uses SCMI | default, `boot-sram` | `scmi-latency/analyse.py` | `test_scmi_latency.py` | no hardware run recorded (draft `scmi-latency/HW-BOUNDS.md`); see [SCMI serving time](../docs/interrupts.md#scmi-の処理時間と占有) |
| `scmi-preempt` | How long one SCMI message from Linux holds off proc0's thread and a priority 7 handler, per message, clock and direction, and IRQ57's own time | default | `scmi-preempt/analyse.py` (diagnostic, sanity checks only; certified boundaries, samples paired with Linux's SCMI trace); `scmi-preempt/static_check.py` | `test_scmi_preempt.py` | HW 2026-12-08, two cold boots, both `result=OK` ([evidence](../docs/evidence/scmi-preempt.md)) |
| `scmi-relay` | SCMI served on proc1, relayed from proc0's IRQ57 | default | `scmi-relay/verify.py`, `scmi-relay/static_check.py` | `test_scmi_relay.py` | HW 2026-12-02 and 2026-12-04, counted R2b/R2c images ([SCMI serving time](../docs/interrupts.md#scmi-の処理時間と占有)) |
| `scmi-relay-probe` | Which interrupt line proc0 can use to hand an SCMI request to proc1 | default | `scmi-relay-probe/classify.py`, `scmi-relay-probe/static_check.py` | `test_scmi_relay_probe.py` | HW 2026-12-07, two boots: design A ([README](scmi-relay-probe/README.md)) |
| `scmi-starvation` | One SCMI load window triggered from Linux | default | `check-core-status.sh scmi` | `test_check_core_status.sh` | STATIC; hardware runs recorded outside the repository |
| `servo-skeleton` | A servo controller skeleton: platform start, a 1 kHz control loop on proc1 and its `samples` ring; `outputs` adds PWM on GPIO12 and the encoder on GPIO22/23, `safety` puts the PWM behind the safety gate (EN on GPIO13) | default, `outputs`, `safety` | `servo-skeleton/verify.py`, a telemetry-only verdict that also matches the booted bundle ID (client: `ping-client`'s `servo-samples`); size budgets in CI | `test_verify_first_runs.py` | HW 2026-12-09 at `d259ae5`, one cold boot per variant, judged by `verify.py` with the booted bundle matched: boot line, 1,000 samples without loss or overrun at 995–1000 µs steps, position/duty 0/0 (default, `outputs`) and −1/1 with duty = \|position\| on every sample (`safety`). The run records of the `safety` boots (also HW 2026-12-08 at `a84e610`) show EN high and a 20 kHz PWM on the ESP32 observer; the verifier does not judge pins. Not observed: safety trips, PWM at a measurable nonzero duty. Size budgets STATIC (CI) |
| `shm-firmware`, `shm-linux` | Shared-memory rings and blocks, SCMI, peripherals and DMA through the link | default (`i2c`, `adc`, `spi`), `proc1-wait`, `sram-profile`, `dma` | `verify-shm.py` | `test_verify_shm.py` | recorded outside the repository; [README](shm-firmware/README.md) |
| `spi-parity`, `spi-tail` | SPI timing, loopback, GPIO chip select and flush timing; detached SPI2/SPI5 | `spi-parity`: `spi1`, `spi3`, `isr-trace`; `spi-tail` staged with `loaded` or `phase-sweep` | `verify-spi-parity.py`, `verify-spi-attribution.py`, `spi-tail/harness/verify*.py` | `test_spi_parity.py`, `test_verify_spi_attribution.py`, `test_verify_spi_loaded.py`, `test_verify_spi_phase.py` | spi-tail: HW 2026-11-30, two cold boots on proc1 ([SPI hardware proof](../docs/spi.md#hardware-proof)); spi-parity: STATIC 2026-11-27, hardware runs recorded outside the repository; [README](spi-tail/README.md) |
| `stack-paths` | Static stack bounds of the platform handlers and image size budgets | (host tool) | `check-stack-bound.py`, `plat-verify.py` | `test_check_stack_bound.py`, `test_plat_verify.py` | STATIC (CI); [README](stack-paths/README.md) |
| `timer-parity` | IRQ-backed delay with and without a 1 kHz absolute alarm schedule | default | `verify-delay.py` | `test_verify_delay.py` | recorded outside the repository |
| `uart-parity` | UART1 IRQ parity with an external peer, or PL011 internal loopback | default (UART1), `uart0`, `uart2`, `uart3`, `uart4`; bin `uart-parity-report` (`uart0-report`) | `verify-uart-parity.py` | `test_verify_uart_parity.py` | HW, undated: internal loopback and UART1 peer ([wait modes](../docs/wait-modes.md)); [README](uart-parity/README.md) |
| `v7` | Builds and packages the example images and the startup probes from a clean checkout | (scripts) | `v7/verify.py` | `test_verify_v7.py`, `test_v7_build.sh`, `test_v7_dual_core.sh` | recorded outside the repository; [README](v7/README.md) |

Linux UART1 next to the RP1 firmware is checked with `check-uart1.sh`, `uart1-peer.py` and
`verify-shm.py --uart1-host` ([shm-firmware README](shm-firmware/README.md#linux-uart1-next-to-the-rp1-firmware)).

## Verifiers and host tests

A verifier reads a capture and either prints its verdict line or fails with the check it
could not satisfy; exit status 0 is a pass. Several print `INCOMPLETE` (exit 3) or `UNDECIDED`
when evidence is missing rather than wrong. The host tests are the `test_*.py` and `test_*.sh`
files in this directory and in a fixture's own directory; CI runs all of them. A verifier's host
test feeds it an invented capture that passes, then one mutation per kind of check, each of
which must be rejected with that check's message.

`support/` (`lab-support`) holds the firmware helpers several images share: the stack watermark,
the PCIe status nonce, bounded polling, the checksummed UART0 writer and the PIO/DMA debug register
addresses. Images whose code would change through the crate boundary include its source files
instead.

`labverify/` holds the helpers the verifiers share (`require`, `elapsed32`, `clean`,
`strip_printk`, `fields`) and `load`, which imports a script with a hyphen in its name and its
sibling modules. The host tests use it, and so do the two verifiers that procedures run only in
place: `pio-sm-parity/verify.py` and `verify-spi-attribution.py`. Hardware procedures copy other
verifiers on their own into a campaign directory, where the package is not available, so those
deliberately keep their own copies of the helpers: `dma-irq-parity/verify.py`,
`pio-dma-parity/verify*.py`, `pio-irq-parity/verify.py`, `i2c-target/verify*.py`,
`pwm-loopback/verify-reload.py`, `safe-outputs/verify.py`, `s1a-premises/verify.py`,
`scmi-relay/verify.py`, `spi-tail/harness/verify*.py`, `verify-v7-baselines.py` and the other
top-level `verify-*.py`. `test_copied_verifiers.py` loads each copied script from a directory
that holds only what a procedure copies with it.
