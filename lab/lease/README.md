# lease: the outputs end when Linux stops feeding

**HYP until run on the head in question.** The images build and the verifier's rules are tested on
made-up captures (STATIC). A trial run of an earlier head (HW, 2026-12-24) showed no output that stayed
on, and faults of this verifier and of these steps, corrected since. It is no evidence for a later head.

Under a lease (`lease_ms`, [protocol.md §10](../../docs/protocol.md)), RP1 forces the safety outputs
safe once the last feed it saw is older than the lease. This lab ends the feeding client in every
way a client can end, and measures on RP1 how long the outputs stay released after it.

- **RP1** (`lease-lab`): `lease_ms = 100`, `progress_ms = 20` (S = 5 ms), `prepare_ms = 80`, EN on
  GPIO13, PWM0 channel 0 on GPIO12 at 100 Hz. proc0 is the monitor core. Through rp1-hal's
  `test-hooks`, its SysTick records per tick the TIMER, the cycles since the tick was due at entry, at
  the load of `LEASE` and at EN's first SAFE store, and the state it published. proc1 owns the
  outputs. Its loop has no wait: it brackets when each new word landed in `LEASE`, apart from the
  monitor, and samples EN and PWM at GPIO23 and GPIO22. After each trip of a released arm proc0
  prints the last 64 ticks, the last 32 landings and what proc1 saw (`LEASE_TRIP` to `LEASE_DONE`).
- **Control image** (`--features control`): the same outputs without a lease, armed by proc1 at the
  first set-point.
- **Linux** (`ping-client`'s `lease`): `hold` is the client, with the product API only. `run ROW
  COUNT` starts and ends one per trial. `records SECONDS` reads synthetic trip records.
- **ESP32**: the existing profile `pulse34`, both edges of EN on GPIO34, 2,048 edges and 15 minutes
  at most. PWM is not wired to it, so RP1 judges PWM through the loopback.

## Rows

| Row | Stimulus | Control or precondition |
|---|---|---|
| `kill` ×100, `pause` ×20, `disarm` ×20, `interrupt` ×10 | SIGKILL, SIGSTOP for 300 ms, `Lease::disarm`, SIGINT at a random phase | the control image keeps EN and PWM on 5 s after a SIGKILL |
| `stop-arming` ×10 | the client is stopped inside `Lease::arm`. RP1 releases its arm, ends it and offers the next. The client goes on: `Refused`, no second release | the next arm must have been on offer |
| `trip` ×20 | RP1's owner trips | – |
| `hog-short`, `hog-long` ×25 | a SCHED_FIFO 50 thread keeps the client's CPU for 0.5 L and 2 L | a trial counts by the gap RP1 measured, at least 20 each |
| `records` | Linux reads records that proc1 replaces without pause | `TRIP_ARM` stored last must show mixed records |
| `stop-owner`, `stop-monitor` | the core stops | one boot each |
| `end` | kernel panic, reboot, poweroff | EN high for a second before; one boot each |

`verify.py`'s docstring holds the pass lines, fixed before any run. The bounds are those of
protocol.md §10 with L = 100 ms, S = 5 ms and M = 1 ms: FORCE starts at most 112 ms after the last
store landed and within (100, 106] ms of the last feed RP1 recorded; 6 ms after a landed
`disarm`.

Differences from a real end: `stop-monitor` stops proc0's thread with interrupts masked, so that the
monitor never ticks again, as after a stop inside its SysTick. proc0 also serves SCMI, so that boot
is over.

`stop-owner`: RP1 does not record when the owner stopped. The time reference is the monitor's ticks: the
owner ended after the last tick that found it running and before the tick that reports the trip, so
EN must fall between the former and the end of the latter's FORCE. The row does not bound the time
from the stop itself more closely than that, at most S + M and the FORCE.

What the kernel ends show:

- `panic-5`, `reboot` and `poweroff` reach the reset seconds after the last feed, so RP1 can report the
  lease's end first (class a).
- `panic-0` shows the longest quiet: Linux is dead, RP1 runs on for 60 s, and EN stays low. The SoC's
  watchdog would cut this short: systemd arms it, and it reset the board about 12 s after the panic in
  5 of 5 trials (HW, 2026-12-24). The step below turns it off. The other choice, to accept the reset and ask
  that EN stays low across it, would show no more than `panic-5` does.
- `reboot-f` and `poweroff-f` are **no evidence for the lease**. RP1 was reset before it could report the
  lease's end in 8 of 8 trials (HW, 2026-12-24), so expect class c, UNDECIDED. They show that EN fell once and
  stayed low across the reset until the next firmware's release. They cannot show whether the lease
  or the reset of the pins ended the outputs, nor how long after the last feed.

## Build

In the repository root (`CARGO_BUILD_JOBS=2`):

```sh
cargo rp1 build --locked -p lease-lab --target thumbv7m-none-eabi --release
cargo rp1 check target/thumbv7m-none-eabi/release/lease-lab --require-note-version 0x204 --hot-exits 0
python3 lab/safe-outputs/static_check.py target/thumbv7m-none-eabi/release/lease-lab
cargo rp1 build --locked -p lease-lab --target thumbv7m-none-eabi --release --features control
cargo build --locked --release --target aarch64-unknown-linux-musl -p ping-client --bin lease
```

## Bench

Each boot: stage the image with the loader, start the runner's UART0 and UART10 capture into
`$LOG/continuous`, force-boot, load `uio_pdrv_genirq`, and copy `lease` to the guest. ESP32 lines go
through the control port. N is any number, new for each record. While a record runs the ESP32 answers
`gpio_read` with `ERR observer_busy`; `obs_status` works.

**1. Control, one boot of the control image.**

```sh
obs_arm 1 pulse34 2048                       # ESP32
lease run control 5 > control.txt            # guest, 50 s
obs_stop 1; obs_status; obs_read 1 0 64      # ESP32 → esp32-control.txt
lab/lease/verify.py control "$LOG" --bundle "$ID"
```

**2. Client rows, one boot of the lease image.** Per row, in this order, with a fresh N:
`trip 20`, `kill 100`, `pause 20`, `disarm 20`, `interrupt 10`, `stop-arming 10`, `hog-short 25`,
`hog-long 25`.

```sh
obs_arm N pulse34 2048
lease run ROW COUNT > ROW.txt                # about 2.5 s per trial
obs_stop N; obs_status; obs_read N 0 64; obs_read N 64 64; …   # all pages → esp32-ROW.txt
```

Then `lease records 20 > records.txt` and
`lab/lease/verify.py life "$LOG" --bundle "$ID"`. Every release of the boot must belong to a trial, so
start no other client in it. The hog rows need a guest that may use SCHED_FIFO on CPU 1.

**3. Core stops, five boots each.** `lease run stop-owner 1 > stop-owner.txt` between `obs_arm` and
`obs_read` as above, then `verify.py stop "$LOG" --bundle "$ID" --core owner`; the same with `monitor`.

**4. Kernel ends, one boot per trial.** From the console:

```sh
obs_arm N pulse34 2048
lease hold --ignore-term > /dev/console &    # wait for LEASE_HOLD armed=…, then 2 s or more
```

Before `panic-0` only, turn the watchdog off (HYP: this step has not run). If the last line is not
`inactive`, do not start the trial:

```sh
busctl set-property org.freedesktop.systemd1 /org/freedesktop/systemd1 \
  org.freedesktop.systemd1.Manager RuntimeWatchdogUSec t 0
cat /sys/class/watchdog/watchdog0/state      # inactive
```

`verify.py` calls the trial INVALID if the bootloader started again within the record.

| `--how` | Command | Trials | Record until |
|---|---|---|---|
| `panic-0` | `echo 0 > /proc/sys/kernel/panic; echo c > /proc/sysrq-trigger` | 5 | 65 s after it |
| `panic-5` | the same with 5 | 5 | the next `LEASE_READY`, or `PLAT_INIT` if no client starts the link |
| `reboot` | `reboot` | 5 | as `panic-5` |
| `reboot-f` | `reboot -f` | 5 | as `panic-5` |
| `poweroff` | `poweroff`, power on after 60 s or more | 3 | the next `PLAT_INIT` |
| `poweroff-f` | `poweroff -f`, power on after 60 s or more | 3 | the next `PLAT_INIT` |

Send `obs_arm` and `obs_stop` once per boot through the runner: `verify.py` takes the length of the
record from its events. Then `obs_stop`, `obs_status`, `obs_read` → `esp32.txt` and
`verify.py end "$LOG" --bundle "$ID" --how HOW | tee -a ends.txt`; at the end
`verify.py classes ends.txt`. The bound is claimed for a way to end only with three trials whose
trip RP1 printed (class a). Power on with the ESP32's power control, not with force-boot: the capture
must hold one force-boot.

**5. Regression.** `servo-observe`'s `trips` and `end-stop` images by their own README.

## What it cannot decide

The order of stores on the bus (only wrong results are counted); what holds EN low while RP1 is in
reset; a core that hangs on a dead link; levels at the motor driver; glitches under 100 ns. The
worst wake-up latency of a real system is not a row either: `hog-*` shows both sides of the lease for
one cause of delay.
