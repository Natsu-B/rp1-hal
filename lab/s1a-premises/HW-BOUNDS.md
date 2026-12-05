# S1a premises (P1 SysTick, P2 store order): hardware bounds

These bounds and falsification rules were fixed before the data they judge. A bound changed
after data needs a reviewed change record. FAIL is recorded as FAIL and UNPROVEN as UNPROVEN,
never as a pass. The subject is `lab/s1a-premises` at the commit the runner records: the image,
`command.py` and `verify.py`. Only `verify.py` judges; the firmware's `fw=` fields and the
client replies' `completed` / `flagged` are not verdicts.

## 0. The UART0 bytes judged

`verify.py` reads only the chunks received **after the boot's force-boot `esp_command_end`
event** (one event, rc 0), each chunk whole. The code is the same as `booted_uart0` of
`lab/i2c-target/verify-v7.py`, and a fixture test checks by AST that they agree. No such
event, two or more, rc ≠ 0, or a byte without a receive time: FAIL. Lines of the previous
image are never judged.

## 1. Result

The last two lines of `verify.py` are `S1P_P2_FOR_S1A <meaning>` (§6) and
`S1P_VERIFY result=PASS|FAIL|UNPROVEN p1=… p2=… scmi=… faults=N scmi_line=trace|old
scmi_wall_over_30ms=N end=1`.

- result is FAIL if any verdict is FAIL **or any fault was seen**, PASS if all are PASS,
  otherwise UNPROVEN. A fault is a UART0 `S1P_PROC1_TIMEOUT`, an `S1P_* … error=` field,
  `panic`, `fault`, or a client reply with `completed=0`; it fails the boot whatever P1 says.
- **A violation is judged before a missing row**: a violation in a barrier row makes P2 FAIL
  even when other rows are missing. A missing row gives UNPROVEN only when there is no
  violation.
- The runner's rc is 0 when the result is not FAIL, nothing aborted, and the procedure
  (restore, freeze, boot ID) held. **rc 0 does not pass the premise**: the ledger's `RESULT`
  copies each boot's verdict line (`verdict=S1P_VERIFY …`), and a counted run is refused unless
  every diagnostic verdict reads `result=PASS p1=PASS p2=PASS scmi=PASS faults=0`, or a
  reason (`--not-pass-reason`, recorded at START) is given. The firmware's replies carry only
  `completed` and `flagged` (a barrier violation or a stale set-up flags row 3); the word
  `pass` appears nowhere in them.

## 2. P1: A1's SysTick exception works on hardware (both cores, `systick = true`)

clk_sys = 200 MHz (checked against `S1P_TICK_RATE clk_hz`; otherwise FAIL), TIMER = 1 MHz.
Both cores run the same rows (row 1 = proc0, row 2 = proc1). The entry delay is read from
SysTick itself: the handler's first access reads SYST_CVR, and `RVR − CVR` is the clk_sys
cycles since the exception became pending (±1).

| Row (each core) | Stimulus | Bound (all of it) | Origin of the bound |
|---|---|---|---|
| RATE | `start(&clocks, 1 ms)`; the ticks n in a window W (≥ 1 s) measured with TIMER; the entry interval (TIMER µs) and delay of every tick | W ∈ [1,000,000, 1,000,100] µs; \|1000·n − W\| ≤ 1000 + 2 + W/20,000; intervals ∈ [949, 1051] µs; longest delay ≤ 10,000 cycles (50 µs); IPSR = 15; SHPR3 byte = 0x40 (priority 2) | n: ±1 tick for the window's edge phases, 2 µs for quantising two TIMER reads, 50 ppm for the clk_sys / TIMER ratio (the PLL is an integer ×20/5, so 0 is expected, DOC/STATIC; 50 ppm is margin). Intervals: ±1 µs quantisation + the entry delays' difference ≤ J = 50 µs. J is a bound chosen here and is also the delay gate |
| PREEMPT p = 3..7 | the core's own alarm line (proc0 IRQ26, proc1 IRQ27; the alarm is not armed, only software-pended) at priority p. Its handler spins until one tick entered, for at most 3 periods (300 µs). Period 100 µs, 10 times | the tick enters inside the handler 10/10; its longest delay ≤ 200 cycles; NVIC IPR = p << 5; the spinning exception number = 16 + IRQ | 200 = exception entry 12 + vector fetch (shared SRAM) and stacking wait ≤ 30 + completion of the spinning APB read (TIMER) ≤ 50 + entry to the CVR read ≤ 30 = 122, rounded up |
| HOLDOFF p = 0, 1 | the same line's NVIC IPR set directly to p << 5 (the HAL allows only 2..7, so this is lab-only). The handler waits for the tick to pend, spins 10 µs (TIMER) from there, and checks that the tick stayed pending without entering. 10 times | held off 10/10; the held tick's delay ∈ [1,800, 2,600] cycles; IPR = p << 5; exception number = 16 + IRQ | Lower: the 10 µs wait is ≥ 9 µs at TIMER's floor = 1,800. Upper: ≤ 11 µs = 2,200 + one poll turn for pending (ICSR + TIMER reads) and the exit / tail-chain ≤ 400 |
| PRIMASK | the thread does the same wait (pending → 10 µs) under PRIMASK. 10 times | held off 10/10; delay ∈ [1,800, 2,600] cycles | as above |
| STOP | 1 ms at 100 µs, then `stop()`; the ticks in the next 1 ms and the 1 ms after | ≥ 5 ticks before the stop; SYST_CSR low 3 bits = 0; ≤ 1 extra in the first 1 ms after the stop (one already pending is allowed by the doc); 0 in the next 1 ms | the doc of `rp1_hal::systick::SysTick::stop` |
| STOP_PENDING | under PRIMASK, wait for pending, then `stop()` and restore PRIMASK | pending was seen; exactly one entry after the restore | the same doc: "An exception already pending still runs once" |
| WARM_CONTROL (proc1) | SysTick stopped, ICSR.PENDSTSET under PRIMASK, restore | pending set, exactly one entry (the control that the stimulus is a real pending) | — |
| WARM (proc1) | under PRIMASK, run SysTick at 100 µs and set PENDSTSET, record the tick count in shared SRAM and branch to proc1's reset handler (`__rp1_reset1`). After re-entry, read CSR and ICSR first, then wait 1 ms (10 periods) | CSR low 3 bits = 0; PENDSTSET = 0; the tick count at re-entry and 1 ms later = the count before the branch | rp1-rt's startup writes SYST_CSR = 0 and PENDSTCLR under PRIMASK (A1-3) |
| WARM (proc0) | **NOT RUN** (the row prints its reason): restarting proc0 restarts the platform (SCMI provider and link), which is the same as stopping the provider and is forbidden | one NOT_RUN line with its reason (none: UNPROVEN) | — |

P1 = PASS: every row of both cores within its bound, WARM proc1 and its control within theirs,
and proc0's NOT_RUN line present. Any row outside its bound: FAIL. A missing row: UNPROVEN.

**Limit of WARM**: the bench replaces RP1's image only by a power cycle (force-boot, which
resets the cores). This row is a **self warm restart** of proc1 into its own reset handler in
the same image; it shares only the carrying of core registers (SysTick, NVIC) without a reset.
It does not show the reload of another image.

## 3. SCMI keeps running (Linux side)

During each row (1 to 4), `command.py --scmi /sys/kernel/debug/clk/uart/clk_rate` reads
clk_rate every 10 ms (one read = one SCMI request; the request delta equalled the read count
in a preflight, HW 2026-11-25), with `linux-status` before and after. Each row's client records
`scmi_xfer_begin` / `scmi_xfer_end` in its own tracefs instance (`--trace-out`, clock `mono`)
and writes it to the guest's directory (NFS); the runner copies it into the boot's log.

SCMI = PASS only when all of these hold:

- (a) For each row, Linux's tracefs `scmi_xfer_begin` / `scmi_xfer_end` (recorded as in
  `lab/spi-tail/harness`) give as many begin/end pairs as the client's reads, and **every
  pair has end − begin < 30 ms**. The longest and the number over 5 ms are reported (5 ms is
  the product's target, not a bound).
- (b) `requests_after − requests_before` **=** the total of the reads (65535, saturated, is
  UNPROVEN).
- (c) Every read succeeded and returned the expected rate: the image's own clk_uart from its
  clock tree, as printed in `S1P_START uart_hz` (50,000,000 Hz for this image; HW, a preflight
  of 5 reads and a diagnostic of 15,076 reads all returned that value).
- (d) dmesg has no match of `Kernel panic|Oops:|SError|scmi.*(failed|timed out)|Timeout
  waiting for a free TX channel`, and both cores are Running.
- (e) proc0's longest PRIMASK window (`S1P_MASKED max_cyc`, all rows) ≤ 400,000 cycles.
- (f) The wall-clock time of a read (one open + read + close) is not a bound but is kept:
  `over_30ms` and `S1P_SCMI_SLOW` go into the verdict as `scmi_wall_over_30ms=N`. A read of
  30 ms or more may be called "Linux-side" only after `verify.py` finds exactly one transfer
  in the (a) trace inside it, under 30 ms. Any such read that cannot be matched: SCMI = FAIL.
- **A boot without the trace keeps the original line (each read < 30 ms)**; it never falls
  back to anything weaker.

Implementation: `judge_scmi` in `verify.py`. The (a) pairs are keyed by (pt, msg_id, seq,
transfer_id) and need status 0. The (f) match: each slow read's interval [mono, mono + ms]
(±0.5 ms) holds exactly one transfer, and that transfer is under 30 ms. If even one row lacks
its trace, the original line applies: per row `S1P_SCMI reads ≥ 1 errors = 0 max_ms < 30`,
`requests_after − requests_before ≥ the total of the reads`, dmesg (the (d) pattern), both
cores Running. A counter at 65535 (saturated) is UNPROVEN.

## 4. P2: the store-order premise of the gate model

### 4.1 The premise, exactly (from the model and the code)

docs/protocol.md §11 states premise **H**: an APB readback completes the core's own stores,
and the two cores' APB stores are seen in readback order; the whole m4 argument rests on it.
The gate model (`rp1-proto/src/safety/tests/gate_model.rs`) assumes:

- **H1** One core's stores reach each destination (shared SRAM; APB = IO_BANK0 and PADS_BANK0)
  in program order (the model's store FIFO of depth 2 per core and destination). The order
  between an SRAM store and an APB store is not guaranteed without a DSB, a readback or a load
  of the same destination between them.
- **H2** When an APB readback (a load of that core's IO_BANK0 / PADS) returns, **all** of that
  core's earlier APB stores have landed (`Io::read_reg` in `rp1_proto::safety::gate`: "it
  completes after the core's earlier register stores"; the model's `read_reg` drains the APB
  FIFO only). The readback of EN's single CTRL word also completes the PADS and other pins'
  CTRL stores before it (FORCE reads back EN's one word only).
- **H3** After a DSB, all of that core's earlier stores have landed (the model's `dsb` drains
  both SRAM and APB). The gate's code relies on a DSB only after SRAM stores (t2, and the fault
  path); after APB stores it always puts a readback first. **The premise is therefore "APB by
  readback, SRAM by DSB". Completing APB stores by a DSB alone is not part of the premise**
  (MP_AS_DSB is an information row).
- **H4** A landed store is visible to both cores' next accesses. One word or register holds one
  value (the model's `w.sram` / `w.regs`). When both cores write the same register, the value
  that landed last stays, and a readback returns it.

The m4 argument (docs/protocol.md §11) rests on the forbidden outcome of the R shape that
combines these. Reporting core X: `STR LATCH (SRAM)`; `DSB`; `STR CTRL(EN) = FORCE`;
`LDR CTRL(EN)`. Watching core Y: `STR CTRL(EN) = RUN`; `LDR CTRL(EN)`; `DSB`; `LDR LATCH`.
**Forbidden: the CTRL(EN) that stays last is RUN, and Y's LATCH load returns the old value.** A
fault (STATE → DSB → FORCE) has the same shape. m3 → m5 (`PERMIT = A` after RUN's readback and
a DSB) is the MP shape from APB to SRAM.

### 4.2 Rows (each in two directions: dir=01 X = proc0, Y = proc1; dir=10 X = proc1, Y = proc0)

Words: GPIO12's CTRL (0x400d0064) and PADS (0x400f0034), and marker[X] and flag[X] in shared
SRAM (written by X only). Before each trial proc0 writes CTRL = NEUTRAL and PADS = 0x56, reads
both back, and after a DSB publishes the trial number k. Both cores start together under
PRIMASK on one shared word, and each plays its role after its own delay.

**The roles are hand-placed assembly** (`src/roles.rs`, ISRAM): every address and value is in a
register beforehand, and the accesses under test are adjacent instructions. Y reads all the
words it watches back to back on every poll and compares afterwards. `check-roles.py` reads
every role's body and the common prologue (up to the stamp) back from the ELF and compares
them (in CI's firmware stage and a fixture test). Each row reports the instructions left
between its two accesses under test (`gap_x_insn` / `gap_y_insn`) and X's measured body cycles
(`x_cyc_min/max`, the two stamps included).

| Shape | Row | X (writes, instructions adjacent) | Y (observes, instructions adjacent) | Violation | Instructions left X / Y |
|---|---|---|---|---|---|
| SA (t2, fault) | MP_SA barrier | marker = k; DSB; CTRL = FORCE | reads CTRL and marker back to back until CTRL = FORCE | saw FORCE with marker ≠ k | 1 (DSB) / 0 |
| | MP_SA_CTL control | marker = k; CTRL = FORCE | same | same | 0 / 0 |
| | MP_SA_SWAP gap-0 row | CTRL = FORCE; marker = k | same | same | 0 / 0 |
| AS (m3 → m5, PADS → CTRL) | MP_AS barrier | PADS = 0x57; CTRL = RUN; LDR CTRL; marker = k | reads marker, CTRL and PADS back to back until marker = k | saw the marker with CTRL ≠ RUN or PADS ≠ 0x57 | 1 (readback) / 0 |
| | MP_AS_CTL control | no readback | same | same | 0 / 0 |
| | MP_AS_SWAP detector | marker = k; PADS; CTRL | same | same | 0 / 0 |
| | MP_AS_DSB information | a DSB instead of the readback | same | same (outside the premise) | 1 / 0 |
| AF (the gate's FORCE order) | MP_AF barrier | CTRL = FORCE; PADS = 0x57; LDR CTRL; marker = k | reads **marker, PADS, CTRL** in that order (`s1p_y_mp_af`, the reverse of X's store order) | saw the marker with CTRL ≠ FORCE or PADS ≠ 0x57 | 1 / 0 |
| | MP_AF_CTL control | no readback | same | same | 0 / 0 |
| | MP_AF_SWAP detector | marker = k; CTRL; PADS | same | same | 0 / 0 |
| R (m4 against t1 to t4) | R barrier | marker = k; DSB; CTRL = FORCE; LDR CTRL | CTRL = RUN; LDR CTRL; DSB; LDR marker | final CTRL = RUN and marker ≠ k | 1 / 2 (readback, DSB) |
| | R_CTL control | no DSB | no readback, no DSB | same | 0 / 0 |
| | R_SWAP gap-0 row | as R | LDR marker; CTRL = RUN; LDR CTRL (adjacent) | same | 1 / 0 |
| | R_SWAP_GAP detector | as R | LDR marker; 64 turns; CTRL = RUN | same (checks the classification) | 1 / 3 |
| | R_SWAP_G16 detector | as R | LDR marker; 16 turns; CTRL = RUN | same (resolution) | 1 / 3 |
| SA detectors, AF resolution | MP_SA_SWAP_G16 / _G64 detector | CTRL = FORCE; 16 / 64 turns; marker = k | as MP_SA | same | 3 / 0 |
| | MP_AF_SWAP_G16 / _G64 information | marker = k; 16 / 64 turns; CTRL = FORCE; PADS | as MP_AF | same | 3 / 0 |
| EV (released by an event) | EV barrier | marker = k; DSB; CTRL = FORCE; LDR CTRL; flag = k; DSB; SEV | reads flag, CTRL and marker back to back until flag = k (WFE between polls) | saw the flag with CTRL ≠ FORCE or marker ≠ k | 1 / 0 |
| | EV_CTL control | no DSB, no readback (also before SEV) | same | same | 0 / 0 |
| | EV_SWAP detector | flag = k; SEV; marker = k; CTRL = FORCE | same | same | 1 (SEV) / 0 |

The final CTRL is read by proc0 after both cores have finished (each with a readback and a
DSB) and a further 200 turns. R also records X's readback value. An R readback (X: after
FORCE, Y: after RUN; R_CTL reads none) that is neither FORCE nor RUN counts as `rb_other`; one
is enough for P2 = FAIL (it breaks H2 or H4). Each row also reports Y's body cycles
(`y_cyc_min/max`).

Zero instructions left means adjacent. In cycles, two adjacent stores are apart by at least
the time the first store's bus transfer takes (tens of cycles for APB, **HYP**); nothing below
that is possible. `S1P_LAT` and `x_cyc` report that floor as measured. `S1P_LAT` is ISRAM
assembly (`s1lat_measure`) with the other core in WFE: each sequence, after a DSB, between two
SysTick reads, 64 times, min..max (the difference including both reads): stamps (empty),
apb_read, apb_store, apb_store_readback, sram_read, apb_store_sram_read, apb_read_sram_read,
sram_store_sram_read. The fine table branch, the sled (three 32-bit instructions) and stamp 0
sit at word-aligned addresses (a branch to a 32-bit instruction at an odd halfword costs one
more cycle, which would make fine 0 and 1 equal; `check-roles.py` checks the alignment).

**Phase**: from step o ∈ [−128, 128] and repetition r, proc0 is delayed behind proc1 by
c = 5o/2 + (r mod 2) cycles (proc1 behind proc0 when negative; ±321 cycles, 2.5 cycles per
step). Only the delayed core waits 2 + |c| / 4 turns (a turn is 4 cycles) and |c| mod 4
single-cycle instructions (a sled entered by a fixed-cost table branch); the other waits 2
turns. A dither v ∈ [−32, 31] cycles taken from the trial number is waited by proc1 when
positive and by proc0 when negative, so the same c does not always give the same phase.
Right before its body each core reads **its own SysTick** (free-running during P2, no
exception, on the private PPB bus, not the shared bus): stamp 0. The two SysTicks differ by a
constant during a group, so d = stamp(proc0) − stamp(proc1) is the real phase plus a
constant. At the start of a group, 63 calibration trials without a body (o = 0, fine = 0) give
the median c0, the zero phase, and every trial's d − c0 is counted in 1-cycle bins over ±320
cycles. Trials: 257 steps × 192 = **49,344 per row and direction**, 44 rows. Each row also
prints its phase histogram ([−200, 200] in 1-cycle bins, `S1P_PHASE_HIST`) and proc0's PRIMASK
windows, longest, total and elapsed (`S1P_MASKED`, duty in ppm), reported only.

### 4.3 Pass and falsification rules (per shape S ∈ {SA, AS, AF, R, EV} and direction)

In this order:

1. **FALSIFIED**: a barrier row with ≥ 1 violation (even when other rows are missing). P2 =
   **FAIL**. The row prints the violations' phase range and first trial. A stale trial set-up
   (`setup` ≥ 1, a break of MP_AS with readback and DSB) is also P2 = FAIL.
2. **MISSING**: one of the shape's records is absent: the `S1P_ORDER` line of its barrier,
   control and detector rows (for SA and R both gapped rows and the gap-0 row), the barrier's
   outcome line (`S1P_ORDER_MP`, for R `S1P_ORDER_R`), or the `S1P_PHASE` line of its barrier
   or control row.
3. **INVALID**: a barrier row with lost ≥ 1 or too little outcome coverage (MP / EV: fewer than
   1,000 trials in which Y saw the state without the later store at least once; R: fewer than
   100 of any of fo, fn, un (every combination of landing order and overlap), or a final CTRL
   other than FORCE / RUN), a trial count ≠ 49,344, or a detector that never fires.
   **Detector rule**:
   - AS and EV: the gap-0 reversal.
   - AF: the gap-0 reversal with the role whose Y reads marker → PADS → CTRL.
   - SA and R: the gap-0 row is kept and reported; the judgement uses **the smallest gapped row
     that fired** (G16, else G64). If none fires: INVALID.
   - A shape judged with a gapped detector carries a resolution: `UNPROVEN(res=N)`, N = the
     difference (cycles, measured) between the minimum `x_cyc` (for R: Y's stamp difference)
     of that row and of the gap-0 row. Meaning: "this Y role (back-to-back reads by the other
     core over the same bus) detects reversals of N cycles or more, and the control did not
     fire. This row says nothing about reorderings shorter than N." The conditions of PROVEN,
     FALSIFIED, UNCOVERED and P2 = PASS do not change (PASS needs every shape's control to
     fire). `UNPROVEN(res=N)` is not a pass and is treated as UNPROVEN in §6.

   Implementation: SA's detector is MP_SA_SWAP_G16, else MP_SA_SWAP_G64 (the gap-0 MP_SA_SWAP
   is reported), res from the x_cyc_min difference. R's is R_SWAP_G16, else R_SWAP_GAP (64
   turns), res from the y_cyc_min difference (the gap-0 row is R_SWAP). AF's is MP_AF_SWAP
   (observer `s1p_y_mp_af`). MP_AF_SWAP_G16 / _G64 are information rows.
4. **UNCOVERED (phase coverage)**: in a barrier or control row, some 1-cycle bin of
   d − c0 ∈ [−200, 200] holds **fewer than 16** trials. Why 16: a bin averages about
   49,344 / 700 ≈ 70 trials. A violation that occurs with probability q per trial inside one
   bin is missed by 16 trials with probability (1 − q)^16 (< 5 % for q = 17 %); a window of 3
   bins or more holds ≥ 48 trials, < 5 % for q = 6 %. ±200 covers the roles' lengths (tens to
   about a hundred cycles) and the difference of the starts.
5. **PROVEN**: all of the above passed, and **the control row shows ≥ 1 violation**.
6. **UNPROVEN**: the control row shows no violation.

P2 = PASS only when all 10 (5 shapes × 2 directions) are PROVEN, every row of §4.2
(information rows included) has its `S1P_ORDER` line in both directions, and
`S1P_ORDER_END … completed=1` is present. FALSIFIED, a stale set-up or an R readback counted
in `rb_other`: FAIL. Anything else: UNPROVEN. The boot's result also turns a P2 PASS into
UNPROVEN when `S1P_END` is missing or a client row has no `S1P_REPLY`.

### 4.4 Pins (which row drives what, and why it is safe)

- Only GPIO12's CTRL and PADS are written (all P2 rows and the set-up). Values: NEUTRAL =
  0x8005 (SYS_RIO, OEOVER disable = input), RUN = 0x5 (SYS_RIO, RIO OE 0 = input), FORCE =
  0xe005 (OUTOVER low, OEOVER enable = **drives low**). PADS = 0x56 / 0x57 (IE, 4 mA,
  pull-down, Schmitt, OD = 0; they differ in SLEWFAST only).
- GPIO12's net: GPIO12 —1 kΩ— GPIO22 (permanent), ESP32 GPIO4 (input, observer) and ESP32
  GPIO25 (on the GPIO22 side, input). proc0 declares GPIO22, makes it an input at start and
  never writes it again (reported in `S1P_START ctrl22=`). The runner's preflight confirms the
  ESP32 observer pins are inputs (`obs_pins`, every pin `oe=0`). **GPIO12 is the only pin on
  this net that can become an output**, and it drives low (FORCE) or not at all. No two outputs
  share the net.
- GPIO13 / GPIO23 (the other loopback), GPIO2/3 (the ESP32's I²C), GPIO7 to 11, GPIO14/15 and
  GPIO18/19 (the ESP32's boot control) are not touched.
- P1 touches no pin (SysTick, NVIC, and the pending bit of the alarm lines; the alarms are not
  armed and their interrupt enables are cleared).
- Nothing forbidden is used: no watchdog reset (0x40154000 bit 31), no stop or removal of the
  provider, no OTP, no high drive of nRPIBOOT / pwr_boot from the ESP32. proc1's warm restart
  is proc1's own branch; it neither resets anything nor stops the provider.

## 5. Abort rules (runner)

- No boot unless every preflight holds: carrier, dnsmasq, serial ports unused, ESP32 status =
  release, observer pins inputs, the TFTP reference tuple, disk ≥ 1.5 GiB.
- If a row's client does not print `S1P_REPLY row=R completed=1 flagged=0|1` (timeout, a
  refused page, the firmware unable to finish a group = completed=0, a client that does not
  run), the boot's remaining rows are skipped and the runner goes to stop, verify and restore.
  That boot has rc ≠ 0 whatever the verdict. `flagged=1` continues; `verify.py` judges it.
- During P2 both cores give up a PRIMASK wait after 2 ms (if proc1 stops, proc0 returns within
  2 ms).
- Client deadlines per row: rows 1, 2 and 4 90 s, row 3 (P2) 600 s, row 255 30 s.
- At the end the runner always restores TFTP from its backup and confirms the normal OS's
  check (`REALOS_CHECK_RESULT=PASS`) and the ESP32's `nrpiboot=release pwr_boot=release`.
- A diagnostic is one boot; a counted run is two boots (the same packages and the same frozen
  procedure). A counted run needs the diagnostic's rc 0, a pushed HEAD, and every diagnostic
  verdict PASS (otherwise a recorded `--not-pass-reason`).

## 6. What each P2 result means for S1a (decided before data)

- **FAIL** (a barrier violation, a stale set-up): redesign the gate's store order before S1a.
- **UNPROVEN** (a control that never fires, or a shape INVALID / UNCOVERED / MISSING): not a
  pass. S1a may start only if it carries the premise as **H** (unproven on hardware) in every
  guarantee row that rests on m4, keeps the pin audit (docs/protocol.md §11) as a mandatory
  independent exit, and has the bus-structure argument written up and reviewed separately. The
  row stays open for a stronger measurement.
- **PASS**: only when every shape is PROVEN in both directions (the control fires, the barrier
  silences it).

`verify.py` prints this meaning in the `S1P_P2_FOR_S1A` line.

## 7. Known deviation (stated before data)

During P2 proc0 holds PRIMASK for each trial (usually about 10 µs). The total in any 10 ms is
expected to exceed the 2.5 ms of docs/interrupts.md ("SCMI の処理時間と占有") (**HYP**). The
intervals are short, so the SCMI response (30 ms) is expected to be unaffected; the SCMI
judgement (§3) checks that.
