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
plus the features named. Verifier and host-test paths are relative to `lab/`. **Evidence** is the
latest recorded result of the fixture as a whole, with its date; "diagnostic" is a single
uncounted run, "gate" a counted run against frozen bounds. The run records themselves are kept
outside this repository.

| Directory | What it proves | Firmware build | Verifier | Host test | Evidence |
|---|---|---|---|---|---|
| `adc-parity` | ADC FIFO delivery, deadlines, nonblocking start and sample, one-shot recovery on the internal sensor | default | `verify-adc-parity.py` | `test_verify_adc_parity.py` | HW 2026-12-06 diagnostic: FAIL (IRQ sample spread above its bound), open |
| `dma-parity` | All-channel single-block DMA, bounded cancellation and controller recovery | default | `verify-dma.py` | `test_verify_dma.py` | HW 2026-12-07 gate: pass |
| `dma-irq-default` | The generated DMA IRQ handler through an ordinary declaration | default, `proc0` | — (size rows in [docs/dma.md](../docs/dma.md)) | — | STATIC (CI build and size) |
| `dma-irq-parity` | Counted DMA completion delivery on one core with a read-only observer on the other | profile `dma-irq-lab`; `proc0`, `recovery` (diagnostics: `diagnostic`, `register-diagnostic`) | `dma-irq-parity/verify.py`, `dma-irq-parity/stack_bound.py` | `test_verify_dma_irq.py`, `test_dma_irq_stack.py` | HW 2026-12-07 gate: pass |
| `edge-observer` | Bounded GPIO, PWM0, timer alarm and SPI0 stimuli for an ESP32 observer | default | `edge-observer/observe.py` | `edge-observer/test_observe.py` | [README](edge-observer/README.md) |
| `esp32-i2c-peer` | ESP32 firmware: the I²C peer and GPIO reader of the bench | (ESP32) | — | — | bench tool, [README](esp32-i2c-peer/README.md) |
| `fault-inject` | Fault injection with a Linux-side collector on the real OS boot set | `--bin fault-inject --features firmware` | `verify-fault.py`, `fault-campaign.sh` | `test_verify_fault.py`, `test_fault_campaign.sh` | STATIC, unverified on hardware; [README](fault-inject/README.md) |
| `gpio-link-scan` | One CM5 bank 0 pin at a time, observed by an input-only receiver | default | see [README](gpio-link-scan/README.md) | — | [README](gpio-link-scan/README.md) |
| `i2c-parity` | I²C controller parity: I2C1 with the ESP32 peer, I2C2/I2C3 on the loopback jumpers | default (I2C1), `i2c0`, `i2c2`, `i2c3` | `verify-i2c-parity.py` | `test_verify_i2c_parity.py` | STATIC 2026-11-28; [README](i2c-parity/README.md) |
| `i2c-target` | Two-core I²C2/I²C3 target on the open-drain bench bus | default | `i2c-target/verify.py` | `test_verify_i2c_target.py` | HW 2026-12-06 diagnostic: pass; `i2c-target/HW-BOUNDS.md` |
| `irq-priority` | Startup exception priorities; stamped control IRQs and proc0 device waits during a Linux clock sweep | default | `irq-priority/check-startup.py` (CI, linked image) | `test_check_startup.py` | STATIC (CI); hardware result not recorded here |
| `irq-proof` | Local interrupt routing, the IRQ rings and the notification proofs | default, `proc0-link`, `local-i2c` | `verify-irq.py` | `test_verify_irq.py` | HW 2026-12-07 gate: pass; [README](irq-proof/README.md) |
| `irq-sweep` | Which NVIC pending bit each block's interrupt output raises | default | `verify-irq.py --sweep` | `test_verify_irq.py` | HW 2026-11-15: all 9 lines routed; HW 2026-12-06 diagnostic: FAIL (ADC line SKIP), open; [README](irq-sweep/README.md) |
| `link-wake` | Link-wake terminal delivery and raw vector pulses with the vector owner on proc1 | `--features firmware` | see [README](link-wake/README.md) | — | HW 2026-11-29; [README](link-wake/README.md) |
| `motor-irq-baseline` | Timer and RPC latency baselines for motor control | default | `verify-v7-baselines.py` | `test_verify_v7_baselines.py` | HW 2026-11-30 gate: pass; [README](motor-irq-baseline/README.md) |
| `ping`, `ping-firmware`, `ping-client` | Startup probes, the ping RPC and delayed replies; `ping` holds the shared command words | `ping-firmware` without features is the V7 `startup-probes` image; its features select a link fixture | `i2c-target/verify-v7.py`, `verify-ping.py` | `test_verify_v7.py`, `test_verify_ping.py` | HW 2026-12-07 gate: pass; [V7 gate](v7/README.md) |
| `pio-deadman` | PIO dead-man output with a pulse sampler on the GPIO13↔23 loopback | default | `pio-deadman/verify.py` | `test_verify_deadman.py`, `test_deadman_rows.sh` | HW 2026-12-02 gate: pass |
| `pio-dma-parity` | One-beat PIO DMA and graceful disable, without pin stimuli | default, `quarantine`, `tx-probe`, `tx-campaign`, `tx-matrix` | `pio-dma-parity/verify.py`, `pio-dma-parity/verify-tx.py` | `test_verify_pio_dma.py` | HW 2026-12-07 gate: pass |
| `pio-irq-parity` | PIO FIFO IRQ delivery and timing on the CM5 loopbacks (Gate C) | default, `proc0` | `pio-irq-parity/verify.py` | `test_verify_pio_irq.py` | HW 2026-12-06 diagnostic: pass |
| `pio-parity` | PIO ownership (Gate A) and a motion-control program (Gate E) | default, `motion`, `motion-pwm` | `pio-parity/verify.py`, `pio-parity/verify-motion.py` | `test_verify_pio_gate_a.py`, `test_verify_pio_motion.py` | Gate A HW 2026-11-28: pass; motion HW 2026-12-07 gate: pass |
| `pio-sm-parity` | PIO state-machine edges sampled against the independent 1 MHz timer (Gate B) | default | `pio-sm-parity/verify.py` | `test_verify_pio_sm.py` | HW 2026-11-28: pass |
| `pm-instrument` | TIMER and SysTick entry timing on both cores | default | `pm-instrument/verify.py` | `test_pm_instrument.py`, `test_pm_sampler.py`, `test_pm_calibration.sh` | HW diagnostics only; [README](pm-instrument/README.md) |
| `pwm-loopback` | PWM0 on the GPIO12→22 and GPIO13→23 loopbacks; reload waits | default, `motor-api`, `reload-test`, `reload-swapped` | `verify-pwm.py`, `verify-motor-api.py`, `pwm-loopback/verify-reload.py` | `test_verify_pwm.py`, `test_verify_motor_api.py`, `test_verify_pwm_reload.py` | reload HW 2026-12-06 diagnostic: pass; [README](pwm-loopback/README.md) |
| `realos` | Boot sets for the stock Raspberry Pi OS kernel with an NFS root | (scripts) | `realos/check-realos.sh`, `realos/check-linux-devices.sh` | `test_realos_backup.sh` | HW 2026-11-24; [README](realos/README.md) |
| `s1a-premises` | Two hardware premises of the safety outputs: SysTick timing and APB store order | default | `s1a-premises/verify.py`, `s1a-premises/check-roles.py` | `test_verify_s1a_premises.py`, `test_check_s1p_roles.py` | HW diagnostics only; `s1a-premises/HW-BOUNDS.md` |
| `safe-outputs` | The safety outputs without a lease on the bench | default, `end-*` | `safe-outputs/verify.py`, `safe-outputs/static_check.py` | `test_safe_outputs.py` | HW 2026-12-07 gate: pass; `safe-outputs/HW-BOUNDS.md` |
| `safe-outputs-early` | An arm requested before `platform::prepare` | default | `safe-outputs/verify.py` | `test_safe_outputs.py` | HW 2026-12-04 ([docs/safety.md](../docs/safety.md)) |
| `scmi-latency` | IRQ57 and a priority 2 alarm on proc0 while Linux uses SCMI | default, `boot-sram` | `scmi-latency/analyse.py` | `test_scmi_latency.py` | unverified on hardware (draft `scmi-latency/HW-BOUNDS.md`); see [SCMI serving time](../docs/interrupts.md#scmi-の処理時間と占有) |
| `scmi-relay` | SCMI served on proc1, relayed from proc0's IRQ57 | default | `scmi-relay/verify.py`, `scmi-relay/static_check.py` | `test_scmi_relay.py` | HW 2026-12-04 ([docs/interrupts.md](../docs/interrupts.md)) |
| `scmi-relay-probe` | Which interrupt line proc0 can use to hand an SCMI request to proc1 | default | `scmi-relay-probe/classify.py`, `scmi-relay-probe/static_check.py` | `test_scmi_relay_probe.py` | HW 2026-12-07: design A; [README](scmi-relay-probe/README.md) |
| `scmi-starvation` | One SCMI load window triggered from Linux | default | `check-core-status.sh scmi` | `test_check_core_status.sh` | STATIC; hardware result not recorded here |
| `servo-skeleton` | Size of a servo controller skeleton | default, `outputs`, `safety` | CI size budget only | — | STATIC (CI) |
| `shm-firmware`, `shm-linux` | Shared-memory rings and blocks, SCMI, peripherals and DMA through the link | default (`i2c`, `adc`, `spi`), `proc1-wait`, `sram-profile`, `dma` | `verify-shm.py` | `test_verify_shm.py` | HW 2026-12-07 gate: pass; [README](shm-firmware/README.md) |
| `spi-parity`, `spi-tail` | SPI timing, loopback, GPIO chip select and flush timing; detached SPI2/SPI5 | `spi-parity`: `spi1`, `spi3`, `isr-trace`; `spi-tail` staged with `loaded` or `phase-sweep` | `verify-spi-parity.py`, `verify-spi-attribution.py`, `spi-tail/harness/verify*.py` | `test_spi_parity.py`, `test_verify_spi_attribution.py`, `test_verify_spi_loaded.py`, `test_verify_spi_phase.py` | spi-parity HW 2026-12-06 diagnostic: pass; spi-tail HW 2026-12-06 diagnostic: FAIL under SCMI load, open; [README](spi-tail/README.md) |
| `stack-paths` | Static stack bounds of the platform handlers and image size budgets | (host tool) | `check-stack-bound.py`, `plat-verify.py` | `test_check_stack_bound.py`, `test_plat_verify.py` | STATIC (CI); [README](stack-paths/README.md) |
| `timer-parity` | IRQ-backed delay with and without a 1 kHz absolute alarm schedule | default | `verify-delay.py` | `test_verify_delay.py` | hardware result not recorded here |
| `uart-parity` | UART1 IRQ parity with an external peer, or PL011 internal loopback | default (UART1), `uart0`, `uart2`, `uart3`, `uart4`; bin `uart-parity-report` (`uart0-report`) | `verify-uart-parity.py` | `test_verify_uart_parity.py` | HW 2026-12-06 diagnostic: pass; [README](uart-parity/README.md) |
| `v7` | Builds and packages the example images and the startup probes from a clean checkout | (scripts) | `i2c-target/verify-v7.py` | `test_verify_v7.py`, `test_v7_build.sh`, `test_v7_dual_core.sh` | HW 2026-12-07 gate: pass; [README](v7/README.md) |

Linux UART1 next to the RP1 firmware is checked with `check-uart1.sh`, `uart1-peer.py` and
`verify-shm.py --uart1-host` ([shm-firmware README](shm-firmware/README.md#linux-uart1-next-to-the-rp1-firmware)).

## Verifiers and host tests

A verifier reads a capture and either prints its verdict line or fails with the check it
could not satisfy; exit status 0 is a pass. Several print `INCOMPLETE` (exit 3) or `UNDECIDED`
when evidence is missing rather than wrong. The host tests are the `test_*.py` and `test_*.sh`
files in this directory and in a fixture's own directory; CI runs all of them. A verifier's host
test feeds it an invented capture that passes, then one mutation per kind of check, each of
which must be rejected with that check's message.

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
