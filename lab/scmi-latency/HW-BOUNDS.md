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
  waiting, the nested priority 2 alarms and IRQ53 entries, and the timer ticks outside the two
  cycle stamps. The fixture records the low entry tick and the elapsed 64-bit timer ticks,
  saturated to the width of one record word. It reads the header and arguments only as far as
  the request's LENGTH covers them, and records zeros for the rest.
- Each batch records the 64-bit timer ticks between its two edges, saturated to one word, so
  the low ticks of its records have one place in it.
  Spans with a nested entry go to a separate table, after the alarm's own span is removed. The
  exception entry and return of the alarm remain in them.
- IRQ57 arms the priority 2 alarm 2 to 49 µs after its own entry, one step per entry, so the
  compare falls inside this IRQ57, outside any, or in the next one of a burst. The NVIC active
  bit of IRQ57, read in the alarm handler, decides which. The unsynchronised entry varies the
  phase below 1 µs.
- The alarm latency is its entry stamp minus the compare time. The compare time comes from a
  timer edge bracketed by SysTick at the start of each batch, and a second edge at the end
  checks the relation. The bracket's width is a common offset of the batch's latencies. The
  alarm records the timer tick after its exit stamp, and the compare time and that tick bound
  both stamps.
- The overlap difference is a latency with IRQ57 active minus the smallest latency without it
  in the same batch. The common offset cancels, and jitter counts against the bound.
- During a batch the proc0 thread runs `nop` from ISRAM and reads one shared SRAM word per 1,024
  passes. Proc1 waits in WFE, or runs 32-bit `nop`s from shared SRAM, or the same from ISRAM.
- The fixture adds about 2 µs to every IRQ57 entry (INFERRED), outside the spans. Linux response
  times of this image are not the product's.

## Procedure

1. Cold boot, real OS, default clock consumers. Batch 0 records Linux's clock discovery. Proc1
   waits in WFE during it, or runs from shared SRAM in the image with the feature `boot-sram`.
2. On Linux, as root, run `collect.py <shared SRAM physical address> <dir> --load-command <cmd>`.
   It reads `clk_summary` during each batch and drains the rings between batches, when nothing
   is recorded. The load command makes Linux send RATE_SET and CONFIG_SET, in the condition of
   batch 0. It must not change a clock or a link that the root file system, the console or another
   measured row depends on. `--replies-command` runs a Linux transfer trace without a batch.
3. Save UART0 from reset to `SCMI_LAT_END`, then run `analyse.py <dir> <uart log>`.

## Acceptance

The result is PASS only if every item has its data. Missing coverage is UNPROVEN, ambiguous
SysTick timing is UNDECIDED, and a violated rule is FAIL. Two cold boots of each image count.

The IRQ57 cycle stamps must each have a unique occurrence between the recorded entry and exit
timer ticks. Legacy batches use the next IRQ57 or the stop edge as the exit bound. An alarm's
stamps must each have a unique occurrence between its compare time and the tick after its exit.
Otherwise the alarm, and the IRQ57 entry it is nested in, are UNDECIDED. A batch of 2^31 µs
(35.8 min) or more is UNDECIDED as a whole: its low ticks have no unique place. Batches of
layouts 1 and 2 record neither the batch length nor the alarm's exit tick, so a run with them is
at best UNDECIDED. The analyser excludes ambiguous spans from timing statistics. Occupancy of the
known spans gives a lower bound for the affected condition and can still establish FAIL.

Every run needs:

- 10,000 requests or more in each of the six conditions (body or alarm × peer).
- No lost record, no missing entry number or batch, no missed alarm. A stamp cost of 60 cycles or
  less.
- UART inventory shows IRQ26, IRQ53 and IRQ57 enabled at priorities 2, 0 and 6, respectively.
- The same final counters read by proc0, proc1 and Linux. The product's request count and the
  wrapper's differ by no more than the entries that began without a request.
- In the condition of batch 0: 12 CLOCK_ATTRIBUTES, 12 RATE_DESCRIBE, 5 BASE, 4 CONFIG_SET and
  8 RATE_SET requests or more to Linux generators, and a load command.
- Priority 2 alarm, for each peer: the overlap difference is 200 cycles or less, from 1,000
  overlaps or more. Every 100-cycle bin from the start of the span to the median span holds an
  overlap. Every batch with an overlap also holds an alarm outside IRQ57.

RATE_SET to a generator with two parents (dma, eth) is a row of its own. Both clocks are in use, eth
by the link of the root file system, so a load must not set them. Without such a request the row is
UNPROVEN. `analyse.py` names it in the result line, and a PASS of the other rows says nothing about
it. Its maximum counts in the row of all requests only if it was measured.

`--bounds baseline` adds no bound on the spans. `--bounds irq57` adds the following, for body
batches and requests without a nested entry.

RATE_GET and CONFIG_SET, p99 and maximum in clk_sys cycles, by the APB reads of the request. Each
row is judged alone and needs 1,000 timed requests or more. A p99 is FAIL only if it exceeds its
bound with every untimed request of the row inside the bound, and UNDECIDED if the untimed
requests decide it. A timed maximum over its bound is FAIL. A CONFIG_SET of pwm0 or pwm1 has 6 reads. Its
bound is the 5-read row plus one step, and it needs no minimum number. An empty 6-read row
is reported with zero samples.

| Peer | 4 reads | 5 reads | 10 reads |
|---|---|---|---|
| WFE | p99 1,300 , max 1,600 | p99 1,359 , max 1,659 | p99 1,654 , max 1,954 |
| SRAM | p99 1,900 , max 2,400 | p99 1,976 , max 2,476 | p99 2,356 , max 2,856 |

All other requests of the same batches: 3,200 cycles at most with the peer in WFE, 4,800 with the
peer busy in SRAM. This row is judged for the condition of batch 0 only, so each SCMI version needs
both images. IRQ57 occupies 20,000 cycles (100 µs) or less of any 1 ms, for every peer. A peer busy
in ISRAM has no span bound. It is reported.

Outside this fixture: the IRQ57 stack is not above the base, ISRAM does not grow, Linux gets 10,000
replies without an error, and the instructions are RATE_GET ≤ 140 + 5 × (reads − 4) and every
request ≤ 350.

### Why the rows depend on the reads

A read is one APB access of the handler as counted on the executed path. Two are PROC_EVENTS.
The rest are the clock's own registers: 2 for slow_sys and a Linux generator, 3 for uart and a
generator with a fractional divider (pwm0, pwm1), 8 for uart_apb and sys. CONFIG_SET reads the CTRL
of a Linux generator once more.

The eight registers of uart_apb and sys are the drift check. Each one holds a separate condition,
and leaving one out would admit a state that the server refuses now. The former target (RATE_GET
≤ 140 instructions, p99 ≤ 1,300 and max ≤ 1,600 cycles for every clock) was set from the count of a
Linux clock before the implementation existed. It cannot hold for these two clocks with the check
in place.

The step for one further read, from the cost model fitted to the former handler (6.8 cycles for an
instruction, 25 for an APB read, INFERRED): 5 instructions (load, compare, branch, and the share
of the address setup) and one read are 5 × 6.8 + 25 = 59 cycles. With the peer busy in SRAM the
model scales the instructions by 1.5 and not the APB read: 5 × 6.8 × 1.5 + 25 = 76. Both are
rounded down. The 4-read row keeps the former numbers, so no clock of that kind gets a softer
bound. The row replaces the pooled p99, which the 10-read clocks (a sixth of the requests of
`clk_summary`) could hide in.

This split was derived before any data. The bounds never move after it. A FAIL is recorded as it
is, and the irq57 change then does not merge on these grounds without a new plan. An expected miss
is an honest outcome: at the instruction bounds (140 and 170) the same
model with its fixed term (1.6 µs) gives 1,372 cycles for 4 reads and 1,726 for 10 reads, above the
p99 bounds. Without that term it gives 1,052 and 1,406.

The former targets stay on record. The instruction target of 140 is missed by the change for uart,
uart_apb and sys (`instructions-current.txt`, which the change adds). `analyse.py` prints the former
cycle targets, pooled over all clocks, as met or MISSED without judging them. Instructions
are those of `count.py`, which include 4 that pend the next entry.
`instructions-former.txt` has the server before the change.

## Not covered

- Priorities 4 to 7 and the thread.
- The time from the mailbox write to the IRQ57 entry, and Linux's wakeup.
- The slowdown of the peer while IRQ57 runs.
- RATE_SET with two parents, unless the result line says otherwise.
