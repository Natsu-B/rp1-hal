# servo-observe

**STATIC · not run.** Two images that observe, through the bench's permanent loopbacks, what the
servo skeleton's hardware records leave open: a PWM output at a nonzero duty while its duty
changes (`wrap`), and the safety gate's trips from a running PWM output (`trips`). Nothing here
has run on hardware; the verifier and its host tests run on synthetic captures only.

| Image | Build | Verifier | Host test |
|---|---|---|---|
| `wrap` | `cargo rp1 build -p servo-observe --target thumbv7m-none-eabi --profile servo-observe-wrap` (see the profile's note in the workspace `Cargo.toml`) | `servo-observe/verify.py wrap UART0` | `servo-observe/test_verify.py` |
| `trips` | the same package with `--release --features trips` | `servo-observe/verify.py trips UART0` | the same |
| `trips`, stop variant | `--release --features end-stop` | the same | the same |

One cold boot per image; each prints its rows on UART0 and nothing needs Linux. `verify.py` prints
one `SOBS_VERDICT row=… result=…` line per row and `SOBS_RESULT image=… result=…`. Outcomes are
PASS, FAIL (with the reason and the captured values), UNDECIDED (the stimulus happened but the
capture cannot decide) and NOT_RUN (the stimulus did not happen); the exit status is 0 for PASS
only. The rules are in `verify.py`'s docstring.

## Bench and pins

Checked against the RP1 pin tables (`rp1-regdb/data/pinmux/bank0.toml`): GPIO12 and GPIO13 are
PWM0 channels 0 and 1 (function a0), GPIO22 and GPIO23 are PIO pins and SYS_RIO. The bench has
permanent 1 kΩ loopbacks GPIO12↔GPIO22 and GPIO13↔GPIO23 (the same pins as I²C2↔I²C3), and the
ESP32 observer reads the GPIO12/22 net on its GPIO4 and GPIO25 and the GPIO13/23 net on its
GPIO34, as inputs. Both images make GPIO22 and GPIO23 RP1 inputs, so on each net RP1's PWM or
GPIO output is the only driver. No external circuit is needed.

## wrap

PWM0 at 20 kHz (2,500 ticks of 50 MHz), channel 0 on GPIO12, channel 1 on GPIO13, duties 25 %
and 75 %.

- **P1**: a PIO state machine at 200 MHz (`pio_motion::pwm_capture` on GPIO22) gives one word per
  period, high time and period in 3-cycle quanta (15 ns). First 64 periods at each duty (the
  references), then 1,000 duty changes on channel 0, each written at a phase that steps through
  the 50 µs period, with two periods captured before and six after the write.
- **P2**: a second state machine samples GPIO22 and GPIO23 at 20 MHz into DMA, 16,000 samples
  (800 µs, 16 periods) per window; 8 windows at steady duties, then 16 windows in which both duties swap
  (channel 0, then channel 1).

A P1 PASS shows, on GPIO12's pad: no captured period other than the old or the new duty around a
change, no period of another length (no split period), the change seen within six periods and
not reverted. The latency from the write to the first new period is printed, not judged: the
datasheet and `docs/pwm.md` say a running channel's DUTY applies at the counter's wrap, which
predicts the next period, but neither states a bound the bench could hold, so no number of
periods is a rule here. A P1 PASS does **not** exclude a runt shorter than one quantum (15 ns):
the capture loop cannot see a pulse narrower than its sampling step, and a glitch that short
inside a period changes neither the high time nor the period beyond the tolerance. It says
nothing about GPIO13.

A P2 PASS shows, at 50 ns resolution on both pads, stable periods, the requested duties, a
constant phase between the channels, and each channel changing once (old, then new) when both
duties swap. The periods in which one channel already shows its new duty while the other still
shows the old one are counted (`mixed`) and not judged: each duty change is a DUTY write and
its own SET_UPDATE (docs/pwm.md), so the HAL does not promise that two channels change in the
same period.

Neither shows the PWM's timing relative to anything outside RP1 or anything about the
encoder path of the servo skeleton.

## trips

The `safety` declaration of the servo skeleton, reduced: monitor on proc0, owner on proc1,
`progress_ms = 20` (S = 5 ms), EN on GPIO13 (GPIO, safe low), PWM0 channel 0 on GPIO12 (safe
low) at 20 kHz. Every row first asks the owner to arm at 50 % duty and waits up to 3 s for
Armed (else that row is NOT_RUN), then checks 1 ms of samples: EN high in all, PWM high in
30–70 %. proc0 and proc1 read GPIO22 and GPIO23 through RIO SYNC_IN and stamp the samples with
TIMER (1 µs).

| Row | Stimulus | PASS needs |
|---|---|---|
| trip ×20 | the owner waits for GPIO22 high and calls `trip(0x5b)` | EN low ≤ W + SLACK after the call's TIMER read, no EN or PWM high sample from W after EN fell, Blocked with Latch and code 0x5b from core 1 |
| audit ×20 | proc0 writes GPIO12's CTRL once with OUTOVER = 3 (output high) and OEOVER = 3 (output enabled) | GPIO22 seen high before EN fell, EN low ≤ S + M + W + SLACK after the write, no high after, CTRL rewritten, Blocked with PinAudit on GPIO12, register CTRL |
| end, drop (default) | the owner drops its `Safe` | as trip, with the code 0xffff (DROPPED) |
| end, stop (`end-stop`) | the owner calls `status::stop(0x5b)` | EN low ≤ W + SLACK after the owner's last TIMER read, no high after, proc1 Stopped with 0x5b, the arm Blocked |
| final | — | GPIO22 and GPIO23 low in every sample of the last 10 ms |

**The audit row's stimulus.** The write makes RP1 drive GPIO12 high with EN still high: the
GPIO12/GPIO22 net goes high, seen by RP1's GPIO22 input and the ESP32's GPIO4 and GPIO25, all
inputs; RP1 is the only driver of the net. The stimulus is bounded: if EN has not fallen within
S + M + W + SLACK plus 5 ms, proc0 writes the original CTRL back itself and the row is FAIL
(`restored=1`); the pin is never left forced high. Every row, whatever its outcome, ends with
the owner unarmed, which leaves GPIO12 and GPIO13 FORCEd low; the final row checks that.

"No high after" counts the samples from W after EN fell: the FORCE stores the outputs one
after the other within W.

**Assumptions.** M = `MONITOR_DELAY_BUDGET_US` = 1,000 µs is the declaration's assumption, and
W = 5 µs is this lab's: it does not measure W or M (`lab/safe-outputs` does, with probes this
image does not carry). SLACK = 50 µs covers one sampling turn and its TIMER read. The latencies
are printed, so a run can be compared with those values.

The stop variant is a third image because `stop` and the drop each end the owner, so only one of
them can be the last row of a boot.

A PASS shows, on the pads, that a trip, a single foreign CTRL write on the PWM pin and the
owner's end each take EN and the PWM low within these bounds while the PWM runs at 50 %, and
that the monitor records them as documented. It does **not** show: the bounds for an owner that
stops making progress, a stalled monitor, a READ_BACK trip, a clk_sys change, or a foreign
writer that keeps writing (docs/safety.md §5 gives that row no bound); nor anything about a
link loss or a command timeout, which the safety gate has no source for (the lease, S1b, is not
implemented).
