# log-end: a core that ends while it holds the log

**STATIC.** Built in CI; no hardware run recorded.

The UART0 log is one Peterson lock shared by the two cores. Main code waits for the other core
without a deadline. Before the release at a core's end (rp1-rt's terminal paths call the
generated `__rp1_log_end`, which runs `Logger::end_of_core`), a core that stopped, panicked or
faulted inside a message kept its claim, so the other core's main code waited in its next log
call for the rest of the firmware epoch. The lock model's host tests show both sides; this
fixture shows them on hardware for one schedule per image.

## What runs

- **proc0, the survivor**: starts the platform, logs `LOG_END_BOOT variant=<variant>
  epoch=<epoch>` (the status epoch of this boot), starts its SysTick (1 ms), launches proc1, logs
  `LOG_END_GO` and tells proc1 to go. It waits up to 1 s for proc1 to hold the log (else it stops
  with 2, `NO_HOLDER`, without logging: a log call there could be the one the witness sees), then
  arms the witness, logs `P0-DONE`, disarms it, and times that call with TIMER.
  After it returns, it looks for proc1's terminal record for up to 100 ms (the release comes
  before the record is published) and logs `LOG_END_RETURN us=<µs> ok=<0|1> entered=<0|1>
  p1_state=<state> p1_reason=<reason>`, then stops with 0x600d.
- **proc0's SysTick**: beats (`status::beat`), and while proc0's main code has the witness armed
  and proc1 holds the log it checks proc0's own IN_LOG (`rp1_hal::logging::__in_log`,
  `test-hooks`); if set, it sets `ENTERED`. The witness is armed only around the `P0-DONE` call,
  so `ENTERED` means that this call was entered while proc1 held the log: a contested call.
  IN_LOG is set at the start of the call, before it asks for the lock, so `ENTERED` does not show
  that the call has run an iteration of its wait for proc1; proc1 ends after it, so the call
  waits from then on.
- **proc1, the holder**: logs one message whose `Display` impl writes the prefix
  `P1-PREFIX-0123456789abcdefghijklmnopqrstuv`, marks that it holds the log and waits for
  `ENTERED`. Only then does it end, inside the message:
  - default (`thread-stop`): `status::stop(0x10e)` in thread mode;
  - `handler-panic`: its SysTick handler (1 ms) panics while it preempts the holder;
  - `display-fault`: `udf` in the `Display` impl, a UsageFault in thread mode.
  Without `ENTERED` within 1 s it stops with 4 (`NO_WITNESS`) instead. If the message ever
  returned, proc1 would stop with 3.
- No link and no shared memory: Linux reads the status words read-only (`linux-status`), which
  needs no startup request.
- **Control** (`build-control.sh VARIANT OUT`): the same source, unchanged, built against the
  commit before the release. That commit lacks the witness function, so the script adds the same
  read-only function to it and nothing else. It checks the commit recorded in the image and that
  the image has no `__rp1_log_end`.
  **STATIC.** This control image requires wire-3 `linux-status`. The wire-4 client
  refuses it, so the paired procedure below applies only to wire 3. There is no
  wire-4 control.

## Procedure

Per image, one cold boot, the fixed image and its control in the same campaign. Each boot gets
its own record (one directory) holding the power-on transcript, the raw UART0 capture and both
status reads, all taken in that boot; the verifier's epoch check is only a consistency check
(an epoch value can repeat after a cold power cycle), so the record is what binds the three
files to one boot.

1. Capture UART0 from before power-on and keep the raw capture: the control's tail claim is
   about its bytes. `verify.py` reads the file as bytes and judges from the boot marker on:
   - `LOG_END_BOOT` must occur exactly once in the whole capture (counted on bytes; zero or
     two is INVALID).
   - On the marker's line, before it, only a runner prefix `[<time>] ` and then a run of NUL
     bytes may stand. The RP1 UART sends NULs as it leaves reset (two in every raw capture of
     a273 and a278), so the marker does not start its line. Printable text there is INVALID.
     Earlier lines are what the previous image printed before the power cycle; they are not
     judged.
   - From the marker on: LF line ends, no CR or NUL byte, at most one runner prefix per line,
     and at most one LF after the last line. A CR, a second LF or any other byte after the
     control's prefix is INVALID.
2. After Linux is up and at least 2 s after `LOG_END_GO` or the prefix, save `linux-status`
   twice, at least 1 s apart (STATUS1, STATUS2).
3. Judge: `verify.py VARIANT fix UART0 STATUS1 STATUS2` for the fixed image,
   `verify.py VARIANT control UART0 STATUS1 STATUS2` for the control.

## Expected, from the code

Fixed image: the prefix line is cut after its last byte and ended by proc0's one line feed;
the next line is `P0-DONE`, then `LOG_END_RETURN` with `ok=1 entered=1` and proc1's terminal
record. The call time is the wait for proc1's end after the witness (up to a SysTick period on
each side) plus the time to put the line into the UART FIFO; no lower bound is claimed.
`linux-status`: proc1 Stopped 270, Panicked 0 or Fault 6 by variant; proc0 Stopped 24589
(0x600d); the epoch of `LOG_END_BOOT`.

Control: the prefix is the last thing on UART0; `P0-DONE` never appears; `linux-status` shows
proc1's end as above (reached only after the witness), and proc0 Running with its beat moving
between the two reads (its SysTick runs, its main code waits in the log).

## What the verifier judges

`verify.py` needs these witnesses for any verdict but INVALID: the boot and go lines, a positive
even epoch in the boot line that both well-formed status reads repeat (consistent with one boot;
the record binds them), status headers whose `shm`, `pcie` and `scmi` fields have a form that
`linux-status` prints (their values are not judged), the
prefix once after the go line (proc1 held the log and had sent that much), proc1's terminal
state and reason for the variant in both reads (reached only after proc0 was seen inside its
log call; `NO_WITNESS` is INVALID), and proc0 alive (Running with a changing beat, or Stopped
with 0x600d). A proc0 that is Running with a still beat is INVALID: a waiting log call is then
not told from a stalled core. A proc0 Stopped with 2 (`NO_HOLDER`) is INVALID: its `P0-DONE`
call never ran.

- `fix`: PASS when the prefix line is exactly the prefix, the next line is exactly `P0-DONE`,
  `LOG_END_RETURN` follows as the last line with `ok=1`, proc1's state and reason and at most
  100 ms, and proc0 is Stopped with 0x600d. `entered=0` is INVALID; otherwise FAIL.
- `control`: REPRODUCED when neither `P0-DONE` nor `LOG_END_RETURN` came out, the last line of
  UART0 is exactly the prefix, and proc0 is Running with a changing beat; NOT_REPRODUCED if
  proc0's message came out.

## What it can and cannot support

- Can: for each image's one schedule, that a core ending in that way inside a message no
  longer blocks the other core's main code, that the bytes of the cut message stop at the cut,
  and (with the control REPRODUCED) that the release is what lets the survivor return.
- One boot covers one schedule: proc1 ends after proc0 was seen inside its contested call
  (entered, not necessarily past its first wait check). A core that ends while it
  is only taking the lock, a handler cut by a second end, an end while proc0's main code is not
  yet in its call, and ends that cannot record (a broken stack, lockup) are not exercised; the
  lock model's host tests cover the interleavings.
- The 100 ms bound is a lab criterion, not a product bound.

## Build

At the commit under test, in the repository root (`CARGO_BUILD_JOBS=2`):

```sh
cargo rp1 build --locked -p log-end --target thumbv7m-none-eabi --release [--features handler-panic|display-fault]
lab/log-end/build-control.sh thread-stop OUT   # or handler-panic, display-fault
```
