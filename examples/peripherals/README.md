# RP1 peripheral examples

One CM5 firmware runs eight finite examples on proc0. Each module lists the
declaration it uses from [Cargo.toml](Cargo.toml) and takes the corresponding
typed resources. SPI0, UART1, I²C1 and ADC0 use IRQ waits.
After each check, UART0 prints
`EXAMPLE_END name=<name> result=PASS` on success or `EXAMPLE_FAIL` with the cause.
The next example runs either way.

| Run order and source | Wiring and expected result |
|---|---|
| [log](src/main.rs) | GPIO14 TX to the UART0 adapter. The line `hello from RP1 proc0` precedes its terminal marker. |
| [blinky](src/blinky.rs) | GPIO13 → 1 kΩ → GPIO23. Three low/high cycles read back on GPIO23. |
| [interrupt](src/interrupt.rs) | No wiring. Three ALARM0 interrupts approximately 20 ms apart. |
| [spi](src/spi.rs) | GPIO8 CS, GPIO9 MISO, GPIO10 MOSI, GPIO11 SCLK. Keep conflicting devices disconnected. The internal loopback returns all four bytes. |
| [adc](src/adc.rs) | No wiring. Three unsaturated internal temperature ADC samples and a temperature reading in millidegrees Celsius. |
| [pwm](src/pwm.rs) | GPIO12 → 1 kΩ → GPIO22. About 100 rising edges in 100 ms, 45–55% high, and no pulses after disable. |
| [i2c](src/i2c.rs) | GPIO2 SDA and GPIO3 SCL to ESP32 GPIO21/22 with 3.3 V pull-ups. Check the 16-byte write is ACKed and the [lab peer](../../lab/esp32-i2c-peer) at 0x2d returns its fixed 64-byte read pattern. Check the peer's `bad_frames` counter to validate the write data. |
| [uart](src/uart.rs) | UART1 IRQ and ALARM1-backed I/O. GPIO0 TX to adapter RX and GPIO1 RX to adapter TX, 3.3 V, 115200 8N1. The [host peer](uart1-peer.py) waits for `UART1 READY` on UART0, sends eight nonce bytes and sends 0x06 only after an exact echo. The firmware allows 15 seconds for the exchange. |

Share ground with each external peer. Capture UART0 on GPIO14 TX at 115200
8N1. Leave Linux UART1 and PWM overlays disabled for this firmware and keep
Linux pin configurations off the example pins.

For UART, start a fresh raw UART0 capture and run the peer with Python 3 and
PySerial. Boot after it prints `UART_PEER_ARMED`.

```sh
python3 examples/peripherals/uart1-peer.py --port "$uart1_adapter" --uart0 uart0.raw --out uart1.raw
```

**STATIC (2026-11-27)** Build and check the integrated image from the repository
root. Use the board DTB with the Linux boot overlays applied.

```sh
cargo rp1 build --locked -p peripherals --target thumbv7m-none-eabi --release
cargo rp1 check target/thumbv7m-none-eabi/release/peripherals --dtb board.dtb
```

**HYP (2026-11-27)** The checks in the table describe expected bench results.
