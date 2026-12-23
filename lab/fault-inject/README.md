# Fault injection (`fault-inject`)

**HW, 2026-12-23**, on wire 4 layout 1: the thread panic and ISR panic on proc0 and the panic on
proc1 passed in both campaigns, each after two cold boots and one reboot. The undefined-instruction,
stacking-error and power-off cells have not run, so the campaign verdict is `INCOMPLETE`. The
layout 2 image is **STATIC**.

This lab image uses the same RP1 clock authority and
`platform::prepare` / `Prepared::start` as the realos firmware. The standard kernel, SCMI modules,
Ethernet and USB setup are described in [Real Raspberry Pi OS environment](../realos/README.md).
Deploy the lab image in its own realos boot set. It owns timer alarms 0 and 1
and accepts one request per firmware boot through the link page's lab scratch
range. The RL wire 4 layout 2 (516) status layout is shared with the regular firmware.

```sh
cargo rp1 build --locked -p fault-inject --bin fault-inject --features firmware \
    --target thumbv7m-none-eabi --release
cargo build --locked -p fault-inject --bin fault-linux --features linux \
    --target aarch64-unknown-linux-musl --release
cargo build --locked --release -p stack-paths
```

Install `fault-linux` and `rp1-device-check` on the prepared realos target.
Stage the [matching Linux status client](../realos/README.md#linux-status-client) for campaign preflight.
Start both UART captures before boot or the Linux shutdown command. Run
`fault-linux KIND NONCE HOST_IPV4 USB_PORT SCMI_N` from the root UART10 console once
per boot. Supply the boot nonce from UART0, the host's Ethernet address,
the attached USB port (for example `3-1`), and an SCMI request count from
1 to 100. The debugfs clock
`/sys/kernel/debug/clk/uart/clk_rate` must be available. Use a quiet target
during the SCMI samples so every increase can be attributed to the test.
Before the matrix, verify on one boot that N clock reads increment SCMI's
request count by N. Cached reads cannot establish this evidence.

| Kind | Expected RL wire 4 layout 2 (516) result |
|---|---|
| `p0-thread-panic`, `p0-isr-panic` | proc0 `Panicked` |
| `p0-thread-udf`, `p0-isr-udf` | proc0 `Fault`, reason 6, CFSR.UNDEFINSTR |
| `p1-panic` | proc1 `Panicked`, proc0 stays `Running` |
| `stkerr` | HardFault diagnostic with a PSP stacking error. Requires an MPU, reason 3, a stacking-error CFSR bit and PC 0. |
| IRQ57 panic | Diagnostic unavailable. IRQ57 belongs to the platform and has no lab injection hook. |

The two 20 Hz, priority-4 timer counters must advance before the request. The
target core's count must stay fixed over at least one second after its terminal
record. For proc1 panic the proc0 timer must keep advancing. The peer must
remain `Running` at both the terminal observation and the final sample.
The firmware publishes the stimulus kind, core and IPSR immediately before
the injection. The target reports that site, ping 20/20 over `eth0`, the
USB control probe, the SCMI replies and counter delta, PCIe state, and
`FAULT_DMESG` counts from the invocation's kernel log window. UART0 supplies
the pre-injection `FAULT_BOOT` nonce.

Pass the deployed boot-set ELF, bundle, manifest and fault-linux SHA-256 to
the host verifier. Supply one
`--run KIND PHASE NONCE UART0 UART10` per capture pair. The nonce is the
eight-digit hex value from `FAULT_BOOT`. Use `cold-1`, `cold-2`, `reboot` and
`poweroff` for each of the five required kinds. Keep each pair from a distinct
boot. For `reboot` and `poweroff`, keep the Linux shutdown and bootloader
markers in the same UART10 capture. For poweroff also supply the capture's
`continuous/events.jsonl`, `continuous/timestamps.jsonl` and `boot.json`
(one directory above `continuous/`). They tie the carrier-low and force-boot
events to the UART transition.

Cold cells are a force-boot from a running Linux. The power-key press of the
force-boot can let Linux power down gracefully (`reboot: Power down`, then the
bootloader's `Halt: power_off: 1` / `Power off`) before the hard cut. Supply the
same three records for cold captures too. The verifier accepts such a halt as a
cold boot only when both halt lines are stamped after the force-boot command
started, the force-boot succeeded, the cell sent no reboot or poweroff command,
and a `power-on-reset 1` boot follows. It reports the boot row as
`detail=cold-via-shutdown`. A halt without these records stays INCOMPLETE.

The target shell wraps command output in bracketed-paste toggles
(`ESC[?2004l` / `ESC[?2004h`). `lab/fault-campaign.sh` removes only these two
sequences before its line-anchored checks and keeps the console text in
`LOG.raw`.

Do not open the ESP32 control port while the CM5 is halted or powered off.
Opening the port resets the ESP32. The lab I2C-peer firmware
(`lab/esp32-i2c-peer`) then asserts at `Wire.begin` on the unpowered CM5 I2C bus
and boot-loops, so it cannot send force-boot (HW, 2026-11). Recovery needs a physical CM5
power-on (IO-board power button or supply replug). Do not start a cold cell
from a halted CM5. Start it from a running Linux.

```sh
python3 lab/verify-fault.py --elf "$BOOT_SET/rp1.elf" \
    --manifest "$BOOT_SET/manifest.txt" --bundle "$BOOT_SET/rp1-bundle.img" \
    --client-sha256 "$FAULT_LINUX_SHA256" --stack-paths target/release/stack-paths \
    --run p0-thread-panic cold-1 "$NONCE" "$UART0" "$UART10"
```

The verifier checks the bundle firmware payload against the ELF, the header
ID against the loader banner, the client hash, the nonce and the boot
identity before combining evidence. A UDF observation must report the
linked stimulus address as its stacked PC. It prints `FAULT_RUN` per boot, `FAULT_KIND` per
required kind and `PLAT_VERDICT` for the full matrix and static stack bound.
Exit 0 is PASS, 1 is FAIL, and 3 is INCOMPLETE. Missing evidence or a
nonce collision across distinct captures needs a fresh capture. `FAULT_DIAG` and `PLAT_LOST=INCOMPLETE` are observational.
