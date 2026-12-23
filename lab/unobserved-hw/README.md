# unobserved-hw: RP1 waits whose ticket Linux spends without visible work

**HW · 2026-12-10, one cold boot per image, at `4fde6635`.** PASS for all three scenarios, and each
control reproduced its bug (below). The first run, earlier the same day, was INVALID on every
boot because proc1 then gave up opening the link after 10 s, before Linux opened it on the NFS root.

Main fixed three RP1 waits that could sleep to their deadline with work waiting, and covered them
only by host tests:

1. `RingRx::wait` (rp1-link 3119e2fa): a publication whose data the waiter did not see spent its
   receive ticket; the wait found the ring empty and slept on, and the next publication sent no
   doorbell.
2. `wait_any` with a service's receive ticket (60b86716): the same for a `Channel` or `Server`
   that a drain or `respond` had armed.
3. `wait_any` with a reply-credit ticket (3380b231): with the reply ring full, `respond` armed
   credit ticket T; a credit Linux had taken for an earlier pop reached T while the ring was
   full again, so Linux's next credit found T spent and sent no doorbell, and the wait ended in
   `NotifyLost` with space free.

This fixture produces each spend on hardware, from the Linux side, without taking the PCIe link
or PERSTn down, and shows whether the RP1 wait re-arms there.

## Result (HW · 2026-12-10)

**What passed:** with the image of this tree, 100 rounds per scenario, every round had its ticket
spent by the hook, woke on the real publication (`published_rang=1`, `ok`) and had no `INVALID`
or `HOOK_NOT_SPENT` round:

| Scenario | Woken | Elapsed, from just before `READY` |
| --- | --- | --- |
| 1: `RingRx::wait` | 100 of 100 | 21196 to 21205 µs |
| 2: `wait_any`, receive ticket | 100 of 100 | 21138 to 21144 µs |
| 3: `wait_any`, reply-credit ticket | 100 of 100 | 22162 to 22170 µs |

Each control, built at the main commit before its fix (8b50c957, 57f54acc, 383dbdfe) and run in
its own cold boot with the same driver, slept to its 1 s deadline in 100 of 100 rounds with
`NotifyLost` (1000005 to 1000009 µs), and its real publication never rang (`published_rang=0`):
`REPRODUCED` for all three. So on this hardware the re-arm is what wakes each fixed wait. Both
cores stayed `Running` in every boot, and UART0 showed only the startup line.

**What it does not show:** the limits below still hold. `READY` and the settle do not show that
proc1 slept in WFE when the spend landed; in scenarios 2 and 3 a spend before the wait's first
probe cannot be told from one during the wait; the PASS covers the image of this tree, and the
comparison rests on each control's `REPRODUCED`. Nor does it show a spend from product code, the
overwrite mid-wrap spend, or a lost session (see the last section).

## What runs

- **Waiter** (`unobserved-hw`, this package, proc1): per round, on `[scenario, round,
  deadline_ms, 0]` from the polled `go` ring, it prepares the scenario, sends `READY` on the
  polled `report` ring, enters the wait with the round's deadline, and reports the wait's result,
  its duration from just before `READY`, and the setup's own outcome and count. It uses product
  API only.
  - Scenario 1: a 1 ms `RingRx::wait` on the empty IRQ ring `dn` first, which must time out: it
    replaces and cancels any ticket armed earlier (at open, or left by a previous round), so the
    only ticket the hook can spend is the one the measured wait arms. Then `RingRx::wait` on
    `dn`.
  - Scenario 2: `Channel::respond` on `ch` until idle (no request, so its receive ticket is
    armed), then `wait_any` on `ch`.
  - Scenario 3: the same, after Linux queued four requests: `respond` fills the depth-4 reply
    ring, and its next call arms reply credit; the report counts the four replies (`served`).
- **Driver** (`ping-client`'s `unobserved-hw SCENARIO [ROUNDS [DELAY_MS [DEADLINE_MS]]]`,
  defaults 100, 20 and 1000): per round it sends `go`, waits for `READY` and 1 ms more, then
  calls the scenario's spend hook every 50 µs until it rings, which happens only for a ticket
  RP1 has armed and nobody has published yet, or until a quarter of DEADLINE_MS has passed since
  `go`. Without a spend it publishes nothing, so proc1's wait times out with nothing to take and
  the next round starts clean. The hooks are `rp1-linux` `test-hooks`:
  - 1 and 2: `RingTx::__wake_without_data` on `dn` or `ch`'s request ring, the IRQ publication
    of a send with no message pushed.
  - 3: `RingRx::__publish_credit_now` on `ch`'s reply ring, a credit with no slot freed, while
    the ring is still full.

  After DELAY_MS it makes the real publication through a hook that is the product path plus
  whether it rang: a send on `dn` or a request on `ch` (`__send_reporting_wake`), or one reply
  taken from `ch` (`__try_recv_reporting_credit`). It prints one `UNOBSERVED_HW_ROUND` line with
  `spent`, the attempts, `published_rang`, the monotonic times since `go` of `READY`, the spend
  and the publication, and proc1's report.
- **Controls** (`build-control.sh SCENARIO OUT`): this package's firmware source, unchanged, built with
  the last main commit before the scenario's fix (8b50c957, 57f54acc and 383dbdfe) and that
  commit's own `cargo rp1`, in a temporary worktree. The script fails unless the image records
  that commit as its source. The recorded comparison used the same wire-3 driver for both images.
  **STATIC.** These control images require that wire-3 driver. The wire-4 driver
  refuses them, so skip the controls on wire 4. The recorded results stand for wire 3.

Expected, from the code: with the image of this tree, the spend wakes proc1, which finds no work
under a spent ticket, arms a fresh one and sleeps; the real publication rings
(`published_rang=1`) and the wait returns about DELAY_MS + 1 ms after `READY`. With a control,
the wait sleeps on after the spend, the publication finds the ticket spent and does not ring
(`published_rang=0`), and the wait ends at its 1 s deadline with `NotifyLost` in all three
scenarios: the final probe of `RingRx::wait` (8b50c957) or the final scan of `wait_any`
(57f54acc, 383dbdfe) finds the work with no doorbell event since the spend's.

Where proc1 is when the spend lands is not observed: `READY` and the 1 ms settle do not show that
proc1 sleeps in WFE. In scenario 1 the spend can hit only the ticket the measured wait armed on
its first probe, so proc1 is inside the wait, asleep or about to be (a doorbell before its WFE
makes the WFE return at once, and the next probe sees the event). In scenarios 2 and 3 the ticket
already exists at `READY`, so the spend can also land before the wait's first probe; the fixed
wait then re-arms on that first probe, which is the same fix. The report cannot tell these
rounds apart.

## Running it

One cold boot per image, on any boot path (initramfs or NFS root): the image of this tree runs
`unobserved-hw 1`, `2` and `3` as three separate runs, in that order, into `s1.txt`, `s2.txt`
and `s3.txt`; each control image runs its own scenario into `sN.txt`. Linux may open the link any
time after RP1 starts (on the NFS root the first open came about 50 s after RP1 started, HW
2026-12-10): proc1 waits for it with no time limit, and serves `go` until RP1 is reloaded, so the
runs may come any time apart and in any order. A run drains what an earlier one left in `report`
and `ch`'s reply ring (`stale`).

A setup failure ends the image before any round: proc1 stops with a reason the driver prints in
its `UNOBSERVED_HW_ERROR` line, with the reason, line and file of every core that is not
running. Reasons: `0x5e01` link open rejected, `0x5e02` proc0 ended before the link started,
`0x5e03` the open could not wait, `0x5e04` a report could not be sent, `0x5e05` `go` could not
be read. A panic records its file and line (`panic-location`).
Then `verify.py LOG --bundle ID` for the image of this tree, and
`verify.py LOG --bundle ID --control N` for a control. The verifier's docstring holds the fixed
plan and the rules. Lines: `UNOBSERVED_HW_SCENARIO scenario=N
result=PASS|FAIL|INVALID|HOOK_NOT_SPENT`, `UNOBSERVED_HW_VERDICT
result=PASS|FAIL|INVALID|HOOK_NOT_SPENT`, and
`UNOBSERVED_HW_CONTROL scenario=N result=REPRODUCED|NOT_REPRODUCED|HOOK_NOT_SPENT|INVALID`.
`HOOK_NOT_SPENT` means the hook never found an armed ticket to spend in some round, so the round
did not set up its scenario; it is neither a pass nor a reproduction. A round counts as woken only
with `published_rang=1`, `ok` and an elapsed time between DELAY_MS and the publication plus
50 ms, and as asleep only with `published_rang=0`, the control's `NotifyLost` and an elapsed time
at the deadline; both need the spend within the first quarter of the deadline, the publication
within its first half, and the setup as planned (scenario 3: four replies). Any other round, and
any capture that is not exactly the planned records in order, is `INVALID` with the reason.

## What a PASS would and would not show

- Would: on hardware, when Linux spends each of these RP1 tickets without visible work, the RP1
  wait of this tree arms a fresh ticket, so Linux's next real publication, made well inside the
  wait, rings and wakes it. Together with a `REPRODUCED` control for the same scenario (its own
  run), the same timed spend leaves the pre-fix wait asleep to its deadline, so the re-arm is
  what wakes it. A PASS alone covers the image of this tree only.
- Would not: a spend arising from product code. Each spend is forced by a `test-hooks` lab hook
  in rp1-linux; Linux's product publications do not publish without new work, and a credit
  arriving late at a ticket armed again (scenario 3's real race) needs a delay inside one Linux
  pop that the fixture replaces by an early credit. Nor does it show the overwrite mid-wrap
  form of a spend, or a lost session: `LinkLost` from a reply's wake and the batch stop need a
  real PERSTn loss, because RP1's session check reads only `SHM_STATUS`, the boot epoch and the
  generation, which only startup publication and the PERSTn handler write; a proc0 terminal
  (panic, fault or stop) changes proc0's status block only, so proc1's calls go on and Linux
  sees `PeerDown(Terminal)`.

`Server::new`'s refusal of an overwrite reply ring has no hardware form here: `Server` is built
only by generated attachment of an `rpc` declaration, and `cargo rp1` already rejects `overflow`
on an `rpc` (host test in rp1-build).
