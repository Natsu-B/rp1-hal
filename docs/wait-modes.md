# Wait modes on CM5

**STATIC.** Use a same-core `wait_timer = "ALARMn"` to generate managed
device bindings. Every driver binds the timer once with
`.blocking(&mut p.wait_timer)` and waits with methods ending in `_until(end)`.
Explicit polling uses `.polling()` with the same method names. The IRQ publishes progress,
and the calling thread waits with WFE under a deadline. Choose polling explicitly. The generator leaves an application
IRQ to the owner when its `custom_*_handler` flag is set.

## Implemented modes

Core numbers below are RP1 proc0 and proc1. **HW** describes the cited
hardware path and fixture. **STATIC** describes the implemented routes.
IRQ numbers and core admission come from the [CM5 declaration table](../rp1-build/src/board.rs)
and [managed binding rules](../rp1-build/src/driver_irq.rs).

| Instance | Managed wait with same-core timer | Evidence |
|---|---|---|
| UART0 | IRQ25 on either core. The UART0 log sink uses bounded synchronous TX. | STATIC. HW · proc0 PL011 internal loopback, RX/RT/TX. |
| UART1 | IRQ42 on either core. | STATIC. HW · external nonce peer and physical flush. |
| UART2 | IRQ43 on either core. | STATIC. HW · proc0 PL011 internal loopback. |
| UART3 | IRQ44 on either core. | STATIC. HW · proc0 PL011 internal loopback. |
| UART4 | IRQ45 on either core. | STATIC. HW · proc0 PL011 internal loopback. |
| SPI0 controller | IRQ19 on either core. | STATIC. HW · internal loopback, FIFO service and wire idle. |
| SPI1 controller | IRQ20 on either core. | STATIC. HW · internal loopback and deadline re-arm. |
| SPI2 controller | IRQ21 on either core. | STATIC. HW · detached loopback, deadline re-arm and wire-idle timing on both cores. |
| SPI3 controller | IRQ22 on either core. | STATIC. HW · internal loopback and re-arm. One original 1 MHz idle-lag gate failed. |
| SPI5 controller | IRQ24 on either core. | STATIC. HW · detached loopback, deadline re-arm and wire-idle timing on both cores. |
| I²C0 controller and target | IRQ7 on either core. | STATIC. HW · controller NACK and re-arm. |
| I²C1 controller and target | IRQ8 on either core. | STATIC. HW · controller ESP32 exchanges at 100 and 400 kHz. |
| I²C2 controller and target | IRQ9 on either core. | STATIC. HW · controller open-drain and target loopback (target IRQ on proc0). |
| I²C3 controller and target | IRQ10 on either core. | STATIC. HW · controller open-drain and target loopback (target IRQ on proc1). |
| ADC0 | IRQ52, one-shot on either core. | STATIC. HW · internal temperature conversions. |
| DMA channels 0–7 | Shared IRQ40 on the declaring core, with deadline and WFE. Set `irq = false` for polling-only ownership. | STATIC. HW · both cores, SRAM copy and PIO TX/RX paths. |
| PIO0 FIFO | IRQ50/51 (PIO_0/PIO_1) on the owning core. PIO TX/RX DMA completion uses IRQ40. | STATIC. HW · pending, FIFO delivery and deadline re-arm on both cores. |
| ALARM0 / ALARM1 / ALARM2 / ALARM3 | IRQ26 / 27 / 28 / 29 on the owning core. IRQ/WFE with `WaitTimer`. ALARM3 is reserved with `host_irq`. | STATIC. HW · alarm and delay fixtures. |
| GPIO bank 0 | IRQ0 on either core. Managed edge events per pin with `EdgeCell` ([GPIO edges](interrupts.md)), or the raw per-pin source. Immediate GPIO reads and writes. | STATIC. HW · raw external edges and separate doorbell force. HW · managed edge events on the GPIO12→22 and GPIO13→23 loopbacks, proc1 (`lab/gpio-link-scan` `edges`). |
| PWM0 / PWM1 | IRQ5 / IRQ41 on the owning core for channel reload. Configuration and duty writes return without a wait. The latency from a duty write to the waveform is HW 未検証; at 20 kHz a write resolvable inside one period showed its new width in the next period (HW · 2026-12-10, `lab/servo-observe`, [PWM](pwm.md)). | STATIC. HW · internal reloads at 1 kHz, one channel at a time, and PWM0 wire loopback. |
| Linux SHM ring, channel and RPC | Every ring direction defaults to IRQ. RP1 waits with WFE and Linux sleeps on UIO. A shared block is accessed by explicit reads and writes. | STATIC. HW · request-driven startup, IRQ RPC and channel echo. |

See [UART and GPIO routes](interrupts.md), [SPI](spi.md#hardware-proof),
[I²C](i2c.md), [ADC](adc.md), [DMA](dma.md), [PIO](pio.md) and [PWM](pwm.md)
for the test conditions and supported roles.

## Periodic waits

**HW, 2026-12-23** (`lab/timer-parity` `periodic`): IRQ and polling waits at 1 kHz kept their
absolute phase over several cold boots. IRQ waits ran on both cores and polling waits on proc0. Delays
of 0.4, 1.01 and 3.3 periods reported 0, 0 and 2 skipped periods. Other periods, other load,
`try_wait` and borrowing `wait_timer()` are **STATIC** (host tests).

With `periodic = "wait_timer"` and a same-core `wait_timer`, use
`let mut ticks = Periodic::new(p.wait_timer, 1_000.micros()).unwrap();`
(import `rp1_hal::{fugit::ExtU32, timer::Periodic}`). Borrow `ticks.wait_timer()`
for other waits between ticks. For a dedicated `periodic = "ALARM1"` on proc1,
bind the declared pair and forward every interrupt to the matching dispatcher.

```rust
#[rp1_rt::interrupt(proc1)]
fn TIMER_1() {
    // SAFETY: proc1 owns ALARM1 exclusively for this periodic wait.
    unsafe { Periodic::on_interrupt::<1>() }
}

// In proc1's entry function, with the handler above installed:
let mut ticks = unsafe { Periodic::from_alarm(p.periodic, p.irq.TIMER_1, 1_000.micros()) }.unwrap();
```

`ticks.wait()?` (equivalently `ticks.blocking().wait()?`) uses IRQ/WFE.
`ticks.polling().wait()?` spins and `ticks.try_wait()?` takes one sample.
Tick n is due at the construction sample plus n periods (2 to `i32::MAX` µs each).
One ready result consumes all due ticks and reports whole periods since the pending
deadline. For a 1,000 µs period due at 5,000, observing 5,999 returns 0 and schedules
6,000. Observing 8,200 instead returns 3 and schedules 9,000. There is no catch-up burst.

## Managed startup probes

**STATIC.** The `ping-startup-probes` image of `lab/ping-firmware` uses managed SPI0
on proc0 and ADC0 on proc1. A build with both bindings first planned 10,206 B of ISRAM
against an 8,192 B budget. SPI FIFO service and wire-idle waiting retain
ISRAM placement. The shared SPI probes eliminate repeated status decoding,
and ADC one-shot orchestration and terminal reporting execute from shared
SRAM. The measured default ELF uses 7,904 B of ISRAM.

## Explicit polling

**STATIC.** Keep the normal path on IRQ and choose the polling column for
an intentional polling build or call. The owner and deadline apply in
either mode. A non-blocking step that asks whether data or completion is ready is named
`try_*` and returns `Result<Try<T>, E>`, where `Try::WouldBlock` means "not yet" and `Err`
a failure. HAL driver errors keep a plain `Timeout` for the operation's own deadline and carry every
other timer refusal as `Wait(timer::Error)`. Link waits use `rp1_link::WaitError::Timer`
for both, including `timer::Error::Timeout`.

These calls keep their own result shapes:

- Starts return the started transfer or an error: ADC `try_start`, SPI
  `try_start_transfer`, I²C `try_start_transaction`, DMA `try_start`,
  `try_start_to_pio` and `try_start_from_pio`.
- One-step state changes return `Result<(), E>`: `try_cancel` on ADC, UART, SPI, I²C and
  DMA (including the transfer handles), borrowed SPI/I²C/DMA `try_recover`, and PWM
  `try_set_duty_ticks`.
- Ownership access returns `Option<&mut _>`: DMA `PioFifo::try_cpu` and `PioTx::try_cpu`.
- Consuming calls return the value or give `self` back: `try_reclaim`, `try_free`, the
  consuming `try_recover` and `try_into_inner`.
- PIO FIFO `Tx::write` returns `bool` and `Rx::read` returns `Option<u32>`. A FIFO word
  has no failure besides "full" or "empty", so the simpler forms carry the same decision.
- I²C target `read` and `write` are immediate buffered operations. They return a count
  that may be short and follow the current transaction phase.

The adaptors are not fully symmetric:

- UART `read_exact_until` and `write_all_until` exist only on the blocking halves and the
  full blocking adaptor. The polling adaptor has the partial `read_until` / `write_until`
  and the embedded-io traits, which use the configured deadline.
- SPI and I²C controllers have `cancel_until` only on the blocking adaptor. A polling
  caller repeats the bounded `try_cancel` step.
- ADC keeps the configured-deadline `Blocking::read` and `read_temperature` as inherent
  methods. Elsewhere configured deadlines are only used by the embedded-hal and
  embedded-io trait implementations; ADC has no such trait here.
- A DMA `polling()` adaptor exists on an IRQ channel too, because each method carries its
  own mode bound. On such a channel its completion and copy methods do not resolve, and
  TX `prefill_until` is its only method.

`Deadline::after(Duration::ZERO)` is a deadline that has already elapsed. Each operation
first makes its own admission checks (thread context, owner and state, such as a reset in
progress or a busy controller), and these refusals come before the deadline check. UART
reads and writes of an empty slice return at once without a deadline check. Otherwise:

- Work not yet started is refused with `Timeout` before any register write or probe (ADC,
  SPI, I²C, UART, I²C target events, PIO FIFO polling, PWM polling, DMA `copy_until`).
- DMA `wait_until` on a running transfer makes a final completion check. On an IRQ channel
  this is the bounded `recheck`, which may read the channel several times.
- DMA `cancel_until` and PIO DMA cancel still request the stop, then make a final stop check.
- `prefill_until` makes one final FIFO-level probe.

| Operation | IRQ/WFE path | Explicit polling |
|---|---|---|
| Timer delay | `p.wait_timer.delay(duration)` | `Timer::new().delay_polling(duration)` |
| UART read, write, wire flush | `uart.blocking(&mut p.wait_timer)` | `uart.polling()` (no `read_exact_until` / `write_all_until`) |
| SPI controller | `bus.blocking(&mut p.wait_timer)`, or `spi::Device::new(bus.blocking(&mut p.wait_timer), cs)` for a GPIO CS device | `bus.polling()`, or `spi::Device::new(bus.polling(), cs)` |
| SPI / I²C controller cancellation | `bus.blocking(&mut p.wait_timer).cancel_until(end)` | `bus.try_cancel()`, an immediate step |
| I²C controller transaction | `bus.blocking(&mut p.wait_timer)` | `bus.polling()` |
| I²C target event | `target.blocking(&mut p.wait_timer).next_event_until(end)` | `target.polling().next_event_until(end)` |
| ADC result | `adc.blocking(&mut p.wait_timer).read_until(channel, end)` | `adc.polling().read_until(channel, end)` |
| DMA completion | `transfer.blocking(&mut p.wait_timer).wait_until(end)` or `transfer.completed().await` | Set `dma.irq = false` for `transfer.polling().wait_until(end)` |
| DMA cancellation | `transfer.blocking(&mut p.wait_timer).cancel_until(end)` in either mode | `transfer.try_cancel()`, an immediate stop request in either mode |
| PIO TX DMA prefill | — | `transfer.polling().prefill_until(end)` in either mode |
| PWM channel reload | `channel.blocking(&mut p.wait_timer).wait_reload_until(end)` | `channel.polling().wait_reload_until(end)` |
| PIO FIFO | `fifo.blocking(&mut p.wait_timer)` | `fifo.polling()` |
| Linux ring, RPC, channel | Omit `notify` in a schema 4 declaration. Arm endpoints before WFE. | Set `notify = "poll"` on each intended ring direction and actively service it on RP1. The Linux client reads the mode from the NOTE. |

[Release API changes](release-notes.md) lists changes to typed ownership,
error recovery, native PWM duty and link startup.
