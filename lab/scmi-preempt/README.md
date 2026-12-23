# SCMI preemption on proc0 (`scmi-preempt`)

A diagnostic. It reports how long proc0's SCMI server (IRQ57, priority 6, resident in shared SRAM)
holds off lower-priority code for one SCMI message from Linux, per message, clock and direction.
It has no bounds, only sanity checks. HW, 2026-12-08: the current layout (3) ran on two cold
boots of a CM5 Lite, both `result=OK` with no exclusion; one message held off the thread for
5.350–9.765 µs at p50 depending on the message. The results, method and what was not measured
are in [SCMI preemption evidence](../../docs/evidence/scmi-preempt.md).

## What is measured

- A sampler in ISRAM reads proc0's SysTick (free-running on clk_sys, 200 MHz, 24 bits, no
  exception) in a tight loop. The interval between two reads is a pass.
- Each stamp is a boundary: right before and right after it the sampler reads an entry word, the
  product's published SCMI word (request count in the high half; IRQ57 rewrites it on every
  entry) plus a lab count of IRQ53 entries. When both reads agree the boundary is certified: no
  counted entry ran across the stamp, and the counts at the stamp are exact. An IRQ57 entry that
  finds a duplicate or no event rewrites the same word unseen, so `analyse.py` rejects every
  batch whose duplicate or spurious count (`ScmiStats`) moved.
- A stamp whose two reads differ is no boundary: an interrupt ran across it. The interval does
  not end there but runs on to the next certified stamp, so it spans k ≥ 2 passes, and the record
  says k and how many command polls lie inside. Its entry count is exact and its duration is
  measured between the same two certified stamps. The reads of the published word sit right
  next to the stamp, which narrows that window without anything depending on it. (HW
  2026-12-08: 15–22 % of the stimulus samples had k = 2, none more; 27–29 % of the entries fell
  in the window with the previous read order.)
- An interval is recorded if and only if the entry word moved between its two boundaries. Every
  other pass, whatever its length, is a quiet pass and counts in the histogram of its class
  (4-cycle bins up to 1,024 cycles, then an overflow count and the longest). So recording never
  depends on a duration: a pass that holds a record push is an ordinary quiet pass of the
  `after-record` class, and the push cannot cause another record. The push follows the record's
  closing stamp, so it lies in the next interval, never in the one it records.
- Classes say what besides the loop lies between the two stamps: `steady`, `after-record` (a
  record push), `after-poll` (the command poll every 4,096 passes), both. Each class's quiet
  passes are its baseline.
- The first interval (holding the RUNNING acknowledgement) and the last (holding the poll that
  saw STOP) are edges with masked boundaries: always recorded, never timed. The measured window
  runs from the acknowledgement's end to the stamp before the stop poll; the collector starts the
  stimulus after RUNNING and sends STOP after the last action returned, so its commands lie inside.
- A record holds the interval, the entry words around both stamps and after the evidence reads,
  the SCMI header and status read when stable (same header twice, channel FREE before and after)
  and, in `wrapped` mode, the wrapper's span, header and first two payload words.
- Modes, one per batch, with proc1 in WFE:
  - `thread`: the sampler is proc0's thread; vector 57 is the product's handler.
  - `handler`: the sampler runs inside TIMER_0 at priority 7, which the thread pends from software
    (the alarm is never armed); vector 57 is the product's handler.
  - `wrapped`: as `thread`, but vector 57 is replaced at run time by a lab wrapper in ISRAM that
    reads the request header and first two payload words and then stamps SysTick around the
    product's handler, reached through the linker's long-call thunk. The stamp cost is calibrated
    at start around an empty function in shared SRAM reached through the same kind of thunk.
- The first batch runs from the first stamp after `SCMI_PREEMPT_READY` until the collector stops
  it, so it covers the rest of Linux's clock discovery (`boot` rows, attributed by the firmware's
  header only). Requests before that stamp are counted, not measured.

The product crates have no measurement code. The `thread` and `handler` modes add nothing to IRQ57;
the IRQ53 counter adds one increment to the PCIe doorbell handler.

Sampling cadence: one quiet pass of the sample's class for k = 1, k passes for a spanned
interval. The common path of a pass is 27 instructions (four entry-word loads, two of them from
shared SRAM, the SysTick load and a histogram increment; STATIC). HW 2026-12-08: steady 49
cycles (245 ns), after a poll 80–83 (400–415 ns), after a record push 320–355. The histograms
count passes in 4-cycle bins; the `SCMI_PREEMPT_BASELINE` lines report each class by its bins'
lower edges, and `baseline_n` on each row how many of its samples used each baseline. The cadence is not an error bound: the checks
certify that every entry is accounted for and attributed, while time that an interrupted pass
spends beyond its quiet length stays in the sample.

## Stimuli (Linux, user space and DT overlays only)

| Stimulus | Linux action | Messages per action |
|---|---|---|
| `rate-get` | read `/sys/kernel/debug/clk/<clock>/clk_rate` (clk-scmi sets `CLK_GET_RATE_NOCACHE`, DOC) | RATE_GET of that clock |
| `config` | open and close Linux UART1 (`dtoverlay=uart1-pi5`, found by its MMIO address) | CONFIG_SET on, RATE_GET, CONFIG_SET off of clock `uart` (a fixed clock: the server records the vote) |
| `rate-set` | apply and remove a configfs overlay with `assigned-clock-rates` on i2s (clock 11, no consumer), each cycle one of 25, 12.5 and 6.25 MHz other than the current rate | RATE_SET, RATE_GET (rate recalculation), RATE_GET (the collector's check) of i2s |

- `config`: before the stage, no other process may have the tty open and the uart clock's prepare
  and enable counts must be 0.
- `rate-set`: before each cycle the same counts of i2s must be 0; the probe of the overlay's
  node must register its regulator within 2 s (a timeout fails the cycle even when the rate already
  matches), and the first rate read after that must be the wanted one. The node's `driver` link is
  not enough: the driver core makes it before the probe sets the assigned rate (HW, 2026-12-23,
  1 boot: the link was seen before the RATE_SET reply in 227 of 300 cycles, the regulator in none;
  2 further boots: no old rate read in 961 cycles each, longest wait 2.4 ms).
  `SCMI_PREEMPT_BIND_WAIT` prints the number of cycles and the longest wait. After removal the node
  must leave the live device tree. The rate before the first cycle is restored and read back at
  the end; that needs `rate-<hz>.dtbo` for it. `rate-50000000.dts` is that file for the rate seen
  on hardware (HW 2026-12: 50 MHz); any other initial rate is refused before measuring. Kernel log
  lines matching `OF: ERROR: memory leak` or a failed probe of `scmi-preempt-rate` (`...: probe with
  driver <driver> failed`, or the older `probe of scmi-preempt-rate failed`) are printed and counted.

A generator CONFIG_SET (a CTRL write) has no clean on-demand trigger with the stock drivers; the
`boot` batch shows the ones Linux sends while it starts, without their clock ID.

## Procedure

1. Build: `cargo rp1 build -p scmi-preempt --target thumbv7m-none-eabi --release`; compile each
   `rate-<hz>.dts` with `dtc -@ -I dts -O dtb -o rate-<hz>.dtbo rate-<hz>.dts`.
2. Boot a RealOS boot set (`realos/`, Linux UART1 kept) with this image. Copy `collect.py` and the
   `.dtbo` files to the guest. Capture UART0 from reset.
3. On the guest, as root: `python3 collect.py <shared SRAM physical address> <dir> --dtbo <dir>`.
   It needs debugfs, tracefs (`scmi/scmi_xfer_begin`, `scmi_xfer_end`, `scmi_msg_dump`) and
   configfs overlays. All three stimuli run in one boot by default. To split them, give `--stimuli`
   and `--no-finish` to every run but the last, with the same `<dir>`; a run refuses a directory of
   another boot (firmware nonce), a finished one, or one that lacks a batch the fixture has run.
   - `--per-kind N` (default 1,000) and `--rate-set-per-kind N` (default 300, one overlay cycle
     each): successful commands to collect per mode and target (each clock, each CONFIG_SET
     direction). The same number is the reporting minimum.
   - `--modes`, `--clock` (repeatable; default `sys` and `eth`), `--pace-us` (default 300),
     `--max-actions` (per batch, not a total: each mode, stimulus and clock runs its own batches;
     the overlay cycles of `rate-set` in all are set by `--rate-set-per-kind` per mode, plus one
     restore), `--max-batches` (per stage).
4. On the host: `analyse.py <dir> --uart <UART0 log>`.

`<dir>/run.json` is the manifest: each run's planned stages and targets (written before
measuring), each stage's outcome, the restore outcome and whether the fixture finished.

## Report

- `SCMI_PREEMPT_BASELINE mode= class=`: the quiet-pass distribution (min, p50, p99, max, overflow,
  as bins' lower edges) and `used_cyc`, the quiet length subtracted for that class.
- `SCMI_PREEMPT_PASS_CHECK mode= class=steady`: the steady pass derived from the mode's batches:
  their measured length (LENGTH_US at MS_CYCLES per ms) less the recorded intervals and the other
  classes' passes (at their bins' lower edges; `derived_low_cyc` puts them at the upper edges),
  over the number of steady passes. When every steady pass is in one bin and the derived range
  lies inside it (`inside_bin=1`) the derived mean is subtracted (`used=derived`); otherwise, or
  when a batch has lost records, no LENGTH_US or an overflowing pass (`derived=none`), the bin's
  lower edge is (`used=bin_edge`). The other classes always use their bin's lower edge, up to
  `bin_cyc - 1` cycles short.
- `SCMI_PREEMPT_ROW mode= kind= clock= dir= status= spans= n=`: held off = raw interval − the
  sum of the quiet lengths (`used_cyc`) of the passes it spans (its first pass's class, then `steady`, and
  `after-poll` for a pass after a poll inside), as min/p50/p99/max in ns; the raw interval in
  cycles; `baseline_cyc` (the composition, e.g. `after-record:348+steady:49.003`,
  `steady:49.003x2`), `baseline_n` (samples per composition, e.g.
  `2@after-poll:80,906@steady:49.003`) and the summed
  spread; how it was attributed (`firmware+trace`; `wrapper+trace` for a `wrapped` sample whose header read was not stable; `firmware` for `boot`); where the clock
  came from (`wrapper`, `trace-payload`, or `none` for `boot`). Rows are split by `spans`: quote
  `spans=1`, whose cadence is one pass of its class; `spans>=2` rows (k passes) are there for
  completeness. `wrapped` adds `stamp_cyc`, the raw span, the calibrated span (raw − stamp) and the
  time outside it (held off − calibrated span), so every subtraction can be redone from the line.
- `SCMI_PREEMPT_BOOT`: requests before the boot window, in it and after it.
- `SCMI_PREEMPT_TRACE instance= channel= source=`: the RP1 SCMI instance and command channel
  Linux's commands must be on (from the manifest; runs that predate the recorded channel use
  the one channel their commands on the instance used, `source=inferred`).
- `SCMI_PREEMPT_REPORT result=OK|SANITY_FAIL|INCOMPLETE` (exit 0, 1, 3) with the count of IRQ57
  entries in every exclusion category and the number of rejected batches.

A sample is one record with both boundaries certified and exactly one IRQ57 entry, not an edge,
paired in send order (the order of Linux's CMND trace events on the RP1 SCMI instance and command
channel, which the collector identifies first) with one of Linux's commands whose begin, command
and end events belong together (the end's protocol, message and sequence as well as its transfer
id), with a successful response and baselines for the classes it spans. Outside `wrapped` mode the
firmware's own stable header must match the command's protocol, message and token; a match by
the trace alone is `unattributed`. Its clock
and direction are the wrapper's capture of the request in `wrapped` mode (captured before the
handler ran; a trace payload that disagrees is counted as `trace_payload_mismatch`, for
information — HW 2026-12: once in over 13,000 commands a RATE_GET's traced payload held the
response) and the trace's request payload otherwise, where a payload that is not the stimulus's
request leaves the sample `unattributed`.

One such payload is a known artifact of Linux's trace and does not fail the report: the traced
request of a RATE_GET is one word that holds the low word of its reply, the rate, instead of the
clock ID (HW, 2026-12-23, 2 boots of 19,410 commands each: once on one boot, in `thread` mode, none on
the other; the firmware's record of that message was normal, status 0). Cause (HYP): Linux
keeps a message's request and reply in one buffer and traces the request after sending it, so a
fast reply can replace it first. In the `thread` and `handler` modes `analyse.py` accepts exactly
this shape: a RATE_GET in its place in the stimulus, status 0 on both sides, the firmware's stable
header matching, and the value equal to the clock's rate (i2s: the last RATE_SET before it in the
batch; `uart`, `sys` and `eth`: their constant rates; no other clock). The command passes every
other check, is left out of the rows since nothing names its clock, and is counted as
`trace_artifacts` on the REPORT line. The count has no limit: the few occurrences seen give no rate
to derive one from, and a target that loses too many samples still ends INCOMPLETE. In `wrapped`
mode it stays a sample and counts as `trace_payload_mismatch`.

OK needs all of: no sanity failure; no rejected batch, even one without entries; every IRQ57 entry of every window a sample or a counted `trace_artifacts` (boot included;
at boot an error response is still a sample, shown with its status: HW 2026-12, two
MESSAGE_ATTRIBUTES per boot answer status 0xffffffff, counted as `boot_error_status`); every planned stage done with its targets at the requested count; the i2s rate
restored; the fixture finished; the UART log's READY, END and every BATCH line matching.
Otherwise INCOMPLETE, with the rows still printed. Exclusion categories: `merged` (two or more
entries in one interval), `ambiguous` (records joined by an uncertified boundary; the firmware
writes none since it spans such stamps, so it is expected to be 0), `edge`,
`unattributed` (no firmware evidence where it is needed, or a direct-mode payload that is not the
stimulus's request nor the known trace artifact), `error`, `no_baseline`,
`trace_unpaired` (trace events that do not pair, or a command on another channel of the RP1
instance; the whole batch), `rejected_batch` (IRQ53,
duplicate or spurious entries, or entries outside the window), `outside_window`, `irq53`. A quiet
pass at least as long as the mode's shortest sample is reported as an unexplained long pass.

Sanity checks (SANITY_FAIL): layout and nonce; edges first and last, holding the batch's first
and last entry word; consecutive records' boundaries agree; a record whose entry word did not
move (the firmware never records one); record groups hold the window's request count; no record
lost; no trace loss (`LOST EVENTS`, entries in buffer ≠ written, per-CPU overrun); Linux's
commands are the stimulus's message sequence and as many as the requests; a firmware header that
is evidence has the command's protocol, message and token and its status agrees; the wrapper's
header matches the command and its captured arguments are the stimulus's request; wrapper entries = requests; no negative held-off
time or calibrated span beyond it; 1 ms = 200,000 ± 200 cycles; batch sequences 0, 1, 2, … from
the boot batch; one READY with the nonce and priorities 6 and 7.

`static_check.py` (CI) checks placement; that the wrapper and the calibration each call their
shared-SRAM callee through exactly one `bl`, between two SysTick reads, to a `movw/movt/bx ip`
veneer that reaches the callee, the two veneers alike; and the stack of the sampling chain only
(the wrappers' platform share against the margin, `main0` → `batch` → sampler against proc0's
stack). Other paths of `batch`, such as logging, are not bounded by it.
