# Interrupt sweep image (HW 2026-11-15)

`irq-sweep` answers one question for each line whose IRQ number was only an estimate before it: which NVIC
pending bit of proc0 does the block's interrupt output raise? No line is enabled, so no handler
runs; the image has no handlers at all.

HW (2026-11-15, 2 boots, identical results): all 9 lines ROUTED to the IRQ of the table
below, on the image as first built. The five DesignWare blocks pended only with the wrapper open
(`wrap0:0/3,wrap1:3/3`), the ADC with both stimuli (`force:3/3,real:3/3`), PWM1 and both IO
banks when forced (`force:3/3`); no other pending bit appeared, and the sweep took about 0.7 s.
Later changes to the image and its checker (the stricter verdict below, the reset and cleanup
handling) are STATIC until the next run.

| IRQ | Block | Stimulus | Runs only if |
|---|---|---|---|
| 7, 9, 10 | I2C0, I2C2, I2C3 | controller enabled and idle (`TX_EMPTY`), unmasked; wrapper `+0x108` closed (`wrap0`), then open (`wrap1`) | no pin selects the block's function |
| 20, 22 | SPI1, SPI3 | block enabled with an empty FIFO (`TXEI`), unmasked; `wrap0`, then `wrap1` | no pin selects the block's function |
| 52 | ADC | `INTF` forced (`force`); then one temperature conversion into the FIFO with `INTE` set (`real`) | the driver's `init` succeeded at startup |
| 41 | PWM1 | `INTF` forced; no channel is enabled | GPIO45 (fan) selects no function (FUNCSEL = NULL) |
| 1, 2 | IO_BANK1, IO_BANK2 | one bit of `PROC0_INTF` forced | `PROC0_INTE`, `PROC0_INTF`, `PROC0_INTS` all read 0 |

This image's table excludes DMA (40), SPI5 (24), PIO (50/51), CLOCKS (59)
and VBUS (60). The pad-detached SPI fixture sweeps SPI5
([Interrupts §4](../../docs/interrupts.md#4-根拠)).

For each line: prerequisites, then three trials of each stimulus. A trial checks the block's
baseline (explicit masks and values), clears the target pending bit, raises the source, reads
both pending words and the block's status, then deasserts: lowers the source, reads the block's
output back low, clears the target bit and checks that it stays clear. How the block is left
depends only on what was done to it (`exit=` on the result line): a block that was only read
(a prerequisite failed) gets no further access (`untouched`); a written one, however its line
ended, is deasserted once more, its interrupt enables and output must read 0, and it goes back
into reset (the ADC is powered down instead) (`left`); if a deassert fails, the block is not
touched again and the sweep stops (`exit=` names the failed step); a block whose reset does
not complete is treated the same way. Every wait is at most 1 ms. Pins are only read: the I2C and SPI drivers are never initialised. The sweep
runs only if both NVIC enable words read 0, and writes none.

Results, one `IRQ_SWEEP irq= block= result= ...` line each, between `IRQ_SWEEP_BEGIN` and
`IRQ_SWEEP_END lines=`: `ROUTED` (every trial of a stimulus set the target bit; `reason=` names
the stimulus), `NOT_ROUTED`, `OTHER_LINE` / `NEW_PENDING` (a pending bit that is not the
target's appeared, without / with the target bit; it is left pending and the line stops),
`SKIP reason=` (a prerequisite did not hold, or the source did not come up) and `ABORT reason=`
(the block or the NVIC did not return to the baseline; the remaining lines are skipped).
`IRQ_SWEEP_PRE` (function selects read, values found) and `IRQ_SWEEP_TRIAL` (every observation)
precede each result. A result says where the block's output is wired, nothing about a driver.

Ownership: the swept blocks are declared for proc0, so Linux's nodes are disabled, and the
sweep runs before the image brings the PCIe endpoint up. `rp1boot` starts Linux right after
RP1, but until the link is up Linux cannot reach an RP1 register. The price is that the sweep
(about 0.7 s) must end before Linux releases PERSTn.

Build a boot set with `FIRMWARE_PKG=irq-sweep bash lab/build-rp1boot.sh`.
Stage the [matching Linux status client](../realos/README.md#linux-status-client) and place
`lab/check-core-status.sh` next to `lab/check-sweep.sh` on the target.
Run `check-sweep.sh` after the sweep. If the matching client was packed in the
initramfs by `pack-shm.py`, run `LINUX_STATUS=/bin/linux-status sh lab/check-sweep.sh`.
The checker records the boot value, device-tree status of all swept blocks,
and both cores' final state. The host decides with

```sh
python3 lab/verify-irq.py --sweep --uart0 UART0_CAPTURE [--uart10 UART10_CAPTURE] [--json OUT]
```

which checks one boot (the last, or `--nonce HEX`). A measurement PASS means every table line was routed by
its expected stimulus: `result=ROUTED exit=left` with `wrap0:0/3,wrap1:3/3` for I2C and SPI,
`force:3/3,real:3/3` for the ADC and `force:3/3` for PWM1 and the banks, borne out by its
`IRQ_SWEEP_TRIAL` lines (all trials in order, the source raised, the target bit clear before the
stimulus and after the deassert, no other new pending bit, the same hit counts). Any other result
(`NOT_ROUTED`, `OTHER_LINE`, `NEW_PENDING`, `SKIP`, `ABORT`) fails and is named. The frame must
hold as well: lines in table order with the boot's nonce, both enable words 0, and
`IRQ_SWEEP_END` before a `PLAT_INIT ok=1` line with a fresh PERSTn wait. It prints
`IRQ_SWEEP_MEASUREMENTS=PASS|FAIL` and `IRQ_SWEEP_VERDICT=PASS|FAIL|INCOMPLETE`.
A verdict PASS requires the matching UART10 check and both cores `Running`.
With UART0 alone, successful measurements produce an INCOMPLETE verdict (exit 3).
`--json` writes the per-line results.
