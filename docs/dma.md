# RP1 DMA driver

`rp1_hal::dma` drives the RP1 DMA controller, a Synopsys DW AXI DMAC (1.02a-lp02, eight
channels, one 128-bit AXI master). Each transfer is one contiguous block without linked
lists: shared-SRAM copies between pool leases, transfers to and from PIO FIFOs
([PIO FIFOs](#pio-fifos)), and caller-managed raw addresses (`unsafe start_raw`).
Completion is signalled through IRQ40 on the owning core ([IRQ40 completion](#irq40-completion))
or observed by explicit polling on a `Polled` channel. [API](#api) lists the calls and the
outcome of each error. The hardware and static campaigns behind the claims, one line per claim
with its evidence class, are in [DMA evidence](evidence/dma.md).
**HW** denotes measurement, **STATIC** code or tests, **DOC** the datasheet
or Linux source, and **HYP** a hypothesis.

## Ownership

```toml
[package.metadata.rp1.proc1]
dma = { channels = [0, 2], pool = { slots = 2, bytes = 1024 } }
```

- STATIC, 2026-11-27. The controller is one block (one reset bit, one clock, one interrupt),
  so one core declares it whole, like `adc` (two owners: E3, bad keys or channels: E0).
  Without the declaration Linux keeps `rp1_dma` with SCMI clocks.
- `channels` selects the generated channel fields. Omission (`dma = {}`) gives all eight channels.
  An empty list reserves the controller. The NOTE still claims block 65.
- **STATIC · 2026-11-27.** The optional `pool` generates `p.dma_pool` on the DMA-owning
  core. `bytes` is the capacity per slot and must be a nonzero multiple of 16.
  The linker places the aligned reservation in shared SRAM and checks the image budget.
- **STATIC · 2026-11-27.** The complete generated set can `try_stop_all` or
  `stop_all_until(&mut wait, end)`. Release uses `try_free` or `free_until` and returns
  the original declaration token. A partially moved channel set cannot release the
  controller. Every issued channel must prove quiescence and retire its state. The driver
  also checks all hardware slots, including reserved channels, before disabling the block.
  `FreeError::driver` returns the owner if recovery has to be retried.
- A forgotten transfer retains its pool claims for the epoch. Recovery may return the
  controller after the channel drains and its terminal status is acknowledged. Controller
  reuse grants no access to the forgotten leases.
- With the declaration the generated overlay disables `rp1_dma`, the image's `linux_resets`
  leave RESETS CTRL0 bit 3 alone, and the SCMI server holds clk_dma (Linux cannot change it).
  STATIC: `rp1-build` artifacts test; HW (2026-11-05): `rp1_dma` reads `status=disabled` and
  no DMA interrupt appears for it in Linux.
- Linux consumers: an enabled node whose `dmas` names `rp1_dma` would defer forever (of-dma
  returns -EPROBE_DEFER for an unregistered provider, DOC). The loader refuses an enabled
  consumer unless its absolute DT path appears in `linux.dma_disable` and
  `on_conflict = "disable"`. Protected nodes always cause refusal. Specifiers use the
  provider's `#dma-cells` (a DREQ number equal to a phandle is not a reference). STATIC:
  `rp1-dt` resolve test. HW (2026-11-05): with the standard CM5 IO DTB + `uart1-pi5` no enabled
  node uses `rp1_dma`; the loader disabled only `gpiomem` (as before). An overlay enabling an
  RP1 SPI/I2S node with `dmas = <&rp1_dma ..>` needs an explicit profile decision. `rp1_pio` is
  different: it is a protected node (in the board's Linux-required list), so a `dmas` conflict
  on an enabled `rp1_pio` makes the resolver **refuse** the plan even with
  `on_conflict = "disable"` (STATIC: `rp1-dt` resolve, protected nodes are never disabled).

## API

- **STATIC.** `p.dma.init(&clocks)` starts clk_dma at 100 MHz (DOC: datasheet ch. 9),
  releases reset, soft-resets the DMAC, and disables all channels and their signals.
  The returned set has one field per selected channel (`ch0` and `ch2` above).
  `rp1::DmaChannel<N>` fixes the owner core, completion mode and PIO capability
  from the declaration. On failure, `InitError::resources` returns the controller token.
- **STATIC · 2026-11-27.** Safe copies borrow two equal-length leases from a fixed
  shared-SRAM pool. A lease selects a range of one slot. Safe admission excludes ISRAM,
  DSRAM, peripherals, stack and the outbound window.
- `try_start(&mut src, &mut dst)` borrows the channel and leases exclusively. An
  admission error preserves both leases. `try_complete` observes once and returns
  `Ok(Try::WouldBlock)` while no outcome is proven. `try_reclaim`
  consumes the handle and returns `Ok(outcome)`, the transfer outcome
  (`Result<(), Error>`), after quiescence and ACK. If
  the proof is pending, it returns the handle in `Err` for retry. Inspect the outcome before
  using the destination. A cancelled transfer can write a prefix or the whole block.
- Waits go through two adaptors. `transfer.blocking(&mut wait_timer)` binds the wait
  timer for `wait_until(end)` (IRQ channels only) and `cancel_until(end)` (either mode).
  `transfer.polling()` gives `wait_until(end)` (`Polled` channels only), and on a
  `PioTxTransfer` also `prefill_until(end)` (either mode). On a `Polled` channel,
  `ch.polling().copy_until(&mut src, &mut dst, end)` and
  `transfer.polling().wait_until(end)` explicitly poll in thread mode. All take
  an absolute `Deadline`. Completion already visible at that deadline wins.
  An invalid deadline in either `wait_until` reports `Wait(InvalidDeadline)`
  before observing or stopping the transfer. The same handle can wait again.
  A deadline that has already elapsed makes a final completion check in `wait_until` (on
  an IRQ channel, the bounded recheck), and `cancel_until` still requests the stop and
  makes its final stop check. `copy_until` refuses
  an elapsed deadline with `Timeout` before the block starts.
- `Timeout` means the same in both `wait_until` forms, for SRAM, raw and PIO transfers.
  Nothing was stopped, the claims stay held, and the caller can wait again. If a fault
  or cancellation is waiting for its stop proof at the deadline, both return
  `Recovering` and keep the original error. Only `try_cancel`, `cancel_until`, a fault
  or Drop request a stop. `copy_until` never hands out its transfer, so it also
  requests the stop on a timeout after the start.
- If a transfer is forgotten or dropped without a stop proof, both leases yield empty
  slices and reject new ranges and DMA admission. Dropping those leases preserves the
  claims. Use `is_quarantined` to inspect a lease after its borrow ends.
- `unsafe Channel::start_raw(src, dst, len)` accepts caller-managed bus addresses.
  Its caller owns the entire lifetime of both ranges, including a lost handle. A graceful
  stop proves local engine quiescence. Remote write drain, outbound window stability and
  publish ordering need independent proof. Retire the remote mapping for the epoch if
  that proof is unavailable.
- `Bus(CH_INTSTATUS)` reports a bus fault. `Timeout` reports an elapsed wait deadline.
  `Recovering` reports a stop or request that is not proven yet.
  `Quarantined(CH_INTSTATUS)` keeps the claims for the firmware epoch. With CH_ABORTED,
  an external forced abort left the engine's stop unproven. Otherwise the engine stopped
  and a faulted PIO request ACK leaves the request's consumption unproven, or the status
  cannot be cleared. An abort replaces an outcome reported earlier. An explicit
  transfer retains its first fault or cancellation for `try_reclaim`. `try_recover`
  requests graceful disable if forgotten work is active and checks the channel before
  reuse.

  | Outcome | Meaning | What to do |
  |---|---|---|
  | `Ok`, `Bus`, `Cancelled` | Stop and PIO request are proven | Drop the handle or call `try_reclaim` |
  | `Timeout` | Nothing was stopped | Wait again, or `cancel_until` |
  | `Recovering` | Stop or request not proven yet | `cancel_until` once, then keep or drop the handle |
  | `Quarantined` | Not provable in this epoch | Drop the handle. The claims return on firmware reload |
  | `Busy` from a start | An earlier transfer is not retired | Retire it, or use another channel or FIFO |
- Programming (DOC, Linux `dw-axi-dmac` with the RP1 DT properties): 8-channel register map
  (`CHEN` write enables at bit 8), `CFG2` layout (`snps,dma-targets = <64>`), contiguous
  source/destination, memory-to-memory with DMAC flow control, priority = channel, MSIZE 4,
  width = largest power of two dividing addresses and length (max 16 B). AXI burst length from
  `snps,axi-max-burst-len = <8 8 4 4 4 4 4 4>` (= the datasheet FIFO depths, 8 / 4 beats),
  written as `beats - 1`: ARLEN/AWLEN use the AXI encoding (Linux `DWAXIDMAC_ARWLEN_8 = 7`).
  Linux validates the DT value as a beat count (`<= ARWLEN_MAX + 1`) but writes it unchanged,
  i.e. one beat more than the FIFO (DOC: `dw-axi-dmac-platform.c`); this driver does not copy
  that. `HS_SEL_SRC/DST = 1` (software) where Linux leaves 0; for memory-to-memory with DMAC
  flow control no handshake is used either way (HW: both copy correctly). Single-block contiguous mode
  (no LLI) is not what Linux uses; it works on RP1
  ([HW, 2026-11-05](evidence/dma.md#hw-results-2026-11-05-lab-shm-firmware---no-default-features---features-dma-clk_sys-200-mhz)).
- Linked lists remain deferred.

### IRQ40 completion

[Evidence: IRQ40 arming](evidence/dma.md#irq40-arming-before-chen).

**STATIC.** The IRQ40 path configures terminal and error signals before
CHEN and leaves those enables in place for the block. The ISR saves the
channel's terminal bits, writes W1C and reads back the bits it tried to clear.
If any remain, the ISR closes that channel's terminal signals and retains the
evidence for thread mode. The ISR skips channels whose signal was already
closed and continues to service open channels. If the signal cannot be closed,
or a scan sees pending on a closed channel and handles no terminal bits, the
ISR disables the owner's NVIC IRQ40 and notifies waiters, which return
`Wait(IrqUnavailable)`. IRQ delivery stays disabled until DMA IRQ initialization.
The ISR leaves common INT_EN unchanged. Explicit completion and cancellation can
still inspect the evidence, which feeds the same stop proof as device status.
Retirement requires CHEN clear, a terminal condition, and W1C with readback. The W1C covers only the
bits that were judged. Bits that latch during it are merged into the outcome.
Unconfirmed stops and forced aborts retain their quarantine. The PIO request ACK
is a second block with its own delivery and proof.

**HYP.** Common pending may still include status after its channel signal has
been masked. The register model also covers signal-gated pending, which drops
the closed channel from the bitmap. With ungated pending, a closed channel and
an open peer reporting only `CH_SUSPENDED` cause IRQ40 to be disabled at the end
of the scan. The mixed pending snapshot has no hardware confirmation.

A start is refused before its signal is armed if the channel still shows status,
and before CHEN unless the signal enable reads back. It does not clear a fault or
abort that latched after the last block retired. `try_recover` acknowledges a fault.

`Transfer::wait` and `PioTransfer::wait` (also on `PioTxTransfer`) use the declaring core's IRQ capability,
its `WaitTimer`, and an absolute deadline. The wait uses WFE until the ISR holds new
evidence and has a final probe for a completion that raced the alarm. Evidence
latched before the wait is probed at once.

`completed().await` is the async form of the same wait. For PIO it covers the
payload, the request ACK and retirement. `Ok`, `Bus` and `Cancelled` are proven
outcomes. Dropping the handle then returns the claims, and `try_reclaim` returns them
with the same outcome. If the first stop observation proves payload DONE, cancellation
preserves the successful transfer outcome. If the stop request comes first, the transfer
reports `Cancelled` after retirement. For TX, cancellation stops the SM in either case,
and remaining FIFO words may be discarded at reclaim. See the [reclaim conditions](#pio-fifos).
Poll in unmasked thread mode using an IRQ-safe waker. Any other context is refused before the device is touched. Dropping the
future removes its waker and leaves the transfer running. The DMA interrupt calls a registered waker's wake function indirectly,
through its vtable, so `cargo rp1 build`'s automatic ISRAM placement does not place that function in ISRAM (STATIC).

Both forms check the device once per new piece of evidence from the ISR. If no
further interrupt can follow and the proof is still missing, they recheck eight
times and return `Recovering`. This covers a status clear that does not take
effect on a channel whose signal the ISR closed, CHEN still set after a final
status, and a DREQ mask or TX `STATUS_H` stall before the request ACK.
Recheck with `try_complete` or use `cancel_until`. Repeating the await without
either repeats the same eight checks.

Some stops cannot be proven at all. The caller's own timer then ends the wait:

- An engine that reports no terminal status, including after a fault or a disable
  request. An await stays pending and a deadline returns `Timeout` or `Recovering`.
- A request ACK whose request never arrives. `cancel_until` and Drop stop its engine.
  The claims stay held. The next `cancel_until` or `try_complete` forces and masks one
  request and repeats the ACK. Only its DONE returns the claims.

[Evidence: D-IRQ campaigns](evidence/dma.md#irq40-delivery-campaigns-d-irq) records what the counted runs showed and did not show.

**STATIC.** On either verified core, declaring DMA and `wait_timer` selects
`Irq` channels by default. The generated controller owns the binding. Use
`transfer.blocking(&mut p.wait_timer).wait_until(end)` for blocking completion or
`transfer.completed().await` for async completion.
Set `irq = false` in the DMA declaration to use `Polled` channels with
`transfer.polling().wait_until(end)`, including when the
core needs a wait timer for another driver. A core that declares
`irq = true` must also declare its wait timer. IRQ40 combines signals
from all DMA channels. Declare DMA on one core, which owns the controller
and its IRQ. A declaration that enables DMA IRQ on both cores is rejected.

### v0.2 migration (STATIC · 2026-11-27)

| Before | After |
|---|---|
| `ch.copy(&src, &mut dst, timeout)` | `ch.polling().copy_until(&mut src, &mut dst, end)` with pool leases (`copy_polling(.., duration)` before v0.3) |
| Safe SRAM→DDR copies | Use `unsafe start_raw` with an independently managed remote mapping and drain proof |
| `unsafe { ch.start(src, dst, len) }` | `try_start(&mut src, &mut dst)` for leases or `unsafe { ch.start_raw(src, dst, len) }` for caller-managed ranges |
| `Transfer::poll`, `Transfer::wait` | `try_complete`, `polling().wait_until(end)` |
| `transfer.cancel()`, `dma::Stopped` and blocking Drop | `try_cancel` or timer-backed `cancel_until`. `try_reclaim` ends the borrow after a proven stop. Drop makes a bounded stop attempt. |
| Exhaustive matches on `dma::Error` | Include a fallback arm for the `#[non_exhaustive]` error type |
| `Dma::free()` (removed in PR 1a) | `channels.try_free()` or `channels.free_until(&mut wait, end)` after assembling the declared set |

With an explicit polling declaration (`irq = false`) and initialized clocks, a local SRAM
copy uses the generated pool and retains the channel set for further operations.

```rust
use rp1_hal::timer::{Deadline, Duration};

let mut dma = p.dma.init(&clocks)?;
let pool = p.dma_pool;
let [mut src, mut dst] = pool.leases(1024)?;
src.as_mut_slice().fill(0x5a);
dma.ch2
    .polling()
    .copy_until(&mut src, &mut dst, Deadline::after(Duration::millis(10))?)?;
assert_eq!(src.as_slice(), dst.as_slice());
```

### PIO FIFOs

**STATIC.** Declare `dma` with a pool and `pio` on the same core. The generated `init`
method provides channels for SRAM copies and PIO transfers. Reserve RX with
`rx.into_dma()` and TX with `tx.into_dma(sm)`, which takes the matching state
machine (SM). Start the SM before handing it to the TX endpoint if the program
needs to consume the stream during DMA. The lease range must be 4-byte aligned
and contain a whole number of 32-bit words.

```rust
let mut dma = p.dma.init(&clocks)?;
let mut rx = rx.into_dma();
let mut transfer = dma.ch0.try_start_from_pio(&mut rx, &mut dst)?;
let mut waits = transfer.blocking(&mut p.wait_timer);
if waits.wait_until(end) == Err(Error::Timeout) {
    let _ = waits.cancel_until(cancel_end);
}
match transfer.try_reclaim() {
    Ok(Ok(())) => consume(dst.as_slice()),
    Ok(Err(error)) => report(error),
    Err(pending) => keep_for_retry(pending),
}
```

The send path uses `try_start_to_pio(&mut src, &mut tx)` with a reserved TX FIFO. It returns a
`PioTxTransfer`, which adds the TX SM controls (`polling().prefill_until`, `start_sm`,
`sync_start`, `tx_fifo_level`, `tx_drain`) to the `PioTransfer` operations; an RX
transfer is a plain `PioTransfer` and has no such calls. `PioTransfer::from(tx)` gives up the
controls where one code path handles both directions. Like rp-hal's
single-buffer DMA, the FIFO type determines direction and pacing. RP1 uses one
fixed APB FIFO address, an incrementing SRAM address and one 32-bit beat per
handshake. Request IDs are 56–63 with consecutive TX/RX pairs for SM0–SM3.
The driver opens only the selected SM's DREQ after enabling the channel. TX DMA
completion means the words reached the FIFO. Check the SM or output separately
for waveform completion. [RP1 DMA bindings](https://github.com/raspberrypi/linux/blob/rpi-6.12.y/include/dt-bindings/mfd/rp1.h) ·
[RP1 PIO DMA thresholds](https://github.com/raspberrypi/linux/commit/f31ed0ba33) ·
[rp-hal single-buffer DMA](https://github.com/rp-rs/rp-hal/blob/main/rp2040-hal/src/dma/single_buffer.rs)

**STATIC.** The borrowed FIFO excludes CPU access and FIFO IRQ waits. Once the transfer has
retired, `try_cpu` borrows the FIFO for CPU use and `try_into_inner` returns it
for SM reconfiguration or release. For TX, `try_into_inner` returns the CPU
FIFO and the stopped SM together. It halts a running SM immediately, even if
the waveform is still in progress. Wait for waveform completion before calling
it if the full waveform is needed. While TX is reserved, the SM cannot be
started or restarted. The opposite FIFO stays available throughout a transfer.

**STATIC.** TX cancellation disconnects the SM's output pads and halts the SM
before requesting graceful disable. Whenever the TX SM halts,
including in `try_into_inner`, its pins follow the pad or external pull
independently of the SM's idle level. `PadConfig::OUTPUT_DEFAULT` uses a weak
pull-down. With no pull, the pins float. A halt during a high STEP pulse on a
pin pulled low cuts the pulse short, and a driver may still count it as a step.
Set a pad pull or external resistor to the inactive level for STEP and similar
outputs.

`try_cancel` takes one step. `cancel_until` requests the stop even if the caller's
deadline has elapsed. For both RX and TX, it returns success only if it can
observe retirement and then sample time before the earlier of the caller's
deadline and 999 µs after its entry sample. A late proof leaves the handle available for
reclaim.
RX masks DREQ before disable. TX leaves the handshake available while
disabling. If the TX FIFO is full, a step injects up to one FIFO capacity of
pulls into the halted SM. They discard queued words and let the DMA write into
the space. Forced
instructions temporarily disable autopull and side-set. After observing
channel disable or completion, the driver masks DREQ and retires the latched
request with a one-word SRAM self-copy. Reuse requires terminal proof for both
operations. Reclaiming a cancelled or failed TX clears the TX FIFO and shift
state and preserves the RX FIFO. On the cancelled handle itself, `start_sm` and `sync_start`
return `TxStartError::Stopping` (or `Quarantined` after a fault). The SM stays halted until it
is restarted, so a halted SM is reused in this order: reclaim the transfer, take the SM and
FIFO with `PioTx::try_into_inner`, call `restart` on the SM (entry PC, initial outputs,
divider phase), reserve TX again with `tx.into_dma(sm)` and arm a new transfer. A start on a
transfer whose SM still waits for that restart returns `TxStartError::NeedsRestart`. A
cancelled RX transfer may have written a prefix.

The ACK has two proofs. CHEN clear with a terminal status proves that its engine
stopped. Only DONE proves that the request was consumed, and only that returns the
claims. A stopped ACK without DONE is repeated. A faulted ACK becomes `Quarantined`
once its engine has stopped.

**STATIC.** The completion step (`poll`, `retire`, `settle_ack` and the block's own `step`)
always runs from ISRAM. It lies between IRQ40 and the return of every wait, and a PIO
transfer takes it twice. The waits reach it through `dyn`, where automatic placement
cannot follow a call, so attributes fix what would otherwise depend on the planner.
Fault, stop and cancellation paths stay in shared SRAM. The lab reports the times of
this placement and makes no claim against another one.

`try_complete` returns `Ok(Try::WouldBlock)` while proof is pending, including after a stop
request. **STATIC.** After normal TX request retirement, `try_reclaim` can
return the endpoints while the SM still consumes queued words. Verify waveform
completion separately. Reclaiming a cancelled or failed TX clears the TX FIFO
of the halted SM. When proof is pending, `try_reclaim` returns the transfer for a
bounded recheck. If the handle is dropped or forgotten with a claim outstanding,
`Channel::is_quarantined()` reports a claim that will remain held until
firmware reload. The lease, FIFO and TX SM stay reserved too. Dropping a
transfer takes one cancellation step. It polls a running request ACK until a 20 µs deadline,
makes one final probe and then requests the ACK's disable.
Drop a handle in thread context. In an ISR the same step and the up to 20 µs spin run
at the ISR's priority and delay everything below it. If the ISR cannot enter the
channel's slot, for example above IRQ40, no proof can complete and the claim stays held.
A full TX FIFO usually needs repeated drain steps and stays quarantined on
drop. Use `cancel_until` and reclaim explicitly when reuse is required.
If the transfer was forgotten, call `PioTx::stop()` to halt the still-owned SM.

Both `wait_until` forms cover the payload and the request retirement
before `end`. `Timeout` in either phase does not halt the TX SM. Use
`cancel_until` to halt it. A fault halts it, and an unproven stop then returns
`Recovering`. A full TX FIFO can need several `cancel_until` drain steps.

The register model checks thresholds 15 for the joined TX FIFO and 31 for
forced TX request retirement. Gate D exercises split FIFO transfers.

[Evidence: Gate D and the TX stop probes](evidence/dma.md#pio-fifos-gate-d-and-the-tx-stop-probes).

A cancelled TX also delivers the words its channel has already read. One step of the stop
pulls at most one FIFO capacity (8 words, or 16 when joined) while the SM is halted, and
ends early at an empty FIFO or a stopped channel. **STATIC.** A step of an 8-word FIFO makes
at most 30 register reads and 20 writes, and interrupts stay enabled.

[Evidence: cancellation timing](evidence/dma.md#pio-tx-cancellation-timing).

Because a step pulls up to one FIFO capacity, one `try_cancel` call does more work than with one
word per step, and a whole cancel takes fewer steps. Drop takes the same step and then polls a
running ACK until a 20 µs deadline. It returns the claims only when that ACK reports DONE (or the
step completes the stop). Otherwise the channel, the FIFO and the lease stay held until the
firmware reloads. A loop of `try_cancel` masks and reopens the request on every call.
The measured times of the first call and of Drop are in the
[timing evidence](evidence/dma.md#pio-tx-cancellation-timing).

[Evidence: shallow-channel cancels](evidence/dma.md#pio-tx-handshake-and-shallow-channel-cancels).

**STATIC.** A DREQ reopen alone is the common observed path. If payload
stop proves first, no drain reopen is needed. While stop is pending, the
HAL can reopen DREQ and force PULLs from a full FIFO with the SM halted, at
most one FIFO capacity per step. They discard queued words as part of
cancellation. A future failure
needs the drain counters and stop/FIFO state, followed by the same quiet,
reuse, guard and FDEBUG checks once retirement is proven.

[Evidence: deep-channel cancels and restart](evidence/dma.md#pio-tx-deep-channel-cancels-output-disconnect-and-restart).

## Cancellation and the abort register

Linux 6.12 (`drivers/dma/dw-axi-dmac/`) picks the register map from `dma-channels`:
`parse_device_properties` sets `reg_map_8_channels = true` for `dma-channels <= 8` (`DMA_REG_MAP_CH_REF`).
With that map `CH_EN`/`CH_EN_WE` are `DMAC_CHEN[7:0]`/`[15:8]` and `CH_SUSP`/`CH_SUSP_WE` are
`DMAC_CHEN[23:16]`/`[31:24]` (`axi_chan_enable`, `dma_chan_pause`); only without it does
Linux use `DMAC_CHSUSPREG` (0x020) and the `EN2` write-enable at bit 16. RP1's `rp1.dtsi` has
`dma-channels = <8>` and the datasheet says eight channels, so RP1 uses the 8-channel map. Linux
never aborts a channel (`dma_chan_terminate_all` writes `CH_EN = 0` and polls). By the same
layout (the Synopsys databook as cited in review; not read here) `CH_ABORT`/`CH_ABORT_WE` are
`DMAC_CHEN[39:32]`/`[47:40]`, i.e. bits 0..7 / 8..15 of the high word at 0x01C;
`DMAC_CHABORTREG` (0x028) belongs to the >8-channel map. The first version wrote 0x028, which
on RP1 does not request an abort (that path was never exercised on HW).

**DOC · 2026-11-27.** The [Synopsys DW_axi_dmac Databook 1.02a, §2.15.4 and
§2.16.3](https://picture.iczhiku.com/resource/eetop/wyKEEOUFJDggQnvB.pdf#page=91) describes
graceful disable and error handling. The channel-enable register descriptions explicitly
allow an abnormal abort to leave AXI operations outstanding.

[Evidence: SRAM cancellation](evidence/dma.md#sram-cancellation-v02-candidate).

**STATIC.** `try_cancel` writes only the channel's enable write-enable bit to request
disable and checks for a terminal state. `cancel_until`
issues that request before checking thread context or deadline. A stop seen by
that request succeeds at once. In thread mode the recheck then runs until the earlier of the
caller's deadline and 999 µs from entry, and at that deadline one final stop check decides,
without the timestamp check a PIO transfer makes after its proof. The timer alarm bounds the
recheck when the initial checks miss the stop. Drop performs a fixed number of MMIO accesses.

The `Transfer` handle itself carries the quarantined claims while it can retry. If
the handle is dropped without proof or forgotten, the claims remain reserved for
the firmware epoch. Reuse requires EN clear, terminal status and a confirmed W1C ACK.
`CH_ABORTED` leaves quiescence unproven. The 1 ms real-time bound includes
preemption and MMIO stalls and is a hardware acceptance criterion.

## Address map

The DMAC is a 40-bit bus master and does not see the processors' 32-bit map (DOC: RP1
Peripherals §2.2 table 1, §2.3.1). `BusAddr::from_proc` translates:

| Processor address | Bus address (DMAC) | Evidence |
|---|---|---|
| shared SRAM `0x2000_0000..0x2001_0000` | `0xC0_2000_0000 + x` | DOC; HW (SRAM→SRAM, SRAM source to DDR) |
| APB/AHB peripherals `0x4000_0000..0x4019_0000` | `0xC0_4000_0000 + x` | DOC (DMAC peripheral address map); HW (PIO FIFO aperture) |
| outbound window `0x8000_0000..0xc000_0000` | `0x80_0000_0000 + x` (ATU space) | DOC; HW: through ATU region 0 that `shm` programs |
| host physical `p` (`BusAddr::host_phys`) | `0x10_0000_0000 + p` (direct-mapped PCIe) | DOC (RP1 `dma-ranges`); HW: works without any ATU region |
| ISRAM / DSRAM `0x1000_0000..`, ROM | not visible | DOC (processor-local); `NotDmaVisible` |

Safe lease storage uses a `#[unsafe(link_section = ".shared")]` reservation issued once
by the owning core. Outbound shm uses the experimental raw path. The PCIe AXI APB peripherals at
processor `0x4040_0000` map to bus `0xC0_4020_0000` and are not translated (rejected).

## Ordering and caches

- The Cortex-M3 has no data cache: no clean/invalidate is needed for DMA buffers.
- Channel setup writes are posted in program order to the DMAC (Device memory, one AHB port).
  Right before the channel-enable write, `rp1_proto::barrier()` (compiler fence + `dsb`)
  completes earlier CPU stores to the source buffer and keeps the compiler from moving
  ordinary buffer stores past the enable.
- Completion is the observed `DMA_TFR_DONE` plus cleared `CHEN`, followed by a barrier
  (STATIC). Every block explicitly sets `CTL_L.NonPosted_LastWrite_En` (bit30) and `AW_CACHE=0`
  (Device Non-bufferable). The earlier claim that DONE alone implied the final AXI write
  response was unsupported and is withdrawn. Linux names bit30 `CH_CTL_L_LAST_WRITE_EN` (DOC).
- [ARM IHI 0022](https://documentation-service.arm.com/static/63ff0ebd56ea36189d4e7ee7) specifies that a non-bufferable write response comes from the final AXI
  destination (DOC); that destination is the endpoint bridge, not host DDR. The interpretation
  that bit30 waits for the last response, that it covers prior writes of the channel, and
  that acceptance at the endpoint orders later M3 window stores behind them is HYP for RP1.
  Register readback and finite error-free streams cannot prove those internal connections.
- DOC cross-check: [CVITEK datasheet, pp. 152–153](https://github.com/milkv-duo/duo-files/blob/main/duo/datasheet/CV1800B-CV1801B-Preliminary-Datasheet-full-en.pdf)
  documents AW_CACHE[29:26] and bit30 synchronizing completion with the last write in another
  DW AXI DMAC integration. This supports the field interpretation, not RP1's internal wiring.
- Even after graceful disable establishes local engine quiescence, accepted outbound writes
  can remain in flight. A CPU barrier orders CPU accesses and cannot drain the DMA's PCIe writes.

## Other peripheral handshakes (HYP)

Peripherals with a DMA handshake (UART, SPI, I2C0..5, PWM FIFO, I2S, ADC FIFO, DMA_TICK)
connect to DMAC handshake interfaces (DOC: datasheet ch. 9; the handshake table is not in the
text we have, the Linux `rp1.h` `RP1_DMA_*` numbers are). Steps: (1) take the DREQ numbers from
the Linux DT binding header with evidence; (2) `CFG2.DST_PER`/`SRC_PER` = DREQ, `HS_SEL` = 0
(hardware), `TT_FC` = 1 / 2, no address increment on the peripheral side, MSIZE = the
peripheral FIFO threshold; (3) per-peripheral glue (SPI `DMACR`/`DMATDLR`, UART `UARTDMACR`);
(4) a lab loopback on SPI0 (TX DMA, RX by CPU) before any RX DMA. The ownership side is ready:
the consuming peripheral and the DMAC must be owned by the same image.
