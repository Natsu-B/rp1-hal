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
| GPIO bank 0 | Raw per-pin source with NVIC IRQ0 on either core. Immediate GPIO reads and writes. | STATIC. HW · external edges and separate doorbell force. |
| PWM0 / PWM1 | IRQ5 / IRQ41 on the owning core for channel reload. Configuration and duty writes return without a wait. When a duty write reaches the waveform is HW 未検証. | STATIC. HW · internal reloads at 1 kHz, one channel at a time, and PWM0 wire loopback. |
| Linux SHM ring, channel and RPC | Every ring direction defaults to IRQ. RP1 waits with WFE and Linux sleeps on UIO. A shared block is accessed by explicit reads and writes. | STATIC. HW · request-driven startup, IRQ RPC and channel echo. |

See [UART and GPIO routes](interrupts.md), [SPI](spi.md#hardware-proof),
[I²C](i2c.md), [ADC](adc.md), [DMA](dma.md), [PIO](pio.md) and [PWM](pwm.md)
for the test conditions and supported roles.

## Managed startup probes

**STATIC.** The default `lab/ping-firmware` image uses managed SPI0
on proc0 and ADC0 on proc1. A build with both bindings first planned 10,206 B of ISRAM
against an 8,192 B budget. SPI FIFO service and wire-idle waiting retain
ISRAM placement. The shared SPI probes eliminate repeated status decoding,
and ADC one-shot orchestration and terminal reporting execute from shared
SRAM. The measured default ELF uses 7,904 B of ISRAM.

## Explicit polling

**STATIC.** Keep the normal path on IRQ and choose the polling column for
an intentional polling build or call. The owner and deadline apply in
either mode. Non-blocking calls are named `try_*` and return
`Result<Try<T>, E>`, where `Try::WouldBlock` means "not yet" and `Err` a failure.
Errors keep a plain `Timeout` for the operation's own deadline and carry every other
timer refusal as `Wait(timer::Error)`.

`Deadline::after(Duration::ZERO)` is a deadline that has already elapsed. Work not
yet started is refused with `Timeout` before any register write or probe (ADC,
SPI, I²C, UART, I²C target events, PIO FIFO polling, PWM polling, DMA
`copy_until`). Work already running (DMA `wait_until` and `cancel_until`, PIO DMA
cancel) makes one final probe, and a cancellation still requests its stop.

| Operation | IRQ/WFE path | Explicit polling |
|---|---|---|
| Timer delay | `p.wait_timer.delay(duration)` | `Timer::new().delay_polling(duration)` |
| UART read, write, wire flush | `uart.blocking(&mut p.wait_timer)` | `uart.polling()` |
| SPI controller, including a GPIO CS device | `spi::Device::new(bus.blocking(&mut p.wait_timer), cs)` | `spi::Device::new(bus.polling(), cs)` |
| I²C controller transaction | `bus.blocking(&mut p.wait_timer)` | `bus.polling()` |
| I²C target event | `target.blocking(&mut p.wait_timer).next_event_until(end)` | `target.polling().next_event_until(end)` |
| ADC result | `adc.blocking(&mut p.wait_timer).read_until(channel, end)` | `adc.polling().read_until(channel, end)` |
| DMA completion | `transfer.blocking(&mut p.wait_timer).wait_until(end)` or `transfer.completed().await` | Set `dma.irq = false` for `transfer.polling().wait_until(end)` |
| DMA cancellation | `transfer.blocking(&mut p.wait_timer).cancel_until(end)` in either mode | `try_cancel()` for one step |
| PWM channel reload | `channel.blocking(&mut p.wait_timer).wait_reload_until(end)` | `channel.polling().wait_reload_until(end)` |
| PIO FIFO | `fifo.blocking(&mut p.wait_timer)` | `fifo.polling()` |
| Linux ring, RPC, channel | Omit `notify` in a schema 3 declaration. Arm endpoints before WFE. | Set `notify = "poll"` on each intended ring direction and actively service it on RP1. The Linux client reads the mode from the NOTE. |

[Release API changes](release-notes.md) lists changes to typed ownership,
error recovery, native PWM duty and link startup.
