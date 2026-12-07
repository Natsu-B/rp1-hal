# DMA evidence

The campaigns behind the claims of [the DMA driver reference](../dma.md). The table has one
line per claim with its evidence class: **HW** (measured on a CM5), **STATIC** (code, build or
host tests), **DOC** (datasheet or Linux source) and **HYP** (hypothesis). The sections below
it keep the records as they were written, including measurements of earlier driver versions.

| Claim | Class | Date | Record |
|---|---|---|---|
| CH_INTSIGNAL_ENA and CH_INTSTATUS_ENA keep their values while CHEN is set; arming before CHEN delivers IRQ40 for PIO TX and SRAM copies on both cores | HW | 2026-11-29 | [IRQ40 arming](#irq40-arming-before-chen) |
| Channel W1C deasserts the IRQ40 completion line | HW | 2026-11-29 | [IRQ40 arming](#irq40-arming-before-chen) |
| Counted D-IRQ passed on proc0 and proc1, idle and under Linux/SCMI/network load (version before `completed`) | HW | 2026-11-29 | [D-IRQ](#irq40-delivery-campaigns-d-irq) |
| IRQ40 delivery is at most 9 µs (transfer image) and 17 µs (recovery image) across 896 rows, none on the opposite core | HW | 2026-12-01 | [D-IRQ](#irq40-delivery-campaigns-d-irq) |
| The longest time from the first IRQ40 to a wait's return, over the single-channel rows only, was 49–51 µs (transfer image) and 51–53 µs (recovery image) at `opt-level = "z"`. These are fixture maxima: they include up to 20 µs in which the fixture's handler lets its observer read the status, and in `cancel-tx` rows the return of `try_cancel` itself, counted in SysTick cycles at an assumed 200 MHz. Pair rows were not measured; this is not a product retirement bound | HW | 2026-12-01 | [D-IRQ](#irq40-delivery-campaigns-d-irq) |
| The recovery image's RX0 request ACK takes 10.1–11.4 µs | HW | 2026-12-01 | [D-IRQ](#irq40-delivery-campaigns-d-irq) |
| Unused stack was at least 560 B on a proc1 owner and 2,176 B on a proc0 owner | HW | 2026-12-01 | [D-IRQ](#irq40-delivery-campaigns-d-irq) |
| 24 unproven results: three cancel rows per recovery run never had a wait ended by IRQ40 | HW | 2026-12-01 | [D-IRQ](#irq40-delivery-campaigns-d-irq) |
| Repeated stopped ACKs, `Quarantined`, payload or ACK faults, `cancel_until` of TX, Drop's 20 µs, undeferred SCMI and ISRAM placement are not shown by D-IRQ | HYP / not run | 2026-12-01 | [D-IRQ](#irq40-delivery-campaigns-d-irq) |
| Linked IRQ40 stack bound 72 B (parity images), 56 B (default images); owner/peer nesting bounds 708/324 B (proc0), 388/644 B (proc1) | STATIC | — | [Linked footprint](#linked-footprint-of-the-dma-mode-api) |
| Removing the IRQ reference from waits shrank the CI firmware images by 16–144 B | STATIC | — | [Linked footprint](#linked-footprint-of-the-dma-mode-api) |
| Gate D: 16,000 split-FIFO transfers exact in 11–3,353 µs, 400 RX aborts retired and reused, stalled TX probes kept quarantine (two campaigns) | HW | 2026-11-29 | [Gate D](#gate-d-hw-2026-11-29) |
| An unassisted one-word TX cancel returned `Recovering` with CHEN still set | HW | 2026-11-29 | [Gate D](#gate-d-hw-2026-11-29) |
| Graceful disable waits for the destination to accept prefetched words | DOC / HYP for RP1 | — | [Gate D](#gate-d-hw-2026-11-29) |
| With TX full, masking DREQ leaves CHEN set; reopening DREQ completes graceful disable within 24 µs; forced abort clears CHEN with CH_ABORTED | HW | 2026-11-29 | [Gate D](#gate-d-hw-2026-11-29) |
| `cancel_until` of a full PIO TX FIFO takes 60–90 µs (`6a2b6cd`), down from 135–143 µs; first `try_cancel` at most 17.2 µs | HW | 2026-12-01 | [Cancellation timing](#pio-tx-cancellation-timing) |
| In unloaded RX trials, every Drop of a request that never came returned the claims (`6a2b6cd`) | HW | 2026-12-01 | [Cancellation timing](#pio-tx-cancellation-timing) |
| How much ISRAM versus shared-SRAM placement adds to the stop path | HYP (not measured) | 2026-12-01 | [Cancellation timing](#pio-tx-cancellation-timing) |
| DMATX bit 30 follows the TX threshold with DREQ disabled and does not prove a retained request | HW | 2026-11-29 | [Shallow channel](#pio-tx-handshake-and-shallow-channel-cancels) |
| 800 joined-FIFO cancels on all four SMs retired within 31 µs and reused channel and SM | HW | 2026-11-29 | [Shallow channel](#pio-tx-handshake-and-shallow-channel-cancels) |
| One of 1,249 shallow cancels failed the drain-path check | HW, unexplained | 2026-11-29 | [Shallow channel](#pio-tx-handshake-and-shallow-channel-cancels) |
| Output disconnect: 64 full split-FIFO stops retired within 217 µs; decay at most 13 µs (pull-down), 4 µs (pull-up) | HW | 2026-11-29 | [Deep channel](#pio-tx-deep-channel-cancels-output-disconnect-and-restart) |
| 1,600 deep-channel full-FIFO cancels stopped and retired within 143 µs and reused exactly | HW | 2026-11-29 | [Deep channel](#pio-tx-deep-channel-cancels-output-disconnect-and-restart) |
| A cancelled TX SM refuses a stale PC; reclaim empties TX and keeps RX; restart at the entry PC echoes the first new word | HW | 2026-11-29 | [Deep channel](#pio-tx-deep-channel-cancels-output-disconnect-and-restart) |
| 100 disable-only SRAM cancels on all eight channels stopped on the first `try_cancel` (at most 6 µs) | HW | 2026-11-27 | [SRAM cancellation](#sram-cancellation-v02-candidate) |
| SRAM→SRAM and SRAM→Linux DDR copies are exact (ATU window and direct-mapped space) | HW | 2026-11-05 | [HW results](#hw-results-2026-11-05-lab-shm-firmware---no-default-features---features-dma-clk_sys-200-mhz) |
| SRAM→DDR reaches 210 MB/s with 64 KiB blocks; CPU posted writes 8.54 MB/s; DMA wins from about 10 words per block | HW | 2026-11-05 | [HW results](#hw-results-2026-11-05-lab-shm-firmware---no-default-features---features-dma-clk_sys-200-mhz) |
| The 8-channel abort layout (`CH_ABORT` at 0x01C) aborts a channel | HW | 2026-11-05 | [Previous driver](#previous-driver-cancellation-proof-and-burst-length-change) |
| Shorter bursts (`beats - 1`) slow SRAM→SRAM 1 KiB blocks to 16.9 / 18.3 µs | HW; cause HYP | 2026-11-05 | [Previous driver](#previous-driver-cancellation-proof-and-burst-length-change) |

## IRQ40 arming before CHEN

**HW · 2026-11-29, one cold boot per core.** The previous D-IRQ campaign
missed long PIO TX completions because the HAL armed the channel after setting
CHEN. Direct writes on both cores confirmed that CH_INTSIGNAL_ENA and
CH_INTSTATUS_ENA hold their previous values with CHEN set. The writes set
neither SLVIF_WRONCHEN_ERR (bit 19) nor another channel or common error in
the probe. CH_INTSIGNAL_ENA reads reserved bits as `0x07c08004`. Pre-enable
arming delivered IRQ40 for 257-word PIO TX and SRAM copies on both cores.
Channel W1C deasserted the completion line. A PIO TX deliberately left
uncleared on the first ISR entry re-pended once and stopped after W1C.

## IRQ40 delivery campaigns (D-IRQ)

**HW · 2026-11-29.** Counted D-IRQ passed on proc0 and proc1 in separate
images, with two cold boots per core and both idle and Linux/SCMI/network
load on each boot.

**STATIC.** That campaign ran before `completed` and before a start checked
for stale status. Its cancel, fault and two-channel rows used the waker only.
The current fixture has those rows for WFE as well, samples each channel before reclaim,
and adds a row in which the peer disables a waiting channel. It is built as a
transfer image and a recovery image. Each run reports how often an await after a cancel
really waited, the time from IRQ40 to the return of each wait, the time of a request
ACK, and the unused stack of both cores. The verifier requires a static bound of the
worst interrupt nesting on each stack and counts what it could not prove in its result.

**HW · 2026-12-01.** Counted D-IRQ passed on `6a2b6cd` with two cold boots of each of the
four images (transfer and recovery, proc0 and proc1). Each boot ran idle and under Linux CPU,
network and SCMI load, in opposite orders. Idle means only that the runner started no load.

| Image | Rows per run | Delivery | Retirement | ACK upper bound |
|---|---|---:|---:|---:|
| transfer | 96 rows of 1,000 trials | at most 9 µs | 49 to 51 µs | – |
| recovery | 2 pair rows of 1,000 trials, 14 rows of 100 | at most 17 µs | 51 to 53 µs | 10.1 to 11.4 µs |

All 896 rows had no bad delivery and none on the opposite core. Delivery is the 1 µs timer
bracket from the terminal status to the entry of the interrupt. Rows that hold IRQ40 back
(`sram`, `fault` and `fault-reuse`) measure it from the end of the hold, so they are not
comparable with earlier campaigns. On proc0 it holds with SCMI deferred. Retirement is the
longest time from the first IRQ40 to the return of a wait at `opt-level = "z"`, over the
single-channel rows only. The pair rows record no retirement time (the verifier requires 0
there), so two channels finishing together are not measured. In the `cancel-tx` rows a trial
can also end when `try_cancel` itself completes the stop, so those rows include the stop API's
return. It includes
up to 20 µs in which the fixture's handler lets its observer read the status, so it is no
product time. Both it and the ACK bound are SysTick cycles at an assumed 200 MHz. The ACK
bound covers one path: the recovery image's RX0 probe, a PIO RX transfer on channel 0, timed
from its retirement step to IRQ40's read of the stopped ACK, 100 trials per run. The verifier
fails a run at 20 µs, its own threshold, equal to Drop's ACK polling deadline. The other ACKs (cancel, stop, fault, TX and two-channel rows) are
only counted or fall inside a retirement time, so they are not held to 20 µs. The unused
stack was at least 560 bytes on a proc1 owner (380 required) and 2,176 bytes on a proc0
owner (1,020 required).

The campaign counted 24 unproven results. In each of its 8 recovery runs, three cancel rows
(`cancel` async, `cancel-tx` WFE and async) never had a wait that IRQ40 ended. It also does
not show:

- a stopped ACK that is repeated, ends with DONE and consumes its request once (HYP),
- `Quarantined`, a PIO payload or ACK fault, a failed signal readback, a TX `STATUS_H` stall,
  a late abort, or status that a clear cannot remove,
- `cancel_until` of a TX transfer, the deadline side of `cancel_until`, or an ACK stopped
  after a refused thread context,
- a Drop that reaches its 20 µs, or the margin of the eight rechecks,
- delivery under undeferred SCMI, or the effect of ISRAM placement,
- a firmware panic after its last status check, `dma-irq-default` or the examples.

## Linked footprint of the DMA mode API

**STATIC.** CI firmware builds compared with `cbfd475` show the changes below
in shared-SRAM image bytes. Removing the IRQ reference from wait calls and
futures shortened the generated thread code. On both transfer images the PIO
completion future's poll function shrank by 8 B. On both recovery images
`.text` shrank by 140 B, including 4 B each from the PIO completion future's
poll function and the fixture's `Trial::new`, `Trial::pio` and `Trial::sram`.
On both default images the future's poll function shrank by 6 B and the
fixture's `Rig::wait` by 4 B. Alignment rounds the image sizes below.

| CI firmware | Before (B) | After (B) |
|---|---:|---:|
| dma-irq-parity proc0 | 45,328 | 45,248 |
| dma-irq-parity proc1 | 45,400 | 45,320 |
| dma-irq-parity proc0-recovery | 49,120 | 48,976 |
| dma-irq-parity proc1-recovery | 49,128 | 49,000 |
| dma-irq-default proc0 | 34,088 | 34,072 |
| dma-irq-default proc1 | 34,240 | 34,224 |

The four parity images retain 231 IRQ40 instructions for transfer and 251
for recovery. All four have a linked IRQ40 stack bound of 72 B. Including
the other handlers and exception frames, the owner and peer bounds are
708/324 B for proc0 and 388/644 B for proc1. Both default images retain 134
IRQ40 instructions and a linked IRQ40 stack bound of 56 B.

## PIO FIFOs: Gate D and the TX stop probes

### Gate D (HW, 2026-11-29)

**STATIC.** For NOTE 3, run both idle and loaded phases on the `transfer`
binary of `pio-dma-parity`. Cold-boot the `quarantine` binary separately and
send one ping after `PIO_D_QUARANTINE_READY`. Pass both UART0 captures to
`verify.py TRANSFER_UART0 QUARANTINE_UART0`.

Two cold boots on `ff7d9c8` exercised all four split FIFOs in both directions,
idle and under Linux/SCMI/network load. The 16,000 exact transfers completed
in 11–3,353 µs, with zero progress in 32,000 blocked or masked windows and
zero content, guard or FDEBUG errors. All 400 RX aborts retired and reused
the channel within the test bounds, with stop proof by 28 µs. The two
stalled TX probes retained quarantine. The boot-1 load overlap was verified
by re-parsing its intact raw capture. [Gate D checks](../../lab/pio-dma-parity/verify.py)

**HW · 2026-11-29 · rebased `839bf7e`.** Two further cold boots passed the
same split-FIFO matrix idle and loaded. All 16,000 transfers were exact in
11–3,353 µs. All 400 RX aborts retired and reused the channel, with stop
proof by 27 µs. Both stalled TX probes retained quarantine. The frozen
verifiers accepted both raw captures and load overlaps during the run.
[Gate D checks](../../lab/pio-dma-parity/verify.py)

**HW · 2026-11-29.** The unassisted one-word TX cancel on `c055d99` returned
`Recovering`. CHEN stayed set with no terminal status. The echo TX FIFO was
empty, its RX FIFO was full (`rxf=8`), and DMATX read `0x40000000` after DREQ
was masked. In the presuspend probe on `cb9ebd2`, the one-word block reported
DONE without CH_SUSPENDED, so the intended suspend stimulus was unproven.

**DOC / HYP for RP1.** The DesignWare databook describes graceful disable as
waiting for the destination to accept prefetched words. The earlier echo
used `push noblock` and FDEBUG was clear.
[DesignWare databook §2.15.4](https://picture.iczhiku.com/resource/eetop/wyKEEOUFJDggQnvB.pdf#page=91)

**HW · 2026-11-29 · TX register probe.** With the SM halted, the TX FIFO full
and RX empty, the source address advanced before any destination credit.
Masking DREQ left CHEN set after 1 ms, even after injected pulls emptied TX.
Reopening DREQ let graceful disable complete within a 24 µs observation.
Suspension also stayed pending with TX full and reached CH_SUSPENDED after
injected pulls, with the SM's enable bit and PC unchanged. A forced abort
cleared CHEN with CH_ABORTED. CH_STATUS read zero even during the blocked
prefetch, so the probe lacked an independent AXI drain witness for abort.

## PIO TX cancellation timing

**HW · 2026-12-01, uncounted boots, one per image.** One probe ran on proc1 with each HAL
version, without load. The probe crate was built with `opt-level = "z"` and the other crates
with the workspace's `"s"`; generic HAL code is compiled at the probe crate's level. Nothing
ran on proc0, and apart from the `opt-level = 3` run below, no user crate at `"s"` or `3` was
measured. Each cell is the longest of 100 trials, except the RX Drop cells marked "claims
lost" and the TX Drop row, which ran once because that Drop does not return the claims.
Values are in microseconds: the upper three rows from the 1 µs timer, the others from core
cycles at the 199.6 per µs that both counters of the same intervals gave.
"Full" is a transfer of 257 words cancelled with a full FIFO. Every Full trial followed until
the stop completed pulled 32 words. The TX Drop row is not one of them: its Drop runs at most
one step and ended with the claims still held.
The `matches!` column is `6a2b6cd` with the comparisons of the current step applied as a patch.

| Path | `9b49cc8` polling | `819a722` polling | `819a722` IRQ | `6a2b6cd` polling | `6a2b6cd` IRQ | `6a2b6cd` IRQ + `matches!` |
|---|---:|---:|---:|---:|---:|---:|
| Full, `cancel_until`, 8-word FIFO | 135 | 156 | 171 | 80 | 90 | 78 |
| Full, `cancel_until`, 16-word FIFO | 136 | 156 | 171 | 60 | 68 | 61 |
| Full, `try_cancel` loop, 8-word FIFO | 205 | 260 | 277 | 84 | 93 | 86 |
| Full, first `try_cancel` | 7.6 | 8.0 | 8.6 | 16.4 | 17.2 | 15.9 |
| TX `cancel_until`, 4 words in the FIFO | 15 | 18 | 22 | 16 | 21 | 19 |
| RX `cancel_until`, no request | 22 | 28 | 35 | 22 | 29 | 28 |
| RX Drop, no request | 11, claims lost | 15, claims lost | 20, claims lost | 23 | 29 | 28 |
| Full, TX Drop (once, claims lost) | – | – | – | 21 | 22 | 21 |

`9b49cc8` is the version of the 2026-11-29 campaign, which measured 137 to 143 µs. `819a722`
precedes `completed`, and `6a2b6cd` is the version of the counted run. The
current step uses `matches!`. Before it pulled several words per step, the same code took
310 µs (polling) and 330 µs (IRQ). In that version the stop path had moved from ISRAM to
shared SRAM to save ISRAM. At `opt-level = 3`, with the same placement, polling took 209 µs,
so the `"z"` code accounts for about 100 µs of the 310. How much the placement adds was not
measured (HYP): no image changed the placement alone.

The first `try_cancel` on a full FIFO takes about twice as long as with one word per step, at
most 17.2 µs observed, and a whole cancel takes fewer steps. That bound is for the first call
only: a later call can also handle the request ACK, and later calls were not timed one by one.
In the unloaded RX trials above, every Drop of a request that never came returned the claims
(HW, `6a2b6cd`).

## PIO TX handshake and shallow-channel cancels

DMATX bit 30 followed the TX threshold with DREQ disabled. It read high on
an empty FIFO and dropped on refill before any DMA acknowledgement. Bit 31
controls the gate. A high bit 30 does not prove that a request is retained
in the handshake FSM or that the DMAC can forward an outstanding write.

**HW · 2026-11-29 · shallow channel.** The counted run passed 800 joined-FIFO
cancels across all four SMs with 1, 7, 8, 9 and 257 words, idle and loaded
over two cold boots. Each reopened DREQ once, needed no forced PULLs, proved
retirement within 31 µs and reused both the channel and SM exactly. The
retained prefixes were 1, 7, 8, 9 and 16 words respectively. All tail guards
held, FDEBUG stayed clear and no late FIFO writes were seen.

**HW · UNEXPLAINED.** Across the final attempts, 1,248 shallow cancels
produced passing rows and one failed the drain-path check. The failing
loaded trial passed stop proof and the stop-time bound. Its drain counters
and exact stop time were unavailable, and it exited before the FIFO quiet,
reuse, guard and FDEBUG checks. A later attempt repeated the same path
check with counter logging and passed it.

## PIO TX deep-channel cancels, output disconnect and restart

**HW · 2026-11-29 · deep channel, injected PULL, output disconnect.**
All 64 full split-FIFO stops during a high GPIO12 pulse proved retirement
within 217 µs. The measured decay was at most 13 µs with pull-down and
4 µs with pull-up, against caps of 15 µs and 6 µs respectively.

**HW · 2026-11-29 · deep channel, full-FIFO stop and reuse.** Two cold
boots ran 800 split-FIFO and 800 TX-joined cancels on all four SMs, idle
and loaded. Each in-flight 257-word transfer started cancellation with a full
FIFO, reopened DREQ and issued 32 forced PULLs, at that version one per step.
Stop and request retirement took at most 143 µs. FIFO levels stayed unchanged for 100 µs after stop
and stayed empty for 100 µs after reclaim. The same channel and SM reused
exactly seven words with intact guards and clear FDEBUG.

**HW · 2026-11-29 · restart after TX cancel.** In all four phases, SM0
refused to start at a stale PC with either manual pull or 32-bit autopull.
Reclaim emptied the TX FIFO and preserved RX. The autopull case read back
a zero OSR with autopull restored. After restart at the entry PC, GPIO22
recorded zero edges for 1 ms and the first new DMA word echoed exactly.
Each cancellation used 32 forced PULLs and proved stop and retirement
within 138 µs.

[TX acceptance checks](../../lab/pio-dma-parity/verify-tx.py)

**STATIC.** Cold-boot the `tx-campaign` binary for disconnect and restart, and
`tx-matrix` for the cancellation and reuse matrix. Trigger each image once
idle and once loaded. Keep the same order on both boots. Pass their UART0
captures to `verify-tx.py DISCONNECT_UART0 MATRIX_UART0`. The verifier applies
the existing 30 s limit to the sum of each matched pair of phase durations.

## SRAM cancellation (v0.2 candidate)

**HW · 2026-11-27 · v0.2 candidate `8eba065`.** Boot P ran 100 mid-transfer,
disable-only SRAM cancellations across all eight channels. Every attempt stopped on
the first `try_cancel` (maximum 6 µs) and left a proper prefix, intact guards and no
later destination changes. The stop logic required EN clear plus `CH_DISABLED` or
`DMA_TFR_DONE` and W1C readback. Each attempt interrupted the block before it wrote the
whole payload. Terminal-bit identity and full decision/Drop timing are instrumented
in the refreshed candidate.

## HW results (2026-11-05, lab `shm-firmware --no-default-features --features dma`, clk_sys 200 MHz)

Correctness: SRAM→SRAM copies of 4, 12, 16, 64, 1000 and 1024 bytes exact, untouched tail
intact; SRAM→Linux DDR: 2 × 512 one-KiB copies (one half through the ATU window, one through the
direct-mapped space) into a canary-filled 1 MiB block, every word verified by Linux and by an
RP1 read-back over PCIe (0 bad, no canary left).

Throughput and latency (RP1 timer, 1 µs; per block = setup + transfer + completion poll):

| Measurement | v1 before the perf commit (1 boot) | v1 (relaxed setup + ISRAM, cold boots) |
|---|---:|---:|
| SRAM→SRAM 1 KiB block, ch0 / ch2 | 21.9 / 22.3 µs | 15.0 / 14.6 µs (68 MB/s; CPU word copy 84.4 µs) |
| SRAM→DDR 16 B block | 14.8 µs | 5.0 µs |
| SRAM→DDR 512 B block | 16.4 µs | 7.1 µs (72 MB/s) |
| SRAM→DDR 1 KiB blocks, ATU / direct | 46.2 / 46.2 MB/s | 86.4 / 86.4 MB/s |
| SRAM→DDR 64 KiB blocks, ATU / direct | 203 / 203 MB/s | 210 / 210 MB/s |
| CPU posted writes to DDR (same data, word stores) | 8.54 MB/s | 8.54 MB/s |

(MB = 10^6 bytes; the right column is from two cold boots, which agree within 1 %.) The ATU window and the direct-mapped space perform the
same. Fixed per-block cost is about 5 µs (16 B block), so DMA beats CPU posted writes
(0.54 µs per word) from about 10 words (40 B) per block upward.

## Previous driver cancellation proof and burst-length change

**HW · 2026-11-05 · three cold boots.** The previous driver used suspend followed
by disable. Lab step in command 16 (channel 2, byte-wide 4094 B SRAM→DDR block through the ATU window,
full block 272 µs): cancelled at 68 / 136 / 204 µs, every time stopped by suspend + disable
(`CH_SUSPENDED` seen, no abort needed) about 7 µs after the request; `CHEN` bit clear on
return; the destination held a prefix (≈1070 / 2110 / 3150 bytes) followed by the untouched
canary, guard bytes intact, no change during a further 2 × 272 µs; the same channel then copied
the full block exactly. A separate step wrote only `CH_ABORT`/`CH_ABORT_WE` for channel 2 to
0x01C mid-transfer: the enable bit cleared within 1 µs with `CH_INTSTATUS = 0x8000_0000`
(`CH_ABORTED`), and the channel copied the full block afterwards. This confirms the 8-channel
abort layout on HW (two cold boots with the probe).

With ARLEN/AWLEN = `beats - 1` (8 / 4 beats instead of Linux's 9 / 5) SRAM→SRAM 1 KiB blocks
take 16.9 µs (ch0) and 18.3 µs (ch2) instead of 15.0 / 14.6 µs; SRAM→DDR numbers are unchanged
(16 B 5.0 µs, 512 B 7.0 µs, 1 KiB blocks 86 MB/s, 64 KiB blocks 210 MB/s). The slowdown is
attributed to the shorter bursts (HYP: not isolated from the other changes of that commit).
