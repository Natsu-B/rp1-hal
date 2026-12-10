# unobserved-hw: RP1 waits whose ticket Linux spends without visible work

**STATIC · not run.** Nothing here has run on hardware; the expectations below come from the code.

Main fixed three RP1 waits that could sleep to their deadline with work waiting, and covers them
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

## What runs

- **Waiter** (`unobserved-hw`, this package, proc1): per round, on `[scenario, round,
  deadline_ms, 0]` from the polled `go` ring, it prepares the scenario, sends `READY` on the
  polled `report` ring, enters the wait with the round's deadline, and reports the wait's result
  and its duration from `READY`. It uses product API only.
  - Scenario 1: `RingRx::wait` on the empty IRQ ring `dn`.
  - Scenario 2: `Channel::respond` on `ch` until idle (no request, so its receive ticket is
    armed), then `wait_any` on `ch`.
  - Scenario 3: the same, after Linux queued four requests: `respond` fills the depth-4 reply
    ring, and its next call arms reply credit; the report counts the four replies (`served`).
- **Driver** (`ping-client`'s `unobserved-hw SCENARIO [ROUNDS [DELAY_MS [DEADLINE_MS]]]`,
  defaults 100, 20 and 1000): per round it sends `go`, waits for `READY` and 1 ms more, then
  calls the scenario's spend hook every 50 µs until it rings, which happens only for a ticket
  RP1 has armed and nobody has published yet. The hooks are `rp1-linux` `test-hooks`:
  - 1 and 2: `RingTx::__wake_without_data` on `dn` or `ch`'s request ring, the IRQ publication
    of a send with no message pushed.
  - 3: `RingRx::__publish_credit_now` on `ch`'s reply ring, a credit with no slot freed, while
    the ring is still full.

  After DELAY_MS it makes the real publication through a hook that is the product path plus
  whether it rang: a send on `dn` or a request on `ch` (`__send_reporting_wake`), or one reply
  taken from `ch` (`__try_recv_reporting_credit`). It prints one `UNOBSERVED_HW_ROUND` line with
  `spent`, the attempts, `published_rang` and proc1's report.
- **Controls** (`build-control.sh SCENARIO OUT`): this package's source, unchanged, built with
  the last main commit before the scenario's fix (8b50c957, 57f54acc and 383dbdfe) and that
  commit's own `cargo rp1`, in a temporary worktree. The driver is the same for both images.

Expected, from the code: with the image of this tree, the spend wakes proc1, which finds no work
under a spent ticket, arms a fresh one and sleeps; the real publication rings
(`published_rang=1`) and the wait returns about DELAY_MS + 1 ms after `READY`. With a control,
the wait sleeps on after the spend, the publication finds the ticket spent and does not ring
(`published_rang=0`), and the wait ends at its 1 s deadline: scenario 1 in its final scan,
scenarios 2 and 3 in `wait_any`'s final scan (scenario 3 as `NotifyLost`).

## Running it

One cold boot per image: the image of this tree runs `unobserved-hw 1`, `2` and `3` in that order
into `s1.txt`, `s2.txt` and `s3.txt`; each control image runs its own scenario into `sN.txt`.
Then `verify.py LOG --bundle ID` for the image of this tree, and
`verify.py LOG --bundle ID --control N` for a control. The verifier's docstring holds the fixed
plan and the rules. Lines: `UNOBSERVED_HW_SCENARIO scenario=N result=PASS|FAIL|HOOK_NOT_SPENT`,
`UNOBSERVED_HW_VERDICT result=PASS|FAIL|HOOK_NOT_SPENT`, and
`UNOBSERVED_HW_CONTROL scenario=N result=REPRODUCED|NOT_REPRODUCED|HOOK_NOT_SPENT|INVALID`.
`HOOK_NOT_SPENT` means the hook never found an armed ticket to spend in some round, so the round
did not set up its scenario; it is neither a pass nor a reproduction.

## What a PASS would and would not show

- Would: on hardware, when Linux spends each of these RP1 tickets without visible work, the RP1
  wait of this tree arms a fresh ticket, so Linux's next real publication rings and wakes it;
  with a control the same spend leaves the wait asleep to its deadline, so the re-arm is what
  wakes it.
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
