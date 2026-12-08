# Real Raspberry Pi OS environment (`realos/`)

Use the **stock** Raspberry Pi OS kernel (6.12.75+rpt-rpi-2712, trixie) in an rp1boot
bundle with an NFS root on a disposable copy of the Raspberry Pi OS root file system.
The configuration selects `multi-user.target` and root autologin on ttyAMA10.

HW: the stock kernel has no SCMI (`# CONFIG_ARM_SCMI_PROTOCOL is not set`). The overlay of
`clock.authority = "rp1"` moves every RP1 clock consumer Linux keeps (Ethernet included) to
`/firmware/scmi`, so with the stock kernel alone no RP1 device that needs a clock probes and
there is no network for the root file system. `build-scmi-modules.sh` builds the SCMI core,
the mailbox transport and `clk-scmi` as modules from the `linux-source-6.12` package of the
same Debian version (the kernel image itself is unchanged); the initramfs loads them before
it waits for `eth0`.

| Step | Script | Runs as |
|---|---|---|
| SCMI modules | `build-scmi-modules.sh` (`KSRC`, `KHEADERS`, `OUT`) | user (cross gcc-14) |
| Root file system | `prepare-rootfs.sh` (`ROOTFS`, `SCMI_MODULES`, `BACKUP_DIR`, optional `CLIENT_BIN`, `TFTP_DIR`, `UIO_RULES` and `UIO_USER`) | root |
| initramfs | `build-initramfs.sh` (`ROOTFS`, `OUT`): the root file system's initramfs-tools in a chroot, `MODULES=list`, `BOOT=nfs`, xz. Requires `unmkinitramfs` on the host | root |
| Standalone initramfs | `build-standalone-initramfs.sh` (`ROOTFS`, `CLIENT_BIN`, `OUT`): busybox, its libraries (read with `readelf`), the RP1 mailbox, SCMI and UIO modules and an `/init` that loads them and starts a console shell; no NFS root | user |
| Boot set | `build-bootset.sh` (`ROOTFS`, `RP1_ELF`, `RP1BOOT_IMG`, `INITRAMFS`, `NFS_ROOT`, `OUT`). Requires `lsinitramfs` and a new output directory with an existing parent | user |
| Target check | `check-realos.sh`, installed as `rp1-realos-check` | root on the target |
| Device check | `check-linux-devices.sh`, installed as `rp1-device-check` | root on the target |

- Command line: `console=ttyAMA10,115200 root=/dev/nfs nfsroot=<server>:<path>,nfsvers=3 rw
  uio_pdrv_genirq.of_id=generic-uio`. No `ip=`: the kernel's own IP autoconfiguration would run
  before the SCMI modules exist; the initramfs does DHCP on `eth0`.
- The NFS export needs `rw,no_root_squash`; NFSv3 (klibc `nfsmount`).
- Keep the root offline for preparation and rollback. Set `BACKUP_DIR` to a new path
  outside both trees. Preparation saves the managed root paths and, with `TFTP_DIR`,
  the full TFTP tree. A retry verifies the original backup and requires the same scope.
  Run `prepare-rootfs.sh --restore` with the same `ROOTFS`, `BACKUP_DIR` and optional
  `TFTP_DIR` to restore and verify them. Use a disposable copy to discard unrelated
  writes made by the running target.
- STATIC: `UIO_RULES` takes the `70-rp1.rules` that `cargo rp1 build` names. The helper installs it
  as `etc/udev/rules.d/70-rp1.rules` and adds the group it names to `etc/group` and, if the root
  has one, `etc/gshadow` (the highest free ID of `SYS_GID_MIN`..`SYS_GID_MAX` of the root's
  `etc/login.defs`, defaults 101 and `GID_MIN - 1`, as `groupadd -r`) unless the group exists.
  `UIO_USER` adds that user to the group if the root's `etc/passwd` has it; otherwise it prints
  the `usermod` command for the target. The group name, the account files (regular files, never
  links), the ID range and the user are checked before anything is written. The backup records
  the rules digest, group and user; a retry with other values is refused until `--restore`.
  It is off by default because the root console logs in as root.
- `--restore` with `UIO_RULES` overwrites exactly `etc/group`, `etc/gshadow`,
  `etc/udev/rules.d/70-rp1.rules` and the staging names `etc/.group.rp1-new` and
  `etc/.gshadow.rp1-new` with their saved state: a file that existed is restored (content, mode,
  owner, extended attributes, modification time to the nanosecond), one that did not exist is
  removed. Changes the target made to these paths after preparation are lost. Other account
  files such as `etc/passwd` or `etc/group-` are not saved and stay as they are.
- `--restore` covers only the paths the helper manages (above and the other prepared files) and,
  with `TFTP_DIR`, the TFTP tree. Files the booted target writes itself (account recovery copies
  such as `etc/group-` and `etc/gshadow-`, lock files, shell history, network state) are not
  restored. For a root that must return exactly to its earlier state, snapshot or copy it before
  booting it. `ROOTFS` must contain `etc/os-release` and must not be `/`; `TFTP_DIR` must not be
  `/` or lie in `/etc`, `/usr`, `/bin`, `/sbin`, `/lib*`, `/boot`, `/var/lib`, `/home` or `/root`
  of the host. Saved root paths and the TFTP tree are restored and verified with nanosecond
  modification times. The backup also records the modification times of the pre-existing
  directories that hold managed paths; `--restore` sets them back after all file operations and
  verifies them. Directories the helper created are removed. A backup written before this
  record existed is still accepted; its directories keep their current times.
- STATIC (host tests only; not run on hardware): `build-standalone-initramfs.sh` writes a gzip
  newc archive with owner 0:0, sorted names and a fixed time, so the same inputs give the same
  bytes. Its `/init` loads `rp1-mailbox`, `scmi-core`, `scmi-module`, `scmi_transport_mailbox`,
  `clk-scmi`, `uio` and `uio_pdrv_genirq of_id=generic-uio` with `insmod`, each after the
  dependencies `modules.dep` lists, leaves out modules in `modules.builtin`, and decompresses
  `.ko.xz`, `.ko.zst` and `.ko.gz` on the host (chosen by magic bytes). The release and every
  `modules.dep` path must be canonical and stay inside the root's module directory; paths in
  `/init` are shell literals. Libraries come from the needing object's `DT_RUNPATH`, then the
  root's `etc/ld.so.conf` directories, then the loader's default directories, and keep their
  paths in the image. The image has no `ld.so.cache`, so a library that only an `ld.so.conf`
  directory outside the defaults provides is refused, as are `DT_RPATH` and anything that is
  not a little-endian ELF64 AArch64 file. It prints `RP1_INITRAMFS_START`,
  `RP1_INITRAMFS_INSMOD_FAIL <module>` per failure, `RP1_INITRAMFS_MODULES ok` (or the failed
  names) and `RP1_INITRAMFS_SHELL`, then runs `/bin/sh` on the console. Clients go where
  `prepare-rootfs.sh` puts them. Use `bundle.sh`'s default command line
  (`rdinit=/init uio_pdrv_genirq.of_id=generic-uio`).
- Before replacing `OUT`, `build-initramfs.sh` runs the unpacked `/bin/sh` in a chroot
  and checks for executable entry points and the required NFS and module files.
  `build-bootset.sh` checks the archive's module release against the selected kernel.
  Both accept `KERNEL_RELEASE` when the root copy has several prepared releases.
  HW (2026-10-28) verified bundle loading up to 32 MiB. Measure the new bundle before
  relying on that boot range. When reusing a copy from the earlier experiment, remove its
  `etc/initramfs-tools-rp1nfs/hooks/zz-rp1nfs-prune` hook first.
- STATIC: `check-realos.sh` prints an inventory (dmesg, lsmod, interrupts, bound platform devices,
  deferred probes, i2c/spi/uio nodes, lsusb). PASS requires a mounted NFS root, active
  `multi-user.target`, the `rp1:link`, `rp1:header`, `rp1:ping-dn` and `rp1:ping-up` UIO nodes, and
  `PING_RC=0` (1000 verified round trips by default). Install the matching `linux-ping` via
  `CLIENT_BIN` and replace the boot set and client together. Keep the original checker and client
  with an archived pre-RPC boot set.
  For an SD boot with the same UIO setup, set `EXPECTED_ROOT_FSTYPE=ext4`.

HW (2026-11-16, `examples/dual-core`, cold boot ×2 + `systemctl reboot` ×1; firmware from
before SCMI moved to IRQ 57, not repeated since): multi-user in
14–16 s of systemd time, three UIO nodes, doorbell rtt p50 about 2.3 µs, check PASS on each
boot. `systemctl reboot` resets the whole board (new bootloader banner, rp1boot reloads the RP1
firmware). `systemctl poweroff` powers down (no UART output, Ethernet link down); the power
button sequence brings it back.

## Linux status client

Build the client from the same checkout and commit as the firmware.

```sh
cargo build --locked -p linux-status --target aarch64-unknown-linux-musl --release
```

For realos, include the resulting `linux-status` in `CLIENT_BIN` when running
`prepare-rootfs.sh`. It installs the client at
`/usr/local/libexec/rp1-lab/linux-status` on the target, the default for
`check-core-status.sh` and `fault-campaign.sh` preflight.

For a one-off check, transfer the client into a private directory on an
executable target filesystem such as `/tmp`. Verify its SHA-256 against
the build artifact, set its execute bit, and set `LINUX_STATUS` to its
absolute target path. Export it on the target for `check-core-status.sh`
or on the host for `fault-campaign.sh`. Stage the client again after a
reboot if the scratch directory is gone. The checks fail if the selected
client cannot run. HW (2026-11-25, realos) observed `/run` mounted with
`noexec`.

## Linux-side RP1 devices (`check-linux-devices.sh`)

`build-bootset.sh` takes `CONFIG_EXTRA` (extra config.txt lines, one per line) and `OVERLAYS`
(`.dts` files compiled with `dtc` into the bundle's `boot/overlays/` and enabled with
`dtoverlay=` lines) to enable Linux devices. Copy `boot/overlays/*.dtbo` to the boot server's
`overlays/` together with the rest of `boot/`. Run the installed checker as root on the target:

```sh
PING_HOST=192.0.2.10 rp1-device-check \
    i2c2 i2c6 spi1.0 pwm0 fan eth:eth0 usb:3-1
```

Replace the example address with a peer reachable through the selected interface and use
the bus numbers and USB port from your setup. Use `usb-storage:sda` for a direct disk read.
The short I2C scan defaults to 0x08–0x0f. Set `FULL_SCAN=1` to opt into the full scan. The
full scan runs only when the short scan took less than five seconds; otherwise its row fails
with `reason=short_scan_slow`. The full scan uses i2cdetect's default quick-write/read-byte
probing, so enable it only on buses without write-sensitive devices.

The script emits a `DEVCHECK` row per probe, with the same keys on every row, and continues
after failures. It ends with one `DEVCHECK_END result=PASS|FAIL` line. I2C scans, the 16-byte
SPI transfer, Ethernet ping, and USB operations require an IRQ count increase for the
selected controller. The 4096-byte SPI transfer goes through DMA and requires an increase on a
shared DMA line. An increase is necessary, not attributed to the probe: background traffic
(the NFS root on `eth0`, other xHCI devices, other DMA users) also counts, and the ping replies,
the USB status reply and the disk read are the operation evidence. The I2C, SPI, Ethernet, and
USB probes also require readable kernel logs with no matching timeouts during the probe.
Failing `evidence=` codes are `no_cursor`, `log_lost`, `timeout`, `no_irq`, `io_error` and
`unavailable` (see the script header). PWM reads its sysfs state back (`evidence=sysfs`: the PWM
core accepted the setting, not a measured GPIO12 output), and an
already-exported PWM channel produces a failed probe. The fan probe requires a nonzero tach
reading (`evidence=tach`), so it needs a fan with its tach wire connected; leave `fan` out
otherwise. The register dump uses read-only `busybox devmem` on bound
blocks. Record the source revision and SHA-256 of the external `RP1_ELF` when comparing with
stock RP1 firmware.

`overlays/linux-spi1-pwm0.dts` enables SPI1 (GPIO18–21, spidev) and PWM0 channel 0
(GPIO12) with pin groups in the string form. The stock `spi1-1cs` and `pwm` overlays use the
legacy numeric `brcm,pins` / `brcm,function` form. rp1boot and `cargo rp1 check --dtb`
translate it as pinctrl-rp1 does and refuse it only on RP1-owned pins or signals (STATIC).
Before 2026-11-17 the numeric form was refused on any RP1 GPIO and the boot stopped
(`RP1BOOT_LINUX_REFUSED`, HW); the user replaced that policy. The stock `pwm` overlay and
`spi1-1cs` both default to GPIO18, so use them together as `dtoverlay=pwm,pin=12,func=4`.

Pre-fix history (HW, 2026-11-17): I2C2/I2C6 and the 16-byte SPI1 transfer timed out with
I2C/SPI wrapper `+0x108` bit 0 clear. The 4096-byte SPI1 transfer completed using DMA.
USBHOST `+0x98` was zero while xHCI interrupts arrived.

STATIC: rp1-hal enables the Linux-owned I2C/SPI wrapper gates and programs the USBHOST
wrapper words before Linux starts. HW (2026-11, [interrupts](../../docs/interrupts.md#4-根拠)):
Linux-side IRQ delivery observed for I2C2, I2C6, SPI1, Ethernet, and USB. HW (2026-11-24, cold
boot, firmware with SCMI on IRQ 57): this checker passes for I2C2, I2C6, SPI1 (16 and 4096 bytes),
PWM0, Ethernet, and USB, and `rp1-realos-check` passes. The fan row was not verified: the test
board reads no tach pulses, also with stock RP1 firmware.
