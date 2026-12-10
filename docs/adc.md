# ADC

**STATIC · 2026-11-28.** ADC0 does 12-bit one-shot conversions. The FIFO
holds one result per conversion, with DMA and free-running mode disabled.

| ADC0 declaration | Wait mode | Immediate API |
|---|---|---|
| ADC and `wait_timer` on the same core | `blocking` (ADC_FIFO IRQ52, alarm, WFE), or explicit polling | `try_start`, `try_sample`, `try_cancel` |
| ADC without a same-core `wait_timer`, or `custom_adc_handler = true` | Explicit polling | `try_start`, `try_sample`, `try_cancel` |

```toml
[package.metadata.rp1.proc0]
adc = {}
wait_timer = "ALARM1"
```

```rust,ignore
use rp1_hal::adc::TEMPERATURE;
let mut adc = p.adc.init(&sys.clocks)?;
let mut adc = adc.blocking(&mut p.wait_timer);
let raw = adc.read(TEMPERATURE)?;
let mc = adc.read_temperature()?;
```

Pass an absolute `Deadline` to `read_until` or `read_temperature_until`, or use
`WaitConfig` to override the default 1 ms timeout of `read`. A deadline that has
already elapsed returns `Timeout` before a conversion starts. Both the IRQ and
explicit polling entry points require unmasked thread mode. A caller without a
wait alarm uses the polling adaptor with the same method names:
`adc.polling().read_until(TEMPERATURE, end)` or
`adc.polling().read_temperature_until(end)`. Timer refusals other than the
deadline itself arrive as `Error::Wait(timer::Error)`.

For a nonblocking conversion, `adc.try_start(TEMPERATURE)` starts one
conversion and `adc.try_sample()` returns `Ok(Try::WouldBlock)` until the result
is ready. A pending conversion keeps its channel. External AIN0–3 require board-issued
`Input<N>` tokens. The CM5 declaration provides the internal sensor.

## Ownership

STATIC: declaring `adc` assigns the block, clock and reset.

- The generated resource has one declared core owner, and the NOTE records
  OWNERSHIP block 64. A same-core wait timer selects `rp1::AdcParts` and the
  generated ISRAM `ADC_FIFO` handler. It owns and masks the interrupt source.
  A declaration without that timer, or with `custom_adc_handler = true`,
  exposes the raw `p.irq.ADC_FIFO` binding. A custom handler must be linked and
  service its own source.
- The overlay disables Linux's `rp1_adc` (the stock DT enables it with the `rp1-adc` hwmon
  driver). The final-DTB check rejects a later overlay that turns it back on.
- The ADC reset (RESETS CTRL0 bit 0) leaves the set that rp1-hal releases for Linux.
  `linux_blocks::bring_up` no longer touches the clk_adc generator. The SCMI server *holds*
  the `adc` clock (ID 7): it reports the generator's actual rate and state, denies
  `CLOCK_RATE_SET` to any other rate, and treats `CLOCK_CONFIG_SET` as a vote only.
  Linux's `clk_disable_unused` therefore cannot stop it.

Without the declaration, the ADC stays Linux's, as before.

Either core may own the ADC. On proc1, `init` needs proc0's clocks.
`Clocks::wait_from_proc0` returns the value proc0's `platform::prepare` published
(see [Clocks on proc1](#clocks-on-proc1)).

## Clocks on proc1

STATIC: only proc0 holds the platform token, so only proc0's `platform::prepare` creates a
`Clocks`. When its clock step (step 2: clk_sys and the blocks Linux owns) succeeds, and only
then, prepare stores the value in a rp1-hal-private `.shared` cell (frequencies first, then a
ready word with a release store). A later step that fails (log, warm start, quiesce,
endpoint, SYSCFG; the last two in `Prepared::start`) does not withdraw it: a published value
means the clocks are up, not that the whole platform bring-up succeeded. A failing clock step leaves the ready word 0.
The value is published once per image load: `prepare` consumes the one `platform::Token`, and
`.shared` is loaded with the image (ready word 0).
`Clocks::wait_from_proc0(&core, timeout)` reads the ready word with an acquire load,
checks the published rates and returns a copy. It retries `Error::NotReady` against the
64-bit 1 MHz timer until `timeout`. Pass `0.micros()` to try once.
A stale clock tree returns `Error::Precondition` immediately.
Only loads and stores are used (no LDREX/STREX in shared SRAM). Safe code cannot build a
`Clocks` from arbitrary numbers, so a proc1 `Clocks` still means "proc0's clock step ran".
Launching proc1 after `start` (the order of the examples) makes the wait return at once.

## Sequence

**STATIC · 2026-11-28.** CS and clock setup follow the Linux ADC driver.
The PAC also describes FCS, FIFO and INTR/INTE/INTF/INTS.

1. `init` starts clk_adc at XOSC / 1 = 50 MHz, releases reset (DONE stays
   zero, HW), powers the ADC and temperature sensor, and confirms READY
   and a clean FIFO. `InitFailure` retains the parts. Use `try_recover` if
   READY or FIFO cleanup was not confirmed.
2. Each start validates idle and removes stale FIFO data. It programs
   AINSEL and issues START_ONCE. The managed path enables the FIFO
   threshold interrupt before START_ONCE. The ISR masks the asserted source
   before signaling WFE. Thread mode takes one FIFO word even if READY is still low.
   The next start checks READY.
   FIFO overflow is `Overrun`; a sample error is `Conversion`.
3. Timeout and `try_cancel` retire the interrupt and discard the result.
   A pending one-shot can still complete. `Recovering` keeps ownership
   until `try_cancel` confirms READY, drains the FIFO within its fixed
   depth and clears sticky flags. Check `is_recovering()` after an error.
   `try_free` requires idle and carries the
   driver in its error when release is unsafe. The clock and reset stay
   configured across release.
4. Temperature uses the Linux scale. mV = 3300 × raw / 4095 (stock DT
   references the 3.3 V supply), and T = 27 − (mV − 706) / 1.721 °C.

## Hardware

**HW · 2026-11-28.** During Linux startup on proc0, the IRQ52 parity
fixture measured 26–27 µs for 100 internal temperature reads, 6–7 µs
for the embedded-hal 0.2 `OneShot` (since removed), 7–8 µs for explicit
polling and 1,012–1,013 µs for a 1 ms timeout with the completion
suppressed. These measure calls from entry through return. The fixture now
measures `try_start` and `try_sample` in place of `OneShot` (`ADC_NB_*`).
**HW · 2026-12-06** (two diagnostic boots): the fixture with `ADC_NB_*` ran to its end, and both
boots FAILED `verify-adc-parity.py` on the IRQ spread rule (≤ 3 µs): the first IRQ read took
15 µs and the other 99 took 18–19 µs.
**HW · 2026-12-10** (one cold boot, the fixture at 3e3689cc): the first read after TS_EN is
reported on its own, then after the same unlogged warm-up 200 reads alternate between `busy`
(the read overlaps a log line's transmission; UART0 busy before 100 of 100) and `idle` (UART0
drained; busy before 0 of 100). Both took 18–19 µs (spread 1 µs each), so on this boot the UART drain did
not move the read time, and the hypothesis that it caused the 12-06 FAIL is not supported. The
first read took 16 µs. The 12-06 FAIL therefore came from the first read after TS_EN being
faster than the rest, not from the drain; the ≤ 3 µs rule (unchanged) judges the idle reads
after the warm-up and PASSED. Still unexplained: why the first conversion after TS_EN is about
3 µs shorter.

Historical polling measurements, HW (2026-10-29, cold boot ×3, lab `shm-firmware` declaring `ADC` on proc0):

- `init` succeeds. The first burst runs before Linux starts.
- After Linux has booted, the burst is repeated on request through the lab link word. By
  then `clk: Disabling unused clocks` has run, and Linux has sent `CLOCK_CONFIG_SET(adc, off)`.
  The SCMI server answered success as a vote only. clk_adc stayed at XOSC / 1, enabled
  (CTRL 0x1000_0800, DIV 1), and every request still converted.
- Linux sees `rp1_adc` disabled and binds no rp1-adc hwmon. Its `clk_summary` shows `adc`
  at 50 MHz, hardware-enabled.
- Repeated reads are stable. Over 1000 conversions per input, the temperature sensor spans
  2–3 LSB, and an input near full scale (input 1, ≈ 4086, HYP tied to 3.3 V) spans 3 LSB.
  Inputs 2 and 3 wander by hundreds of LSB (HYP: floating).
- Temperature: about 68–69 °C right after the RP1 firmware starts, and about 76 °C once
  Linux is running (raw ≈ 772). BCM2712's `cpu-thermal` read 70.5 °C at the same time.
  The sensor law is uncalibrated (DOC formula), so the absolute accuracy is not established.
- One `read()` call takes 7.1 µs on proc0 at boot (1000 calls in 7.08–7.11 ms), and about
  34.4 µs while Linux is running. The call includes the register accesses around the
  conversion.
  HYP for the slowdown: APB access latency on proc0 rises once Linux and proc1 are active.
  It was not investigated further.
- The first conversion after TS_EN reads about 5–7 LSB higher than the steady value.

The board wiring of inputs 0..=3 on the CM5 IO board is not documented here. Their values
are recorded but have no known meaning (HYP: unconnected or tied).
