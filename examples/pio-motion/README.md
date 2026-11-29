# PIO motion control

**STATIC.** This crate supplies three PIO programs, their command or capture
formats, and host models that run the assembled instructions. The firmware
fixture in [lab/pio-parity](../../lab/pio-parity) uses the same programs with
IRQ/WFE waits. Build it for RP1 with either `--features motion` or
`--features motion-pwm`.

| Program | Builder settings | Firmware entry |
|---|---|---|
| `quadrature()` | Two adjacent input GPIOs, left input shift, RX JOIN | [Encoder](../../lab/pio-parity/src/motion/digital.rs) |
| `step_dir()` | OUT for DIR, mandatory side-set for STEP, right output shift, 1 MHz | [Step/dir and synchronized start](../../lab/pio-parity/src/motion/digital.rs) |
| `pwm_capture()` | One input GPIO for WAIT PIN and JMP PIN, right shift, RX JOIN, 20 MHz | [PWM capture](../../lab/pio-parity/src/motion/pwm.rs) |

**STATIC.** At 20 MHz, PWM capture's 16-bit countdown covers periods up to
9.83065 ms. Keep both levels longer than the sampling path, including
rearming after a packed PUSH, and service the FIFO before it stalls. At
1 MHz, a step command covers 1–65,535 pulses with a period of 14–32,781 µs.
Once accepted, the current command runs to its end if the feeding task
falls behind. A stalled pull keeps STEP low. To stop immediately, cancel
the TX transfer and use an inactive pull on STEP. This may truncate the
pulse already in progress.

**HW.** Idle and loaded loopback measurements are documented in the
[PIO guide](../../docs/pio.md#motion-control-examples).
