# SCMI preemption evidence

How long one SCMI message from Linux holds off lower-priority code on proc0. The fixture is
`lab/scmi-preempt` ([README](../../lab/scmi-preempt/README.md)). The SCMI server is described
in [SCMI serving time and occupancy](../interrupts.md#scmi-の処理時間と占有).

One line per claim with its evidence class: **HW** (measured on a CM5), **STATIC** (code,
build or host tests), **DOC** (specification or Linux source) and **HYP** (inferred, not
measured directly).

| Claim | Class | Date |
|---|---|---|
| One clock request from Linux held off proc0's thread for 5.355–9.770 µs at p50, depending on the message and clock (RATE_GET 5.355–6.385, CONFIG_SET 6.090, RATE_SET 9.770) | HW | 2026-12-08 |
| A priority-7 handler that was already running was held off by the same amounts as the thread, to within 5 ns | HW | 2026-12-08 |
| Within one message and clock, min to max spanned at most 30 ns, in rows of 261–1,023 samples per boot and mode | HW | 2026-12-08 |
| While Linux discovered its clocks at boot, single messages held off proc0 for 3.320–8.900 µs | HW | 2026-12-08 |
| The handler's own span, calibrated for the stamp cost, was 5.100–9.520 µs at p50; 0.690–0.710 µs of the wrapped interval lay outside it | HW | 2026-12-08 |
| The sampling cadence is one quiet pass of the sample's class: 48 cycles (240 ns) steady, 80 cycles (400 ns) after a command poll. It is not an error bound on the held-off time | HW | 2026-12-08 |
| The p50s are unchanged when the samples with an after-poll baseline (8–12 per boot) are left out | HW | 2026-12-08 |
| Every IRQ57 entry in every measured window was accounted for and attributed to its command: no exclusion, both boots `result=OK` | HW | 2026-12-08 |
| The traced request payload of one wrapped-mode RATE_GET per boot showed a response value, not the request | HW; cause HYP | 2026-12-08 |
| Generator CONFIG_SET on demand, proc1 busy in shared SRAM, entry latency of a priority-7 handler made pending during IRQ57, other kernels and drivers, messages not triggered | not measured | — |

**HW · 2026-12-08, two cold boots, CM5 Lite, lab image `scmi-preempt` as of `b773716`, Linux
6.12.75+rpt-rpi-2712.** Both boots ended `result=OK`. Every exclusion category was 0 and every
planned target reached its count. Boot 1 holds two runs of the fixture: a short set, then the
full set. Where the boots differ, the tables give the range. The analyser was later tightened: any
rejected batch now blocks OK, the trace's command channel and end header are checked, and
direct modes need the firmware's own header. Rerun on the saved data, it gives the same rows
and the same verdicts.

## What it means

In the default configuration (SCMI on proc0, IRQ57 at priority 6, the handler in shared SRAM,
proc1 idle), each Linux clock request delays proc0 thread code, and handlers at priority 7, by
about 5.4–9.8 µs, depending on the message. While Linux discovers its clocks at boot, a single
message delays them by 3.3–8.9 µs. These are measured values for the messages this fixture
triggered, one message at a time. They are not a bound for every possible message, and they do
not cover back-to-back requests.

## Method

**The sampler.** A loop in ISRAM reads proc0's SysTick, which runs free on clk_sys at 200 MHz.
The time between two reads is a pass. A quiet pass takes 48 cycles. A pass that an interrupt
lands in is longer by the interrupt's whole cost: exception entry, the handler, and return.

**Boundaries.** Right before and right after each stamp, the sampler reads an entry word. This
is the product's published SCMI word, which IRQ57 rewrites on every entry, plus a lab count of
IRQ53 entries. If both reads agree, no interrupt ran across the stamp, and the stamp is a
certified boundary. An interval between two certified boundaries has an exact count of entries.

**Spans.** If an entry runs across a stamp, the two reads differ. That stamp is not a
boundary, and the interval runs on to the next certified stamp. Such an interval spans k
passes, and the record holds k. The result tables use k = 1 only. In these runs 15–22 % of the
stimulus samples had k = 2, and none had k ≥ 3. Their medians were 5–10 ns below the k = 1
medians.

**Baselines.** An interval is recorded only if the entry word moved across it. Every other
pass, whatever its length, counts in a histogram of its class:

- steady passes;
- the pass after a record push;
- the pass after the command poll that runs every 4,096 passes.

Held off = raw interval − the median quiet pass of each pass it spans. At k = 1 that is the
steady 48 cycles, or 80 for a pass after a poll. Both classes were single-valued on both boots
(48 and 80 cycles, spread 0). The pass after a record push varied from 320 to 352 cycles, but
no k = 1 sample started with one. No quiet pass reached the 1,024-cycle limit.

**Modes.** Proc1 waits in WFE in all modes. Each batch runs in one mode:

- `thread`: the sampler is proc0's thread.
- `handler`: the sampler runs inside a priority-7 interrupt handler (TIMER_0, pended from
  software).
- `wrapped`: as `thread`, but a lab wrapper in ISRAM replaces vector 57. It captures the request
  header and first two payload words, then stamps SysTick around a call to the product's
  handler. The stamp cost was 33 cycles on both boots. The fixture calibrates it at start
  around an empty function reached the same way. The calibrated handler span is the raw span
  minus the stamp cost. The rest of the wrapped interval is reported as "outside".

**Messages.** Linux sends the messages from user space only, without kernel changes:

- RATE_GET: reads of `clk_rate` in debugfs for the sys, eth, uart and i2s clocks.
- CONFIG_SET on/off and a RATE_GET of uart: opening and closing Linux UART1.
- RATE_SET of i2s followed by two RATE_GETs: applying and removing a configfs overlay with
  `assigned-clock-rates`.

A collector on the guest records Linux's SCMI trace events. Intervals are paired with Linux's
commands in send order, and each pair must match:

- message and token, in the firmware's own copy of the request header when that copy is stable;
- the response status;
- in `wrapped` mode, the wrapper's captured header and arguments.

The first batch runs from the fixture's start until the collector takes over. It covers the
rest of Linux's clock discovery and is attributed by the firmware's header alone.

## Result

Held-off time at k = 1, in µs: p50, with min–max in brackets, over both boots. Thread and
handler are the product's numbers. The `wrapped` columns include the wrapper's own work (see
below). n is samples per boot and mode.

| Message | Clock | n | Thread | Priority-7 handler | Wrapped | Calibrated handler span | Outside span |
|---|---|---:|---|---|---|---|---|
| RATE_GET | eth | 973–1,015 | 5.355 (5.340–5.365) | 5.355 (5.340–5.365) | 5.795 (5.780–5.805) | 5.100–5.105 (5.095–5.110) | 0.690 (0.685–0.695) |
| RATE_GET | i2s | 499–540 | 5.355 (5.340–5.365) | 5.355 (5.340–5.365) | 5.795 (5.780–5.805) | 5.100–5.105 (5.095–5.110) | 0.690 (0.685–0.695) |
| RATE_GET | uart | 842–908 | 5.625 (5.610–5.635) | 5.625 (5.610–5.635) | 6.065 (6.050–6.080) | 5.375 (5.365–5.380) | 0.690 (0.685–0.700) |
| RATE_GET | sys | 962–1,023 | 6.385 (6.370–6.395) | 6.385 (6.370–6.395) | 6.825 (6.810–6.835) | 6.130 (6.125–6.140) | 0.690 (0.685–0.700) |
| CONFIG_SET on | uart | 862–900 | 6.090 (6.075–6.100) | 6.090 (6.075–6.100) | 6.550 (6.535–6.560) | 5.835–5.840 (5.830–5.845) | 0.710 (0.705–0.715) |
| CONFIG_SET off | uart | 856–905 | 6.090 (6.075–6.100) | 6.090 (6.075–6.100) | 6.550 (6.535–6.560) | 5.835 (5.830–5.845) | 0.710 (0.705–0.715) |
| RATE_SET | i2s | 261–281 | 9.770 (9.755–9.785) | 9.770 (9.755–9.780) | 10.230 (10.215–10.240) | 9.515–9.520 (9.510–9.525) | 0.710 (0.705–0.715) |

- uart is a fixed clock. The server records the CONFIG_SET as a vote and writes nothing to the
  clock (STATIC).
- The wrapped held-off time is 0.44–0.46 µs above the thread value in every row. That is what
  the wrapper adds, so the product's figure is the thread column.
- "Outside" is the wrapped held-off time minus the calibrated span. It holds exception entry
  and return, the wrapper's own reads and the long-call veneer (HYP for the split between
  them).

## Boot batch

The messages Linux sent while it discovered the clocks after the fixture started: 58 entries on
boot 1 and 62 on boot 2. All of them were samples. Held off at k = 1, in µs.

| Message | n (boot 1 / 2) | p50 | min–max |
|---|---|---|---|
| BASE_VERSION, BASE_ATTRIBUTES | 1 / 1 each | 3.355–3.360 | 3.355–3.360 |
| BASE_DISCOVER_VENDOR | 1 / 1 | 4.005 | 4.005 |
| BASE_DISCOVER_SUB_VENDOR | 1 / 0 | 4.105 | 4.105 |
| BASE_DISCOVER_IMPL_VERSION | 1 / 1 | 3.320 | 3.320 |
| BASE_DISCOVER_LIST_PROTOCOLS | 1 / 1 | 3.440–3.445 | 3.440–3.445 |
| BASE_DISCOVER_AGENT | 1 / 2 | 5.815–5.820 | 5.815–6.250 |
| VERSION (clock protocol) | 1 / 1 | 3.385–3.390 | 3.385–3.390 |
| ATTRIBUTES (clock protocol) | 1 / 1 | 3.355–3.360 | 3.355–3.360 |
| MESSAGE_ATTRIBUTES (clock protocol), status 0xffffffff | 1 / 2 | 3.320–3.325 | 3.320–3.325 |
| CLOCK_ATTRIBUTES | 11 / 11 | 7.860–7.865 | 7.190–8.900 |
| RATE_DESCRIBE | 11 / 7 | 7.135 | 5.480–7.810 |
| RATE_GET | 15 / 15 | 5.355 | 5.185–6.475 |
| CONFIG_SET | 3 / 9 | 6.520–6.525 | 6.325–6.855 |

- Boot rows pool different clocks and requests, so they spread wider than the stimulus rows.
- The boot batch carries no clock ID: only the firmware's header attributes it.
- The remaining entries of each boot had k = 2 and are not in the table. On boot 2 this
  includes the only BASE_DISCOVER_SUB_VENDOR, at 4.100 µs.
- Requests before the fixture's first stamp were counted, not measured. There were none on
  either boot.

## Resolution and error sources

- **Sampling cadence.** At k = 1, a sample's cadence is one quiet pass of its class: 48 cycles
  (240 ns) for a steady pass, 80 cycles (400 ns) for the pass after a command poll. A k = 2
  sample spans two passes. Within a row, min to max is at most 30 ns.
- **After-poll samples.** Almost every k = 1 sample has a steady baseline. With an after-poll
  baseline there were:
  - boot 1: 6 thread, 0 handler and 6 wrapped samples;
  - boot 2: 2 thread, 4 handler and 2 wrapped samples.

  Leaving them out changes no p50 in the result table. The thread RATE_SET maximum of 9.785 µs
  on boot 1 is one of them.
- **What `result=OK` certifies.** Every entry was accounted for and attributed to its command.
  It is not an error bound on the subtraction of the baseline. If an interrupt made the pass it
  lands in slower beyond its quiet length, for example by stalling a shared-SRAM read, that time
  stays in the sample. The narrow rows suggest it is small, but it is not measured separately
  (HYP).
- **The cycle rate.** Cycles convert to time at 200 MHz. The fixture checks that 1 ms of the
  1 µs timer is 200,000 ± 200 SysTick cycles.
- **What held off includes.** The whole cost of the IRQ57 entry as the interrupted code sees it:
  - exception entry and return;
  - the product's handler in shared SRAM;
  - whatever the interrupt does to the interrupted pass's own shared-SRAM reads.

  It is measured with proc1 in WFE, so there is no contention from the other core.
- **The stamp cost.** The calibration measured 33 cycles, the same at start on both boots.
  It is subtracted only from the wrapped span.
- **The baseline is a median.** The classes the k = 1 samples used were single-valued (spread 0).
  So taking the median adds no error here.

## Informational categories

Neither category excludes a sample.

- **`boot_error_status`, 2 per boot.** The clock-protocol MESSAGE_ATTRIBUTES requests at boot
  were answered with status 0xffffffff. That is NOT_SUPPORTED (−1) in SCMI (DOC). They are
  timed like any other request and shown with their status.
- **`trace_payload_mismatch`, 1 per boot, both in `wrapped` mode.** In each case Linux's traced
  request payload for a RATE_GET held a clock rate instead of a clock ID, that is, the
  response. The wrapper's capture of the same request, taken before the handler ran, had the
  right clock. The header, token and status agreed. The sample keeps the wrapper's identity.
  - The cause is inferred, not shown (HYP): the trace event reads the shared message buffer
    after the response has overwritten it.
  - In the other modes, a payload like this would leave the sample unattributed. None
    occurred.

## Side effect of the RATE_SET stimulus

The stimulus applies and removes a device-tree overlay for each RATE_SET. Over the runs, the
kernel logged the following:

| Boot | Overlay cycles | OF refcount ("memory leak") lines | Failed probes of the overlay's node |
|---|---|---|---|
| Boot 1 | 990 | 8 | 2 |
| Boot 2 | 960 | 6 | 3 |

These lines come from the test stimulus, which applies and removes overlays in the guest. They
are not a property of the product.
The i2s rate was restored to its initial 50 MHz after every run.

## Not measured

- **Generator CONFIG_SET on demand.** A CONFIG_SET that writes a clock generator's CTRL has no
  clean trigger with the stock drivers. The boot rows contain the ones Linux sends at start,
  without their clock ID.
- **Proc1 busy in shared SRAM.** Every mode ran with proc1 in WFE. Contention on shared SRAM
  slows the handler. The earlier `lab/scmi-latency` image measured about 1.7 × the cycles
  ([SCMI serving time](../interrupts.md#scmi-の処理時間と占有)).
- **Entry latency of a priority-7 handler that becomes pending during IRQ57.** The `handler`
  mode measures a priority-7 handler that is already running when IRQ57 preempts it.
- **Other kernels and driver sets.** Only Linux 6.12.75+rpt-rpi-2712 with the stock clk-scmi
  driver was measured.
- **Messages not triggered.** These include RATE_SET of other clocks, RATE_GET of the other
  clocks, and the base and discovery messages after boot. The table is not a bound for them.
- **Bursts.** The stimulus paces its actions (300 µs apart by default), and no interval held two
  entries. Requests that arrive back to back were not measured.
