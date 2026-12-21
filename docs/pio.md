# Programmable I/O

**STATIC.** Declare the SMs and any PIO pins on one core with RP1 clock
authority. Use the platform clocks or `Clocks::wait_from_proc0` on proc1.
Enable the HAL's `pio-asm` feature to use `pio_asm!` or `pio_file!`.

```toml
[package.metadata.rp1.proc1]
pio = { sms = [0], pins = [] }
wait_timer = "ALARM0"
```

```rust,no_run
# use rp1_hal::{clocks::Clocks, pio::{Irq, PioParts, UninitStateMachine}, timer::WaitTimer};
# #[cfg(feature = "pio-asm")]
use rp1_hal::pio::pio_asm;
# #[cfg(not(feature = "pio-asm"))]
# use pio::pio_asm;
use rp1_hal::{pio::{PIOBuilder, PIOExt}, timer::{Deadline, Duration}};

# struct Sms { sm0: UninitStateMachine<0, Irq<1, 3>> }
# fn echo_once(parts: PioParts<1, Sms>, clocks: &Clocks, wait_timer: &mut WaitTimer) {
let (pio, sms) = parts.split_wait(clocks).unwrap();
let echo = pio_asm!("pull block", "mov isr, osr", "push block", "park:", "jmp park");
let program = pio.install(&echo.program).unwrap();
let (sm, mut rx, mut tx) = PIOBuilder::from_installed_program(&program)
    .build(sms.sm0).unwrap();
let end = Deadline::after(Duration::from_ticks(1_000)).unwrap();
tx.blocking(wait_timer).write_until(21, end).unwrap();
let running = sm.start().unwrap();
let word = rx.blocking(wait_timer).read_until(end).unwrap();
assert_eq!(word, 21);
running.stop().uninit(rx, tx);
program.uninstall().unwrap();
# }
```

`split_wait` polls through reset with a 1 ms deadline per transition.
`split` gives the parts back on `NotReady` for applications that schedule
their own retries. Each reset transition measures its 1 ms limit with the
timer's low word from the call that started it, so retry within 2^32 µs
(about 71 min) of that start: a retry 2^32 µs or more after it can pass an
expired limit, however often `split` was called in between. Use `Buffers::OnlyTx` or `Buffers::OnlyRx` to join the FIFOs.

**STATIC.** `read` and `write` are immediate. Select `polling()` for
an explicit busy wait. With a PIO declaration and a same-core `wait_timer`,
`blocking(&mut wait_timer)` uses PIO_0 and WFE. Call `on_irq1()` on the
blocking adapter to select PIO_1 for that operation.
A disabled FIFO returns `Disabled` even if the deadline has expired. An
expired deadline at entry leaves the FIFO untouched. Once a wait starts,
data available at its final probe wins over timeout. Waits require thread mode
with interrupts unmasked.

**HW (2026-11-28).** Gate C verified both lines for each SM's RX and TX on
proc1 over two cold boots, idle and under Linux, SCMI and network load.

**HW · 2026-11-30, diagnostic.** Forced sources on PIO_0 and PIO_1 set
the matching pending bit on both cores. The declaring core then serviced
RX and TX on both lines for all four state machines. Both owner assignments
completed deadline retirement and re-arm in idle and loaded cohorts.

`Pins` accepts only `PioPin<N>` tokens generated for `pio.pins`. Input pads
stay isolated. Output pads use an `InitialOutput` setting for their latch and
direction. For example, `HiZHigh` preloads a high latch with the driver off
for side-set PINDIRS. The builder checks the program's pin accesses against
the moved tokens. Recover them with `sm.uninit(rx, tx)` and `Pins::take`.

## MOV STATUS

**STATIC.** A program that reads `STATUS` needs
`PIOBuilder::mov_status(MovStatus::TxLessThan(n))` or `RxLessThan(n)`.
`MOV x, STATUS` then reads all ones while the selected FIFO holds fewer
than `n` words. `build()` returns `BuildError::MovStatus` if the setting
is missing, `n` is 0, or `n` exceeds that FIFO's capacity in the
selected JOIN mode. Before this check, a STATUS read without a setting
compared against 0 and never read all ones.

**STATIC.** RP1 places STATUS_SEL at EXECCTRL bit 5 and STATUS_N at
bits 0–4. This differs from the RP2040 layout. After configuring the
SM, `build()` reads back EXECCTRL, except the read-only bit 31, and
SHIFTCTRL. A mismatch releases the SM and its pins and returns
`BuildError::Readback`.

**STATIC.** The `unstable-deadman` feature exposes `DeadMan`, which runs
the 12-instruction dead-man program on one SM. The feature is unstable,
exists for its lab probe, and is not covered by the 1.0 API freeze. The
planned safe output will use the dead-man without this feature. The pin
stays low until the first `rearm`. The SM then holds it high while `feed`
pushes the token in time and latches it low when the deadline expires.
A successful `feed` confirms that the FIFO accepted the token. After the
last empty `MOV STATUS` read, a successful push can coincide with a trip
at the current deadline. The token then stays queued until an explicit
`rearm`.
The longest time from the last push to the low level is `dead_man_bound`
SM cycles. This bound excludes the APB write and pad synchronisation.
`DeadMan` cannot stop, restart or release its SM.

## DMA FIFOs

**STATIC.** Declare PIO and DMA with a pool on the same core and initialize DMA
with `init`. Reserve RX with `rx.into_dma()` for `try_start_from_pio`.
For TX, use `tx.into_dma(sm)` to move the matching SM and arm with
`try_start_to_pio`. This preserves whether the SM is stopped or running.
Reclaim the transfer before using either reserved FIFO. TX `try_into_inner`
returns the FIFO and stopped SM together after retirement.

**STATIC.** For a short command list that fits the stopped SM's FIFO, arm
the DMA transfer, use its IRQ-backed `blocking(timer).wait_until` to prefill, then call
`transfer.start_sm()` before reclamation. For longer transfers, use
`transfer.polling().prefill_until(end)` to wait for the first queued TX word, then
start while DMA continues feeding the FIFO. Use `tx_fifo_level()` when a
specific fill level matters. `PioTxTransfer::sync_start(&mut [&mut a, &mut b])`
validates two to four DMA-owned TX SMs and enables them with one divider
restart and enable write. An empty FIFO, stale clock, already running SM,
stop or quarantine returns a specific `TxStartError`. Each transfer retains
its lease, channel and SM. Check waveform completion separately from DMA
completion.

**STATIC.** `try_into_inner` halts a running TX SM immediately, even if it is
still producing a waveform. Wait for the waveform to finish before calling it
if the full waveform is needed. Halting through cancellation or `try_into_inner`
disconnects the outputs. The pad or external pull sets the pin level
independently of the SM's idle level. `PadConfig::OUTPUT_DEFAULT` uses a weak
pull-down. With no pull, the pin floats. A halt during a high STEP pulse on a
pin pulled low cuts the pulse short, and a driver may still count it as a step.
Configure a pad pull or external resistor to the inactive level for STEP and
similar outputs.

**STATIC.** Cancelling a DMA TX or handling a transfer failure disconnects
the pads and halts the SM. `Timeout` from a wait does neither. The stop path
can discard queued TX words to make room for a pending DMA write. After stop
and DREQ retirement, reclaim clears the TX FIFO and shift state and preserves
the RX FIFO. Call `restart` before starting the SM. A recovered stopped SM requires `restart` before either start API can
enable it.
`Recovering` leaves the channel, lease and SM quarantined while proof is
pending. [PIO DMA ownership and deadlines](dma.md#pio-fifos)

**STATIC · IRQ40.** `blocking(timer).wait_until` of `PioTransfer` and `PioTxTransfer` uses the owning core's IRQ
capability and a dedicated wait timer. `completed` is its async
form. Both cover payload completion and PIO request retirement. `Timeout`
retains the transfer for another wait or cancellation. Reclamation still
requires stop proof and request retirement.
DMA with a same-core wait timer uses IRQ40 by default on its declaring core.
Use `polling().wait_until` for explicit polling. [IRQ40 completion](dma.md#irq40-completion)

**HW · 2026-11-29.** With GPIO12 driving a high pulse and GPIO22 observing,
the default pull-down brought the input low within 13 µs of pad isolation.
The cut pulse was at most 46 µs wide, compared with at least 575 µs for
the uninterrupted pulse. With an explicit pull-up the input stayed high.
Neither case showed an extra edge in the 1 ms observation after settling.
The test ran idle and loaded on two cold boots, with 32 cancellations per
pull. [Disconnect acceptance checks](../lab/pio-dma-parity/verify-tx.py)

## Motion-control examples

**STATIC.** The [PIO motion examples](../examples/pio-motion) provide the
assembled programs and host cycle models. The [Gate E fixture](../lab/pio-parity)
shows their IRQ/WFE setup with the GPIO12↔22 and GPIO13↔23 loopbacks.

- Quadrature samples both adjacent inputs in one instruction.
  `00 → 01 → 11 → 10 → 00` counts +1 per transition, and the reverse
  counts −1. A two-bit change or RX stall invalidates position. For an
  overrun, stop the SM, clear the FIFO, acknowledge RXSTALL with
  `clear_rx_stall`, and restart with a fresh reference position and AB
  baseline.
- Step/dir queues finite commands. A 1 MHz SM gives DIR 20 µs setup and
  20 µs hold, and STEP 10 µs high. The instruction that waits for another
  command holds STEP low. An explicit stop disconnects the pad, so use a
  pull-down that holds the motor driver's STEP input low. A stop may cut a
  high pulse short.
- PWM capture uses a single FIFO word per high/period pair. A 20 MHz SM
  samples every three cycles. A new input timeout with no RXSTALL or wrap
  flag means the expected waveform did not arrive. The wrap flag and
  RXSTALL indicate counter range and receiver bandwidth failures,
  respectively. Use RX DMA and IRQ40 to service a continuous stream.

**HW · 2026-11-30 JST.** The loopback captures under idle and Linux/SCMI/network
load met the bounds for all four 10,000-transition Gray sequences, the 100
injected two-bit changes, 1,000 STEP pulses per direction and the first
rising edge of both DMA-prefilled SMs. Native PWM0 at 1 and 10 kHz supplied
10,000 high/period pairs for each of 25, 50 and 75 percent duty. Both stuck
levels timed out within 1,000–1,050 µs. The timing checks include the
sampling and timer bounds. These captures passed offline replay after a
host runner stopped at load verification.

## rp-hal API differences

- `split`, `build` and `start` return `Result` and return ownership on error.
- **HW (2026-11-28).** `build()` clears the selected SM's sticky FDEBUG flags.
- `mov_status(MovStatus::TxLessThan(n))` corresponds to rp-hal's
  `set_mov_status_config(MovStatusConfig::Tx(n))`. It is required when
  the program reads STATUS, and `n` is checked against the FIFO capacity.
- `in_pin_base` and `in_count` describe the relative input range. On RP1,
  `in_count` bounds validation of PIO v0 programs in software.
- `program.uninstall()` uses the originating PIO borrowed by the allocation.
  Each SM borrows that handle. A dropped or forgotten SM keeps the
  allocation reserved for the lifetime of the PIO owner.
- `(a, b).sync_start()` combines rp-hal’s `with().sync().start()` steps in
  one operation and one enable/divider write. The tuple gives the caller
  every SM back if validation fails.
- `restart()` runs while stopped and restores the entry address, initial pin
  latches and directions, and divider phase. This replays the initialization
  preamble while the pads are isolated. FIFO contents are retained. rp-hal
  restarts a running SM at its wrap target.
  [rp2040-hal source](https://docs.rs/rp2040-hal/0.12.0/rp2040_hal/pio/struct.StateMachine.html#method.restart)

Parity follow-ups include scoped cross-SM IRQ flags, `MOV x, PINS`
(which reads the whole PIO v0 input window), and sharing IN, JMP and WAIT
inputs between SMs. Shared inputs need a pad owner that keeps the mux
configured until the last reader releases it and preserves exclusive drive
ownership. Whether RP1 PIO can sample an input with a different FUNCSEL is
unverified (HYP).
