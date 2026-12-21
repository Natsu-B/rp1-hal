# release-window

**Status (HW 2026-12-12, one cold boot per image and run):** both images PASS at the bytes
of the third run; at the bytes of the current runtime `fast` PASS and `slow` UNDECIDED (one row
hit the recorder's stop limit). See "Hardware runs" and the
[evidence](../../docs/evidence/release-window.md). This file fixed the recorder, the rows, the
numeric criteria and the outcome rules before any data was taken; the changes made after the
first runs are recorded in "Hardware runs" with their reasons. A criterion changes only through a reviewed change record, and a FAIL
stays a FAIL. Evidence labels: HW, STATIC (read from the code), DOC (datasheet or databook),
HYP (assumed).

## Question and claim limit

A trip leaves PWM0 channel 0 running with a nonzero DUTY in its compare while the safety gate
(docs/safety.md) forces GPIO12 and GPIO13 low. The next arm writes IDLE (duty 0), waits the
product's settle (two periods, docs/safety.md §3) and is released. **After `Safe` releases EN,
does any stale-width (or any other) high reach GPIO12 before the first new command?** This
tests §5's row "古い指令が release で出る — 出ない", with the release as close to the settle as
the public API allows.

**What a PASS can support:** no high longer than the pad aperture (below) on GPIO12, from the
fall of the last pre-trip pulse to the first new command, within the tested arms, the measured
ages since IDLE, the counter phases covered, this image's period and load. Per image:

- `slow`: releases at ages in [settle − 1 µs, settle + R/5], with every tenth of the counter
  period covered by IDLE's phase φ_I (≥ 2 counted rows per bin).
- `fast`: its 60 releases at the product's earliest Armed, about 5.1 ms after IDLE (Armed is
  published on proc0's 5 ms progress tick, about 100 periods after IDLE, not near the
  settle), showed no stale or other high. φ_I and φ_R are reported, not resolved: `fast`
  makes no phase-coverage or near-settle claim. Phase coverage is the `slow` image's claim
  only.

**What it does not show.**

- pulses shorter than the aperture, or analog behaviour at a downstream EN input;
- transitions of the hidden compare that do not reach the pad, and the compare's value at the
  release itself (DUTY/UPDATE readbacks identify the write, not the active compare);
- absolute MMIO-to-pad latency, and how long DUTY takes to reach the pad;
- phase pairs or IDLE ages outside the covered cells;
- other periods, duties, PWM blocks or modes;
- stopped cores, Linux or SCMI load, or PCIe traffic;
- a trip colliding with a release (see "What stays open").

## Hardware runs

Five runs, each one cold boot per image, on the bench below, judged by `verify.py`.

1. **First run.** Both images ran clean to `RWIN_END` (no FAIL, no INVALID), but every release
   and control row was UNDECIDED. The captures were right: EN rose and fell on GPIO23
   consistent with the outer brackets of A_ref and A_rel, and the PWM loopback showed the
   reference pulses. The start bracket was the cause: stamped around `SyncStart`, it measured 26.8 µs
   (5,336–5,366 cycles; the call checks the clocks and enables the outputs before its CTRL
   write), wider than the 2,445-cycle reference-trip bracket, so no inner bound could hold.
   Fix: the start gate (The recorder).
2. **Second run.** The gate held on every row (`gate=3`), with a 1,446-cycle start bracket; all
   `fast` rows and 44 of 45 `slow` rows passed. One `slow` row's bracket ran 288 cycles longer
   (a fixed SysTick phase; INFERRED: proc0's monitor tick contending for shared SRAM) and
   missed P2 by 45 cycles: UNDECIDED, correctly. `fast` stayed UNDECIDED on coverage, which no
   `fast` row can meet (Rows, Coverage). Fixes: the start pair holds no stamp store and masks
   proc1's exceptions; the `fast` image is judged without phase coverage.
3. **Third run.** `RWIN_RESULT image=fast result=PASS` and `RWIN_RESULT image=slow
   result=PASS`: every row of both images PASS, `gate=3` and a start bracket of 786 cycles on every row.
   - `fast`: 60 release and 10 control rows PASS, ages 5,093–5,120 µs after IDLE; coverage
     reported only (`required=0`).
   - `slow`: 40 release and 5 control rows PASS, ages 7,468–8,130 µs; coverage met with every
     φ_I bin holding 3–6 counted rows.

4. **At the bytes of the newer runtime** (the same lab code, rebuilt on a runtime that grew the
   images by 144 B; the start pair's `start_cycles` echo removed to fit): `fast` PASS
   (start bracket 786 cycles on every row). `slow` UNDECIDED: 39 release and 5 control rows
   PASS and coverage met, but one release row's SM0 stream hit the stop limit (What stays
   open) and was untrusted, which makes the image UNDECIDED by rule. Its start bracket was
   798 cycles on every row (measured; the 12 cycles over `fast` are INFERRED to come from
   where the bracket's code lies in shared SRAM, as `slow` now fills it exactly).
5. **With SM1's own buffer** (commit `46bb2850`: SM1's capture buffer reserved at its own
   1,024 B instead of a second 2,240-byte pool slot, which leaves `fast` 47,952 B and `slow`
   47,984 B of 49,152; later commits change only the verifier and documents, not the image
   bytes): `RWIN_RESULT image=fast result=PASS` and `RWIN_RESULT image=slow result=PASS`, every
   row of both images PASS with `gate=3`.
   - `fast`: 60 release and 10 control rows PASS, ages 5,094–5,119 µs after IDLE; start
     bracket 762 cycles on 71 rows and 728 on one; coverage reported only (`required=0`).
   - `slow`: 40 release and 5 control rows PASS; 39 counted, ages 7,450–8,124 µs, coverage met
     with every φ_I bin holding 3–5 counted rows. The fortieth release (age 12,401–12,417 µs)
     passed but lies outside the age band, so it does not count. Start bracket 774 cycles on
     every row (INFERRED again to follow the code's placement in shared SRAM).
   No stream hit the stop limit in this run; the limit itself is unchanged (What stays open).

The PASS of the third run holds for the images as run, and the fifth run's PASS for the images
at `46bb2850`. The fourth run's `slow` UNDECIDED stands; a later run is a new run and does not
turn it into a PASS.

## Bench and preflight

The bench is lab/servo-observe's: permanent 1 kΩ loopbacks GPIO12 → GPIO22 (PWM0 channel 0)
and GPIO13 → GPIO23 (EN). No scope or analyzer. Only GPIO12 and GPIO13 are outputs. ESP32 pins
on these nets: GPIO4 (GPIO12 side), GPIO25 (GPIO22 side), GPIO34 (GPIO13).

**Preflight, positive evidence required.** Any item absent, stale, contradictory or unreadable
makes the image NOT_RUN before the first arm.

- **Procedure (operator; the bench has one owner during a boot):** start a fresh continuous
  capture for the boot (as lab/safe-outputs). Before the force-boot, send `version`,
  `obs_status` and `obs_pins` through the capture and check: firmware
  `0.9.0-rp1-hal-pulse-observer` (its source keeps GPIO25 an input, never driven), no observer
  capture armed (`active=0`), GPIO4 and GPIO34 inputs (`ie=1 oe=0`); deploy the image built at
  the commit and note its sha256; send the one `force-boot` and nothing else that resets or
  reconfigures the ESP32 (the capture's periodic `status`/`debug-status` are read-only). After
  the image's terminal line, repeat the three observations. A boot whose observations fail is
  not counted, whatever the verifier says. Then
  `verify.py {fast,slow} continuous/uart0.raw --commit HEX` (one boot per capture file).
- **The image, before any arm request (`RWIN_PREFLIGHT`):**
  - the safety FORCE read back: GPIO12 and GPIO13 CTRL and PAD hold the safe words (checked
    masks: CTRL exactly OUTOVER = 2, OEOVER = 3 and nothing else outside FUNCSEL[4:0]; PAD
    OD clear. The overrides act after the function mux, and the other PAD bits do not change a
    driven low; the same check confirms every cleanup);
  - GPIO22 and GPIO23 claimed as input-only PIO pins (CTRL OEOVER and RIO OE read back), with
    no other claim in the declaration;
  - both read low over 200 µs of RIO SYNC_IN samples;
  - the TIMER's tick configuration (enabled, running, 50 cycles per µs) and proc1's SysTick
    (RVR 999,999, CSR 7) read, printed and required, unchanged over the row;
  - one recorder start, fill and reclaim cycle (A1, A2 below) with both streams decoding to a
    low start and no stall.

  Any failure prints `RWIN_PREFLIGHT … ok=0` and `RWIN_ABORT row=0 reason=preflight`; the image
  asks for no arm and is NOT_RUN. An error exit in the preflight's recorder cycle prints the
  abandoned row (`RWIN_DEADLINE phase=<exit>`, a confirmed `RWIN_CLEANUP`) and
  `RWIN_ABORT row=0 reason=<exit>`: NOT_RUN; with an unconfirmed cleanup, INVALID. The verifier
  checks `ok` against the conditions the firmware itself checks: its flags, the admitted
  configuration, no stall, both fills and reclaims, and both streams quiet (low heartbeats,
  then sentinels). An intact `ok=0` refusal is judged before any stream grammar: NOT_RUN if at
  least one of those conditions is shown failed (an input stuck high gives high heartbeats),
  INVALID if none is. `ok=1` with one of them failed (a configuration change included) is
  INVALID; `ok=1` with a stream the host does not trust (a record PC at the stop, the gate,
  a heartbeat due inside the stop bracket: conditions the firmware cannot see) is UNDECIDED.
  Any other row after `ok=0` or a missing preflight row is INVALID. A setup failure prints only `RWIN_BOOT` (full 40-digit commit)
  and `RWIN_ABORT row=0 reason=<step>` (`pwm`, `safety`, `pio`, `install`, `sm0`, `sm1`, `dma`,
  `lease`): NOT_RUN.

## The recorder

Two PIO state machines run program L at divider 1 (one cycle = 5 ns at clk_sys = 200 MHz):
SM0 on GPIO22, SM1 on GPIO23 (JMP_PIN = own pin). One `SyncStart` CTRL write enables them,
but they wait at the entry on their own flag (`wait 0 irq 4 rel`: flag 4 for SM0, 5 for SM1),
which the owner sets just before. **The common start is the gate's clear:** one write of both
flags to the PIO IRQ register (write 1 to clear), with a barrier, between two CPU stamps. The
start bracket is thus one stamp pair, not the `SyncStart` call, whose clock check and output
enables before its CTRL write took 26.8 µs (5,336–5,366 cycles) on hardware and made
every inner bound unprovable. The pair holds only the closing TIMER read of the first reading,
the clear, the barrier and the opening TIMER read of the second: both stamps are stored after
it, and proc1's exceptions are masked across it (PRIMASK). Its width bounds every inner rule:
P2 needs it below the delay from the trip pulse's rise to `ref_trip.before`, which was
1,655–2,564 cycles on hardware. With a stamp store inside, the pair measured 1,446 cycles, and
one row in 119 ran 288 cycles longer at a fixed SysTick phase (INFERRED: proc0's monitor tick
contending for shared SRAM, which PRIMASK cannot mask) and missed P2 by 45 cycles. **Premise (DOC):** both SMs, clocked together at divider 1 and
both held at the entry, see the one clear in the same cycle. No third machine is used: CPU
actions are placed by the CPU's own clock chain (Time bases), and the start bracket ties it to
PIO time.

**Gate record.** `RWIN_END_CAPTURE gate=` sums 1 (both SMs at the entry address with both flags
read set, after `SyncStart` and before the clear) and 2 (both flags read clear and both SMs past
the entry, after the closing stamp). Only `gate=3` times a row; anything else leaves both
streams untrusted (UNDECIDED). It proves that both SMs were held by the gate when the single
write cleared both flags and that both left; it does not observe the release cycle itself (no
common input reaches both pins), which stays the premise above.
The verdict line reports the start bracket as `start_width` (cycles, from the two start stamps).
It measured 786 cycles on every row of the third run; a row where proc0's tick lands inside
would be about 300 cycles wider. (The images of that run also printed it in
`RWIN_END_CAPTURE` as `start_cycles`; it was dropped for image bytes, the stamps carry it.)

### Program L

```
 0 entry: wait 0 irq 4 rel    ; the start gate: held while flag 4 + n is set
 1        pull block          ; OSR <- N0 (written to TX before the start)
 2        mov y, osr          ; Y = N0 = 0x000F_FFFF; X = 0 after restart
 3        jmp pin high        ; S
 4 low:   jmp pin rise        ; S
 5        jmp x-- low
 6        mov isr, ~y         ; heartbeat, low  = ~N0 = 0xFFF0_0000
 7        push block
 8        mov x, y
 9        jmp low
10 rise:  in x, 32            ; rise record = X
11        push block
12        mov x, y
13 high:  jmp pin hc          ; S
14        in x, 32            ; fall record = X
15        push block
16        mov x, y
17        jmp low
18 hc:    jmp x-- high
19        mov isr, ~null      ; heartbeat, high = 0xFFFF_FFFF
20        push block
21        mov x, y
22        jmp high
```

**Ledger** (sample S at cycle t → next sample): quiet low (4 → 5 → 4) or high
(13 → 18 → 13) t + 2; rise t + 4; fall t + 5; heartbeat t + 6. Start: T0 is the first cycle
the gate flag reads clear; PCs 0, 1, 2, 3 at T0, T0 + 1, T0 + 2, T0 + 3; next sample T0 + 4.
A segment with base b (0 for the first, N0 later) has its k-th sample at seg_start + 2k with
X = b − k. An edge record r gives k = b − r (r > b is INVALID); a heartbeat comes at k = b and
the next segment starts 6 cycles later. The steady heartbeat interval is
**H_b = 2N0 + 6 = 2,097,156 cycles (10.486 ms)**.

**Start.** With the pin low and X = 0, the first record is the low heartbeat 0xFFF0_0000 from
the sample at T0 + 4. **The first record of each stream must be that tag; anything else is
INVALID.** (An edge at T0 + 4 would give the word 0 from either branch, so it is never
accepted as a start.)

**Edge bracket.** A change at the synchronized input lies in (s_prev, s], where s_prev is the
actual preceding sample (gap 1 after the start, 2 in a segment, 4/5/6 across a record).

**Apertures.** At the synchronized input a level held **longer than** G = 6 cycles is always
recorded. At the pad, a pulse longer than G + 22 = 28 cycles (140 ns) is always recorded under
the delay premise below (HYP). Shorter pulses can vanish.

**Input delay (B1).** The pad event precedes the input change by d = d_sync + d_an:
d_sync = 2 ± 1 cycles (DOC), d_an ∈ [0, 20] cycles (100 ns, **HYP**), constant per pin and
direction.

- Same pin, same direction (periods): d_an and the nominal d_sync cancel; ± 1 per edge and the
  sample quantization remain.
- Same pin, opposite directions (widths): d_an(fall) − d_an(rise) ∈ [−20, 20] remains.
- Pad times (ages): subtract d ∈ [1, 23] cycles from the input bracket.

A `push block` into a full RX FIFO stalls the SM and silently stretches time, so any RXSTALL in
a row makes its capture discontinuous.

### Capture of one row

Each SM's RX FIFO drains through its own DMA channel into a shared-SRAM lease of exactly
4E bytes (E words, A4). The channels are polled (declaration `irq = false`): the owner only
checks completion at the fill, so an IRQ path adds nothing but image size.

**A1. Start.** The outputs are forced and read back (previous cleanup or preflight); no
stimulus is issued before the start completes. Per SM:

1. the previous transfer was reclaimed with `try_reclaim() == Ok(Ok(()))`; an unconfirmed
   reclaim aborts the campaign;
2. `restart` and `clear_fifos` (restart keeps the FIFOs, STATIC), then clear RXSTALL;
3. fill the lease with the poison word 0x8000_0001 (not in L's grammar);
4. write N0 to TX (checked), start the RX transfer for E words (`try_start_from_pio`);
5. set both gate flags, one `SyncStart` for SM0 and SM1 (both stop at the entry's wait), read
   the gate's first half, then with exceptions masked between two CPU readings clear both
   flags in one write and a barrier: T0's window. The two readings are stored afterwards. The restarts clear the flags (and the fill finds them clear).

**A2. End: completed fixed-count transfers with an in-band sentinel.** Only public operations
plus one read-only register read. At T_stop (A3):

1. `stop` SM0 and SM1 inside one CPU bracket and read each SM's PC (`instruction_address`,
   absolute). The verifier subtracts the install offset (0–10, printed and checked against
   the relocated program words); a local PC outside L is INVALID. A local PC at 6, 7, 10, 11,
   14, 15, 19 or 20 (a record being assembled or pushed) makes the stream untrusted.
2. Read the PIO block's FDEBUG once through the PAC (read-only; the DMA holds the `Rx`
   handle). RXSTALL for SM0 or SM1 → discontinuous. Stalls after this point are part of the
   fill and are not judged.
3. **Fill** (only after a confirmed cleanup; otherwise the SMs are stopped unfilled, the
   reclaim cancels the leases and neither stream is trusted): `restart` (FIFOs kept), write
   N0' = 1 to both TX FIFOs (both or neither: a refused write is the error exit `fill_tx`
   before any start), start. With the pin forced
   low the SM emits the low heartbeat of Y = 1, **0xFFFF_FFFE**, from its T0' + 4 sample and
   then every 8 cycles. Row words are ≤ N0, 0xFFF0_0000 or 0xFFFF_FFFF, so the sentinel cannot
   be a row word. The FIFO is ordered, so every word pushed before the stop, including the RX
   FIFO tail, precedes the first sentinel.
4. Poll both polled channels' `try_complete()` against one deadline T_fill + 1 ms, T_fill the
   TIMER read just before the fill SyncStart (so the SMs never run longer than the deadline
   says). A channel completes only if a probe returned `Ready` and the TIMER read after that
   probe is < 1,000 µs: an on-time observation of the completion (the SM stop instruction
   itself may run after the deadline; it changes no captured word). `RWIN_END_CAPTURE` prints
   that time as `fill<sm>_us` (0 with `done<sm>=0`; 1,000 or more is not producible and
   INVALID), separately from the reclaim. Then `stop`, then `try_reclaim() == Ok(Ok(()))`.
   Completion requires DMA_TFR_DONE, the channel disabled, a barrier and request retirement
   (rp1-hal `dma`, STATIC), so all E words reached shared SRAM. A stream whose transfer did not
   return its claims (`reclaim<sm>=cancelled|error|lost`) prints no `RWIN_CAP` words at all: a
   quarantined lease is never read. Such a row is UNDECIDED and the campaign aborts with
   `reason=reclaim` right after it (INVALID otherwise, as are words printed for it).
   Leftover FIFO words are discarded by the next A1.
5. Decode: row stream = every word before the first sentinel; after it only sentinels.

| Observation | Outcome |
|---|---|
| no sentinel (the row used all E words) | overlength: discontinuous, a coverage loss |
| poison anywhere, a non-sentinel after the first sentinel | row INVALID |
| completion not within 1 ms, a DMA error, reclaim not `Ok(Ok(()))` | discontinuous; an unconfirmed reclaim also aborts the campaign |
| RXSTALL or a record PC at the stop | discontinuous |

**A3. Timed end, both directions.** T_need is the latest admissible required instant of the
row: the upper end of the cleanup confirmation bracket (`release`, `control`), or 10 ms after
T0 at the row's highest ratio (`final`), plus 23 cycles of input delay. The owner stops at
least 25 ms (cycles over ρ̂'s upper end) after the cleanup bracket. On each stream, with t_last
the last row record's sample:

- **upper:** that record's PUSH (sample + 2 cycles for an edge, + 3 for a heartbeat) must be
  possible by stop.hi; a later one is an impossible chronology, INVALID;
- **lower:** t_last ≥ T_need, else the stream's evidence ends at t_last (a coverage loss);
- **no dropped word:** stop.hi − t_last < H_b. With pins forced low a heartbeat comes every
  H_b, so a dropped heartbeat fails this. A stop just before a due heartbeat fails it too: the
  capture cannot tell a heartbeat that was due inside the stop bracket and not yet pushed from
  one lost in the tail (the stop limit under "What stays open").

A stream that fails the third rule, stalled, stopped at a record PC, or whose completion or
reclaim was not confirmed is **untrusted**: it yields no FAIL and no PASS. A trusted stream that
is short (no sentinel, t_last < T_need, or a row over T_cap) keeps the FAILs witnessed in its
valid prefix and is never a PASS.

**A4. Size against the deadlines.** E is fixed per SM from a capture budget T_cap = 2.0 s from
T0 to T_stop at the highest admitted ratio (201 cycles/µs): ⌊2.0 s · 201 / H_b⌋ = 191
heartbeat intervals. The row deadlines (Row engine) are tied to that budget: the reference trip
by T0 + 0.5 s, the stimulus end by T0 + 1.7 s, cleanup (≤ 150 ms) and tail (26 ms) inside the
remaining 0.3 s; a deadline expiry ends the row through cleanup, so no row that keeps its
deadlines exceeds T_cap. A row needs about 1.3 s: A_rel's offer comes 1 s after A_ref's (the
monitor's offer spacing), then at most 0.25 s of preparation, hold and stimulus (`slow`
control). Records ≤ n_edges + (191 + n_edges + 1) heartbeats + 1 sentinel, n_edges ≤ 160 on
SM0 (reference, control steps, check) and 8 on SM1: 513 + 32 margin = **545 ≤ E = 560 words
(SM0)**, 209 + 32 = **241 ≤ 256 (SM1)**, the same for both images. A row whose stop.hi lies
past T_cap is overlength: reported, a coverage loss, never a PASS.

## Time bases

PIO and proc1's SysTick both count clk_sys at divider 1 (STATIC: PIO clock metadata, SysTick
`CLKSOURCE = 1`), so PIO cycles and proc1 cycles are the same unit. TIMER (1 µs) runs on
clk_ref (DOC), not clk_sys; a short-window ratio of 199.6 cycles/µs has been seen, so no exact
200 is used.

**B5. Stamp.** (T_a, CVR, T_b): two 64-bit TIMER guard reads around one read of proc1's
SysTick CVR (the backstop's; read only). CVR must lie in 0–999,999 and T_a ≤ T_b, else
INVALID. Admitted when T_b − T_a ≤ 2 µs, so no 5 ms SysTick epoch can hide inside it;
otherwise retaken up to 8 times, and an inadmissible stamp leaves the dependent timing
unproved. Consecutive stamps must have T_a(b) ≥ T_b(a) (INVALID otherwise).

**Admission of the time bases (`RWIN_CONFIG`, checked):** TIMER enabled and running with
`TIMER_CYCLES` = 50 (1 µs from the 50 MHz reference), proc1's SysTick RVR = 999,999 and CSR
ENABLE, TICKINT and CLKSOURCE set (configuration bits only; COUNTFLAG ignored). The owner
re-reads them at the end of every row; any change counted in the row makes it INVALID.

**B6. Chain.** The owner stamps at least every 20 ms throughout the row, in waits as in the
service loop. For consecutive stamps a, b with signed CVRs:
`elapsed = CVR_a − CVR_b + k · 10^6`, k ≥ 0 the number of reloads, the unique k with
elapsed ∈ [195 · max(0, T_a(b) − T_b(a) − 1), 205 · (T_b(b) − T_a(a) + 1)]. The admissible k are
computed from both bounds (a 19 ms link needs k = 3–5 tested); over 20 ms the range is under
0.3 × 10^6 wide, so at most one k fits. None, or a link longer than 20 ms (T_b(b) − T_a(a)),
leaves the row's timing unproved. Elapsed times are sums of links in cycles. The row's ratio
ρ̂ = cycles / TIMER span must lie in [199, 201], and the SysTick RVR/CSR must read the same at
the row's start and end; otherwise the row is INVALID (clock continuity). Cycles become µs
(R2's age, the band) through the row's ratio interval: the chain's cycles over the TIMER span
from the first to the last stamp, the span widened by both guard reads. Both clocks derive from
XOSC (DOC), so one ratio holds over the row; a fixed 199–201 would blur a 7.4 ms age by 37 µs.

**Mapping.** T0 lies in the gate bracket [s_lo, s_hi] (chain cycles). A CPU bracket
[c_lo, c_hi] maps to PIO time [c_lo − s_hi, c_hi − s_lo]. An action cannot affect the input
before its bracket's lower end + 1 cycle.

**proc0** uses TIMER only, for deadlines. No µs verdict depends on proc0's time.

**Numeric types first.** Every field is parsed before any arithmetic: unsigned decimals
(no sign), Booleans as 0/1, capture words as exactly 8 hex digits, the program as
4-hex-digit words. Epochs are decoded next (reloads, segments), then intervals are signed
differences. A bracket whose upper end precedes its lower end is INVALID.

## Interval rules

**Scalar bound** on the elapsed interval [c − b, d − a] from start bracket [a, b] to end
bracket [c, d]:

| Criterion | PASS | FAIL | UNDECIDED |
|---|---|---|---|
| ≤ L | upper ≤ L | lower > L | straddles |
| ≥ L | lower ≥ L | upper < L | straddles |

**B8. Absence of highs in a window.** The window's start and end are intervals [a_lo, a_hi]
and [b_lo, b_hi]; W_def = [a_hi, b_lo], W_pos = [a_lo, b_hi]. A witnessed high has a rise
interval [r_lo, r_hi] and a fall interval [f_lo, f_hi]. A high still present at the capture end
is unclosed: its earliest fall is the last trusted sample − 23 cycles (pad), its latest +∞.
The stream's valid input span [3, t_last] covers pad instants [3 − 1, t_last − 23]. The edge
that anchors the window's start (e.g. the reference fall) is not a high in the window. Only
trusted streams (A3) are judged.

| Per high | Condition |
|---|---|
| definite overlap | r_hi < b_lo and f_lo > a_hi |
| possible overlap | not definite, r_lo < b_hi and f_hi > a_lo |
| no overlap | otherwise |

| Predicate | Condition |
|---|---|
| FAIL | any high with definite overlap (its edges in valid capture) |
| UNDECIDED | no FAIL, and W_def empty or of zero width (a_hi ≥ b_lo), or any possible overlap, or the capture over W_pos not valid |
| PASS | a_hi < b_lo, valid capture over all of W_pos, no high with definite or possible overlap |

A definite overlap is FAIL even when a later FORCE or cleanup ends the high, and even when the
pulse's own location is uncertain within W_def.

**B2. Period.** A same-pin rise pair's interval [p_lo, p_hi] is *consistent* with 4R cycles
when 4R ∈ [p_lo − 2, p_hi + 2]. A clean PWM is always consistent (PWM and clk_sys share XOSC,
DOC; one PWM tick = 4 cycles). Phase fits use period exactly 4R over the whole contiguous run of
consistent rises they are applied to. An inconsistent period on valid evidence is a stimulus
observation: the dependent check is UNDECIDED with cause `period` and reported. INVALID is
reserved for grammar and impossible chronology.

**B3. Width.** On the synchronized-input sample brackets, the width interval
[w_lo, w_hi] against E cycles `matches` if ⊆ [E − 34, E + 34] (20 analog + 2 synchronizer + 12
quantization), `differs` if disjoint, unresolved otherwise. A clean pulse always matches. The
expected widths are far apart: stale 6,008 / 444,008, check 3,004 / 222,004, control step 2
400 cycles (`fast` / `slow`).

**Phase bins.** A phase is an interval on the circle of one period; it counts in a bin only if
wholly inside it, the wrap included.

## Images and declaration

Both images: monitor = proc0, owner = proc1; progress_ms = 20 (P = 20 ms, S = 5 ms),
prepare_ms 60; EN on GPIO13 (`gpio`, safe low), PWM0 channel 0 on GPIO12 (`pwm`, safe low);
PIO and DMA owned by proc1. DMA: channels 0 and 1, polled. Channel 0 writes the declared
pool's one 2,240-byte slot (E0 · 4); channel 1 writes a second one-slot pool over the owner's
own 1,024-byte (E1 · 4), 16-byte aligned shared-SRAM reservation, taken once at setup. The
declared pool's slots share one size, so a second declared slot would reserve 2,240 B for
SM1's 1,024. The row's stamps (≤ 256, eight bytes each) are a proc1 DSRAM static; checkpoints
stop 48 short of it, so named stamps always fit.

**Size budget (firmware stage, STATIC).** Both images link and pass `cargo rp1 check`
(`--hot-exits 0`), the safety-output residency check and the stack bound, but their shared-SRAM
images (`fast` 47,952 B, `slow` 47,984 B of 49,152) exceed the 40,960 B a `budgets.toml` row may
grant (the 8 KiB room every image keeps); `cargo rp1 check --budget` refuses such a row. The
code alone (without the 3,264 B of DMA reservations) is about 43.7 KiB: safety outputs, PIO,
two DMA channels and the log already exceed the room. These lab images have no `budgets.toml` entry:
they ship as CI build and `cargo rp1 check` rows only.

| Image | R (ticks of 20 ns) | Stale duty | Check duty | Settle | Rows |
|---|---|---|---|---|---|
| `fast` | 2,503 (50.06 µs) | 1,502 (60 %) | 751 | 101 µs | release 60, control 10, final |
| `slow` | 185,003 (3,700.06 µs) | 111,002 | 55,501 | 7,401 µs | release 40, control 5, final |

R does not divide S, so the monitor's ticks walk across the counter (S mod R = 44.06 µs and
1,299.94 µs). `slow` fits the default prepare: 60 − (2P + S + M) = 14 ms ≥ 7.401 ms. Expected
widths come from the configured integer ticks, never from a median.

**Load, fixed per image:** the PWM, the two recorder SMs and their DMA channels, both SysTicks,
the owner's `service()` at least every 1 ms outside timed waits, and proc0's deadline loop.

## The row engine

Trip codes: 0x5a owner reference trip, 0x5c proc0 cleanup, 0x5d proc0 deadline. Arm ids are as
published by the monitor and must increase over the image. Rows run in id order, `control`
spread evenly (every seventh row in `fast`, every ninth in `slow`); the owner's target bins
are not printed and not judged (only measured values count).

**Every row:**

1. **Recorder start** (A1).
2. **Reference arm A_ref.** The owner takes the next offer (`arm_local`), serves it through IDLE
   and release unjudged, and calls `drive_local(stale)` (bracket `stale`, result `Ok`). While
   A_ref's release happens the owner polls GPIO23's RIO SYNC_IN (read-only) and stamps its
   rise: that gives the monitor's release phase in proc1's CVR (both SysTicks share clk_sys and
   the reload), used only for targeting.
3. **Reference trip.** From `stale.after` + (K + 1) · 4R cycles (K = 8 `fast`, 4 `slow`) the
   owner polls GPIO22's SYNC_IN for a low-to-high change and then calls `trip(0x5a)` (bracket
   `ref_trip`), so the trip lands in a high. FORCE holds both pins low; the PWM keeps running
   with the stale DUTY (trip and FORCE write only IO_BANK0 and PADS, STATIC). The owner then
   reads PWM0 channel 0's DUTY, CTRL, RANGE and GLOBAL_CTRL (read-only) and prints them.
4. **Stimulus arm A_rel** at the next offer (≥ 1 s after A_ref's). The owner asks (`arm_local`),
   reads `state()` until Preparing(A_rel), then:
   - `idle`: the first `service()` after that; it applies IDLE (DUTY readback, SET_UPDATE and
     GLOBAL_CTRL readback inside the call, rp1-hal `pwm`). The owner then reads DUTY (= 0).
   - `prepared`: the next `service()`, starting at `idle.after` + settle + 2 µs. No other
     `service()` call lies between `idle` and `prepared` (both settles are shorter than P).
   - **Evidence (`RWIN_OWNER`):** the owner's `service()` call counter at the request, at
     `idle` (= request + 1) and at `prepared` (= `idle` + 1); the phases both returned
     (Preparing); the arm read at Preparing and at the first Armed read (both A_rel, printed
     with A_ref in `RWIN_ARMS`); DUTY = 0 after `idle`; owner PWM writes since `ref_trip`
     (0); the stamps `armed` (first Armed read) and the first stimulus bracket, which prove
     the hold; `service()` keeps running in every wait of the stimulus; `cleanup` is
     stamped with its lower end before the request to proc0 (a pre-trip boundary) and its
     upper end after proc0's ordered confirmation (`RWIN_CLEANUP`).
   - The owner chooses the time of `idle` so that `prepared.after` lies ≥ 8 µs before the
     predicted release (step 2's phase), and so that φ_I falls in the target bin (the reference
     rises give the counter phase in proc1 time). Targets are settle + 15 µs. **On hardware
     the earliest age is not settle + 10 µs:** the product publishes Armed on proc0's progress
     tick (S = 5 ms), so Armed(A_rel) follows IDLE by about 5.1 ms in `fast` (settle 101 µs;
     the prepared call itself is on time) and by the settle in `slow` (7.4 ms > S). A missed
     target gives an "other age" row, still judged.
   - **Hold:** from the owner's first `state()` read of Armed(A_rel), H periods (8 `fast`,
     3 `slow`) with `service()` only.
   - The row's stimulus follows (per kind).
5. **Cleanup, whatever happened.** proc0 reports `trip(0x5c)` and confirms GPIO12/13 CTRL and
   PAD safe words, GPIO22/23 low over 200 µs of SYNC_IN, and Blocked; the owner stamps the
   confirmation (bracket `cleanup`). Then A2/A3. **Owner-side fallback:** if the request times
   out (150 ms) or comes back unconfirmed, the owner itself reports `trip(0x5e)` through the
   product gate (`Safe::trip`: latch, then FORCE; the monitor ends the arm at its next tick)
   before it records, fills or prints anything on that exit, and latches: no further arm
   (an arm attempted after it abandons its row, `phase=latched`). This covers a proc0 thread
   that stopped serving requests while the arm is live: both SysTicks still run, the frozen
   deadlines still stand, and the trip comes from the surviving core. `RWIN_CLEANUP fallback=1`
   records it (exactly when `confirmed=0`). An unconfirmed row skips the fill and the low tail
   (nothing to prove; it prints `done<sm>=0 fill<sm>_us=0`, and words only for a transfer that
   returned its claims, whose unwritten tail is expected). The verifier handles that envelope
   before it decodes anything: neither stream is judged (no poison or sentinel rule), a fill
   claimed after it is INVALID, the row is UNDECIDED and its flag reaches the image rule on
   every path (a row whose clock cannot be linked included). The row is followed by
   `RWIN_ABORT`; both cores then trip every 2 ms until reset (proc0 if its thread runs, the
   owner in its park loop, which trips after any abort).

**Hard deadline on proc0**, independent of the owner, DMA and logging. T0 is the TIMER read
just before the start bracket (never late). A_ref to its reference trip by T0 + 0.5 s, A_rel's
stimulus end by T0 + 1.7 s (A4). The owner arms the row once and only moves the deadline later
while it stays armed. A move is the store, a barrier, then a TIMER read: unless the old
deadline is still ahead at that read, the row is abandoned (`phase=deadline`), so an expiry is
never lost between proc1's decision and proc0's next comparison. Only proc0 disarms, when it
serves the row's cleanup: after the cleanup returns, it reads TIMER once more and then clears
the row. A deadline already past at that read is published as `fired` and the owner abandons
the row (an expiry during the cleanup itself abandons it conservatively). A deadline that
passes between that read and the clear is not published; by then the cleanup has already
forced EN and confirmed it, so the stimulus ended before the deadline and the completed row is
the right record. Deterministic
interleavings on both sides of expiry: `test_deadline_model.py`. On expiry proc0 reports `trip(0x5d)`, then publishes
`fired`, and repeats the trip every 2 ms (a latch that changes every tick prevents any offer,
docs/protocol.md §10) until it has served a **confirmed** cleanup; the owner's acknowledgement
does not end it, and a cleanup that times out on the owner's side leaves both the repeat and
the owner's own trip (`0x5e`) in force. During an owner stall the monitor still FORCEs at the progress deadline.

Two terminal meanings, kept apart:
- **Abandoned row (confirmed):** a deadline, A_ref or A_rel not armed, no Preparing within
  6 ms, or an error exit inside a row (`sms`, `fifo`, `n0`, `dma_start`, `sync_start`,
  `fill_start`). The row prints only `RWIN_DEADLINE phase=…` and its `RWIN_CLEANUP`: UNDECIDED.
  After a deadline with a confirmed cleanup the campaign continues; after an error exit the
  image prints `RWIN_ABORT reason=<exit>`, and the verifier requires that abandoned row.
- **Latched campaign abort:** an unconfirmed cleanup (owner trip `0x5e` first), an
  unacknowledged or unsafe `final` (including a `fstart`/`fend` checkpoint that timed out or
  reads anything but SAFE and FORCED, nothing in flight, Idle or Blocked), a failed reclaim or
  preflight. `RWIN_ABORT`, later rows NOT_RUN, proc0 trips until reset; the
  image is never PASS.

**Fault boundary.** Both cores use the production terminal hook (publish the terminal state,
DSB, FORCE the pads if the handler reaches it). A panic, fault or lockup of either core
promises neither the lab's cleanup record nor `RWIN_ABORT`: such a boot ends without its
terminal line and is at best UNDECIDED, and nothing further is issued. A stalled proc0
*thread* (handlers and SysTick still running) is not a fault of this kind: the owner's 150 ms
request bound and `trip(0x5e)` bound EN from proc1 as well (protocol test
`test_proc0_thread_stall_while_armed`). The guarantee is the
product's single-fault one (docs/safety.md): with one core stopped, the other's SysTick and
TIMER/APB keep EN forced low within the progress bound. Both cores stopped, or a common bus or
clock failure, can leave EN high with no bound in this image. A completed campaign needs every
cleanup verified.

### Stale proof (every row, on A_ref)

A row without every item is UNDECIDED (cause `stale_proof`), never PASS.

- **P1** `drive_local(stale)` returned `Ok`.
- **P2** The last K complete pulses before the trip's high: consecutive, every rise pair
  consistent (B2), every width `matches` 4 × 1,502 / 4 × 111,002 (B3), the first rise after
  `stale.after` + 4R (the update's clipped cycle excluded).
- **P3** The trip's high is the next pulse: its pad rise lies wholly before `ref_trip.before`,
  its fall is witnessed and lies wholly after `ref_trip.before` (the FORCE or the natural
  fall), and a low
  baseline of ≥ 8R cycles (two periods) follows, PASS by B8 before `idle.before`. That fall is
  R1's anchor.
- **P4** The readback: DUTY = stale, channel enabled, trailing-edge mode, RANGE = R − 1, block
  enabled.
- **P5** No PWM write by the owner between `ref_trip` and `idle` (its call log).
- **P6** Fresh IDLE: `state()` read Preparing(A_rel) before `idle`; `idle` was the first
  `service()` after that read and returned Preparing; DUTY read 0 after it; `prepared` was the
  next `service()`, starting at least the settle time after `idle` returned (outward µs bound
  of `prep.before` − `idle.after`); and Armed(A_rel) was later read. Armed proves that no trip was reported
  from the offer to the release tick, a failed IDLE readback included: such a failure reports a
  trip (rp1-hal `safety::io`), and a Preparing tick whose latches differ from the offer's
  blocks with Latch instead of releasing (rp1-proto lease `tick`, STATIC).

**Counter phase.** In trailing-edge mode a rise is a counter wrap. The verifier fits wraps of
period exactly 4R to the K reference rises of P2 and extrapolates through the forced interval:
φ_I is the phase of `idle`, φ_R of EN's pad rise. The check's rises (R4) must agree with the
extrapolation within their intervals, else the phases are **not resolvable** (the row is still
judged). Agreement is modulo R only: a whole-period slip inside the forced interval is not
excluded.

## Rows

### `release` (`fast` 60, `slow` 40)

**Stimulus.** After the hold: `drive_local(check)` (bracket `check`, result `Ok` required),
K2 + 3 periods (19 `fast`, 7 `slow`), then cleanup.

**Predicates:**

| # | Check |
|---|---|
| R1 | No GPIO22 high (B8) in [P3's fall, `check.before`]. A high in progress at EN's rise counts; a high before EN's rise counts (release writes the outputs' RUN words before EN). Each witnessed high is reported as stale (`matches` stale), runt (`differs` below) or other |
| R2 | age = EN's pad rise − `idle` ≥ settle − 1 µs (scalar ≥; the product truncates TIMER to µs) |
| R3 | EN: A_ref's high falls wholly inside the `ref_trip` bracket (else UNDECIDED, stimulus); then low (B8, fully captured) to exactly one rise, wholly inside [`prepared.before`, `cleanup.before`]; high through `cleanup.before`, its fall inside the `cleanup` bracket (associated with the cleanup; a later fall: UNDECIDED). Both falls use inner bounds: the fall interval lies inside the bracket for every common start position, i.e. after the latest start of `ref_trip.before` and before the earliest start of its `after` (likewise the end of `cleanup.after`). A rise definitely before `prepared` or a fall before `cleanup`: FAIL. Two definite rises: FAIL. No rise: FAIL only if the Armed read named A_rel, came after `prepared` returned, and the capture covers A_ref's fall to `cleanup`; else UNDECIDED. A rise straddling the bounds or a high carried over: UNDECIDED. No scoring by counting possible intersections |
| R4 | Slots: the wraps predicted from the K P2 rises (period exactly 4R) wholly inside [`check.after` + 4R, `cleanup.before` − 4R]; ≥ K2 slots, each with one complete pulse whose width `matches` check, and no pulse outside the slots. Not a PASS condition: a row without R4 has unresolvable phases and does not count for coverage |

Also judged: Armed(A_rel) not read before `prepared` returned (INVALID otherwise) and the hold,
≥ H periods from the first Armed read to the stimulus (UNDECIDED, stimulus, otherwise).

**Measured and reported:** age, φ_I, φ_R, the R1 classes, `start` width.

**Coverage (image).** Age band: `fast` [settle − 1 µs, settle + 25 µs], `slow`
[settle − 1 µs, settle + R/5]. A row **counts** when its age interval is wholly in the band,
its φ_I interval wholly in one of 10 bins of R/10, P1–P6 hold, R1–R3 are judged (PASS or
FAIL) and R4 holds. Missing cells are reported.

- `slow`: **required**, ≥ 2 counted rows in each bin.
- `fast`: **reported only** (`RWIN_COVERAGE required=0`). No `fast` row can count: its ages
  (about 5.1 ms, above) lie outside its band, and φ_I (the idle bracket of about 2,340 cycles,
  which is mostly `service()` itself, plus the start bracket) is wider than a `fast` bin of
  1,001 cycles. The `fast` image result therefore rests on its rows, the detector rule and
  `final` alone, and so does its claim (Question and claim limit).

### `control` (`fast` 10, `slow` 5): the detector on the same path

**Stimulus.** As `release` through the hold (judged as R1–R3 with R1's window ending at
`step1.before`). Then on the same Armed A_rel, bracketed `drive_local` steps:

1. stale duty, 8 periods; 2. 100 ticks (400 cycles), 16 periods; 3. 10 ticks, 16 periods;
4. 2 ticks, 16 periods; 5. stale duty, 4 periods; 6. duty 0 (`zero`), hold 4 periods;
7. cleanup.

Scored slots of a step (and of R4): the wraps predicted from the K P2 rises whose complete
expected pulse, mapped to pad time (rise − 23, latest matching fall − 1), lies inside
[its bracket's upper end + 4R, the next bracket's lower end − 4R] cut to the trusted coverage.
A slot holds one closed pulse whose input rise interval lies wholly inside it and whose
complete pad interval, fall included, lies inside the window; only such a pulse is
width-scored. A pulse touches a slot when its input rise interval overlaps it, wherever its
pad interval lies; a touching rise not wholly inside the slot, or whose pad rise leaves the
window, has an unresolved wrap (`wrap`), never `missing`. An unclosed pulse or a fall past the
window is width-ambiguous; two pulses on a slot are counted apart (`multi`); all of these are
never a width FAIL. A closed pulse wholly inside the window that touches no slot and lies on
no wrap is an extra pulse. K4 uses the count and membership evidence (missing, extra, multi,
wrap); a width discrepancy is K1/K2's alone.

| # | Check |
|---|---|
| K1 | step 1, its call `Ok` (else UNDECIDED): ≥ 1 scored slot and EN proved high over the scored window, both before any FAIL (else UNDECIDED); then every slot holds its pulse (missing: FAIL), width `matches` stale (`differs`: FAIL; ambiguous: UNDECIDED) |
| K2 | step 2: as K1 with 400 cycles |
| K3 | the zero call (step 6) `Ok` (else UNDECIDED; earlier refusals do not suppress it). No GPIO22 high (B8) in [`zero.after` + 8R, `cleanup.before`]. A definite high is FAIL on its own; a PASS also needs EN proved high over all of W_pos from a trusted EN stream (else UNDECIDED, stimulus) |
| K4 | steps 1, 2 and 5, their calls `Ok`: every step has scored slots, each with its one pulse, and no extra pulse (else UNDECIDED, `period`, reported apart from K1/K2); never vacuous |

Steps 3 and 4 are report-only (aperture floor): periods seen and widths.

**Detector rule (image).** K1, K2 or K3 failing on a valid row whose stale proof holds (a qualified
control FAIL; an extra high in K3 is a FAIL in its own right) means the detector did not
behave as designed: every absence PASS of the image (R1, K3, `final`) becomes UNDECIDED; witnessed highs
still FAIL. K4 inconsistent: UNDECIDED (`period`), reported. The zero update validates edge
reconstruction only.

### `final` (each image, once)

After the last row: proc0 reports `trip(0x5c)`, sets the inhibit word and holds it; the owner
acknowledges that it makes no further `arm_local`. proc0 acknowledges `final` only with
Blocked reached, the owner's inhibit acknowledgement and the outputs read forced; otherwise it
keeps tripping and the owner prints `RWIN_ABORT reason=final` (also on an unsafe end state or a
configuration change). proc0 checkpoints (`fstart`) before the recorder start (A1).
GPIO22 and GPIO23 show no high (B8) over the supported pad interval [3, 3 + 10 ms at the row's
highest ratio] in PIO cycles: it starts where coverage starts (the first low record's sample at
cycle 4, less the 1-cycle minimum pad delay); before it only the forced-low readback of
`OP_FINAL` holds. A3's timed end applies. proc0 reads GPIO12/13 CTRL and PAD
and the published state at `fstart` and at `fend` (after that window): Blocked or Idle
(offered, EN forced), with no request in flight. A checkpoint inside the window: UNDECIDED. Then one terminal line: `RWIN_END` or `RWIN_ABORT`.

## Numeric criteria fixed before sampling

| Name | Value |
|---|---|
| Apertures | input > 6 cycles; pad > 28 cycles (HYP) |
| Input delay | d_sync 2 ± 1 cycles (DOC), d_an 0–20 cycles (HYP) |
| Period | 4R ∈ [p_lo − 2, p_hi + 2] |
| Width `matches` | ⊆ [E − 34, E + 34] cycles |
| Stamps | guard span ≤ 2 µs; links ≤ 20 ms; ρ ∈ [195, 205] per link, ρ̂ ∈ [199, 201] per row |
| R2 | settle − 1 µs (101 µs `fast`, 7,401 µs `slow`; `PwmOutput::__settle_us`) |
| Band | `fast` [settle − 1, settle + 25] µs (reported only); `slow` [settle − 1 µs, settle + R/5] |
| Coverage | `slow`: 10 φ_I bins × ≥ 2 counted `release` rows; `fast`: reported only |
| Durations | K = 8 / 4; H = 8 / 3; K2 = 16 / 4; baseline ≥ 8R cycles; final 10 ms |
| Capture | H_b = 2,097,156 cycles; T_cap 2.0 s; E = 560 / 256 words (≥ 545 / 241 needed); tail ≥ 25 ms; fill ≤ 1 ms |
| Deadlines | reference trip by T0 + 0.5 s, stimulus end by T0 + 1.7 s, inhibit trips every 2 ms |

## Outcomes

`verify.py {fast,slow} UART0 --commit HEX` judges one boot's UART0 capture against the full
40-digit commit and checks the header: image, embedded commit, declaration values, R, duties,
N0, the relocated program words, E, the time-base admission, row ids and kinds, counts. The
record grammar is in `verify.py`'s docstring: every line holding `RWIN_` must be one
well-formed, newline-terminated record (a malformed one makes the image INVALID), fields
exactly once and of their type, stamp names fixed and in order, arm ids nonzero and increasing,
`RWIN_END log_errors=0` (UART writes that failed or were dropped). A stream's `RWIN_CAP` words
are present exactly when its reclaim is `ok`.

| Axis | Values |
|---|---|
| Issuance | issued / NOT_RUN. NOT_RUN only from an intact record that the precondition refused before any output-changing call: `RWIN_REFUSED reason=no_offer|exhausted` in a release/control row, the image's setup abort (`RWIN_BOOT` then `RWIN_ABORT row=0 reason=<setup step>`), preflight `ok=0` with a condition shown failed, followed only by `RWIN_ABORT row=0 reason=preflight`, rows after an abort that names the last printed row. A missing row is UNDECIDED; a missing record inside a row, a missing preflight and any work after a refused preflight are INVALID; none is NOT_RUN |
| Integrity | valid / INVALID. Row: grammar, poison, first record, impossible chronology, clock continuity. Image: header mismatch, not exactly one terminal line |
| Predicates | PASS / FAIL / UNDECIDED per check |
| Coverage | the bins (required for `slow` only), the detector rule, `final` |

**Aggregation.** (1) A malformed record makes the image INVALID with no row verdicts. An invalid
image envelope (row order, arm ids, an abort not naming the last row, an unconfirmed cleanup
or failed reclaim not followed by its abort, the END count) makes the image INVALID; its rows'
FAILs are still published as `FAIL(envelope_invalid)`.
A missing cleanup record is INVALID; a cleanup that reports no confirmation is UNDECIDED and
must be followed by its row's `RWIN_ABORT`. (2) Otherwise any valid FAIL
makes the image FAIL. (3) Otherwise any required row UNDECIDED, NOT_RUN or INVALID, missing
required coverage (`slow`), the detector rule triggered or an unconfirmed `final` makes it UNDECIDED.
(4) Otherwise PASS, which needs exactly one `RWIN_END`.

Lines: `RWIN_VERDICT row=… kind=… issued=… integrity=… result=… counts=… checks=… reasons=… cause=…`, `RWIN_COVERAGE bins=… met=… required=… detector=…`,
`RWIN_RESULT image=… result=…`. Exit status 0 only for PASS.

## Runtime

Each row uses two offers ≥ 1 s apart: about 1.3 s, then prints about 22 kB (stamps every
10 ms, all 816 capture words; ≈ 1.9 s at 115,200 baud, with `service()` between lines). `fast`
72 rows ≈ 4 min; `slow` 47 rows ≈ 2.6 min. One cold boot per image.

## What stays open

- **The stop limit of the recorder.** The tail rule (A3, "no dropped word") cannot tell a
  heartbeat that fell due inside the stop bracket, not yet pushed when the SM stopped, from
  one heartbeat lost after the stream's last edge. The window is at most about 2,700 cycles
  (the stop bracket after SM0's stop plus the start bracket) of H_b = 2,097,156: about 0.13 %
  per stream (less for SM1), so on the order of one UNDECIDED row in every several `slow`
  runs. Such a row is untrusted and makes the image UNDECIDED by rule; there is no evidence of
  a lost word (a lost word before the last edge would misplace the check pulses by H_b, and
  `push block` never drops). Removing the ambiguity needs a stop record (each SM's X pushed
  after the stop, giving the exact stop sample); not built.
- **A trip colliding with a release** (§5 "trip と release の同時"; m4 counted at the pads) is
  a later lab. It needs: a coherent proc0 watch whose consecutive observations use guarded
  stamps and read ICSR.PENDSTSET, so that exactly one monitor ISR between two observations is
  proved; the EN rise contained in that ISR window via proc0 ↔ proc1 anchors with ratio-aware
  bounds; disjoint m4 / after / before classes, `before` meaning no detectable release over a
  race window starting at the first PREPARED publication opportunity; C1–C3 on B8 semantics
  from the first return to low; a cleanup guard after the 12 ms window; a frozen sweep count;
  and ≥ 5 valid pad-visible m4 rows with evaluable C2.
- Premise H (docs/protocol.md §11) as a general claim; lab/s1a-premises P2 tests it.
- DUTY-application latency with EN high, and whether two periods of settle are tight.
- The `max-table` image (EN plus four outputs): deferred.
- A monitor stopped inside the release window (needs test-hooks; not used).
- Which `service()` call published PREPARED: the Armed wait may call `service()` again before
  the Armed read. `RWIN_OWNER svc_armed` records the count there (P6: not below `svc_prep`) and
  the verdict reports `prep_by=labelled` (no call in between) or `ambiguous` (either call may
  have published it). R3 does not depend
  on it (its bound starts at the labelled call, which precedes any later publisher); a
  stronger association than that report is open.

**Open premises of this design:** the input delay bounds (d_an HYP, d_sync DOC); the common
start of SM0 and SM1: both are held at the gate and both leave it (`gate=3`, HW per row), but
that they leave in the same cycle is not observed (DOC); PIO and SysTick on the same clk_sys (STATIC); PWM ticks at exactly
4 cycles (DOC).

## Firmware-stage checklist

- **Deadline and terminal protocol (as built, `src/owner.rs`, `src/monitor.rs`, STATIC):**
  proc0's thread loop prints nothing and waits on nothing but its own bounded steps. The owner
  publishes `deadline_at` then `deadline_row` (release stores) at T0, and moves `deadline_at`
  after the reference trip with the store-barrier-TIMER rule above; it waits for the offer
  itself (3 s, before A1: no offer is `RWIN_REFUSED`). On expiry proc0 reports `trip(0x5d)`
  first, then publishes `fired`, and repeats the trip every 2 ms until it serves a confirmed
  cleanup; the owner acknowledges in its next wait step and then requests the cleanup. proc0
  compares the deadline again just before it disarms in the cleanup.
- **Bounds on EN, kept apart (STATIC path bounds, none measured at the pads):**
  - *product progress bound* (proc1 thread stalled): proc0's SysTick FORCEs within
    P + 2S + 2M + W of the last progress beat (P = 20 ms, S = 5 ms; docs/safety.md);
  - *monitor backstop* (proc0 SysTick lost): proc1's backstop FORCEs within
    4S + 2S + 2M' + W of the last monitor beat;
  - *owner request bound* (proc0 *thread* stalled, its SysTick alive): every owner request
    gives up 150 ms after its own TIMER sample (plus polling, interrupt and MMIO latency) and
    trips `0x5e` before returning; an unconfirmed cleanup trips it too, and the owner latches
    (no further arm);
  - *lab row deadlines* (0.5 s, 1.7 s from T0): proc0's TIMER comparison in its thread loop,
    so their latency is that loop's polling interval plus the trip path; they bound the row's
    stimulus, not the pad timing.
  The pad and interrupt latency of any of these is unmeasured (no scope on this bench). An
  unconfirmed cleanup or any abort makes both cores trip every 2 ms until reset; a timed-out
  `final` or checkpoint request also trips from the owner. `final`: proc0 publishes the
  inhibit, trips and waits for Blocked and the owner's acknowledgement before the first
  checkpoint; the owner makes no `arm_local` after it. Premises: TIMER, shared SRAM and APB
  reads complete, and the surviving core's context runs (HYP).
- **GPIO25:** the ESP32 firmware `0.9.0-rp1-hal-pulse-observer` (lab/esp32-i2c-peer) has
  GPIO25 in its input-only set (STATIC); the operator checks the version before each boot.

## Verifier and host tests (written before data)

`verify.py` holds every constant above, with the exact rules and the UART record format the
firmware must print in its docstring. `test_verify.py`
has passing and failing fixtures for each check, and these adversarial cases (its fixtures
stamp a checkpoint every 10 ms and stop them at the producer's 208-entry cap; a stretched row
whose checkpoints run out before its stop is UNDECIDED on the clock link, never FAIL: with the
cleanup at the owner's 150 ms bound after a 1.7 s stimulus, a slow row reaches it).
`test_deadline_model.py` models the deadline handoff:

- **structure:** duplicated, reordered or missing rows, markers or fields; a repeated row id;
  the wrong boot, image, commit or settings; a reused or decreasing arm id;
- **capture:** identical first `0` words from opposite initial levels; a first record other
  than the low tag; a value above N0 that is not a tag; a heartbeat tag contradicting the
  level; a dropped same-level heartbeat whose shifted end still clears T_need; poison in the
  prefix; a non-sentinel after a sentinel; no sentinel (overlength); RXSTALL at the stop; a
  record PC at the stop; completion or reclaim not confirmed;
- **clock:** a stamp split by an interrupt (guard span too long); a hidden 5 ms epoch between
  CVR reads; a link with no or two admissible k; ρ̂ outside [199, 201]; a SysTick
  reconfiguration;
- **intervals:** a pulse lost in a gap; widths at ± 34 cycles with minimum edge uncertainty; a
  high wider than W_pos on both sides (definite FAIL); a narrow high of uncertain location
  inside W_def (FAIL); a possible-only overlap (UNDECIDED); an empty or margin-only window; an
  unclosed high at the capture end; a straddling rise;
- **stimulus:** fewer than K reference pulses; a reference trip in a low; a short baseline; a
  wrong DUTY readback; a `service()` between `idle` and `prepared`; no Armed; control that
  fails to excite; an extra high in K3 ended by the cleanup; a wrong period in P2 (UNDECIDED)
  and in K4 (UNDECIDED, not INVALID); a φ_I interval crossing a bin edge or the wrap; a valid
  FAIL beside missing evidence; the longest `slow` control row within E.

**Recorder model:** a host test runs the 23 words of L on a cycle model of one PIO SM (the
gate's WAIT, JMP PIN, push block with an 8-word RX FIFO, restart that keeps the FIFO; that two
SMs leave the gate in the same cycle is the DOC premise above, not modelled; the gate record is
its per-row evidence) and checks the ledger per path, the start record, edges, heartbeats,
the origin at the gate's clear for any hold length, back-to-back edges, RX-full stalls with a
sticky RXSTALL, the fill's sentinel spacing, an RX tail ordered before the sentinel, and that
a stop at a non-record PC leaves exactly the records whose samples preceded it (a
half-assembled record only at a record or decision PC).
