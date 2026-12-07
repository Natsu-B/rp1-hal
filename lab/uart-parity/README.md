# UART parity (`uart-parity`)

## Internal PL011 loopback (UART0, UART2–4)

Build `uart-parity` with `--features uart0`, `uart2`, `uart3` or `uart4` for
internal PL011 loopback with disconnected pads. UART0 publishes its summary
over SHM. Build the Linux reader with
`cargo build --release --target aarch64-unknown-linux-musl -p uart-parity
--bin uart-parity-report --features uart0-report`.

## UART1 IRQ parity

`cargo rp1 build --locked -p uart-parity --target thumbv7m-none-eabi --release`
builds the UART1 parity firmware. Connect the crossed 3.3 V UART peer on
GPIO0/1 at 115200 8N1 and capture UART0 from boot. U uses no timing GPIOs.
Proc1 brackets RIS, TX FIFO-empty and BUSY transitions with read-only MMIO
samples. Proc0 timestamps entry to the priority-4 UART1 handler and the
return from flush. Both use the RP1 1 MHz timer.

```sh
python3 lab/uart-parity-peer.py --port "$PEER" --uart0 "$UART0" --out "$TRANSCRIPT"
python3 lab/verify-uart-parity.py --uart0 "$UART0" --peer "$TRANSCRIPT"
```

The nonce binds the UART0 samples to the two UART1 byte transcripts. Require
one IRQ of the expected source in each of 1,000 RX watermark, RX timeout and TX
trials, with an entry upper bound of 50 µs and a transition bracket of at most
10 µs. RX+RT serviced together counts as one receive IRQ. Both 100,000-byte
streams must match every byte. The RX stream permits 1–7,031 combined RX and
RT IRQs and the TX stream permits 1–6,250 TX IRQs. Opposite and other IRQ
counts must be zero.

Flush must start before the FIFO empties and return with BUSY clear. The
upper bound on completion delay, from both the sampled BUSY transition and
the earliest modeled stop-bit end, is one nominal bit plus 50.5 µs. The
model adds one 8N1 frame to the TX FIFO-empty transition using the programmed
divisor, with a bit of phase allowance and a timer tick of quantization.
Absolute wire timing and per-frame wire gaps require an external capture.

`PARITY_UART_NB_END` covers 1,000 tries against each empty RX and full TX
FIFO, each within 10 µs including quantization. The firmware checks a
no-input deadline, reset and re-arm, and identical eight-byte echo payloads
with IRQ waits and explicit `.polling()`. The host verifier emits
`PARITY_UART_IRQ_END` after checking those markers and the raw samples.
