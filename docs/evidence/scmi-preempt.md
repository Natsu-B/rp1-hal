# SCMI preemption evidence

How long one SCMI message from Linux holds off lower-priority code on proc0. The fixture is
`lab/scmi-preempt` ([README](../../lab/scmi-preempt/README.md)). The SCMI server is described
in [SCMI serving time and occupancy](../interrupts.md#scmi-の処理時間と占有).

One line per claim with its evidence class: **HW** (measured on a CM5), **STATIC** (code,
build or host tests), **DOC** (specification or Linux source) and **HYP** (inferred, not
measured directly).

| Claim | Class | Date |
|---|---|---|
| One clock request from Linux held off proc0's thread for 5.350–9.765 µs at p50, depending on the message and clock (RATE_GET 5.350–6.380, CONFIG_SET 6.085, RATE_SET 9.765) | HW | 2026-12-08 |
| A priority-7 handler that was already running was held off by the same amounts as the thread, to within 5 ns | HW | 2026-12-08 |
| Within one message and clock, min to max spanned at most 35 ns, in rows of 261–1,023 samples per boot and mode | HW | 2026-12-08 |
| While Linux discovered its clocks at boot, single messages held off proc0 for 3.315–8.895 µs | HW | 2026-12-08 |
| The handler's own span, calibrated for the stamp cost, was 5.100–9.520 µs at p50; 0.685–0.705 µs of the wrapped interval lay outside it | HW | 2026-12-08 |
| A steady quiet pass takes 49.00 cycles (245 ns), derived from the batch lengths; the pass after a command poll takes 80–83 cycles, which the 4-cycle histogram bins cannot separate | HW | 2026-12-08 |
| The sampling cadence is one quiet pass of the sample's class. It is not an error bound on the held-off time | HW | 2026-12-08 |
| The p50s are unchanged when the samples with an after-poll baseline (8–12 per boot) are left out | HW | 2026-12-08 |
| Every IRQ57 entry in every measured window was accounted for and attributed to its command: no exclusion, both boots `result=OK` | HW | 2026-12-08 |
| The traced request payload of one wrapped-mode RATE_GET per boot showed a response value, not the request | HW; cause HYP | 2026-12-08 |
| Generator CONFIG_SET on demand, proc1 busy in shared SRAM, entry latency of a priority-7 handler made pending during IRQ57, other kernels and drivers, messages not triggered | not measured | — |

**HW · 2026-12-08, two cold boots, CM5 Lite, lab image `scmi-preempt` as of `b773716`, Linux
6.12.75+rpt-rpi-2712.** Both boots ended `result=OK`. Every exclusion category was 0 and every
planned target reached its count. Boot 1 holds two runs of the fixture: a short set, then the
full set. Where the boots differ, the tables give the range. The analyser was later tightened: any
rejected batch now blocks OK, the trace's command channel and end header are checked, and
direct modes need the firmware's own header. It now subtracts the steady pass derived from the
batch lengths (49.00 cycles) instead of its histogram bin's lower edge (48). Rerun on the saved
data, it gives the same verdicts, and every held-off value is 5 ns lower per steady pass a sample
spans. The tables below are from that rerun.

## What it means

In the default configuration (SCMI on proc0, IRQ57 at priority 6, the handler in shared SRAM,
proc1 idle), each Linux clock request delays proc0 thread code, and handlers at priority 7, by
about 5.4–9.8 µs, depending on the message. While Linux discovers its clocks at boot, a single
message delays them by 3.3–8.9 µs. These are measured values for the messages this fixture
triggered, one message at a time. They are not a bound for every possible message, and they do
not cover back-to-back requests.

## Method

**The sampler.** A loop in ISRAM reads proc0's SysTick, which runs free on clk_sys at 200 MHz.
The time between two reads is a pass. A steady quiet pass takes 49 cycles (see Baselines). A
pass that an interrupt lands in is longer by the interrupt's whole cost: exception entry, the
handler, and return.

**Boundaries.** Right before and right after each stamp, the sampler reads an entry word. This
is the product's published SCMI word, which IRQ57 rewrites on every entry, plus a lab count of
IRQ53 entries. If both reads agree, no counted entry ran across the stamp, and the stamp is a
certified boundary. An IRQ57 entry that finds a duplicate or no event rewrites the same word, so
it would go unseen; the analyser rejects every batch in which the server's duplicate or spurious
count moved (none on either boot). An interval between two certified boundaries has an exact
count of entries.

**Spans.** If an entry runs across a stamp, the two reads differ. That stamp is not a
boundary, and the interval runs on to the next certified stamp. Such an interval spans k
passes, and the record holds k. The result tables use k = 1 only. In these runs 15–22 % of the
stimulus samples had k = 2, and none had k ≥ 3. Their medians were 10–15 ns below the k = 1
medians.

**Baselines.** An interval is recorded only if the entry word moved across it. Every other
pass, whatever its length, counts in a histogram of its class:

- steady passes;
- the pass after a record push;
- the pass after the command poll that runs every 4,096 passes.

Held off = raw interval − the quiet length of each pass it spans. The histograms count passes
in 4-cycle bins and give only a bin's lower edge. On both boots every steady pass fell in the
bin 48–51 and every pass after a poll in the bin 80–83 (spread 0).

- **Steady passes: 49 cycles.** The analyser derives their mean from each mode's batches: the
  batch length (LENGTH_US at the measured cycles per ms), less the recorded intervals and the
  other classes' passes, over the number of steady passes. All eight estimates (four modes, two
  boots) were 48.995–49.004 cycles, inside the bin, and it subtracts that mean. Taking the bin's
  lower edge instead made every value 5 ns too high per steady pass.
- **The pass after a poll: 80–83 cycles.** This method cannot separate it, so the analyser
  subtracts 80. The few samples that span such a pass may be up to 15 ns too high.
- The pass after a record push varied from 320 to 355 cycles (bins 320–352), but no k = 1
  sample started with one. No quiet pass reached the 1,024-cycle limit.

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
| RATE_GET | eth | 973–1,015 | 5.350 (5.335–5.360) | 5.350 (5.335–5.360) | 5.790 (5.775–5.805) | 5.100–5.105 (5.095–5.110) | 0.685 (0.680–0.695) |
| RATE_GET | i2s | 499–540 | 5.350 (5.335–5.360) | 5.350 (5.335–5.360) | 5.790 (5.775–5.800) | 5.100–5.105 (5.095–5.110) | 0.685 (0.680–0.690) |
| RATE_GET | uart | 842–908 | 5.620 (5.605–5.635) | 5.620 (5.605–5.630) | 6.060 (6.045–6.080) | 5.375 (5.365–5.380) | 0.685 (0.680–0.700) |
| RATE_GET | sys | 962–1,023 | 6.380 (6.365–6.390) | 6.380 (6.365–6.395) | 6.820 (6.805–6.835) | 6.130 (6.125–6.140) | 0.685 (0.680–0.700) |
| CONFIG_SET on | uart | 862–900 | 6.085 (6.070–6.095) | 6.085 (6.070–6.095) | 6.545 (6.530–6.555) | 5.835–5.840 (5.830–5.845) | 0.705 (0.700–0.710) |
| CONFIG_SET off | uart | 856–905 | 6.085 (6.070–6.100) | 6.085 (6.070–6.095) | 6.545 (6.530–6.555) | 5.835 (5.830–5.845) | 0.705 (0.700–0.710) |
| RATE_SET | i2s | 261–281 | 9.765 (9.750–9.785) | 9.765 (9.750–9.775) | 10.225 (10.210–10.235) | 9.515–9.520 (9.510–9.525) | 0.705 (0.700–0.710) |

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
| BASE_VERSION, BASE_ATTRIBUTES | 1 / 1 each | 3.350–3.355 | 3.350–3.355 |
| BASE_DISCOVER_VENDOR | 1 / 1 | 4.000 | 4.000 |
| BASE_DISCOVER_SUB_VENDOR | 1 / 0 | 4.100 | 4.100 |
| BASE_DISCOVER_IMPL_VERSION | 1 / 1 | 3.315 | 3.315 |
| BASE_DISCOVER_LIST_PROTOCOLS | 1 / 1 | 3.435–3.440 | 3.435–3.440 |
| BASE_DISCOVER_AGENT | 1 / 2 | 5.810–5.815 | 5.810–6.245 |
| VERSION (clock protocol) | 1 / 1 | 3.380–3.385 | 3.380–3.385 |
| ATTRIBUTES (clock protocol) | 1 / 1 | 3.350–3.355 | 3.350–3.355 |
| MESSAGE_ATTRIBUTES (clock protocol), status 0xffffffff | 1 / 2 | 3.315–3.320 | 3.315–3.320 |
| CLOCK_ATTRIBUTES | 11 / 11 | 7.855–7.860 | 7.185–8.895 |
| RATE_DESCRIBE | 11 / 7 | 7.130 | 5.475–7.805 |
| RATE_GET | 15 / 15 | 5.350 | 5.180–6.470 |
| CONFIG_SET | 3 / 9 | 6.515–6.520 | 6.320–6.850 |

- Boot rows pool different clocks and requests, so they spread wider than the stimulus rows.
- The boot batch carries no clock ID: only the firmware's header attributes it.
- The remaining entries of each boot had k = 2 and are not in the table. On boot 2 this
  includes the only BASE_DISCOVER_SUB_VENDOR, at 4.090 µs.
- Requests before the fixture's first stamp were counted, not measured. There were none on
  either boot.

## Resolution and error sources

- **Sampling cadence.** At k = 1, a sample's cadence is one quiet pass of its class: 49 cycles
  (245 ns) for a steady pass, 80–83 cycles (400–415 ns) for the pass after a command poll. A
  k = 2 sample spans two passes. Within a row, min to max is at most 35 ns.
- **After-poll samples.** Almost every k = 1 sample has a steady baseline. With an after-poll
  baseline there were:
  - boot 1: 6 thread, 0 handler and 6 wrapped samples;
  - boot 2: 2 thread, 4 handler and 2 wrapped samples.

  Leaving them out changes no p50 in the result table. The thread RATE_SET maximum of 9.785 µs
  on boot 1 is one of them. Their baseline, 80 cycles, may be up to 3 cycles (15 ns) short.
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
- **The baseline's resolution.** The histogram bins are 4 cycles wide. For steady passes the
  derived mean replaces the bin's edge; its eight estimates agree within 0.01 cycle. The window
  length it uses is taken as exact; the spread of the estimates bounds that error. For the pass
  after a poll the bin's lower edge stays, with up to 3 cycles (15 ns) of systematic error.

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
    occurred in these two boots. One did in a later boot (HW, 2026-12-23); the analyser now
    leaves such a command out of the rows and counts it as `trace_artifacts`.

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
