# SCMI latency on proc0: hardware bounds (draft, not frozen)

STATIC / HW 未検証. Nothing here has run on hardware. Freeze the bounds, the image, the
collector and the analyser by SHA-256 before the first counted boot.

## What is measured

- The clock is proc0's SysTick on clk_sys (200 MHz, 24 bits), read in the wrapper that replaces
  the IRQ57 vector. A span starts after the wrapper's bookkeeping and ends when the product's
  handler returns. It excludes exception entry and return.
- The stamp cost is the same bracket around an empty function. The analyser prints its minimum
  and maximum and subtracts the minimum.
- A record holds the entry number, the message header and two arguments, whether a request was
  waiting, the nested priority 2 alarms and IRQ53 entries, the two stamps and the timer tick.
  Spans with a nested entry go to a separate table, after the alarm's own span is removed. The
  exception entry and return of the alarm remain in them.
- IRQ57 arms the priority 2 alarm 4 to 49 µs after its own entry, one step per entry, so the
  compare falls inside this IRQ57, outside any, or in the next one of a burst. The NVIC active
  bit of IRQ57, read in the alarm handler, decides which. The unsynchronised entry varies the
  phase below 1 µs.
- The alarm latency is its entry stamp minus the compare time. The compare time comes from a
  timer edge bracketed by SysTick at the start of each batch, and a second edge at the end
  checks the relation. The bracket's width is a common offset of the batch's latencies.
- The overlap difference is a latency with IRQ57 active minus the smallest latency without it
  in the same batch. The common offset cancels, and jitter counts against the bound.
- During a batch the proc0 thread runs `nop` from ISRAM and reads one shared SRAM word per 1,024
  passes. Proc1 waits in WFE, or runs 32-bit `nop`s from shared SRAM, or the same from ISRAM.
- The fixture adds about 2 µs to every IRQ57 entry (INFERRED), outside the spans. Linux response
  times of this image are not the product's.

## Procedure

1. Cold boot, real OS, default clock consumers. Batch 0 records Linux's clock discovery.
2. On Linux, as root, run `collect.py <shared SRAM physical address> <dir>`. It reads
   `clk_summary` during each batch and drains the rings between batches, when nothing is
   recorded. `--load-command` adds a load that uses RATE_SET or CONFIG_SET.
3. Save UART0 from reset to `SCMI_LAT_END`, then run `analyse.py <dir> <uart log>`.

## Acceptance

All rows need: 10,000 requests or more in each of the six conditions (body or alarm × peer),
no lost record, no missing entry number or batch, no missed alarm, a stamp cost of 60 cycles or
less, and the same shared counters read by proc0 and proc1.

| Item | Bound (clk_sys cycles) |
|---|---|
| Baseline (`--bounds baseline`) | No bound on the spans. Overlap difference ≤ 200 maximum, 1,000 overlaps or more for each peer |
| IRQ57 change, peer WFE (`--bounds irq57`) | RATE_GET and CONFIG_SET p99 ≤ 1,300 and max ≤ 1,600. All requests max ≤ 3,200 |
| IRQ57 change, peer busy in SRAM | p99 ≤ 1,900, max ≤ 2,400. All requests max ≤ 4,800 |
| IRQ57 change, every peer | IRQ57 occupies ≤ 20,000 cycles (100 µs) of any 1 ms |
| IRQ57 change, outside this fixture | IRQ57 stack not above the base, no ISRAM growth, instructions RATE_GET ≤ 140 and every request ≤ 350, 10,000 Linux responses without an error |

Peer busy in ISRAM has no span bound. Report it. The bounds cover the body batches without a
nested entry. RATE_SET rows count only if the load command produced them.

## Not covered

- Priorities 4 to 7 and the thread.
- The time from the mailbox write to the IRQ57 entry, and Linux's wakeup.
- The slowdown of the peer while IRQ57 runs.
