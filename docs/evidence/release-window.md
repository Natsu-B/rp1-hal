# Release-window evidence

Does a stale-width (or any other) high reach a PWM pin after the safety gate releases EN on a
new arm? The fixture is `lab/release-window` ([README](../../lab/release-window/README.md)): PWM0
channel 0 on GPIO12 and EN on GPIO13 behind the safety gate, both looped back through 1 kΩ to
GPIO22/23 and recorded there by two PIO state machines. The gate itself is described in
[safety](../safety.md).

One line per claim with its evidence class: **HW** (measured on a CM5), **STATIC** (code,
build or host tests), **DOC** (specification) and **HYP** (inferred, not measured directly).

| Claim | Class | Date |
|---|---|---|
| Pre-rebase images: `slow` (period 3.7 ms): 40 releases at 7,468–8,130 µs after IDLE, with IDLE's counter phase covering every tenth of the period (3–6 counted rows per tenth), showed no stale-width or other high on GPIO12 longer than the 140 ns pad aperture, from the last pre-trip pulse to the first new command | HW | 2026-12-12 |
| Pre-rebase images: `fast` (period 50 µs): 60 releases at 5,093–5,120 µs after IDLE showed the same; the counter phases are reported, not resolved, so `fast` makes no phase-coverage claim | HW | 2026-12-12 |
| The detector on the same path, after a release on every control row (10 `fast`, 5 `slow`): every slot held its stale-width pulse and its 100-tick pulse at the right width and period, and no high followed the zero command; 10-tick pulses (200 ns) were counted in 14–15 periods of the scoring window, which leaves out one period at each end of the step (from the end of the step's call to the start of the next step's call, 16 complete pulses, 17 on one `fast` row, all at 39–43 cycles of input width), and 2-tick pulses in none (reported, not judged) | HW | 2026-12-12 |
| EN, recorded on GPIO23: on every release and control row exactly one rise between the prepared call and the cleanup, and its fall inside the cleanup bracket (R3) | HW | 2026-12-12 |
| The two recorders leave their start gate in the same cycle | DOC premise; per row HW only that both were held and both left | 2026-12-12 |
| At the newer runtime's bytes: `fast` PASS; `slow` UNDECIDED, one row untrusted by the stop limit below, all other rows PASS and coverage met | HW | 2026-12-12 |
| With SM1's capture buffer at its own size (images 1,168 B smaller): `fast` PASS and `slow` PASS, every row PASS, `slow` coverage met with 39 counted releases | HW | 2026-12-21 |
| Pulses shorter than the aperture, trip-release collisions, other periods, duties, blocks or loads | not measured | — |

**HW · 2026-12-12, one cold boot per image, CM5 Lite, images built from the lab's pre-merge
revision `c41fe21f`.** Both `RWIN_RESULT` lines were PASS: every preflight, release, control and
final row passed, and no row was FAIL, UNDECIDED, INVALID or NOT_RUN. The start gate held on
every row, with a 786-cycle start bracket. The two earlier runs of the lab and what changed
after them are in the lab README ("Hardware runs").

**HW · 2026-12-12, one cold boot per image, the same lab code rebuilt on a newer runtime** (the
images grew by 144 B; the start pair's `start_cycles` echo was removed to fit). `fast` PASS
with a 786-cycle start bracket on every row. `slow` UNDECIDED: 39 release and 5 control rows
PASS and coverage met, but one release row hit the stop limit below and is untrusted, which
makes the image UNDECIDED by rule; a re-run would be a new run, not a PASS for this one. Its
start bracket measured 798 cycles on every row; the 12 cycles over `fast` are INFERRED to come
from where the bracket's code lies in shared SRAM (`slow` fills it exactly).

**HW · 2026-12-21, one cold boot per image, images built from the lab's commit `46bb2850`**
(SM1's capture buffer reserved at its own 1,024 B instead of a second 2,240-byte pool slot:
`fast` 47,952 B and `slow` 47,984 B of shared SRAM; later commits change only the verifier and
documents). Both `RWIN_RESULT` lines were PASS: every preflight, release, control and final row
passed, with `gate=3` on every row. `slow` counted 39 of its 40 releases (ages 7,450–8,124 µs
after IDLE, every tenth of the period holding 3–5) and met coverage; the fortieth passed at
about 12.4 ms, outside the age band, and does not count. `fast` releases came 5,094–5,119 µs
after IDLE. The start bracket measured 762 cycles (one row 728) on `fast` and 774 on `slow`.
No stream hit the stop limit below in this run; the limit is unchanged.

## Known recorder limit: the stop

The tail rule (no heartbeat may be missing before the stop) cannot tell a heartbeat that fell
due inside the stop bracket, not yet pushed when the state machine stopped, from one heartbeat
lost after the stream's last edge. The window is at most about 2,700 cycles of the 2,097,156-
cycle heartbeat interval: about 0.13 % per stream, so on the order of one UNDECIDED row in
every several `slow` runs (HW: one row in about 800 streams so far). Nothing shows a lost word:
the recorder's `push block` never drops, and a loss before the last edge would misplace the
check pulses by a heartbeat interval. A stop record (each state machine's countdown pushed
after the stop) would remove the ambiguity; it is not built.

## Product observations

Measured on this fixture's configuration: clk_sys 200 MHz, monitor on proc0 and owner on
proc1, `progress_ms = 20` (S = 5 ms), EN plus one PWM output.

- **`SyncStart` is not a narrow start instant.** Stamped around the call, two SMs' common start
  spanned 26.8 µs (5,336–5,366 cycles), because the call checks the clocks (two full reads of
  the clock registers) and enables the outputs before its CTRL write. A caller that needs the
  start instant must take it from something else; the lab holds both SMs at a `wait` on their
  own IRQ flags and clears both flags in one write (HW, two runs).
- **Armed follows IDLE by about one monitor tick, not by the settle.** With a 101 µs settle
  (`fast`), the prepared call returned on time after the settle, but Armed (EN high) came
  5.09–5.12 ms after IDLE, because the monitor publishes Armed on its own progress tick
  (S = 5 ms), consistent with the preparation time in [safety](../safety.md). With a settle
  longer than S (`slow`, 7.4 ms) the release followed the settle (HW).
