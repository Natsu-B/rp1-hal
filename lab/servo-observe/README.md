# servo-observe

Three images that observe, through the bench's permanent loopbacks, what the servo skeleton's
hardware records leave open: a PWM output at a nonzero duty while its duty changes (`wrap`), and
the safety gate's trips from a running PWM output (`trips` and its stop variant). Results so far
are in "Hardware" below; the audit row has not yet been observed.

| Image | Build | Verifier | Host test |
|---|---|---|---|
| `wrap` | `cargo rp1 build -p servo-observe --target thumbv7m-none-eabi --release` | `servo-observe/verify.py wrap UART0` | `servo-observe/test_verify.py` |
| `trips` | the same package with `--release --features trips` | `servo-observe/verify.py trips UART0` | the same |
| `trips`, stop variant | `--release --features end-stop` | `servo-observe/verify.py trips-stop UART0` | the same |

One cold boot per image; each prints its rows on UART0 and nothing needs Linux. `verify.py`
reads the capture once, strictly (order, one record per place, exact fields, the header against
its plan); a malformed capture is INVALID and no row is judged. It prints one
`SOBS_VERDICT row=… result=…` line per row and `SOBS_RESULT image=… result=…`. Outcomes:

- PASS;
- FAIL: the stimulus happened and a check on valid evidence failed;
- UNDECIDED: the stimulus was issued but the capture cannot decide;
- NOT_RUN: the stimulus was not issued (each stimulus has its own issuance marker);
- INVALID: a malformed capture.

A repeated row judges all its trials and reports the worst, with counts per outcome. The exit
status is 0 for PASS only. The exact rules are in `verify.py`'s docstring.

## Bench and pins

Checked against the RP1 pin tables (`rp1-regdb/data/pinmux/bank0.toml`): GPIO12 and GPIO13 are
PWM0 channels 0 and 1 (function a0), GPIO22 and GPIO23 are PIO pins and SYS_RIO. The bench has
permanent 1 kΩ loopbacks GPIO12↔GPIO22 and GPIO13↔GPIO23 (the same pins as I²C2↔I²C3). The
ESP32 pins on those nets are inputs and unused here. Every image makes GPIO22 and GPIO23 RP1
inputs, so on each net RP1's PWM or GPIO output is the only driver. No external circuit is
needed, and nothing here needs a scope or an analyzer.

Intended end state: `wrap` leaves GPIO12 and GPIO13 GPIO inputs (output disabled, PAD OD set)
and checks both pads' words; the `trips` images leave both pins driven low under the gate
(CTRL OUTOVER = 2, OEOVER = 3; PAD as released, OD clear) and check those words and both
levels. Driven low under the gate is an acceptable end state on this bench.

## wrap

PWM0 at 20 kHz (2,500 ticks of 50 MHz), channel 0 on GPIO12, channel 1 on GPIO13, duties 25 %
and 75 %. If only one channel enables, the image stops it, disconnects it and ends; every later
failure also ends with both outputs at duty 0, stopped and made inputs before `SOBS_WRAP_END`.

- **P1**: a PIO state machine at 200 MHz (`pio_motion::pwm_capture` on GPIO22) gives one word per
  period, high time and period in 3-cycle quanta (15 ns). First 64 periods at each duty (the
  references), then 1,000 duty changes on channel 0 alternating down and up. Each is written at
  a nominal offset after a captured word; the offsets step through all 50 µs bins in both
  directions. Two words are captured before the write and six after, and the write is
  bracketed by TIMER reads.
- **P2**: a second state machine samples GPIO22 and GPIO23 at 20 MHz into DMA, 16,000 samples
  (800 µs, 16 periods) per window; 8 windows at steady duties, then 16 windows in which both
  duties swap (channel 0, then channel 1), each channel's write bracketed by TIMER. The image
  watches the state machine's RX stall flag while the window runs, separately from the end.

**P1 is a waveform-shape check** across nominal write offsets, not a latency measurement: there
is no timestamp of when SET_UPDATE reaches the PWM. A P1 PASS shows, on GPIO12's pad, for every
update: no word other than the old or the new duty (`neither`), no word whose period is off or
whose high time is not below its period (`split`), no new word before the write
(`new_before_write`), the new duty seen within six periods (else `not_seen`) and never reverted
(`revert`). The number of periods from the write's period to the first new word is reported
only where the write's bracket lies inside one period, and not judged: the datasheet and
`docs/pwm.md` say a running channel's DUTY applies at the counter's wrap but state no bound the
bench could hold. A P1 PASS does **not** exclude a runt shorter than one quantum (15 ns), and it
says nothing about GPIO13.

**A P2 PASS shows**, at 50 ns resolution on both pads: complete periods of 1,000 samples, the
requested duties in the steady windows (at least 12 complete periods per channel), and in each
update window, per channel and its own write, at least two complete old periods before the write
and two complete new ones after it, old then new, no new period before the write. Both channels
keep one phase, compared modulo the period with each GPIO22 rise paired with one GPIO23 rise.
A window with a stall inside it, an overflowed edge list or a short capture is UNDECIDED. The
periods in which one channel already shows its new duty and the other still its old one are
counted (`mixed`) and not judged: each duty change is its own DUTY write and SET_UPDATE
(docs/pwm.md), so the HAL does not promise that two channels change in the same period.

Neither shows the PWM's timing relative to anything outside RP1 or anything about the
encoder path of the servo skeleton.

## trips

The `safety` declaration of the servo skeleton, reduced: monitor on proc0, owner on proc1,
`progress_ms = 20` (S = 5 ms), EN on GPIO13 (GPIO, safe low), PWM0 channel 0 on GPIO12 (safe
low) at 20 kHz. proc0 runs the rows and samples GPIO22 and GPIO23 through RIO SYNC_IN, stamped
with TIMER (1 µs). Every row:

1. asks the owner to arm at 50 % and waits up to 3 s for a fresh arm, newer than the last
   row's (else NOT_RUN); then 1 ms of samples: EN high in all, GPIO22 high in 30–70 % with
   19–21 rising edges, both pins on plain function words;
2. checks right before the stimulus that the gate is still Armed with that arm, both CTRL
   words are the RUN words and EN is high (else NOT_RUN);
3. starts sampling, then issues the stimulus; the issuer records the time just before it
   (`issued`), so a stimulus never issued is NOT_RUN and a capture lost after it UNDECIDED;
4. ends with a cleanup whatever happened: proc0 reports a trip of its own (`Reporter::trip`,
   a FORCE of every declared pin), at once if EN did not fall or GPIO12's CTRL is not the safe
   word, else after it recorded the monitor's trip; then it checks both CTRL and PAD words,
   200 µs of low levels and the gate Blocked. A row whose cleanup is not confirmed, or whose
   owner did not answer, ends the campaign (`SOBS_ABORT`); the rows after it are NOT_RUN.

| Row | Stimulus | PASS needs |
|---|---|---|
| trip ×20 | the owner waits for a GPIO22 rising edge and calls `trip(0x5b)` within the high phase | EN fell after a witnessed high, its first low sample ≤ W + SLACK after the call's TIMER read; Blocked with Latch and code 0x5b from core 1 |
| audit ×20 | proc0 writes GPIO12's CTRL once with OUTOVER = 3 (output high) and OEOVER = 3 and reads it back | the forced high told from the PWM's (below), EN's first low sample ≤ S + M + W + SLACK after the write, CTRL rewritten to the safe word, Blocked with PinAudit on GPIO12, register CTRL |
| end, drop (`trips`) | the owner drops its `Safe` | as trip, with the code 0xffff (DROPPED) |
| end, stop (`trips-stop`) | the owner calls `status::stop(0x5b)` | EN's first low sample ≤ W + SLACK after the owner's last TIMER read; proc1 Stopped with 0x5b; the arm Blocked with Conditions, no pin and no code |
| final | — | both pins on the safe-low words, the gate Blocked, GPIO22 and GPIO23 low in every sample of 10 ms |

For every stimulus row: EN must have been seen high before it fell; a sampling gap that
straddles the bound is UNDECIDED, a last high sample past it FAIL; from W after the fall,
1 ms is covered with no sampling gap above 20 µs and no EN or GPIO22 high sample.

**The audit row's stimulus.** The write makes RP1 drive GPIO12 high with EN still high: the
GPIO12/GPIO22 net goes high, seen by RP1's GPIO22 input (and the unused ESP32 inputs); RP1 is
the only driver of the net. Its end does not depend on observing EN: without a fall within
S + M + W + SLACK plus 100 µs of the write, proc0 stops sampling and its cleanup trip FORCEs
both pins low at once; the stale RUN word is never written back. Because an ordinary PWM high
also looks high, the row counts only if CTRL reads back as written, GPIO22 stays high in every
sample from 2 µs after the write until EN fell, and EN stays high longer than one PWM high time
(25 µs) after the write; otherwise UNDECIDED. The PWM-low time is reported separately from EN's
fall.

## What the numbers are

Each latency is a lab criterion: the first EN-low sample at the observing core, from the lab's
own timestamp of the stimulus (the owner's TIMER read before `trip`, drop or `stop`, or proc0's
before its CTRL write). These are not the origins of docs/safety.md §5, and this lab adds no
instrumentation of those. For the stop row the lab's origin is earlier than §5's (the stop
itself). M = `MONITOR_DELAY_BUDGET_US` = 1,000 µs is the declaration's assumption, and W = 5 µs
is this lab's; SLACK = 50 µs covers one sampling turn and its TIMER read. The lab does not
measure W or M (`lab/safe-outputs` does, with probes this image does not carry). A row can show
a gross failure to force within its bound; it cannot confirm W.

The sampler runs on proc0, the monitor core, so the monitor's SysTick preempts it. No sample is
taken while the tick's handler runs; when that tick is the one that FORCEs (the audit row), EN's
fall lies between the last high sample before the handler and the first low one after it, and
the bracket's width includes the handler's time. The verifier judges that bracket as above (a
bracket across the bound is UNDECIDED), so the preemption can widen the uncertainty but not hide
a late fall. Sampling from proc1 would not remove it: the backstop's SysTick runs there.

Attribution: a trip, drop or stop row is `owner` when neither core's SysTick (the monitor's or
the backstop's, which also FORCE) came between the stimulus and EN's first low sample, and
`ambiguous` otherwise. It is reported, not judged.

The stop variant is a separate image because `stop` and the drop each end the owner, so only
one of them can be the last row of a boot.

A PASS shows, on the pads, that a trip, a single foreign CTRL write on the PWM pin and the
owner's end each take EN and the PWM low within these bounds while the PWM runs at 50 %, and
that the monitor records them as documented. It does **not** show: W itself, the bounds for an
owner that stops making progress, a stalled monitor, a READ_BACK trip, a clk_sys change, or a
foreign writer that keeps writing (docs/safety.md §5 gives that row no bound); nor anything
about a link loss or a command timeout, which the safety gate has no source for (the lease,
S1b, is not implemented).

## Hardware

**HW · 2026-12-10**, one cold boot per image, the images at 3e3689cc:

- `wrap` (built at opt-level "z" with the then `servo-observe-wrap` profile): PASS. P1: 1,000
  of 1,000 updates PASS in both directions over all 50 offset bins, no failure label; the new
  width in the next period for the 920 updates whose write was resolvable, 80 not resolvable. P2: 24 of 24 windows PASS, `mixed` 0, poll gaps 3–4 µs, no stall while a
  transfer ran (`stall_after` 1 in every window, reported, not judged; expected, as the state machine
  keeps sampling after DMA stopped reading). End: both pins GPIO inputs, both loopbacks low.
- `trips` and `end-stop`: trip rows 20 of 20 PASS (EN's first low sample 3–7 µs after the call,
  attribution `owner` 20 of 20) and the end rows PASS (drop 6 µs, stop 6 µs); final PASS. These
  are the lab criteria above, not a confirmation of W.
- The audit row at 3e3689cc was not observed: in all 40 rows the write read back as written and
  the monitor blocked with PinAudit on GPIO12 CTRL, but proc0's capture ended on its first
  sample, taken before the write. Its no-fall cutoff compared the later write time with an
  unsigned difference, which wrapped; that verdict was FAIL from the lab defect. The cutoff is
  now signed, the capture records where it ended and its largest gap before EN fell, and a
  capture that ended before the bound is UNDECIDED, not FAIL.

**HW · 2026-12-10**, `trips` and `end-stop` again, one cold boot each, the images at c91d37a2:

- Both images PASS on every row. Trip rows 20 of 20 (EN's first low sample 2–7 µs after the
  call, `owner` 20 of 20), end rows PASS (drop 3 µs, stop 6 µs), final PASS.
- Audit row: 20 of 20 PASS in each image, none UNDECIDED. The forced-high CTRL write read back
  as written, GPIO22 stayed high until EN fell, and EN's first low sample came 125–134 µs after
  the write (last high sample 120–124 µs), against the lab bound of 6,055 µs; the PWM pin went
  low in the same sample. Each capture covered 1 ms after the fall with no gap above 10 µs, and
  the monitor recorded PinAudit, GPIO12, CTRL. The values cluster, so these rows sampled one
  position of the write within the monitor's 1 ms tick, not the worst case.
- The `end-stop` record below was the same in this run.
- In that run's `end-stop` image the monitor's record after the owner's `status::stop` was
  `PinAudit`, GPIO13, CTRL, not the core's end: proc1's status word showed Stopped with 0x5b.
  The owner's end FORCEs the pins while the gate is still Armed, and that monitor's next tick
  found the safe words where it expected the RUN words. The monitor now accepts a pin's safe
  CTRL word while a core it sampled is not Running, so the verifier requires `Conditions` with
  no pin and no code for this row; that run's record would now FAIL.

**HW · 2026-12-10**, `trips` and `end-stop` with the monitor's changed pin audit, one cold boot
each, the images at eb65b1ce:

- Both images PASS on every row. The stop row's record reads `Conditions` with no pin and no
  code (proc1 Stopped with 0x5b, gate Blocked, EN's first low sample 4 µs after the call).
- The audit rows still record PinAudit, GPIO12, CTRL: 20 of 20 in each image, EN's first low
  sample 123–134 µs after the write. Trip rows record Latch, the drop row Latch with DROPPED.

**HW · 2026-12-10**, `wrap` built with the release profile, one cold boot, the image at 622cde2d:

- PASS, with the same numbers as the "z" build above. P1 steady 2504 / 7502 / 10001; 1,000 of
  1,000 updates PASS over all 50 offset bins in both directions, no failure label, the new
  width in the next period for the 920 resolvable writes, 80 not resolvable. P2: 24 of 24
  windows PASS, `mixed` 0, poll gaps 3–4 µs, no stall while a transfer ran. End: both pins GPIO
  inputs, both loopbacks low.
- A one-tick race remains (docs/safety.md): if the monitor read proc1's state as Running just
  before the owner's end and FORCE, that tick records `PinAudit` on a clean stop. The record
  cannot tell this from a foreign write, so the verifier judges it FAIL, not UNDECIDED; it
  should be rare, and a repeat of the row tells it from a real fault.
