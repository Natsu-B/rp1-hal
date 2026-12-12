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
| `slow` (period 3.7 ms): 40 releases at 7,468–8,130 µs after IDLE, with IDLE's counter phase covering every tenth of the period (3–6 counted rows per tenth), showed no stale-width or other high on GPIO12 longer than the 140 ns pad aperture, from the last pre-trip pulse to the first new command | HW | 2026-12-12 |
| `fast` (period 50 µs): 60 releases at 5,093–5,120 µs after IDLE showed the same; the counter phases are reported, not resolved, so `fast` makes no phase-coverage claim | HW | 2026-12-12 |
| The detector on the same path, after a release on every control row (10 `fast`, 5 `slow`): every slot held its stale-width pulse and its 100-tick pulse at the right width and period, and no high followed the zero command; 10-tick pulses (200 ns) were recorded in 14–15 of 16 periods and 2-tick pulses in none (reported, not judged) | HW | 2026-12-12 |
| EN, recorded on GPIO23: on every row exactly one rise between the prepared call and the cleanup, and its fall inside the cleanup bracket (R3) | HW | 2026-12-12 |
| The two recorders leave their start gate in the same cycle | DOC premise; per row HW only that both were held and both left | 2026-12-12 |
| Pulses shorter than the aperture, trip-release collisions, other periods, duties, blocks or loads | not measured | — |

**HW · 2026-12-12, one cold boot per image, CM5 Lite, images built from the lab's pre-merge
revision `c41fe21f`.** Both `RWIN_RESULT` lines were PASS: every preflight, release, control and
final row passed, and no row was FAIL, UNDECIDED, INVALID or NOT_RUN. The start gate held on
every row, with a 786-cycle start bracket. The two earlier runs of the lab and what changed
after them are in the lab README ("Hardware runs"). The merged images differ in size from the
ones run (the runtime changed in between); the bench repeats both images at the merged commit.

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
