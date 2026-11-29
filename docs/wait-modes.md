# Wait modes on CM5

**STATIC.** Use a same-core `wait_timer = "ALARMn"` to generate managed
device bindings. The synchronous adapter is `.blocking(&mut p.wait_timer)`.
The IRQ publishes progress, and the calling thread waits with WFE under a
deadline. Choose polling explicitly. The generator leaves an application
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
| SPI2 controller | IRQ21 on proc0. Explicit polling on proc1. | STATIC. HW · proc0 detached loopback and wire-idle timing. |
| SPI3 controller | IRQ22 on either core. | STATIC. HW · internal loopback and re-arm. One original 1 MHz idle-lag gate failed. |
| SPI5 controller | IRQ24 on proc0. Explicit polling on proc1. | STATIC. HW · proc0 detached loopback and wire-idle timing. |
| I²C0 controller and target | IRQ7 on either core. | STATIC. HW · controller NACK and re-arm. |
| I²C1 controller and target | IRQ8 on either core. | STATIC. HW · controller ESP32 exchanges at 100 and 400 kHz. |
| I²C2 controller and target | IRQ9 on either core. | STATIC. HW · controller open-drain and target loopback. |
| I²C3 controller and target | IRQ10 on either core. | STATIC. HW · controller open-drain and target loopback. |
| ADC0 | IRQ52, one-shot on either core. | STATIC. HW · internal temperature conversions. |
| DMA channels 0–7 | Shared IRQ40 on the declaring core, with deadline and WFE. Set `irq = false` for polling-only ownership. | STATIC. HW · both cores, SRAM copy and PIO TX/RX paths. |
| PIO0 FIFO | IRQ0/1 within the PIO block on proc1 (NVIC PIO_0/PIO_1). Explicit polling on proc0. | STATIC. HW · proc1 FIFO delivery and re-arm. PIO TX/RX DMA completion uses IRQ40. |
| ALARM0 / ALARM1 / ALARM2 / ALARM3 | IRQ26 / 27 / 28 / 29 on the owning core. IRQ/WFE with `WaitTimer`. ALARM3 is reserved with `host_irq`. | STATIC. HW · alarm and delay fixtures. |
| GPIO bank 0 | Raw per-pin source with NVIC IRQ0 on either core. Immediate GPIO reads and writes. | STATIC. HW · external edges and separate doorbell force. |
| PWM0 / PWM1 | Configuration and duty updates are immediate. Raw IRQ5 / IRQ41 routes; no managed reload wait. | STATIC. HW · PWM0 drive and loopback. |
| Linux SHM ring, channel and RPC | NOTE v3 defaults every ring direction to IRQ. RP1 waits with WFE and Linux sleeps on UIO. A shared block is accessed by explicit reads and writes. | STATIC. HW · request-driven startup, IRQ RPC and channel echo. |

See [UART and GPIO routes](interrupts.md), [SPI](spi.md#hardware-proof),
[I²C](i2c.md), [ADC](adc.md), [DMA](dma.md), [PIO](pio.md) and [PWM](pwm.md)
for the test conditions and supported roles.

## Polling migration

**STATIC.** Keep the normal path on IRQ and choose the polling column for
an intentional polling build or call. The owner and deadline apply in
either mode.

| Operation | IRQ/WFE path | Explicit polling |
|---|---|---|
| Timer delay | `p.wait_timer.delay(duration)` | `Timer::new().delay_polling(duration)` |
| UART read, write, wire flush | `uart.blocking(&mut p.wait_timer)` | `uart.polling()` |
| SPI controller, including a GPIO CS device | `spi::Device::new(bus.blocking(&mut p.wait_timer), cs)` | `spi::Device::new(bus.polling(), cs)` |
| I²C controller transaction | `bus.blocking(&mut p.wait_timer)` | `bus.polling()` |
| I²C target event | `target.next_event_until(&mut p.wait_timer, end)` | `target.next_event_polling_until(end)` |
| ADC result | `adc.blocking(&mut p.wait_timer).read(channel)` | `adc.read_polling(channel)` |
| DMA completion | `transfer.wait(&p.dma_irq, &mut p.wait_timer, end)` | `transfer.wait_polling(end)` |
| PIO FIFO | `fifo.blocking(&mut p.wait_timer)` | `fifo.polling()` |
| Linux ring, RPC, channel | Omit `notify` in a schema 3 declaration. Arm endpoints before WFE. | Set `notify = "poll"` on each intended ring direction and actively service it on RP1. The Linux client reads the mode from the NOTE. |

[Release API changes](release-notes.md) lists changes to typed ownership,
error recovery, native PWM duty and link startup.
