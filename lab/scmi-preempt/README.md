# SCMI preemption on proc0 (`scmi-preempt`)

A diagnostic. It reports how long proc0's SCMI server (IRQ57, priority 6, resident in shared SRAM)
holds off lower-priority code for one SCMI message from Linux, per message, clock and direction.
It has no bounds, only sanity checks. HW, 2026-12: the first layout ran on a CM5 (held off
5.4–9.8 µs at p50 depending on the message). The current layout (2) is STATIC: not yet run.

## What is measured

- A sampler in ISRAM reads proc0's SysTick (free-running on clk_sys, 200 MHz, 24 bits, no
  exception) in a tight loop. A pass of 256 cycles or more is an interval; every shorter pass goes
  into a histogram. No time is left out: the record push after an interval and the command poll
  every 4,096 passes fall inside the next pass, which carries their class (`after-record`,
  `after-poll`) so that it is compared with quiet passes of the same class.
- Per interval the record holds: the interval, the number of IRQ57 entries in it (the product's
  request count, published on every entry), the number of IRQ53 entries (a lab counter in front of
  the product's handler), the SCMI header and response status read only when stable (the same
  header before and after, the channel free both times), and in `wrapped` mode the wrapper's data.
- Modes, one per batch, with proc1 in WFE:
  - `thread`: the sampler is proc0's thread; vector 57 is the product's handler.
  - `handler`: the sampler runs inside TIMER_0 at priority 7, which the thread pends from software
    (the alarm is never armed); vector 57 is the product's handler.
  - `wrapped`: as `thread`, but vector 57 is replaced at run time by a lab wrapper in ISRAM that
    reads the request header and first two payload words and then stamps SysTick around the
    product's handler, reached through the linker's long-call thunk. The raw span is reported, and
    the span less the cost of stamping around an empty function in shared SRAM reached through the
    same kind of thunk (calibrated at start; `static_check.py` checks both thunks are the same
    instructions).
- The sampler acknowledges RUN only after its first stamp; the collector starts the stimulus after
  that and stops the sampler only after every action has returned.
- The first batch runs from `SCMI_PREEMPT_READY` until the collector stops it, so it covers Linux's
  clock discovery (`boot` rows; few messages per kind, attributed by the firmware's header only).

The product crates have no measurement code. The `thread` and `handler` modes add nothing to IRQ57;
the IRQ53 counter adds one increment to the PCIe doorbell handler.

## Stimuli (Linux, user space and DT overlays only)

| Stimulus | Linux action | Messages per action |
|---|---|---|
| `rate-get` | read `/sys/kernel/debug/clk/<clock>/clk_rate` (clk-scmi sets `CLK_GET_RATE_NOCACHE`, DOC) | RATE_GET of that clock |
| `config` | open and close Linux UART1 (`dtoverlay=uart1-pi5`, found by its MMIO address) | CONFIG_SET on, RATE_GET, CONFIG_SET off of clock `uart` (a fixed clock: the server records the vote) |
| `rate-set` | apply and remove a configfs overlay with `assigned-clock-rates` on i2s (clock 11, no consumer), cycling through 25, 12.5 and 6.25 MHz but never the current rate | RATE_SET, RATE_GET (rate recalculation), RATE_GET (the collector's check) of i2s |

Before `config` the collector requires that no other process has the tty open and that the uart
clock's prepare and enable counts are 0; before each overlay cycle, the same counts of i2s. After
each removal it checks the node left the live device tree. It saves the i2s rate before the first
cycle and restores and checks it at the end, which needs `rate-<initial hz>.dtbo` (copy a `.dts`
and change the rate if the initial rate is not one of the three). It prints the kernel log lines
of the overlay cycles that match `OF: ERROR: memory leak` or `probe of scmi-preempt-rate`, with
their counts.

A generator CONFIG_SET (a CTRL write) has no clean on-demand trigger with the stock drivers; the
`boot` batch shows the ones Linux sends while it starts, without their clock ID.

## Procedure

1. Build: `cargo rp1 build -p scmi-preempt --target thumbv7m-none-eabi --release`; compile each
   `rate-<hz>.dts` with `dtc -@ -I dts -O dtb -o rate-<hz>.dtbo rate-<hz>.dts`.
2. Boot a RealOS boot set (`realos/`, Linux UART1 kept) with this image. Copy `collect.py` and the
   `.dtbo` files to the guest.
3. On the guest, as root: `python3 collect.py <shared SRAM physical address> <dir> --dtbo <dir>`.
   It needs debugfs, tracefs (`scmi/scmi_xfer_begin`, `scmi_xfer_end`, `scmi_msg_dump`) and
   configfs overlays. All three stimuli run in one boot by default. To split them, give `--stimuli`
   and `--no-finish` to every run but the last, with the same `<dir>`; a run refuses a directory of
   another boot (firmware nonce) or a finished one.
   - `--per-kind N` (default 1,000) and `--rate-set-per-kind N` (default 300, one overlay cycle
     each): successful transfers to collect per mode and target (each clock, each CONFIG_SET
     direction). The same number is the reporting minimum in the analysis.
   - `--modes`, `--clock` (repeatable; default `sys` and `eth`), `--pace-us` (default 300),
     `--max-actions`, `--max-batches`.
4. Save UART0 from reset to `SCMI_PREEMPT_END`, then on the host: `analyse.py <dir> --uart <log>`.

## Report

- `SCMI_PREEMPT_BASELINE mode= class=` quiet-pass distribution per mode and class (min, p50, p99,
  max; 2-cycle bins). The resolution is the steady pass, a few cycles.
- `SCMI_PREEMPT_ROW mode= kind= clock= dir= n=`: held off = interval − its class's quiet p50, as
  min/p50/p99/max in ns, the raw interval in cycles, how it was attributed (`firmware+trace` or
  `trace` when the header was not stable) and where the clock came from (`trace-payload`, or `none`
  for `boot`). `wrapped` adds the raw span, the calibrated span and the time outside it.
- `SCMI_PREEMPT_REPORT result=OK|SANITY_FAIL|INCOMPLETE` (exit 0, 1, 3).

A sample is an interval with exactly one IRQ57 entry, paired in order with one of Linux's traced
transfers, with a successful response. Intervals with more entries are counted as `merged`, error
responses as `error_responses`; neither is a sample.

Sanity checks (any failure is SANITY_FAIL): layout and firmware nonce; the IRQ57 entries over all
intervals equal the batch's request count, and the count around the batch; no duplicate or
spurious IRQ57 entry and no IRQ53 entry in a batch; no record lost; the trace lost nothing (no
`LOST EVENTS` marker, entries in buffer = entries written, no per-CPU overrun) and every transfer
ended; Linux's transfers are exactly the stimulus's sequence per action and as many as the
requests; a stable header has the transfer's protocol, message and token, and its status agrees;
in `wrapped` one wrapper entry per request and the wrapper's header and arguments match the
request payload; quiet passes of every class stay below ¾ of the threshold; 1 ms = 200,000 ± 200
cycles; the i2s rate was restored; the UART0 log has one READY and (when finished) one END line
with the run's nonce and a BATCH line matching every saved batch.

INCOMPLETE: a requested target has fewer samples than requested, or the `boot` batch lost records,
merged entries or could not attribute a sample (its rows then say `validity=partial(...)`).
