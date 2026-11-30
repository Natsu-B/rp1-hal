# Gate and IRQ57 of proc1, read only (STATIC / HW 未検証)

This image answers two questions with reads: what proc1 reads at the gate `0xf8000008` after proc0
has opened it, and whether IRQ57 becomes pending on proc1 while Linux uses SCMI. It has not been
run on hardware.

Its own code does not write the gate and does not enable a line on proc1. The only write of proc1
is ICPR1 bit 25, which clears proc1's own pending bit. Writing the gate from proc1 is another image
and another decision.

## Sequence

Cold boot, real OS at multi-user. Write each command word to the link page + 0x28 and wait for its
`GATE_DONE` before the next.

| Command | Proc1 does | Lines on UART0 |
|---|---|---|
| (boot) | Waits | `GATE_READY nonce=<8 hex> steps=5` |
| `0x47505200` | Nothing. Proc0 reads its gate, ISER1, ISPR1 and PROC_EVENTS | `GATE_BEGIN step=R0`, `GATE_DONE step=R0 requests=<n> p0_gate=0x1 p0_iser1=0x2200000 p0_ispr1=<x> p0_events=<x> started=0x0 done=0x0` |
| `0x47505201` | Reads ISER0, ISER1 and ISPR1. If no line is enabled, clears ICPR1 bit 25 and reads ISPR1 | `GATE_BEGIN step=R1`, `GATE_DONE step=R1 requests=<n> p1_iser0=0x0 p1_iser1=0x0 p1_ispr1_before=<x> p1_ispr1_cleared=<x> started=0x1f done=0x1f` |
| `0x47505202` | Reads the gate once | `GATE_BEGIN step=R2`, `GATE_DONE step=R2 requests=<n> p1_gate=<x> p0_gate=0x1 started=0x3f done=0x3f` |
| `0x47505203` | Reads ISPR1 | `GATE_BEGIN step=R3`, `GATE_DONE step=R3 requests=<n> p1_ispr1=<x> started=0x7f done=0x7f` |
| | Linux reads `clk_summary` 30 times (360 requests) | |
| `0x47505204` | Reads ISPR1 | `GATE_BEGIN step=R4`, `GATE_DONE step=R4 requests=<n> p1_ispr1=<x> p0_gate=0x1 started=0xff done=0xff`, then `GATE_END nonce=<same> requests=<n> result=COMPLETE` |

`started` and `done` are one bit for each access of proc1. Proc1 sets `started` before the access
and `done` after it. If proc1 does not answer within 200 ms, proc0 prints `GATE_STALL step=R<n>
requests=<n> started=<x> done=<x>` and `GATE_END ... result=ABORTED`, and takes no further command.
The bit in `started` that is not in `done` is the access that did not return. Proc0 keeps serving
SCMI.

`p0_iser1` is IRQ53 and IRQ57. A clear of IRQ53 (a PERSTn detector that is off) is not an error here.

## Outcome

`classify.py <uart0 log>` checks the order and the values and prints one outcome.

| Outcome | p1_gate bit 0 | IRQ57 pending on proc1 | Meaning |
|---|---|---|---|
| `SHARED_READ_NO_LINE` | 1 | no, with 240 requests or more | Proc1 reads the open gate and the line does not reach it. Whether the output of the gate differs for each core stays open |
| `SHARED_READ_LINE` | 1 | yes | The line reaches proc1 |
| `CLOSED_READ_NO_LINE` | 0 | no | Proc1 reads another value than proc0. A write could show whether it has its own gate |
| `CLOSED_READ_LINE` | 0 | yes | The line reaches proc1 without its gate |
| `NONE` | | | Stalled, aborted, a wrong line order, fewer requests, proc0's gate changed, or a line enabled on proc1 |

A pending bit of a disabled line stays set until it is cleared, so a short pulse is not lost
(INFERRED from the NVIC). Both cold boots must give the same outcome.

## Abort and recovery

Stop and write no further command if a line above is missing for 5 s, on `GATE_STALL`, on a Linux
SCMI timeout or error, or if a core is not `Running` in `linux-status`. Everything the image touches
is lost at a reset. Recovery is a forced cold boot with the known-good boot set.
