# takeover-q: does a new lock holder see every store of a dead one?

**HW, 2026-12-24, one cold boot, CM5 (BCM2712 D0), kernel 6.12.75: PASS. No wrong value in 10,000
trials with a killed owner and 100,000 with an unlock, on BAR2** ([result](#result)). This is evidence
for the layout, not a release gate. A single wrong value in a later run means: **stop, do not freeze
the layout**, and find out why first.

When the owner of an endpoint dies, the kernel drops its lock and the next process takes over. It
then reads link SRAM through BAR2 and trusts what it finds. That is safe only if its reads come
after every store of the dead owner, including one that the owner made in the instruction before
it died and never read back. No document promises this across two processes and two mappings of
the same BAR. This lab hands a lock over many times, with the last store directly before the
release, and compares every word with what the plan says must be there.

A run bounds a rate for one board, kernel and memory geometry. **It cannot prove the ordering.**

## Result

HW, 2026-12-24, one cold boot, CM5 (BCM2712 D0), kernel 6.12.75, 16 KiB pages:

```text
TQ CELL boot=1 row=Q1 path=BAR2 arm=keep planned=10000 valid=10000 invalid=0 viol=0 unexpl=0 last=2500 body=4500 clean=2500 dirty=500 chainA=500 chainB=500 mig=4713 same_cpu=2529 gap_ns=22445/179537/7992852
TQ CELL boot=1 row=Q2 path=BAR2 arm=keep planned=100000 valid=100000 invalid=0 viol=0 unexpl=0 last=25000 body=45000 clean=25000 dirty=5000 chainA=5000 chainB=5000 mig=47396 same_cpu=24868 gap_ns=852/5981/7994093
TQ BOOT boot=1 trials=112400 boundary_last=ok verdict=PASS
TQ RESULT run=bar2-keep boots=1/1 cells=2/2 controls=ok class=none verdict=PASS not_implemented=Q3,overwrite,DDR,K2,K3a,K3b,K3c,K4a,K4b
```

All twelve control lines were witnessed 200 of 200 times. `gap_ns` is the shortest, median and longest
time from the clock reading before O's last store to S's lock, in chain trials with M in between.

**It supports** that on this path a successor reads the final value of every store of the owner before
it: 0 wrong values. If the trials were independent, the rate of wrong values that this mix can
show would be below 3.0·10⁻⁴ for a killed owner and 3.0·10⁻⁵ for an unlock (95 %, rule of three).
That independence cannot be proved.

**It does not support** anything about blocks on shared DDR, a successor that overwrites, a clean
close, other boots, boards or kernels, or the other parts listed as not implemented.

The run used the image and client of commit `df339826` (image SHA-256 `d8ede410…e0fcd6`). A command that
this subset never sent and a check that it kept switched off were removed from the image
afterwards, with the client's store that switched the check off. The present image and client
have not run on hardware. The log format is unchanged: the present verifier gives the same result
for that log.

## What is implemented

`--subset bar2-keep`, in one cold boot. "Keep" means that the successor only reads.

| Row | How the owner lets go | Trials | 95 % bound with no wrong value |
|---|---|---:|---:|
| Q1 | `kill(own pid, SIGKILL)` | 10,000 | 3.0·10⁻⁴ |
| Q2 | `F_UNLCK` of the open file description lock | 100,000 | 3.0·10⁻⁵ |

| Control | Shows that this is reported | Trials |
|---|---|---:|
| K0 | nothing: another process makes one of the owner's stores in its place | 200 × 2 rows × 2 passes |
| K1a | a CLEAN that lands after the successor has read the owner word | 200 × 2 passes |
| K1b | a lane store that lands after the successor's first pass: low half, high half, both | 200 × 3 × 2 passes |

The controls run before and after the measurement. They are compared with the same expected values as
every other trial, and a control trial counts only if its differences are exactly the listed ones.
If one is missing, the detector did not see it and the run is UNQUALIFIED. Any other difference is a
wrong value like in the measurement: FAIL.

**Not implemented:** the clean close (Q3), the arm in which the successor overwrites (with K2),
everything on shared DDR (with K3a, K3b, K3c, K4a and K4b), and more than one boot per run. The
client, the runner and the verifier refuse any other subset with an error, and `TQ RESULT` lists
these parts as `not_implemented=`, so a PASS never speaks for them.

## One trial

Lanes are 15 pairs of words in the link SRAM of a ring that nothing attaches. `OWNER` is a LAB word
that stands for an endpoint's owner word, and byte 15 of `rp1:link` for its lock. The block `q`
only shows that proc1 is alive and reads right values throughout.

1. The successor S holds the lock. It checks that everything still is as the last trial left it,
   stores a baseline with values that occur in no other trial, and reads it back.
2. The owner O, a new process with its own mappings, takes the lock and waits until S has tried it
   in vain. It stores DIRTY with a readback, then 1 to 60 lane operations with barriers in
   random places. The plan says after which store it stops: one in the body, the last of the body,
   CLEAN, or DIRTY. That store and the release are two adjacent instructions, and no system call
   lies between the stores before it, except a planned change of CPU.
3. In a tenth of the trials a third process M holds the lock between O and S. It releases at once
   (chain A), or makes one lane store of its own and then releases (chain B).
4. S takes the lock, reads the owner word twice and the session once, then all lanes. It reads
   everything again at least 1 ms later, and in 1 % of the trials once more after 20 ms.
5. S compares only after the last read. The first wrong value ends the run.

CPUs, spin, script, cut, migration of O and the order of S's reads come from a random seed that the
log names. In every second unit of 220 trials four threads copy memory as hard as they can.

Each difference has a class: **B**, a store that its writer had not read back; **X**, one that it
had completed itself, on which the running system relies too; **U**, a value that nobody stored.
A command that RP1 does not answer, a changed session, all ones or a time limit is
*unexplained*, not wrong, and also ends the run.

## Build

In a clean tree at the commit under test, in the repository root (`CARGO_BUILD_JOBS=2`):

```sh
target=${CARGO_TARGET_DIR:-"$PWD/target"}
image=$target/thumbv7m-none-eabi/release/takeover-q
client=$target/aarch64-unknown-linux-musl/release/takeover-q-client
cargo rp1 build --locked -p takeover-q --target thumbv7m-none-eabi --release
cargo rp1 check "$image" --require-note-version 0x204 --hot-exits 0
python3 lab/check-stack-bound.py "$image"
cargo build --locked --release --target aarch64-unknown-linux-musl -p takeover-q-client
python3 lab/takeover-q/cut_order.py "$client"      # nothing splits the last stores and the release
python3 lab/takeover-q/prepare.py "$image" "$client" "$OUT"
```

`prepare.py` writes the image, the client, `run-boot.sh`, a `manifest` and `SHA256SUMS` to the new
directory `$OUT`. Make a [RealOS boot set](../realos/README.md) from `$OUT/takeover-q.elf` with the
matching `rp1boot`, and copy the other files together into the guest directory `B`.

## Run

One cold boot. Capture UART0 and the console from before reset. Disable every automatic client:
the run must make the first start of the link. Until then UART0 shows only `PLAT_INIT ok=1` of this
image; `TQ1 ready` follows when `run-boot.sh` starts the link, and `TQ1 park` must never come. Load generic UIO and stop everything that uses the
other CPUs. Then, as root:

```sh
"$B/run-boot.sh" --subset bar2-keep --expect
"$B/run-boot.sh" --subset bar2-keep "$RUN_DIR"
```

- **Duration: 18 minutes** (HW: 18.1 minutes for 112,400 trials, 9.66 ms each on average, 7.0 to
  7.3 ms at the start and about 9.7 ms later). The client prints its rate and the time left every
  30 s. A pilot on a boot of its own with `--units 5 --controls 20` (HW: 1,340 trials at 7.01 ms)
  never counts.
- **Log: 10.4 MB** (HW), in `/dev/shm` during the run and then copied to the new directory `RUN_DIR`.
- **Afterwards always a cold boot**, whatever the result. The LAB words, the lanes and the block
  keep their last values and the client refuses to start on them.

The client checks the note of the booted firmware against the manifest, the first epoch, and that
all its words are 0. It stores only to `OWNER`, `CMD`, the lanes and `q`. It ends all its
processes when S gives no sign of life for 1 s, and proc1 stops reading the block 2 s after the last
command.

## Verdict

On the host, from the log alone:

```sh
python3 lab/takeover-q/verify.py bar2-keep "$RUN_DIR"
```

It computes the plan, every expected value and every text line again from the seed and compares them
with the log (under 1 minute). The pass lines, twelve `TQ CTL` lines apart:

```text
TQ CELL boot=1 row=Q1 path=BAR2 arm=keep planned=10000 valid=10000 invalid=N viol=0 unexpl=0 last=2500 body=4500 clean=2500 dirty=500 chainA=500 chainB=500 ...
TQ CELL boot=1 row=Q2 path=BAR2 arm=keep planned=100000 valid=100000 invalid=N viol=0 unexpl=0 last=25000 body=45000 clean=25000 dirty=5000 chainA=5000 chainB=5000 ...
TQ BOOT boot=1 trials=N boundary_last=ok verdict=PASS
TQ RESULT run=bar2-keep boots=1/1 cells=2/2 controls=ok class=none verdict=PASS not_implemented=...
```

| Verdict (exit status) | Meaning | Then |
|---|---|---|
| PASS (0) | no wrong value, everything planned is there | the bounds above, for this board, commit and kernel |
| FAIL (1) | a wrong value, also in a control or an incomplete boot | **stop, do not freeze the layout**; the class says which premise the values contradict |
| UNQUALIFIED (2) | no wrong value, but something is missing, unexplained or not as planned; `why=control` means that a control did not show its difference | nothing is known. Repair and repeat the whole run |

## What a PASS leaves open

- A store that lands after S took the lock but before S read that word. The first word S reads has
  the shortest exposure, so in half of the trials that is the lane O stored last.
- A store that lands after the last read of a trial, except where the next trial's first check
  still finds it.
- Rare cases. The bounds above are for a whole row. Alone, the 500 DIRTY cuts of Q1 and its 500
  trials of each chain give 6.0·10⁻³, and its 2,500 CLEAN cuts 1.2·10⁻³.
- Independence. One boot, one board and one temperature: if wrong values come in groups, the
  bounds are weaker than they look. There is no second boot in this subset.
- Longer scripts, other addresses, several endpoints at once, other kernels, and the parts that
  are not implemented.
- The product's own code. The lab copies its access sequence and does not call it.

## Host run

`cargo build --release -p takeover-q-client --features fake`, then `run ... --fake` with any
well-formed hashes: files and a thread that runs the firmware's observer take the place of the CM5.
`TAKEOVER_Q_FAULT=N` makes the owner of trial N leave its last store out, which must end the run
with FAIL. The log says `run=bar2-keep-fake`, and that never passes the verifier.
