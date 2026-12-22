# Interrupt proof image

STATIC: `irq-proof` has three profiles. The default image carries the GPIO and doorbell
self-tests, SPI0, the critical-section and ISR logging proofs, ping and down1. The
`proc0-link` image carries TIMER_0 and the proc0-owned rings. The `local-i2c` image
owns I2C1 without a link wait timer so the raw wrapper remains testable. The two link
profiles measure the stack margins of both cores.

Every marker line on UART0 ends with `nonce=<8 hex digits>`, a value made at boot; the firmware
also stores it in the link page (+0x3ec8, `lab-word read command`) for Linux to print. Items that need no Linux run right after boot. The default proof reports after proc1
has served 1,000 pings. The proc0-link proof reports `IRQ_PROC0_BEGIN`, the TIMER_0
and GPIO26 results, then `IRQ_PROC0_XCORE`, `IRQ_PROC0_UNHANDLED`, `IRQ_PROC0_STACK` and
`IRQ_PROC0_MASKED` for both cores, and `IRQ_PROC0_PASS`. They decide as `IRQ_XCORE`,
`IRQ_STACK` and `IRQ_MASKED` below, and `IRQ_PROC0_UNHANDLED` must be `p0=0 p1=0`. The local boot
reports `IRQ_LOCAL_I2C_BEGIN`, `IRQ_WRAP i2c1` and `IRQ_LOCAL_I2C_PASS`.

| Marker (UART0) | Shows | Decides |
|---|---|---|
| `IRQ_PROOF_BEGIN sweep=0` | start of a boot's proof | cuts the capture; `sweep=0` (no estimated line is raised in this image) |
| `IRQ_P0_TIMER0`, `IRQ_P1_TIMER1` | 1000 alarm interrupts at 1 kHz enter the handler and return | `n=1000`, `ipsr=42` / `43`, `us` within 999000..1010000, `pre_pending=0`, `post_pending=0` |
| `IRQ_INTF_ONLY core=0 pin=22` | whether `PROCn_INTF` alone (INTE = 0) raises INTS and the NVIC line | only `pre_pending=0`, `post_pending=0`; `ints`, `nvic`, `need_inte` are findings (`IRQ_INTF_INTE` follows if INTE had to be set) |
| `IRQ_P0_DBELL`, `IRQ_P1_DBELL` | each declared doorbell's force reaches its handler | pin 26 / 27, `n=1`, `ipsr=16`, pending 0 before and after |
| `IRQ_P0_GPIO22` | proc0's `IO_BANK0` handler, entered by `PinIrq::force` | `n=100`, `ipsr=16`, pending 0 before and after |
| `IRQ_WRAP i2c1`, `IRQ_WRAP spi0` | wrapper closed: the unmasked source is active in the controller but not pending; opened by `enable_interrupt`: one handler entry | `pre_pending=0 off_stat=1 off_pending=0 on_n=1`, `ipsr=24` / `35`, `post_pending=0` |
| `IRQ_CS` | main updates a two-word pair in critical sections against a 10 kHz handler | `iters>=100000`, `isr_n>=1000`, `torn=0`, `control_torn>=1` (the same update unmasked must be caught), `max_masked_us<=100` |
| `IRQ_LOG`, `IRQ_LOG_MAIN i=`, `IRQ_LOG_ISR k=` | a handler's `log!` is dropped without waiting while main writes | 20 main lines in order, `isr_dropped>=1`, `drop_max_us<=100`, as many `IRQ_LOG_ISR` lines as `isr_logged` |
| `IRQ_DEFAULT` | a line enabled without a handler is masked by the default handler; the core goes on | `irq=28 count=1 masked=1 pre_count=0 pre_pending=0` |
| `IRQ_P1_GPIO27` | proc1 acknowledged the GPIO27 force in its ISR | `entries>=1`, `ipsr=16`; the force self-test above still requires exactly one entry |
| `IRQ_P1_PING` | the thread served the first 1000 pings after IRQ acknowledgement | `seen>=1000`, `ipsr=0`; `PING_RTT` records Linux round-trip latency on UART10 |
| `IRQ_XCORE` | no handler ran on the core it was not written for | both 0 |
| `IRQ_UNHANDLED` | unhandled interrupts per core | `p0=0 p1=1` (the `IRQ_DEFAULT` one) |
| `IRQ_STACK` | untouched bytes at the bottom of each stack (painted at entry) | both at least 512 |
| `IRQ_MASKED` | longest interval with user IRQs masked by `critical_section` per core, timed from an initially clear BASEPRI | both at most 100 µs |
| `IRQ_PROOF_PASS` / `IRQ_PROOF_FAIL <item>` | verdict; a failed item also prints `IRQ_PROOF_FAIL <item>` at once | PASS is the last marker, no FAIL line |

After the proof each `p1 shm cmd=` line carries `stack_free=`, which must stay at 512 or more.
The default image declares a 3 KiB proc1 stack (`IRQ_STACK ... p1_size=3072`) for its endpoints
and the batch buffer of commands 10..13.
The lines whose number was only an estimate before the sweep are not raised here; [`irq-sweep`](../irq-sweep/README.md) does that.

Package three boot sets with `FIRMWARE_PKG=irq-proof bash lab/build-rp1boot.sh`, using
the default, `FIRMWARE_FEATURES="--features proc0-link"` and
`FIRMWARE_FEATURES="--features local-i2c"`. The two link sets need `shm-linux`,
`linux-status` and the UIO modules. Capture both UARTs from power-on on each boot and
run `lab/check-irq.sh proc1`, `lab/check-irq.sh proc0` and `lab/check-irq.sh local-i2c`
on the matching image.

```sh
python3 lab/verify-irq.py --uart0 PROC1_UART0 --uart10 PROC1_UART10 \
    --proc0-uart0 PROC0_UART0 --proc0-uart10 PROC0_UART10 \
    --local-i2c-uart0 I2C_UART0 --local-i2c-uart10 I2C_UART10
```

The verifier checks the last boot of each profile by default. Use `--nonce`,
`--proc0-nonce` and `--local-i2c-nonce` to select earlier boots. It requires distinct
nonces, matching UART0 and UART10 evidence, and `usb_pd_init status 3` and
`max-current 3000` from each boot’s banner. `--proof-only` omits the SHM and notification
regressions on the two link boots. Host tests run with `python3 lab/test_verify_irq.py`.

## Notification proofs

The default image gives proc1 the vector for `down1` credit, with GPIO27 for the data
doorbell and IRQ ping. The proc0-link image gives proc0 the vector for `down0` credit
and both outbound rings, with GPIO26 for the data doorbell. Both use GPIO25 for startup.
The ISR acknowledges the force and records its vector. The thread drains data and
publishes credit after that acknowledgement. It raises the doorbell again on `More`
and once after attaching readers to service data queued at open. The earlier assertion
that the **reply** ran with IPSR 16 was removed: replies now run in thread mode (IPSR 0).
The GPIO27 IRQ still reports IPSR 16.

TIMER_0 still records the 1 kHz test and interrupt-entry latency in the ISR.
During `mix-irq`, TIMER_0 provides 2,000 ticks at 500 µs intervals. The thread publishes
one `tick0` message per recorded tick while sending `events0`. The 1% late bound
still measures Linux's wait for either ring (a successful wait reaching 10 ms
is late).

| Boot | Command | UART10 result |
|---|---|---|
| proc1 | `down-irq 1000000` | `DOWNIRQ_PASS` |
| proc1 | `down-irq --max 1 --burst 128 100000` | `DOWNIRQ_MORE n=100000 max=1 burst=128` with raises > 0, `DOWNIRQ_MORE_PASS` |
| proc1 | 50 killed `down-irq --stream-only` writers, then `down-irq 10000` | `DOWNIRQ_KILLS=50`, `DOWNIRQ_KILL_PASS` |
| proc1 | `down-irq --publish-only 8`, then `down-irq --open-only 8` | `DOWNIRQ_UNRUNG_PASS`, `DOWNIRQ_REOPEN_PASS` |
| proc1 | `controls` | `CONTROL_J1` / `CONTROL_J2` (head or arm readback omitted, record only) |
| proc0 | `down0-irq 10000` | `DOWN0IRQ_PASS` |
| proc0 | `host0-irq 100000` between status checks | both `RINGIRQ0` rows with `n=100000`, `check=ok` and at most 1 % late wakes (the paced row slept and was woken), `RINGIRQ0_PASS count=100000`, SCMI serving, `RP1_HEALTH Ok` |
| proc0 | `mix-irq 100000` (thread-published `events0` and timer-paced `tick0`) | `MIXIRQ events=100000`, every tick received, `ticks_sent + ticks_full = 2000`, late ≤ 1 %, `MIXIRQ_PASS` |
| proc0 | `irq-listener` | `IRQ_LISTENER_BUSY` from the competing process, then `IRQ_LISTENER_READY` for the same generation after the first closes and `IRQ_LISTENER_PASS` |

The kill loop checks delivery by the next writer. To isolate its open-time notification,
`--publish-only` leaves eight messages unread for 1 s. `--open-only` sends nothing and
requires all eight to drain without corruption. If a Linux → RP1 ring has pending data
and its tail holds still for 1 s, the client fails with `*_STALL`. The RP1 reader has no
timed re-check.

HW (2026-11-26, cold boot ×1): the earlier image, which drained in the ISR, passed transfer,
budget, concurrent readers and kill checks with zero stalls. Both record-only controls
recorded zero stalls. The thread-mode split and listener handoff have STATIC coverage
pending hardware.
