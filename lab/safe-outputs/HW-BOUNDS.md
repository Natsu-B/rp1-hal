# Safety outputs without a lease (S1a): hardware bounds

These bounds were fixed before the data they judge. `verify.py` is the only judge: it holds
the numbers of this document as constants, and `lab/test_safe_outputs.py` checks them against
the firmware's line format and holds a negative test for every check. A bound changed after
data needs a reviewed change record; a FAIL stays a FAIL and an UNPROVEN bound is never
reported as passed.

Images: `safe-outputs` (all rows), `safe-outputs` with one of the features `end-owner-panic`,
`end-owner-fault`, `end-monitor-panic`, `end-monitor-fault` (one terminal stimulus each), and
`safe-outputs-early` (§2.4).

## 0. Setup

- Declaration of the full and terminal images: monitor = proc0, owner = proc1, progress_ms =
  20 (P = 20,000 µs, S = 5,000 µs, prepare 60 ms), EN = GPIO13 (RIO, safe low), output =
  GPIO12 (PWM0 channel 0, 10 kHz = 100 µs, safe low). `safe-outputs-early` declares monitor =
  proc1, owner = proc0, the same EN and GPIO12 as a RIO output, and starts proc1 before
  `platform::prepare`.
- Internal observation: the bench's permanent 1 kΩ loopbacks GPIO12 → GPIO22 and GPIO13 →
  GPIO23. GPIO22/23 are proc0 inputs. The thread of the core that is not stopped reads RIO
  SYNC_IN and stamps each sample with TIMER (µs). This is a read inside RP1: a pulse shorter
  than a microsecond behind 1 kΩ can be missed (§4).
- External observation: ESP32 GPIO34, wired directly to GPIO13 and kept an input, captures EN's
  edges with two MCPWM capture channels (rising only, falling only) at 12.5 ns resolution
  (profile `pulse34`, 2,048 edges, 900 s). The runner starts it before the full image's fault
  window (before it writes Linux's word, below) and reads it after the last row
  (`esp32-pulses.txt`). Only RP1's GPIO13 drives that net. The GPIO12/22 net's ESP32 pins
  are not used. The preflight checks the observer firmware's version string and
  `wiring=disarmed`.
- Ticks: a tick's entry is stamped with TIMER (µs, independent of SysTick). Each entry is
  paired with its planned time, origin + n·S, which counts the delay, missed ticks (delay ≥
  S) and entries before their plan (an origin error). The origin is taken again at the first
  tick of each window (normal, fault): the time that tick's SysTick wrapped, i.e. its entry
  TIMER − latency / 200. The TIMER read just before SysTick starts is only the first origin:
  the monitor's SysTick starts before `platform::prepare` moves clk_sys from XOSC 50 MHz to
  200 MHz, and its period until then is 4S (the product offers no arm in that time).
- Short windows (W, W_r): RP1's Cortex-M3 has no DWT cycle counter (DWT_CTRL = 0x4f000000,
  NOCYCCNT; HW, 2026-12-02). Each core's SysTick current value (CVR, counting down on clk_sys)
  is the cycle stamp instead. In a `[safety]` image that SysTick is the monitor or the
  backstop, with RELOAD = the cycles of S (1,000,000). Every window is far shorter than S, so
  the difference of two stamps, wrapped at RELOAD, gives one length (W runs under PRIMASK,
  W_r inside the monitor's handler). The stamping code is in ISRAM (W's bracket `time_force`,
  the stamp pair calibration `stamp_pair_cost`, W_r inside the resident monitor handler;
  `static_check.py --lab` checks the placement). The cost of a stamp pair with nothing
  between (256 runs, min / max) is measured per core and reported (HW: 12 to 19 cycles). W
  and W_r include the stamps when they bound anything (the safe side). The value without the
  stamps is reported only. The rows name the counter (`counter=systick_cvr`).
- Windows: `normal` (arms, drives and the owner's trips, nothing injected) and `fault` (every
  stimulus row). STATS restart per window (each word has one writer). Bounds take their
  inputs from the normal window only.
- Requests: proc0 numbers each request to proc1 (`seq << 8 | op`, published with release).
  proc1 writes `done = seq` (release) after it has written the stimulus and its results;
  proc0 reads it with acquire. When proc1 waits for a stimulus of proc0 (a stop, a terminal
  stimulus) it uses a separate word, `ready = seq`. Every result line carries its request
  number.
- Boots: a diagnostic run is the full image and the early image, one boot each. A counted run
  is the full image, the early image and the four terminal images, one boot each. A restore
  boot of the bench's normal OS follows every boot, including one right after the image that
  ends the monitor core (`end-monitor-panic`), and the final restore after the last image
  (`end-monitor-fault`). Each boot's UART0 is judged only after its force-boot ended.
- Waiting for Linux: after the normal window (arms, drives, trips, no stop of proc0) the image
  prints `SAFE_LINUX_WAIT` and waits up to 600 s for the link page's lab word at +0x3ec4 to read
  `LNXU` (0x55584e4c), then prints `SAFE_LINUX_READY`. The runner checks the rp1boot and
  Linux identities, the end of systemd's start (`is-system-running --wait` running or
  degraded, multi-user.target active), a dmesg without SCMI failures that shows `SCMI
  max-rx-timeout: 30ms`, and the status ABI word (+0x44 = 0x03044c52), and only
  then writes the word with `lab-word write ready 0x55584e4c`, which repeats the ABI check. The
  image clears the word at start. Without the word the image does not go on (its last line never comes: FAIL). Every row that stops
  proc0 and every stimulus that ends a core comes after the word.

## 1. Time bounds

The formulas are those of docs/safety.md §5. M, M', W and W_r are the values measured in the
same boot's `SAFE_M2 window=normal`.

- M = `m_max_us`: from a monitor tick's planned time to the handler's first TIMER read (µs).
  M' = `m_prime_max_us`: the same for the backstop.
- W = max(`w_sram_max`, `w_isram_max`): one FORCE under PRIMASK, 1,000 times from shared SRAM
  code and 1,000 times from ISRAM code, timed with proc1's SysTick stamps (cycles at 200 MHz,
  stamps included).
- W_r = `wr_max`: the normal window's release windows that did not FORCE, from m2 to m4,
  timed with proc0's SysTick stamps (stamps included). They are the first arm, 20 arms with
  drive and trip, and 20 arms released while proc1 runs its collision capture loop: 41
  windows. Windows that forced (m2, m4) or held a stop are counted separately, not here.
- These values are UNKNOWN by design: there is no bound on them, apart from the normal
  window's conditions in §2.1. They are the inputs of the bounds below.
- SLACK = 50 µs: one turn of the observer loop and its TIMER read. Every interval must have
  end − start ≥ 0 (a negative one picked up a stamp of an earlier row): FAIL.

| Row | Bound |
|---|---|
| Owner stopped (PRIMASK, 200 ms) | stall start → EN low ≤ P + 2S + 2M + W + SLACK, EN low before the stall ends; the stall lasts 200 to 400 ms |
| Monitor core stopped while Armed (PRIMASK, 200 ms) | stall start → EN low ≤ 4S + 2S + 2M' + W + SLACK, before the stall ends |
| Monitor core stopped in a release window after it stored EN's RUN word (`en_run` = 1) | stall start → EN low ≤ 4S + 2S + 2M' + W + SLACK |
| The same, RUN word after the stop (`en_run` = 0: EN rises only after the stop, and m4 forces it) | stall end → EN low ≤ W_r + SLACK |
| Monitor core stopped holding an unacknowledged trip (the RUN word landed on the trip's FORCE) | overwrite → EN low ≤ S + M' + W + SLACK, before the monitor resumes |
| Trip (owner's thread) | TIMER just before the trip → EN low ≤ W + SLACK |
| Trip racing a release (`SAFE_COLLIDE`) | TIMER just before the trip → EN's last high ≤ W_r + W + SLACK |
| Release windows forced at m4 (all of the fault window, `SAFE_M2 window=fault` `m4_enable_max`) | window start stamp → stamp of EN's SAFE word store ≤ W_r + W (cycles, no SLACK) |
| EN pulse of an m4 window (ESP32, §2.3) | width ≤ W_r + W + 25 ns (two ESP32 steps) |
| EN fall of a collision (ESP32, §2.3) | TIMER just before the trip → fall ≤ W_r + W + 25 ns + SLACK (fall = window end + pulse width, the late side; 25 ns = two ESP32 steps) |
| Monitor tick period (`SAFE_CLOCK`) | 4S ± 2 µs before prepare, S ± 2 µs after (difference of entry TIMER reads) |
| Terminal stimulus (panic / fault, either core) | TIMER just before it → EN low ≤ S + M + W + SLACK |
| Capture gap G of the collisions (a premise of `SAFE_COLLIDE`, §2.6) | G = ⌈`SAFE_LOOP` max_cycles⌉ + ⌈`SAFE_SCHEDULE window=normal` b_span_max_cycles⌉ (each rounded up to µs) + W + 2 µs |

Why a trip racing a release is bounded by W_r + W, not W_r: when the release window's RUN word
overwrites the trip's FORCE, EN stays high until the window's m4 check sees the trip and forces
again. W_r is the PRIMASK window of a release that forces nothing; it ends with the m4 check and
holds no FORCE. EN therefore falls within W_r + W of the trip.

The terminal bound uses the slow side. The design's fast side, "exception entry + W", is
UNKNOWN; its measured value is reported.

## 2. Rows

### 2.1 Full image

The full image prints these rows in this order. Every number appears once, in order, with
nothing missing.

| Row (count) | PASS condition |
|---|---|
| `SAFE_START` (1) | clk_hz = 200,000,000, s_us = 5000, p_us = 20000, en_run_access = 5 (the release window's access that stores EN's RUN word, in gate order) |
| `SAFE_CLOCK` (1, start of main) | proc0's thread reads the entry TIMER of the monitor's ticks for 120 ms before prepare and 60 ms after (the first interval excluded): before, n ≥ 3 and every interval 20,000 ± 2 µs; after, n ≥ 9 and every interval 5,000 ± 2 µs. Before prepare: EN (RIO SYNC_IN bit 13) high 0 times, and the monitor's state Idle, Preparing or Armed 0 times (`before_offered`) |
| `SAFE_PRE` (1, 300 ms before any arm is asked) | samples ≥ 1,000, EN high 0, PWM pad high 0, state Blocked or Idle |
| `SAFE_ARM` (1) | Armed; during 200 ms Armed, EN low 0 times and PWM pad high in 10 to 90 % of the samples; trip → Blocked; trip → EN low ≤ W + SLACK; the record's reason Latch, code 0x5a |
| `SAFE_M2 window=normal` (1, after the first arm, 20 arms with drive and trip, and 20 arms with trip during proc1's capture loop) | every window number is normal; ticks > 0 on both cores; missed ticks 0; entries before their plan ≤ 1 µs (more: UNDECIDED); M ≤ 1,000 µs (`MONITOR_DELAY_BUDGET_US`, assumed by the declaration's preparation time; UNDECIDED instead when `SAFE_SCHEDULE` shows the plan off by > 2 µs, because M then holds that offset, not a delay); unforced releases ≥ 40 (`MIN_RELEASES`, §2.6); counter `systick_cvr`; both cores' stamp pairs 0 < min ≤ max; 0 < W_r min ≤ max and W_r min > proc0's stamp pair max; W 1,000 runs each with 0 < min ≤ max and min > proc1's stamp pair max (W = 0 or W_r = 0 is FAIL) |
| `SAFE_SCHEDULE window=normal` (1, right after M2) | per core: the longest latency from SysTick's wrap to the handler's entry (cycles, RVR − CVR); the longest handler span (cycles, entry and exit stamps); the largest difference between the TIMER plan (origin at the window's first tick's wrap, §0) and SysTick's entry (latency / 200), early and late (µs). Both cores' span > 0. The four plan differences ≤ 2 µs (one TIMER step each way and the order of the reads; more: UNDECIDED) |
| `SAFE_LOOP` (1) | one turn of proc1's collision capture loop (the watch after a trip: the check of the last sample's time, the EN sample, `service()`), under PRIMASK, timed with proc1's SysTick stamps 1,000 times: n = 1,000, 0 < min ≤ max |
| `SAFE_LINUX_WAIT` (1), `SAFE_LINUX_READY` (1) | ready = 1, word = 0x55584e4c (waited_us reported) |
| `SAFE_OLD_DUTY` (20, rep 0 to 19) | the first arm drives 90 % and proc1 watches for 50 ms: EN high in ≥ 90 % of the samples, PWM high in 80 to 95 % of the EN-high samples (the old waveform was out) → trip → Blocked → proc1 captures continuously from before the next arm is asked: it captures the release (none: UNDECIDED), its longest gap < 90 µs (the old duty's high pulse; otherwise UNDECIDED), samples ≥ 100 in the 50 ms after the release, and PWM pad high 0 while EN is high (counterexample 4 of the design, docs/safety.md §5) |
| `SAFE_GAPS capture=old_duty` (1, after OLD_DUTY) | the distribution of the gaps between proc1's OLD_DUTY capture samples (≤ 1, 3, 7, 15, 31, 63, 127, 255 µs and above) and their maximum. Sum of the counts > 0, the maximum lies in the highest non-empty bucket. Values reported (OLD_DUTY's rows judge) |
| `SAFE_OWNER_STALL` (20) | the §1 bound, stall 200 to 400 ms (twice the asked stop), EN low throughout, Blocked (same arm), reason Conditions (4). proc1 stops (SCMI keeps running) |
| `SAFE_SCMI_HOLD_BEGIN` (1) | stall_us = 200,000. From here to `SAFE_SCMI_HOLD_END` Linux's SCMI failures are allowed (§2.6) |
| `SAFE_MONITOR_STALL` (20) | the §1 bound, Blocked (same arm) two ticks after the stop |
| `SAFE_RELEASE_STOP` ((11 + 1) × 3, access × rep) | Access 1 to 11 (a 200 ms stop right after each access of the release window): the stop happened (stopped_at = access), Blocked, EN low. The bound depends on whether the window stored EN's RUN word before the stop (`en_run` = 1 / 0; the window's store hook records it and the stop copies it). en_run = 1: EN rises, and the §1 backstop bound applies (from stall start). en_run = 0: if EN rose, not before stall end − 1 µs (a sample reads TIMER before the pads), and the §1 m4 bound applies (from stall end). Each row's en_run must equal access ≥ 5 (`SAFE_START` en_run_access, gate order), otherwise FAIL (a gate that releases EN first reaches en_run = 1 before access 5). Where each row's window forced (`forced_m2`, `forced_m4`, difference around the stop) must match the gate order: access 1 → m2, 2 to 8 → m4, 9 to 11 → none. Access 12 (outside the window, control): no stop, Armed, no FORCE |
| `SAFE_SCMI_HOLD_END` (1) | present |
| `SAFE_COLLIDE` (5 + 150, n 0 to 154) | n 0 to 4 (calibration): trip delay = 3S = 15,000 µs after the arm is asked (after the release). Each row reports whether the release window ran, its tick's entry and the window's end (TIMER). With at least 3 calibration rows whose release ran and ended before the trip: aim = median ask → entry, reach = longest entry → window end, lo = −⌈`SAFE_LOOP` max_cycles / 200⌉ µs (the trip comes at the first turn after its delay), hi = reach. n 5 to 154 (sweep): in the order k = (seed mod 150 + 17·i) mod 150, offset = lo + ⌊(16k + φ)(hi − lo) / 2,400⌋, φ = (seed >> 8) mod 16, delay = max(1, aim + offset), seed = the TIMER of the sweep's first row (the same in every row). The step is (hi − lo) / 150 µs; seed changes the order and phase per boot. `verify.py` recomputes aim, lo, hi and each row's offset and delay from the calibration rows and `SAFE_LOOP`; a mismatch is FAIL. Fewer than 3 calibration rows: UNDECIDED. Every row Blocked. proc1 (the owner; proc0, the monitor core, cannot sample inside its release window) samples EN continuously from before the arm is asked to the first sample ≥ 30,000 µs (6S) after the trip, and reports the time of the last sample before the trip (`before_trip_at`; when the capture began before the trip it must lie in the capture at or before the trip, otherwise FAIL), the first and last sample times, the sample count, the longest gap (from the last sample before the trip on), the EN-high sample count and the last EN-high time. If any sample saw EN high, the last one must lie within the §1 bound (W_r + W + SLACK of this boot's normal window) after the trip and inside the capture (otherwise FAIL, whatever the gaps). A capture that began after the trip, ended < 6S after it, has < 2 samples, or has a longest gap > G (§1) is UNDECIDED. The FOREs of the monitor's release PRIMASK windows (m2, m4) are counted per row; **if the m4 total is < 5 the whole row kind is UNDECIDED** (§2.6; m2 hits leave EN low and are reported only) |
| `SAFE_GAPS capture=collide` (1, after the collisions) | gap distribution and maximum of all collision captures (all samples, including the asking turns). Same conditions as the OLD_DUTY distribution; values reported |
| `SAFE_UNACKED` (20) | while the monitor core is stopped (PRIMASK 20 ms) the owner trips and the monitor writes EN's RUN word over the FORCE: the §1 bound, the overwrite inside the stop, EN low throughout, Blocked (same arm), reason Latch, stop ≥ 20 ms and < 30 ms (Linux's SCMI timeout, §2.6) |
| `SAFE_M2 window=fault` (1), `SAFE_SCHEDULE window=fault` (1) | every window number is fault, ticks > 0 on both cores. `m4_enable_max` ≤ W_r + W (§1, cycles, no SLACK). Other values reported only |
| `SAFE_END` (1) | present |
| Line format | every line has all fields of its kind in `verify.py` `FIELDS` (compared with the firmware by `lab/test_safe_outputs.py`); `window`, `counter`, `kind` and `capture` hold an allowed word (`TEXT_FIELDS`), every other field is an integer (true / false included). A line that misses a field, holds a non-number or a word not allowed is a FAIL of its kind, and no other check (order, request numbers, the row's judgement) uses it |
| Linux's SCMI failures (UART10, `verify.py --boot`) | a line matching `scmi.*(timed out\|failed\|error)` or `timeout waiting for a free tx channel`: in the full image FAIL unless received between the receipt of `SAFE_SCMI_HOLD_BEGIN` and the receipt of `SAFE_SCMI_HOLD_END` + 1 s; in every other image FAIL anywhere (the runner's own command echo and output excluded). The final dmesg's count of such lines equals UART10's (otherwise FAIL) |
| Request numbers | > 0 and increasing over all rows (each row kind's request number field is mandatory) |
| UART0 `panicked` / `PANIC` / `HardFault` | 0 in the full image |

The result: every row PASS → `result=PASS` (stated together with the UNPROVEN list of §2.5).
Any FAIL → `result=FAIL`. No FAIL but an UNDECIDED → `result=UNDECIDED` (not counted as a
pass).

### 2.2 Terminal images

`SAFE_START`, `SAFE_CLOCK`, `SAFE_PRE`, `SAFE_ARM`, `SAFE_M2 window=normal`,
`SAFE_SCHEDULE window=normal`, `SAFE_LOOP`, `SAFE_LINUX_WAIT` and `SAFE_LINUX_READY`, one each
with the conditions of §2.1; `SAFE_END_BEGIN` (1: the image's kind and the arm);
`SAFE_END_RESULT` (1: the image's kind; the ended core is 1 in an owner image and 0 in a
monitor image; that core's state word is Panicked in a panic image and Fault in a fault image;
the §1 terminal bound; EN low throughout). In the images that end the monitor core (proc0),
proc1 observes and prints. The terminal stimulus is the boot's last step, after Linux has
started (after the word), and a restore boot follows the monitor's terminal image directly
(§0).

SCMI keeps answering after a core has ended: proc0's park raises BASEPRI only to SysTick's
priority, so IRQ57 is still served (docs/safety.md §3). No terminal image therefore allows an
SCMI failure (FAIL anywhere on UART10, checked against the final dmesg). After the last row
the runner reads the SCMI clock's rate 20 times from Linux (debugfs `clk/uart/clk_rate`, one
SCMI request each) and times each read (`scmi-after-end.txt`): FAIL unless
`S1A_SCMI_AFTER_END reads ≥ 20 errors = 0 over_30ms = 0`. The early image gets the same reads
and judgement. A diagnostic run does not run the images that end a core (the runner checks).

### 2.3 EN seen by the ESP32 (full image, `verify.py --boot` reads `esp32-pulses.txt`)

- A usable record: one status line, stopped, nothing lost, no PCNT saturation, PCNT counts in
  both directions = the edges read, edges alternating rise and fall, starting with a rise and
  ending with a fall. An unusable record fails nothing; it makes the four ESP32 bounds
  (m4_pulse, release_stop_m4, collide_m4, collide_pulse) UNPROVEN (§2.5).
- Alignment: the EN pulses the fault window's rows predict (`RELEASE_STOP` rows with en_run =
  1 whose internal samples saw the rise and the fall, and the `SAFE_COLLIDE` calibration
  rows) are the anchors. Each pulse rise is tried as the ESP32 position of the first anchor;
  its score is the number of the first 10 anchors whose nearest pulse within ±300 µs has the
  anchor's width within tolerance. The highest score must reach ⌊0.8 × min(anchors, 10)⌋
  (8 of 10), otherwise the record does not align and counts as unusable. From there each row,
  outwards, takes the nearest pulse within ±300 µs, and each matched pulse updates the
  offset. Width tolerance of an anchor: 20 µs for `RELEASE_STOP`, the release window's
  length + 20 µs for a calibration collision.
- FAIL, each: a pulse of an m4 row (`RELEASE_STOP` access 2 to 4, a `SAFE_COLLIDE` row with
  forced_m4) wider than W_r + W + 25 ns. A collision pulse whose fall (release window end +
  width) is later than W_r + W + 25 ns + SLACK after the trip. A collision row's pulse
  (forced_m4, or a trip after a release that did not force) whose latest possible fall (window
  end + 1 µs + width + 25 ns) is before the trip (the pulse is not that row's). A pulse matched to a row
  whose FORCE came before EN's RUN word (access 1, a collision forced at m2). A pulse shorter
  than 1 ms, inside the span of the matched rows, that matches no row.
- Reported: pulses, matched pulses, m4 pulses seen and not seen, the widest m4 pulse, m4
  stops seen (`release_stop_m4_seen`), m4 collisions seen (`collide_m4_seen`), and collisions
  whose EN stayed high past the start of the trip (`collide_high_at_trip`, §2.5
  collide_pulse).

### 2.4 `safe-outputs-early` (one row, `verify.py --image early`)

The owner on proc0 creates `Safe` before `platform::prepare`. For 200 ms it asks for an arm on
every turn, tries to drive the output, and reads the state and EN. Then it prepares and starts,
waits up to 3 s for the arm, and trips.

`SAFE_EARLY`: clk_hz = 200,000,000; before_us ≥ 200,000 (ten ticks of 4S) and turns > 0. Before
prepare, each of these is 0: offered, active, other (a turn that is neither `Off` nor
`Blocked(None)`), off_after (an `Off` after another phase was seen), driven and en_high. The
last turn is `Blocked(None)` (blocked_at_end = 1). The number of `Off` turns (off) and the time
of the last one (off_us) are reported only: `Off` is the phase before the monitor's first tick
and offers or releases nothing. After prepare: armed_after = 1 (the refusal was the clock's),
blocked_after_trip = 1 after the trip, trip_us ≤ 100,000, en_low = 1, final state Blocked.
Anything else is FAIL.

### 2.5 Exercised bounds and UNPROVEN

For every bound, `verify.py` counts the rows that could have broken it (EN was high when the
bound's interval began) and prints `SAFE_VERIFY bound=<name> exercised=<count> min=<minimum>
ok|UNPROVEN`:

| Bound | Rows | Minimum |
|---|---|---|
| trip | `SAFE_ARM` | 1 |
| clock | `SAFE_CLOCK` with ≥ 3 intervals before prepare | 1 |
| owner_stall, monitor_stall | EN high before the stop | 5 |
| release_stop_backstop | en_run = 1 and EN rose | 5 |
| collide | the last sample before the trip saw EN high (a later high included) | 5 |
| unacked | `SAFE_UNACKED` | 5 |
| end | the terminal images | 1 |
| m4_window | fault window rows with forced_m4 | 5 |
| m4_pulse | m4 pulses seen by the ESP32 | 5 |
| release_stop_m4 | en_run = 0 stops whose m4 pulse the ESP32 saw | 5 |
| collide_m4 | forced_m4 collisions whose pulse the ESP32 saw | 5 |
| collide_pulse | collisions whose release wrote the RUN word before the trip was reported (forced_m4, and trips after a release that did not force), with a pulse seen by the ESP32 | 5 |
| early | the early image | 1 |

An m4 pulse (0.4 to 2 µs on hardware) happens outside the tripping core and the stopped
monitor, so RP1's internal samples (about every 10 µs) do not count them. For a collision whose
window did not see the trip at m2 and wrote the RUN word (EN last) before its m4 read, EN can
only fall by the trip's FORCE (after the report) or m4's FORCE (after reading the report); the
report follows the trip's stamp. EN therefore stays high past the trip's start, and the end of
its pulse is what the bound W_r + W + SLACK limits. This follows from the order alone, not from
the stamps.

The minimum 5 is the minimum hit count of §2.6 (2^−5 ≈ 3 %); a bound that is one row by
construction has minimum 1.

**Rule**: a bound below its minimum is UNPROVEN and proves nothing. The rows' judgements (FAIL,
UNDECIDED) do not change, and UNPROVEN makes a boot's result neither FAIL nor UNDECIDED. A
boot's PASS means "the exercised bounds held, and the named UNPROVEN bounds were not
exercised". The runner writes `S1A_UNPROVEN <image> <names|none>` per image into the
campaign's decision, and a PASS is only ever reported together with that list.

### 2.6 Derivations of the sweep and the minimums

- **Collision sweep.** The calibration rows place the release's tick against the ask in the
  same boot. The sweep then covers from one capture-loop turn before that tick's entry (−⌈loop⌉)
  to the window's end (reach) with 150 points; the seed's order and phase keep repeated boots
  off each other's points. Forecast before data: an m4 window (RUN store to m4 check) of about
  half of W_r (0.5 to 3 µs) against a trip phase spread of one turn + reach + the ask's turn
  (15 to 50 µs) gives 2 to 20 % of trips at m4: 3 to 30 of 150, about 10 expected, i.e. about
  twice the minimum below. Fewer than the minimum is UNDECIDED (re-run with more points).
- **Minimum hit count 5 (m4).** Only collisions forced at m4 (EN rose and m4's FORCE drops it)
  can show the race. If a fault shows in at least half of them, five independent ones all
  miss it with probability 2^−5 ≈ 3 % < 5 %; four would give 6 %. Fewer than 5 is
  UNDECIDED, never PASS. Independence rests on the seed's order and phase, the trip's
  quantisation to one loop turn and the ask's jitter (an assumption, §4).
- **Minimum 40 unforced releases for W_r.** If the windows' lengths are exchangeable, the next
  window exceeds the maximum of the n before it with probability ≤ 1/(n + 1): 2.4 % for n = 40.
  Half of the normal window's arms run while proc1's collision capture uses shared SRAM and
  APB, as in the fault window's collisions, so W_r includes contended windows.
- **SCMI.** Linux's SCMI mailbox transport waits 30 ms for a reply (Linux 6.12
  `drivers/firmware/arm_scmi/transports/mailbox.c`, `.max_rx_timeout_ms = 30`; the DT
  property `arm,max-rx-timeout-ms` is not emitted by rp1-build's overlay, and the runner checks
  dmesg for `SCMI max-rx-timeout: 30ms` every boot). proc0 serves SCMI on IRQ57, so a PRIMASK
  stop of proc0 longer than 30 ms times out the requests in it. Hence: every row that stops
  proc0 runs after Linux has started (after the word of §0). `SAFE_UNACKED` stops for 20 ms:
  longer than its bound S + M' + W ≈ 5 ms, which is all the row needs (the backstop forces
  again within that bound while the monitor is stopped), and shorter than 30 ms.
  `SAFE_MONITOR_STALL` and `SAFE_RELEASE_STOP` keep 200 ms, because their meaning is a stop
  that surely exceeds the backstop bound 4S + 2S + 2M' + W ≈ 30 ms; only these two row kinds
  sit between `SAFE_SCMI_HOLD_BEGIN` and `_END`, and only failures in that window (+ 1 s) are
  allowed. Failures outside it, during Linux's start, or in dmesg but not on UART10 are FAIL.
  SCMI timeouts are never ignored as a whole.
- **Capture gap G.** Between two samples of the watch loop after a trip lie one loop turn
  (`SAFE_LOOP`, measured under PRIMASK), proc1's only interrupt (the backstop's SysTick, whose
  handler length is `b_span_max_cycles`), and, in the trip's own turn, the trip's FORCE (W)
  with its report and TIMER read (about 20 instructions and one APB read). The 2 µs cover the
  truncation of TIMER's µs (< 1 µs) and the report and read (≤ 1 µs). The cycles of APB and
  shared SRAM accesses cannot be read off the ELF, so the ELF fixes the path (which functions
  run) and the same boot measures it. A plan off by more than 2 µs makes M hold that offset
  rather than a delay: UNDECIDED, not FAIL.

## 3. Values reported only (UNKNOWN by design)

M, M', W (shared SRAM and ISRAM: min / max / count, and without the stamps), W_r (min / max /
count, and without the stamps), both cores' stamp pairs (min / max), the release windows'
FORCE counts (m2, m4) and their longest windows (`m2_max`, `m4_max`), the same for the fault
window, the `SAFE_CLOCK` intervals, the ESP32's pulse count and widest m4 pulse, the longest
`S1A_SCMI_AFTER_END` read, the terminal stimulus's measured time, the measured owner and
monitor stops, overwrite → EN low, `to_armed_us`, the ticks' latency, span and plan offsets
(both windows), the capture loop's turn, the two capture gap distributions, G, the
collisions' aim, lo, hi, seed and m2 / m4 hits, and the time spent waiting for Linux.

## 4. Premises and limits

- Premise H (APB readback order) is **not proven by these rows**. A PASS of
  `SAFE_RELEASE_STOP`, `SAFE_COLLIDE` and `SAFE_UNACKED` only shows that no counterexample to
  H appeared. The `SAFE_COLLIDE` sweep covers one turn before the release tick's entry to the
  window's end with 150 points, but the trip time is quantised to one capture-loop turn and the
  ask jitters by one turn, so the phase coverage is statistical (§2.6).
- The internal observation reads the 1 kΩ loopback through RIO SYNC_IN, so pulses shorter than
  a microsecond (EN during an m4 window) can be missed. A missed pulse counts neither for nor
  against a row. The ESP32 sees the GPIO13 net directly and measures those pulses to ±25 ns.
  The ESP32 and RP1 clocks are independent; rows and pulses are matched by anchors and a
  ±300 µs window (§2.3). An m4 row whose pulse the ESP32 did not see, or whose record was
  unusable, does not count towards m4_pulse (which can then be UNPROVEN, §2.5).
- Outside premise H: the ESP32's width is the time EN was high at the pad and says nothing
  about the order of stores inside RP1. `SAFE_OLD_DUTY` judges only when the capture's gaps are
  shorter than the old duty's high pulse, and is UNDECIDED otherwise. `SAFE_COLLIDE` concludes
  "no late EN high" only when the gaps from the last sample before the trip on are at most G
  (a high shorter than G can be missed; a late high that was seen always FAILs). A PASS of that
  row therefore shows that no EN high lasting G or longer came later than W_r + W + SLACK
  after the trip.
- The terminal bound is judged with the slow-side formula; the design's fast side is reported
  as a value.
- The W and W_r stamps are values of the running monitor's or backstop's SysTick, so anything
  that stops that SysTick or changes its RELOAD would break the lengths (nothing in the image
  does). The stamp pair cost can only be subtracted within its calibrated range; the bounds use
  the values with the stamps.
- PCIe loss, PERSTn, a stopped Linux (lease) and the dead-man are out of scope (NOT RUN).
- A lab image's boot whose `systemctl is-system-running` is degraded counts as a finished
  start (the normal OS's RP1 unit can fail with a lab RP1 image; unverified).
- The SCMI reads after a core has ended assume that one debugfs `clk_rate` read is one SCMI
  request (Linux's clock cache is not in the way; unverified, the same premise as
  lab/s1a-premises).
- The `SAFE_CLOCK` EN reads assume GPIO13's pad input is enabled (the safe pad setting, IE).
- `platform::prepare` comes about 120 ms later and start about 60 ms later in these images
  (measured by `SAFE_CLOCK`). Effects on the preparation time and the wait for Linux are
  expected to be none (unverified).
- Before `platform::prepare` the monitor's period is 4S (20 ms), so the §1 bounds do not hold
  then. The product offers no arm until clk_sys is the 200 MHz PLL (`SAFE_CLOCK`, §2.4); in
  `safe-outputs` the owner (proc1) starts after prepare.
