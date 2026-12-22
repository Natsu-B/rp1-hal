# Relay line from proc0 to proc1 (R2-0)

This image decides which interrupt line proc0 can use to hand an SCMI request to proc1:

- relay A: proc0 forces IO_BANK1 `PROC1_INTF` bit 0; proc1's line 1 should become pending and
  nothing else (proc0's line 1, the bank's MSI-X vector 1 to Linux).
- relay B: proc0 forces IO_BANK0 `PROC1_INTF` bit 27 (proc1's line 0), and proc1 pends its own
  line 57 (two stages).

It follows the R2-0 probe specification with its amendment (the MSI-X observation is RP1's own
`INTSTATL`, the link stages run only after clean pre-link stages, load is a measured SCMI
request count, and the two boots compare named fields). HW (2026-12-07, two boots):
`RELAY_DECISION design=A`.

The image declares no doorbell, GPIO interrupt or custom handler on either core, so bank-0 bit 27
and lines 0 and 1 of both cores are unused by it. proc0 serves SCMI in every stage, as in every
image.

## Stages

P0..PB1 run inside the platform init, after the log and before the PCIe endpoint (the position of
the IRQ sweep): Linux cannot reach RP1 and no MSI-X message can be sent. P0 and P1 run in the log
step, the only step that holds `&mut Proc0` (the launch needs it); P2, PA and PB1 in the hook that
follows it. Nothing of the init runs between the two. After the link, Linux writes one command per
stage to the lab word at link page + 0x3ec8 (`lab-word write command VALUE`).

| Stage | When | Command | What | Stops |
|---|---|---|---|---|
| P0 | before link | — | proc0 reads bank 1 (10 words from `INTR`), bank 0 `INTR` and `PROC1_INTE/F/S`, its `ISER0`, `ISPR0`, `INTSTATL` and `MONITOR2`. Gate A: bank-1 `PROC1_INTE/F/S` all 0. Gate B: bit 27 of bank-0 `PROC1_INTE/F/S` all 0 | a closed gate: that bank's write stages report `skip=REFUSED`. Link already up (warm): every write stage `skip=WARM` |
| P1 | before link | — | launch proc1, TIMER before and after (`launch_us`), proc1's TIMER at `main1` (`start_us`) | no proc1 within 100 ms: abort |
| P2 | before link | — | proc1 reads its `ISER0/1`, `ISPR0/1`, `IABR0/1` | line 0, 1 or 57 enabled: abort |
| PA | before link, gate A | — | 3 pulses on bank 1, then the control (below) | proc1's line already pending: `PENDING_BEFORE`. CLR readback not 0: abort (`STUCK`) |
| PB1 | before link, gate B | — | the same on bank 0, bit 27, line 0 | as PA |
| L0 | after link | `0x52300000` | P0's reads and P2's reads again, SCMI request count | bank-1 `PROC1_*` not 0: A stops (`REFUSED_AFTER_LINK`); bank-0 bit 27 not 0: B stops |
| LA | after link | `0x52300001` | only if PA passed every check: one proc0-only pulse (SET, read `PROC1_INTF` and `INTSTATL`, CLR), then as PA | PA not clean: `skip=PRELINK`. `INTSTATL` bit 1 rose: `MSIX`, A stops |
| LH | after link | `0x52300002` | only if LA passed: proc1 handles IRQ 1; proc0 forces once per ms until 1,000 forces and 360 SCMI requests, at most 3.5 s | a force not handled within 1 ms: `HANDLER`; `INTSTATL` bit 1 rose: `MSIX`; time out: `CAP` |
| LB1 | after link | `0x52300003` | only if PB1 passed: as LA on bank 0 | as LA, bit 0 of `INTSTATL` |
| LB2 | after link | `0x52300004`: not approved; `0x5230b204`: approved | proc1's line 57: vector, priority, enable with `ARMED = 0`, a watch window until 120 SCMI requests (at most 3 s), then 1,000 × (`ARMED = 1`, pend, wait 1 ms) | an entry with `ARMED = 0`: `DIRECT57`; a pend not entered: `NO_ENTRY` |
| L9 | after link | `0x52300005` | as L0 | — |

A pulse: proc1 clears its pending bit of the line and reads `ISPR0` (set: `PENDING_BEFORE`);
proc0 reads `INTSTATL`, SETs the force, reads `PROC1_INTF`, `PROC1_INTS`, `PROC0_INTS`,
`PCIE_INTS`, `INTSTATL` and its own `ISPR0`; proc1 reads `ISPR0` (`delivered`); proc0 CLRs and reads
back `PROC1_INTF` / `PROC1_INTS` (bank 1: all bits 0; bank 0: bit 27 0); proc1 clears and reads
`ISPR0` (`after`). The control: proc1 clears, waits 1 ms, reads `ISPR0`. A pulse stage is clean when
all 3 pulses were delivered, the force showed in `PROC1_INTF` and `PROC1_INTS`, the readbacks
were 0, and `p0_leak`, `pcie`, `msix`, `msix_before`, `p0_ints`, `after` and `control` are 0.

proc1 marks each access in `started` before it and in `done` after it (its handlers in bits 24 and
up). If proc1 does not answer within 200 ms, proc0 prints `RELAY_STALL <stage> started=<x>
done=<x>` and takes no further command; a force that was up is cleared first.

## Writes

Every register write of the image's own code is a function of `src/w.rs`, one row each.
`static_check.py` checks the built image; `lab/test_scmi_relay_probe.py` checks the source.

| Row | Core | Register | Value | Stage | Restore |
|---|---|---|---|---|---|
| `WA-set` | proc0 | bank-1 `PROC1_INTF` SET alias `0x400d_6114` | bit 0 | PA, LA, LH | `WA-clr` in the same pulse |
| `WA-clr` | proc0; proc1's IRQ 1 handler in LH | bank-1 `PROC1_INTF` CLR alias `0x400d_7114` | bit 0 | PA, LA, LH | (is the restore), read back |
| `WB-set` | proc0 | bank-0 `PROC1_INTF` SET alias `0x400d_2114` | bit 27 | PB1, LB1 | `WB-clr` |
| `WB-clr` | proc0 | bank-0 `PROC1_INTF` CLR alias `0x400d_3114` | bit 27 | PB1, LB1 | (is the restore), read back |
| `WN-icpr0(1)`, `WN-icpr0(0)` | proc1 | own `ICPR0` | bit 1 / bit 0 | PA, LA, PB1, LB1, LH | — |
| `WN-ipr1` | proc1 | own `IPR 1` `0xe000_e401` | priority 6 | LH | left; the line is disabled at the end |
| `WN-iser0` | proc1 | own `ISER0` | bit 1 | LH | `WN-icer0`, `WN-icpr0(1)` |
| `WN-icer0` | proc1 (thread; handler after 16 empty entries) | own `ICER0` | bit 1 | LH | — |
| `WV-1` | proc1 | proc1's vector entry 17 | the handler; the default at the end | LH | only while the entry is the default |
| `WC-icpr1` | proc1 | own `ICPR1` | bit 25 | LB2 | — |
| `WC-ipr57` | proc1 | own `IPR 57` `0xe000_e439` | priority 6 | LB2 | left |
| `WC-iser1` | proc1 | own `ISER1` | bit 25 | LB2, approved only | `WC-icer1`, `WC-icpr1` |
| `WC-ispr1` | proc1 | own `ISPR1` | bit 25 | LB2 | the handler's entry consumes it |
| `WC-icer1` | proc1 (thread; handler on an unexpected entry) | own `ICER1` | bit 25 | LB2 | — |
| `WV-57` | proc1 | proc1's vector entry 73 | the handler; the default at the end | LB2 | only while the entry is the default |
| `WS` | both | the crate's `.shared` words, the lab COMMAND word (cleared at start) | — | all | image memory |

Never written: pads, `GPIO_CTRL`, any `INTE` or `INTR`, any `PROC0_*` or `PCIE_*` register,
`PROC_EVENTS`, `HOST_EVENTS`, `0xf8000008`, the SCMI shmem, proc0's NVIC, clocks. The product
code linked into the image (platform init, runtime launch) writes what it writes in every image.

Reads added by the amendment, both plain reads with no side effect (regdb `pcie-apbs.toml`:
`hardware_read = "plain"`): PCIE_APBS `INTSTATL` `0x4010_8108` (raw source level of MSI-X vectors
0..31; bit 1 is IO_BANK1's vector, bit 0 IO_BANK0's) and `MONITOR2` `0x4010_81a4` (bit 20, link
up; the platform init reads it too).

## UART0 lines

```
RELAY_START nonce=<8 hex>
RELAY_BEGIN <stage>
RELAY_DONE <stage> <fields> result=<word> started=0x<x> done=0x<x>
RELAY_STALL <stage> started=0x<x> done=0x<x>
PLAT_INIT ok=1 ...
RELAY_READY nonce=<same> state=<RUN|ABORTED>
RELAY_SUMMARY abort=<none|NO_ALIVE|LINE_ENABLED|STALL|STUCK> a_stop=<..> b_stop=<..> b2=<..>
RELAY_END nonce=<same> requests=<n> result=<COMPLETE|ABORTED>
```

One `RELAY_DONE` per stage, then the summary and the end marker. A boot whose run aborted before
the link prints `RELAY_READY ... state=ABORTED`, the summary and `RELAY_END ... result=ABORTED`
after `PLAT_INIT`.

## Outcome

`classify.py <uart0 log> [--dmesg FILE ...] --approve-b2 <0|1>` prints `RELAY_NOTE` lines and
`RELAY_PROBE a=<..> b1=<..> b2=<..> launch_us=<n> start_us=<n> b1_proc1=<inte>,<intf>,<ints>
b0_proc1_bit27=<0|1>`, and exits 1 for a boot that is not complete.

| Letter | Values, first match wins |
|---|---|
| `a` | `ABORT` (no `RELAY_END ... COMPLETE`, a stall, `STUCK`, warm start, a Linux SCMI error, marks that differ), `REFUSED`, `REFUSED_AFTER_LINK`, `PENDING_BEFORE`, `MSIX` (`INTSTATL` bit 1 rose with a force), `LEAK` (proc0's line 1 pending), `UNPROVEN` (bit 1 already up before a force), `NO_LINE` (PA 0/3 with every other check clean, LA skipped), `HANDLER`, `UNPROVEN` (LH below 1,000 forces or 360 SCMI requests), `OK`, `INCONSISTENT` |
| `b1` | `ABORT`, `REFUSED` (before or after the link), `MSIX`, `LEAK`, `UNPROVEN`, `NO_LINE`, `OK`, `INCONSISTENT` (also proc1's line 0 pending before a force) |
| `b2` | `ABORT` (also: the image's approval differs from the campaign file), `NOT_APPROVED`, `DIRECT57`, `NO_ENTRY`, `UNPROVEN` (fewer than 120 SCMI requests in the watch window), `OK`, `INCONSISTENT` |

`OK` needs every pulse stage of its bank clean before and after the link, the handler loop
complete under load (A) or 1,000 / 1,000 entries with no unexpected entry (B2), and L9 equal to L0
on the bank's `PROC1_*` bits and proc1's line.

`classify.py --decide <boot 1> <boot 2>` compares `a`, `b1`, `b2`, `b1_proc1` and
`b0_proc1_bit27` (not the times) and prints `RELAY_DECISION design=<A|A_UNDECIDED|B|PENDING_B2|NONE>`.
`a=UNPROVEN` or `a=INCONSISTENT` on both boots gives `A_UNDECIDED` (A neither shown nor refuted; a
new campaign is needed), never `B` or `PENDING_B2`.

Both forms also print `RELAY_LIMIT`: the MSI-X observation has no positive control (the `INTSTATL`
address and meaning are checked statically; the bank's `PCIE_INTS` = 0 is observed separately at
every pulse). A boot's line adds the `INTSTATL` words read at L0 and L9.

## Abort and recovery

The runner writes no further command after: no `RELAY_DONE` within 5 s, `RELAY_STALL`, a Linux
SCMI timeout or error, a core that is not `Running`, or `result=ABORTED`. No second boot follows a
failed one. Recovery is a forced cold boot with the known-good boot set; the image writes nothing
that survives a reset (INFERRED for RP1 registers).
