# V7 hardware acceptance

Freeze the bounds, runner, observer, parsers and packages by SHA-256 before
any boot. Validate the procedure on diagnostic captures before counted boots.
Use one cold boot for each row on the pushed commit. Save both raw UARTs,
boot ID, effective DT and NOTE, hashes, wiring, peer and observer bytes.
Record every failed row. Investigate anomalous observations and retain the
UNEXPLAINED classification when the evidence is inconclusive.

| Row | Required evidence |
|---|---|
| Peripherals | One execution of all eight `EXAMPLE_END` markers within the 60 s boot window. Exact 8 B UART nonce echo and ACK within 15 s of READY. Exact I²C patterns and peer delta 1 write/16 B, 2 reads, 0 bad frames, 0 preload errors. Leave Linux UART1 unbound. |
| IRQ examples | One execution each of the ordinary 1,000 RPCs and channel nonce with the same example ELF and userspace build. Core and SCMI health, standard kernel, effective DT, UIO and boot-set identity. Use the guide from a clean checkout. |
| M0 | On proc1 ALARM1, and each other V7 timer assignment (proc0 ALARM0/1, proc1 ALARM0/2), 100,000 absolute 1 ms deadlines, max entry delay ≤50 µs, longest continuous mask ≤100 µs, zero missing and duplicate IRQs, 100 past-deadline rejections and 100 early cancels. Measurement window ≤120 s. ALARM3 with host IRQ is reserved. |
| M5 IRQ | NOTE v3, 5,000 exact RPC echoes, nearest-rank p99 ≤100 µs, max ≤1 ms. Two exact channel nonces, one idle-to-wake check per endpoint with observed UIO wake. |
| M5 poll | Same v3 startup, owners, types, counts, idle windows and checker. All four ring directions explicitly poll. Zero runtime UIO wakes on the measured endpoints. Record RTT, including latency caused by the explicit poll interval. |
| M6 | Use the existing `MOTOR_API_END` verifier with all prior gates, including its ≤2 µs native call upper bound. 100,000 duty updates at 1 kHz in ≤120 s, 0/25/50/75/100% with ≤1 pp error, 100 rejected inputs of each kind, zero output changes on rejection, stop, re-init, and pad readback. |

M0 records every entry and mask bracket in timer ticks (1 µs resolution).
The sample contains the first ISR timestamp, start of the Slot bracket,
GPIO marker time, end of the Slot bracket, the last ISR timestamp and
the observed BASEPRI/PRIMASK states. The Slot interval lies inside the
same-source IRQ exclusion interval. Score the enclosing union once and
add a tick for quantization. Save min, nearest-rank p99, max, jitter,
stack watermark and acquisition overhead. The GPIO13→GPIO23 physical
loopback is checked at each deadline. The independent ESP32 GPIO34
capture starts before the first deadline and contains 200–1,900 edges.
Require matching PCNT, no loss, the correct polarity sequence and ≤3 µs
residual to the RP1 marker timestamps after fitting the clock scale.
The observer's nominal tick is 12.5 ns. UART markers bracket the timed
section. Samples leave proc0/proc1 thread mode after each IRQ through
the trace block and are read from Linux after the terminal marker.

M5 captures elapsed times with Linux monotonic nanoseconds, two idle
intervals ≥1 s, a unique run nonce in each mode, 5,000 raw RTT samples
and exact reply values, plus kernel affinity and UIO observations. Each
run must take under 60 s. The lab-only post-idle nonce replies use a 2 ms
alarm delay, separate from the 5,000 unmodified RTT samples. This keeps
the reply from winning Linux's ready-first path before it can arm UIO.
For each endpoint, require ≥900 ms of measured RP1 WFE during the idle
interval and an observed Linux IRQ wake. The poll control must record
zero RP1 WFE in the idle interval and zero endpoint IRQ wakes. V7 uses
the idle baseline. The four real-OS
idle/load runs, peer terminal and delayed-duplicate test are V8 gates.

M6 independently observes GPIO12 at ESP32 GPIO4 during each plateau.
For nonconstant duty require at least 100 complete cycles with ≤1 pp
error and periods within 1% of 1 ms. For 0/100%, require zero observer
edges and three matching level reads. ESP32 observation pins stay inputs
with no pulls. SDA/SCL use the open-drain peer and shared ground.

Hold the hardware lock through capture and restoration. Verify the
backed-up TFTP inventory before staging and after restoration. Boot
REALOS bundle 9db702c598ec0518 and require REALOS_CHECK_RESULT=PASS.
