# I²C controller parity (`i2c-parity`)

## I2C2 / I2C3 on the loopback jumpers

Build `i2c-parity` with `--features i2c2` or `i2c3` for the fixed
GPIO12↔22 and GPIO13↔23 open-drain jumper fixture. Only the declared controller
uses the I²C mux. Both ends use weak pull-ups. The fixture samples SCL and
checks 100 address NACKs through TX_ABRT.

## I2C1 with the ESP32 peer

**STATIC · 2026-11-28.** Build `i2c-parity` with `cargo rp1 build --release
--target thumbv7m-none-eabi -p i2c-parity`. It observes the generated I2C1
handler's accepted bits and times the transactions with the RP1 timer.
The fixture uses the ESP32 peer at 0x2d on GPIO2/3 and sends read-only probes
to 0x2e for NACK. A GPIO3 override holds SCL low during the timeout test
and restores open-drain control before re-arm. The 96-byte write phase
exceeds the TX FIFO and needs ESP32 peer firmware 0.7.2 to validate every byte.
Sample the ESP32 counters through one open capture descriptor before boot,
within three seconds of `I2C_FMP_BEGIN`, and after `I2C_FIXTURE_END`. Keep CM5
powered when opening the descriptor. Verify the UART0 and counter captures
with `python3 lab/verify-i2c-parity.py UART0 PEER_BEFORE PEER_BEFORE_FMP PEER_AFTER`.
The 1 MHz trials remain open pending an Fm+-capable data peer.
