# P-M timing instrument

The diagnostic boots one RP1 image. Both cores run the 1 kHz TIMER measurement
with SysTick free-running, then measure priority-2 SysTick entry at a 20 ms
reload. Proc0 measures matched IRQ57 entry with SysTick disabled as an IRQ
source and with a tick pending at release. Proc1 serves the Linux IRQ RTT
workload. The RTT client uses a deliberate 2 ms SysTick delay and requires
exactly one recorded UIO wake for each echo. The historical V7 measurement
and the new 1 MHz and cycle observations appear together in the verifier.

The priority-0/1 blocker is a local lab alarm IRQ. The IRQ57 pairs use NVIC
software pending; the original handler still serves real SCMI events. These
rows measure the lab ISR and do not give a bound for the production monitor,
a real fault or a live PERSTn transition.

Run from this checkout with a clean HEAD. Set `PM_TASK` to the external task
directory holding `PM-DESIGN.md`, `HW-BOUNDS.md` and `HW-BOUNDS.sha256`.
Supply `CARGO_TARGET_DIR`, `ROOTFS`, `INITRAMFS`, `STOCK_BOOT`,
`NFS_ROOT` and `KERNEL_RELEASE` for the RealOS package. The launcher also
needs `CM5_HACK_ROOT`, `TFTP_DIR`, `PM_CAPTURE` (the RealOS continuous
capture helpers), and `PM_RESTORE_TUPLE` (the pinned normal boot manifest).
For a diagnostic, supply the bench lock in `PM_LOCK` and the serial device
paths in `LINUX_UART`, `RP1_UART` and `ESP32_PORT`. Set
`PM_DIAGNOSTIC_ROUND` to append a round number to the campaign directory name.
The dry run takes `PM_RESTORE_BOOT` to seed its temporary TFTP directory.

```sh
lab/pm-instrument/package.sh
lab/pm-instrument/dry-run.sh pass
lab/pm-instrument/dry-run.sh bad-wake
lab/pm-instrument/launch.sh diagnostic
```

The launcher records the frozen input hashes under `PM_TASK/ledger`.
Its one diagnostic boot is followed by the normal-image restore and the
RealOS check, including when the P-M verifier rejects the measurements.
Raw captures, the verifier output and the recovery evidence are in the
timestamped campaign directory.
