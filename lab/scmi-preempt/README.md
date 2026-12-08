# SCMI preemption on proc0 (`scmi-preempt`)

A diagnostic. It reports how long proc0's SCMI server (IRQ57, priority 6, resident in shared SRAM)
holds off lower-priority code for one SCMI message from Linux, per message kind. It has no bounds,
only sanity checks. STATIC: no hardware run is recorded.

## What is measured

- A sampler in ISRAM reads proc0's SysTick (free-running on clk_sys, 200 MHz, 24 bits, no
  exception) in a tight loop. A pass longer than 64 cycles is a gap. After a gap, outside the timed
  interval, it reads the SCMI header and status the server has just answered from the channel's
  shared memory and pushes one record. A read of the command word every 4,096 passes restarts the
  interval, as does each record.
- Modes, one per batch, with proc1 in WFE:
  - `thread`: the sampler is proc0's thread; vector 57 is the product's handler.
  - `handler`: the sampler runs inside TIMER_0 at priority 7, which the thread pends from software
    (the alarm is never armed); vector 57 is the product's handler.
  - `wrapped`: as `thread`, but vector 57 is replaced at run time by a lab wrapper that reads the
    request header and first argument and then stamps SysTick around the product's handler. It gives
    the handler's own time per message (body) and the time outside it (exception entry and return,
    the wrapper's reads and stores).
- The first batch runs from `SCMI_PREEMPT_READY` until the collector stops it, so it covers Linux's
  clock discovery (`boot` rows; few messages per kind).
- Held off = gap − the batch's shortest pass. The resolution is one pass (`pass_min`, a few
  cycles; `pass_max` is the longest pass below the threshold). Each batch also counts SysTick cycles
  in 1 ms of the 1 MHz timer.

The product crates have no measurement code. The `thread` and `handler` modes add nothing to IRQ57.

## Stimuli (Linux, user space and DT overlays only)

| Stimulus | Linux action | Messages |
|---|---|---|
| `rate-get` | read `/sys/kernel/debug/clk/<clock>/clk_rate` (clk-scmi sets `CLK_GET_RATE_NOCACHE`, DOC) | RATE_GET of that clock |
| `config` | open and close Linux UART1 (`dtoverlay=uart1-pi5`, found by its MMIO address) | CONFIG_SET on and off of clock `uart` (a fixed clock: the server records the vote), RATE_GET |
| `rate-set` | apply and remove a configfs overlay with `assigned-clock-rates` on i2s (clock 11, no consumer), alternating 25, 12.5 and 6.25 MHz | RATE_SET of i2s, RATE_GET |

A generator CONFIG_SET (a CTRL write) has no clean on-demand trigger with the stock drivers; the
`boot` batch shows the ones Linux sends while it starts.

## Procedure

1. Build: `cargo rp1 build -p scmi-preempt --target thumbv7m-none-eabi --release`; compile each
   `rate-<hz>.dts` with `dtc -@ -I dts -O dtb -o rate-<hz>.dtbo rate-<hz>.dts`.
2. Boot a RealOS boot set (`realos/`, Linux UART1 kept) with this image. Copy `collect.py` and the
   three `.dtbo` files to the guest.
3. On the guest, as root: `python3 collect.py <shared SRAM physical address> <new dir> --dtbo <dir>`.
   It needs debugfs, tracefs (`scmi/scmi_xfer_begin`) and configfs overlays. Options: `--modes`,
   `--stimuli`, `--clock` (repeatable; default `sys` and `eth`), `--per-kind` (default 1,200),
   `--pace-us` (default 300).
4. Save UART0 from reset to `SCMI_PREEMPT_END`, then on the host: `analyse.py <dir> --uart <log>`.

## Report

`SCMI_PREEMPT_ROW mode= kind= clock= n=` with held-off min/p50/p99/max in ns, and for `wrapped` the
body and outside-body times. `SCMI_PREEMPT_REPORT result=OK|SANITY_FAIL|INCOMPLETE` (exit 0, 1, 3).
Sanity checks: records = gaps = IRQ57 entries (product `requests + spurious57`); in measured
batches no record lost, Linux's traced transfers = requests, the trace lost nothing, every header
is the clock protocol with a new token; in `wrapped` one wrapper entry per gap, wrapper entries =
IRQ57 entries, and the clock argument of RATE_GET and CONFIG_SET matches the stimulus; 1 ms =
200,000 ± 200 cycles. INCOMPLETE: a requested mode and stimulus has fewer than 1,000 records of its
message kind.
