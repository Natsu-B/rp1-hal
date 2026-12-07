# SPI2 and SPI5 SCMI workload acceptance

Every started boot and scored trial counts. Preserve failures. The previous
counted unloaded PASS and SPI2 deferred FAILED remain independent records.

## Loaded row

- Two distinct cold boots of the detached proc0 SPI2/5 managed-IRQ fixture.
  Hold the stock Linux kernel, loader, initramfs and input DTB fixed. The
  final DT must reserve SPI2 and SPI5 exclusively for RP1. No pad routing,
  external chip select or UART0 logger. Compare all 54 GPIO CTRL/PADS words
  from before SPI initialization through cancellation and compare the ten
  SPI-capable pads to the pre-Linux baseline.
- Begin after systemd and multi-user are ready. Per boot, run the default
  path and then the deferred path, with 9,000 interleaved flushes per
  controller in each mode. Use detached DW SSI internal loopback, mode 0,
  eight-bit frames and a full 64-frame FIFO at 1 MHz. Require exact RX,
  TX FIFO empty and shifter idle on return, one TXEI wake, no unexpected IRQ,
  and the launch-to-return window below. Captured proc1 idle brackets must
  be at most 6 µs wide and the independent last BUSY at or before return.
- Use the production IRQ priorities 4 (device and shared wait alarm),
  0 (IRQ53), 6 (IRQ57); no IRQ53, unaccounted IRQ or stamp overflow. Residual
  is returned minus last BUSY plus 1 µs, less the union of measured platform
  ISR body overlap with the idle-to-return interval, floored at zero.
  Score nearest-rank p99 from all residuals. Default max <=16 µs and
  p99 <=8 µs. Deferred max <=3 µs and zero IRQ57 entries in scope. These
  limits are per controller per boot. Preserve histograms, exact maxima
  and the first overlapping/failed stamp per controller and mode.
- Use Scmi::deferred (with_scmi_deferred when frozen) around SPI launch and flush, through the return
  timestamp and NVIC pending read. Allow at least 3,000 µs of service time
  between operations in the paced workload. The conservative mask scope
  including entry/exit overhead must be <=600 µs, leaving room within the
  2.5 ms / 10 ms application budget for other IRQ and mask time. Require
  default-path ISR entry overlap and deferred NVIC pending overlap on at
  least one measured flush of each controller in each loaded boot.
- Use 100 consecutive Linux clock-summary reads per mode. Require loaded
  windows in both modes to record >=100 new RP1 SCMI requests and >=100
  new IRQ57 entries, with no duplicate or spurious SCMI change. Require
  at least 100 matched CLOCK_RATE_GET tracepoint pairs per mode, no lost
  trace events and success for every traced SCMI reply.

Launch-to-return window: [503, 603) µs

The firmware and verifier read this window from this file.

## Unloaded regression

- Use one additional distinct cold boot, without deliberate SCMI load.
  Keep the original 9,000-flush schedule per controller, the 3 µs gate,
  and the pad, sweep, re-arm and transfer checks. The regression boot
  takes the place of the original two-boot sample count.

## Diagnostics and V7

- Use two diagnostic cold boots with the loaded schedule and the same
  limits. Preserve timer and core-cycle observations for both controllers.
  The instrumented images provide timing evidence separately from the
  two qualification boots.
- For V7, require all seven peripheral demos, the live I²C peer and UART
  echo, 1,000 IRQ RPC replies, the named polling channel echo, SCMI serving,
  and both cores running.

## Bench and provenance

- Freeze this file and the unchanged original unloaded bounds with SHA-256
  before boot. Freeze harness and image manifests also. Save continuous
  raw UART and console transcripts, firmware payload digests, source
  hashes, distinct boot IDs, and transport, Linux and recovery evidence.
- Keep the shared hardware lock through recovery. Snapshot the TFTP tree
  and prove identical SHA-256 inventories before changing it. Restore the
  saved baseline boot set (REALOS bundle 9db702c598ec0518), match the
  original TFTP inventory, require
  REALOS_CHECK_RESULT=PASS, and verify both controls released.
- Limit Cargo to two jobs under the shared build lock, use a task target
  directory and remove it afterward. Stop new work below 1.5 GiB.
