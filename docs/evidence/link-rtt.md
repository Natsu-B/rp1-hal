# Link RPC round-trip evidence

What the round trip of a direct IRQ RPC (`linux-ping`, the lab `ping-client`) is made of, and
how to read its numbers. One line per claim with its evidence class: **HW** (measured on a
CM5), **STATIC** (code, build or host tests) and **HYP** (derived from the two, not measured
directly). The protocol is in [protocol §3.6](../protocol.md#36-rpc-の返信通知).

| Claim | Class | Date |
|---|---|---|
| Back-to-back IRQ RPCs take 12.80–12.98 µs p50 and 13.24–13.28 µs p99 (lab baseline and wake images, 1,000–5,000 calls per boot) | HW | 2026-12-08 |
| No call in these runs slept: the client's wait statistics show zero sleeps and zero wakes, so every reply was taken by a look before the client armed | HW | 2026-12-08 |
| A call makes 11 non-posted reads of the link page over PCIe, 7 of them before the request doorbell, and no syscall on this path except one non-blocking `read` of `rp1:irq` when the first look finds nothing | STATIC | 2026-12-08 |
| Before it arms, the client looks for the reply at three points: after the four liveness reads that follow the doorbell, after the IRQ count intake and two more reads, and after two further reads | STATIC | 2026-12-08 |
| A reply that misses the first look is taken about 3.1 µs later. With a firmware function of the service loop in shared SRAM, an image alternated sample by sample between 12.85 and 15.96 µs | HW | 2026-12-07 |
| In the lab GPIO link image, RP1 publishes the reply 405 SysTick cycles after the reply closure sets its GPIO, and 685–691 cycles when the priority-2 edge interrupt runs first | HW | 2026-12-08 |
| Delaying the reply by 0.75 µs never changed the round trip; 1.25 µs added about 3.2 µs to 49–78 % of the calls | HW | 2026-12-08 |
| One link-page read costs about 0.85–0.95 µs, so about 10 µs of the round trip are Linux's reads; RP1's work, about 4 µs, runs under the reads after the doorbell, and the reply waits about 1.0–1.4 µs for the first look | HYP | 2026-12-08 |

## Reading round-trip numbers

- **The distribution has steps.** A round trip ends at one of the client's looks, so a reply
  that is late by a fraction of a microsecond can cost a whole step of about 3.1 µs. A second
  cluster near 16 µs means replies missed the first look, not that RP1 took 3 µs longer.
- **A faster RP1 does not show.** While the reply arrives before the first look, changes to
  the firmware's service time are invisible in the round trip. They appear only when they
  move a reply across a look.
- **Samples that carry extra RP1 work sit one step up.** In the GPIO link image, the calls
  whose reply raises a GPIO edge take an interrupt before the reply is published and land at
  16.0–17.1 µs. Its gate judges them separately from the other calls.
- **The Linux setup decides the maximum.** Without the real-time client settings, 4 of 13
  boots had a maximum above 34 µs. A scheduler tick on the client's CPU fell inside all 51
  traced samples above 25 µs, and in 31 of them a kworker ran (the `ondemand` governor's
  work, `vmstat`). With the settings, the same row's maxima were 18.3–24.7 µs in four runs.

## Order of the liveness checks

The reads after the doorbell are liveness checks: the window, the status epoch, proc0 and the
serving core. A reply is taken only after all of them, so a terminal core, a restarted
firmware or a lost window is reported in preference to a reply that is already there. Host
tests pin this order by tracing the link accesses of a call. Taking a present reply earlier
would shorten the round trip and the step, and would let a reply mask those states for that
call. The four reads before the request are not redundant either: after a firmware reload
with a different status ABI the status epoch restarts at the same value, and only the ABI
read tells the two sessions apart.
