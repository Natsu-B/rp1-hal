# Getting started

This guide builds the minimal template firmware and its Linux client, boots them on a CM5 Lite
with Raspberry Pi OS Lite arm64 (trixie) over TFTP/NFS or from SD, and runs one ping session.
At the end you have two UART logs (UART10 for the loader and Linux, UART0 for RP1) and a
`linux-app` run that prints 10 matching replies and `linux-app exit=0`.

You need a CM5 Lite on an IO board, two 3.3 V serial adapters, an isolated Ethernet link (for
TFTP/NFS) or a spare SD card, and a Debian/Ubuntu build host with sudo (§1).

The commands pin template `b285465` and HAL `2aa34d3`, the pair behind the latest hardware
run in [Evidence](#evidence) (**HW · 2026-12-10**). Earlier runs used template `ef11d81` with
HAL `e25e3cc`, template `64cf927` with
HAL `20319b4`, template `3cfd44e` with
HAL `b165294`, template `f4c4ed9` with HAL `2d1e74d`, template `beaef84` with HAL `ee7a50b` and, for the helpers, template `67d2b79`
(crates at `ee7a50b`) with `cargo-rp1` and the lab helpers at `2d1e74d`. These runs booted
over TFTP/NFS and with a standalone initramfs over TFTP. The manual SD route (§5) was not
exercised.

## 1. Before you start

- Use a CM5 Lite and IO board with a boot order that includes NETWORK for TFTP or SD for the manual
  path. Check the bootloader's UART output to see which mode it selected.
- Use the stock 2712 arm64 kernel, its CM5 Lite IO board DTB (`bcm2712-rpi-cm5l-cm5io.dtb`) and the
  overlays shipped with that kernel. The template uses `clock.authority = "rp1"` and owns RP1
  UART0 on GPIO14/15. Keep GPIO26 and GPIO27 free for the startup and data doorbells and check any extra overlays
  against the firmware's pin declarations.
- **Hands-on.** Connect a 3.3 V serial adapter RX to GPIO14 (RP1 UART0 TX) and connect ground.
  Leave GPIO15 free for this guide. Connect a second 3.3 V adapter to the IO board debug UART
  (BCM2712 UART10). Both ports use 115200 8N1.
- **Hands-on.** Isolate the CM5 Ethernet link from other networks before enabling DHCP or
  exporting the lab root.
- For TFTP/NFS, start with a working boot set you can restore. It can be stock or a known-good
  experiment. Get the stock DTB and overlays separately, from the target OS's kernel package.
- Prefer a writable, disposable copy of the arm64 trixie root for NFS. Before copying, measure
  the original with `sudo du -shx` and check the destination with `df -h`.
  Allow space for the full copy, the backups and builds. If space is tight, use an existing
  lab root only if you can take it offline as described in step 4.
  Use a real copy, not a hard-link copy (`cp -al`). A system booted from either tree writes
  through the shared inodes (**HW · 2026-12-08**).
  Prepare a spare, working SD card for step 5. You need sudo on the host for rootfs and boot
  staging, and Git read access to the template and its HAL dependency. If Cargo needs your Git
  credentials, set `CARGO_NET_GIT_FETCH_WITH_CLI=true`.

On the Debian/Ubuntu build host, install the equivalents of these packages and have rustup available.
On an arm64 host use `gcc-14` and `binutils`. On x86 also install `gcc-14-aarch64-linux-gnu`,
`binutils-aarch64-linux-gnu`, `qemu-user` and `qemu-user-binfmt`.

```sh
sudo apt-get install git build-essential bc bison flex libssl-dev kmod xz-utils \
  python3 llvm device-tree-compiler binutils-arm-none-eabi initramfs-tools-core \
  rsync nfs-common rpcbind picocom
```

Install `libelf-dev` if your kernel build asks for ELF development headers.
For TFTP/NFS, also install `nfs-kernel-server` on the host that exports `ROOTFS`.
Run host commands in Bash and keep the shell variables throughout. Stop a step on an error.
Start in a clean `rp1-hal` checkout. Use a separate worktree at the template's HAL pin
for the builds and the lab helpers.
If you need a checkout, run `git clone https://github.com/Natsu-B/rp1-hal` and enter it.

```bash
HAL=$(pwd -P)
HAL_REV=2aa34d3edeafdf2f258a8404e13efd2915767d16
WORK=$(mktemp -d "$(dirname "$HAL")/rp1-start.XXXXXX")
HAL_PINNED="$WORK/hal"
git -C "$HAL" worktree add --detach "$HAL_PINNED" "$HAL_REV"
export CARGO_BUILD_JOBS=2
```

**Hands-on (SD only).** Insert a spare, bootable card in a host reader. Identify the FAT boot and
ext4 root partitions with `lsblk -f` and mount them separately. Use the ext4 mount as `ROOTFS`.
For `STOCK_BOOT`, use the matching stock FAT mount or a host copy of `/boot/firmware` from a
running Pi. Check the Pi's kernel release and package version as in step 2 before copying.
If the offline root has no populated `/boot/firmware`, leave the prompt blank to assemble the
files from its firmware and kernel packages.

```bash
read -erp 'Path to the offline arm64 root filesystem: ' ROOTFS
ROOTFS=$(realpath -e "$ROOTFS")
test "$ROOTFS" != /
read -erp 'Path to matching stock boot files (Enter to assemble): ' STOCK_BOOT
KERNEL_RELEASE=6.12.75+rpt-rpi-2712
BOARD=bcm2712-rpi-cm5l-cm5io.dtb
if [[ -n $STOCK_BOOT ]]; then
  STOCK_BOOT=$(realpath -e "$STOCK_BOOT")
else
  STOCK_BOOT="$WORK/stock-boot"
  KERNEL_BOOT="$ROOTFS/usr/lib/linux-image-$KERNEL_RELEASE"
  mkdir -p "$STOCK_BOOT/overlays"
  cp -a "$ROOTFS/usr/lib/raspi-firmware/." "$STOCK_BOOT/"
  cp -a "$KERNEL_BOOT/broadcom/." "$STOCK_BOOT/"
  cp -a "$KERNEL_BOOT/overlays/." "$STOCK_BOOT/overlays/"
  (
    set -e -o pipefail
    cd "$KERNEL_BOOT/broadcom"
    sha256sum "$BOARD"
    cd "$KERNEL_BOOT"
    sha256sum overlays/overlay_map.dtb
    find overlays -name '*.dtbo' -print0 | LC_ALL=C sort -z | xargs -0r sha256sum --
  ) > "$WORK/stock-source.sha256"
  (cd "$STOCK_BOOT" && sha256sum -c "$WORK/stock-source.sha256")
fi
```

### SD only

Back up both partitions to a separate disk with room for the full root. Get the root partition's
PARTUUID and verify that the stock cmdline and fstab point to that partition.

```bash
read -erp 'Mounted SD FAT partition: ' SD_BOOT
read -erp 'New backup directory on a separate disk: ' SD_BACKUP
test "$(findmnt -n -o FSTYPE --mountpoint "$SD_BOOT")" = vfat
test "$(findmnt -n -o FSTYPE --mountpoint "$ROOTFS")" = ext4
mkdir "$SD_BACKUP"
SD_DEV=$(findmnt -n -o SOURCE --mountpoint "$ROOTFS")
PARTUUID=$(sudo blkid -s PARTUUID -o value "$SD_DEV")
test -n "$PARTUUID" && grep -Fw "root=PARTUUID=$PARTUUID" "$SD_BOOT/cmdline.txt"
sudo rsync -rt "$SD_BOOT/" "$SD_BACKUP/boot/"
sudo rsync -aHAX --numeric-ids --one-file-system "$ROOTFS/" "$SD_BACKUP/root/"
```

## 2. Build SCMI modules

The stock `6.12.75+rpt-rpi-2712` kernel has no SCMI client modules. The retained RP1 devices need
SCMI clocks, including Ethernet before DHCP. Use the same Debian version for the kernel, flavor
headers and source. On the target, check `uname -r` and `dpkg-query -W "linux-image-$(uname -r)"`.
In the offline root's config, expect `# CONFIG_ARM_SCMI_PROTOCOL is not set`,
`CONFIG_MODVERSIONS=y` and `CONFIG_ARM64_16K_PAGES=y`. `COMMON_CLK_SCMI` should be absent.

```bash
DEB_VERSION=1:6.12.75-1+rpt1
test "$(dpkg-query --admindir="$ROOTFS/var/lib/dpkg" -W -f='${Version}' \
  "linux-image-$KERNEL_RELEASE")" = "$DEB_VERSION"
test -r "$ROOTFS/boot/vmlinuz-$KERNEL_RELEASE"
grep -E 'ARM_SCMI_PROTOCOL|COMMON_CLK_SCMI|CONFIG_MODVERSIONS|CONFIG_ARM64_16K_PAGES' \
  "$ROOTFS/boot/config-$KERNEL_RELEASE"
```

If you need the inputs, download them from a Raspberry Pi OS arm64 APT environment with that
package version available. Copy the flavor headers and source package to the build host.

```bash
apt-get download "linux-headers-$KERNEL_RELEASE=$DEB_VERSION" "linux-source-6.12=$DEB_VERSION"
```

On the build host, enter a directory containing only those two DEBs. Verify their versions before
extracting them. If you already have matching inputs, set `KHEADERS` and `KSRC` and continue at
the release check. The flavor headers may already be in `$ROOTFS/usr/src/linux-headers-$KERNEL_RELEASE`.
Check `linux-headers-$KERNEL_RELEASE` with the same `dpkg-query` used for the image. Reuse source
extracted from a verified `linux-source-6.12` DEB of the same version.

```bash
mkdir "$WORK/packages"
(
  set -e
  for pkg in "linux-headers-$KERNEL_RELEASE" linux-source-6.12; do
    deb=$(realpath -e "$pkg"_*.deb)
    test "$(dpkg-deb -f "$deb" Version)" = "$DEB_VERSION"
    dpkg-deb -x "$deb" "$WORK/packages"
  done
)
KHEADERS="$WORK/packages/usr/src/linux-headers-$KERNEL_RELEASE"
tar -xJf "$WORK/packages/usr/src/linux-source-6.12.tar.xz" -C "$WORK"
KSRC="$WORK/linux-source-6.12"
```

Before building, check for the same stock config values in both files below.

```bash
test "$(cat "$KHEADERS/include/config/kernel.release")" = "$KERNEL_RELEASE"
test -s "$KHEADERS/Module.symvers"
grep -H -E '^(CONFIG_|# CONFIG_)(ARM_SCMI_PROTOCOL|COMMON_CLK_SCMI|MODVERSIONS|ARM64_16K_PAGES)' \
  "$KHEADERS/.config" "$ROOTFS/boot/config-$KERNEL_RELEASE"
```

The [SCMI build helper](../lab/realos/build-scmi-modules.sh) modifies the extracted source, builds
four modules against the stock `Module.symvers` and checks their vermagic. Keep the stock kernel
image. Use GCC 14 for arm64 (`aarch64-linux-gnu-gcc-14` by default, or set `KCC=gcc-14` on arm64).

```bash
SCMI_MODULES="$WORK/scmi"
KSRC="$KSRC" KHEADERS="$KHEADERS" OUT="$SCMI_MODULES" bash "$HAL_PINNED/lab/realos/build-scmi-modules.sh"
for module in "$SCMI_MODULES"/{scmi-core,scmi-module,scmi_transport_mailbox,clk-scmi}.ko; do
  modinfo -F vermagic "$module"
  sha256sum "$module"
done
```

### How Linux gets RP1 clocks

Install the four modules in `/lib/modules/<release>/updates/rp1-hal/` and run
`depmod -b "$ROOTFS" "$KERNEL_RELEASE"`. Step 4 does this with the rootfs helper. Step 5 does it
manually. The load order is `rp1-mailbox`, `scmi-core`, `scmi-module`,
`scmi_transport_mailbox`, then `clk-scmi`. Check built-in drivers in
`$ROOTFS/lib/modules/$KERNEL_RELEASE/modules.builtin` as well as loadable modules.

`rp1boot` applies the ELF's generated `.rp1.dtbo` to the stock device tree. It adds
`/firmware/scmi` with RP1 mailbox channel 0, shared SRAM and clock protocol `@14`, and switches
the retained clock consumers. Use the stock DTB directly. The generated overlay supplies the SCMI
entries. For userspace, load `uio_pdrv_genirq` with `of_id=generic-uio`. Its `uio` dependency is
loaded by modprobe when it is a module.

## 3. Build firmware and boot set inputs

Keep `cargo-rp1`, the template firmware, the Linux client and `rp1boot` on the template's HAL pin.
**STATIC.** At this pin the template generates NOTE schema 3, from before wire 4, with IRQ
notification. The tools and clients of this tree read only wire 4 layout 3 (version 0x304) and
refuse it. Proc0 calls `rp1::link::enable_on_request` and sleeps without a deadline until the first Linux
shared-memory request on GPIO26. Its 10-second window setup and publication timeout starts
when the request arrives.
Proc1 calls `p.link.open(&mut p.irq.IO_BANK0)` and sleeps until proc0 publishes the startup
result. On Linux, `Firmware::open()` opens the link and `wait_ready` requests shared memory
with its own 10-second timeout. Each subsequent ping call has a one-second timeout. Linux
uses the GPIO27 doorbell to wake proc1 and waits for replies on `rp1:irq`. Proc1 owns the
host IRQ vector. Its service loop wraps the vector owner in `rp1_link::notify::TerminalRelay`
and calls `relay` once per iteration to pass newly published terminal states to Linux. The
template logs the first failed pulse to UART0. The relay counts later failures and retries a
failed pulse on the next call.

With Nix, you can run the build commands below in the template's `nix develop` shell, which
CI also uses. It already provides the toolchain and `cargo-rp1` at the template's HAL pin, so
the `cargo install` command is optional there. With template `b285465`, the installed
`cargo-rp1` prints the `udev rules for group` line below (**HW · 2026-12-10**, `cargo install`
run inside `nix develop`). The shell's own `cargo-rp1` printed it with template `f4c4ed9`
(**HW · 2026-12-08**). With a template pinned before that line existed, run the `cargo install`
command too; otherwise `UIO_RULES` stays empty and `test -f` fails.

```bash
TEMPLATE="$WORK/example"
git clone https://github.com/Natsu-B/rp1-hal-example "$TEMPLATE"
git -C "$TEMPLATE" checkout --detach b285465d4ca559493ad190af72a897c78f5a80e0
cd "$TEMPLATE"
cargo install --locked --git https://github.com/Natsu-B/rp1-hal \
  --rev "$HAL_REV" --root "$WORK/tools" cargo-rp1
export PATH="$WORK/tools/bin:$PATH"
cargo rp1 build --locked -p firmware --target thumbv7m-none-eabi --release |
  tee "$WORK/firmware-build.txt"
UIO_RULES=$(sed -n 's/^udev rules for group [a-z0-9_]*: //p' "$WORK/firmware-build.txt")
test -f "$UIO_RULES"
cargo build-linux
bash scripts/build-rp1boot.sh "$WORK/loader"
TEMPLATE_TARGET=$(cargo metadata --locked --no-deps --format-version 1 |
  python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
RP1_ELF="$TEMPLATE_TARGET/thumbv7m-none-eabi/release/firmware"
RP1BOOT_IMG="$WORK/loader/rp1boot.img"
LINUX_APP="$TEMPLATE_TARGET/aarch64-unknown-linux-musl/release/linux-app"
mkdir "$WORK/clients"
install -m 0755 "$LINUX_APP" "$WORK/clients/linux-app"
sha256sum "$RP1_ELF" "$RP1BOOT_IMG" "$LINUX_APP"
```

**STATIC.** From `$TEMPLATE`, check the NOTE IRQ wake, the declaration hash, ownership, the
size, [hot-exit](build.md#hot-exit-の検査) and resident-call limits in `budgets.toml`, and conflicts against the board tree.
The check also warns about the five direct calls from resident code that the limits allow. The following check applies
the D0 overlay selected in the hardware run and `uart1-pi5`, which the NFS helper adds by default.
Set `BOARD_REVISION_OVERLAY` to the overlay your boot firmware selects or leave it empty if
there is none. Include any additional overlays or use a matching firmware-merged base DTB.
The loader checks the final tree again at boot.

```bash
BOARD_REVISION_OVERLAY=overlays/bcm2712d0.dtbo
STOCK_DT=("$BOARD" overlays/overlay_map.dtb overlays/uart1-pi5.dtbo)
[[ -z $BOARD_REVISION_OVERLAY ]] || STOCK_DT+=("$BOARD_REVISION_OVERLAY")
(cd "$STOCK_BOOT" && sha256sum -- "${STOCK_DT[@]}") > "$WORK/stock-dt.sha256"
BOARD_DTB="$STOCK_BOOT/$BOARD"
if [[ -n $BOARD_REVISION_OVERLAY ]]; then
  fdtoverlay -i "$BOARD_DTB" -o "$WORK/board.dtb" "$STOCK_BOOT/$BOARD_REVISION_OVERLAY"
  BOARD_DTB="$WORK/board.dtb"
fi
fdtoverlay -i "$BOARD_DTB" -o "$WORK/nfs-board.dtb" \
  "$STOCK_BOOT/overlays/uart1-pi5.dtbo"
cargo rp1 check "$RP1_ELF" --dtb "$WORK/nfs-board.dtb" \
  --require-link-wake --budget budgets.toml firmware
```

The check ends with the budget line. **HW · 2026-12-10** (template `b285465`, and the same at `ef11d81`) it was:

```text
STATIC: size budget image 25336/25584 B (248 left) isram 3748/4000 B (252 left) dsram 2904/3160 B (256 left) link_page 384/640 B (256 left) hot_exits 0 (limit 0) hot_indirect 0 (limit 0) hot_candidates 0 (limit 0) handlers_outside_isram 0 (limit 0) resident_calls 5 (baseline 5) resident_reach 8 (baseline 8)
```

The template's budget row sets only `hot_exits = 0`; a row that sets one hot-exit limit holds
the other three kinds at 0.

`cargo rp1 build` ends with a line `udev rules for group rp1: <path>`. It names the udev
rules that the firmware build generated for the declaration's `uio_group` (default `rp1`).
`UIO_RULES` keeps that path for step 4 and step 6. **HW · 2026-12-10** (`cargo-rp1` at
`2aa34d3` from the `cargo install` command, template `b285465`, and at `e25e3cc` with template
`ef11d81`; also **HW · 2026-12-09** at
`20319b4` with template `64cf927` and at `b165294` with template `3cfd44e`, and
**HW · 2026-12-08** with
`cargo-rp1` at `2d1e74d`). The line named
`…/thumbv7m-none-eabi/release/build/firmware/<hash>/out/70-rp1.rules`. The rootfs helper
installed that file unchanged, and it applied at boot.

The bundle commands generate the boot files described in [Loader](loader.md).

### Standalone initramfs

A standalone initramfs boots without an NFS root. The
[standalone initramfs helper](../lab/realos/build-standalone-initramfs.sh) packs it from the
root that the rootfs helper prepared in step 4, so run that helper first. It takes busybox and
the SCMI, mailbox and UIO modules for `KERNEL_RELEASE` from the root, the programs in
`$WORK/clients`, and the ELF interpreter and shared libraries those programs need. It reads
the libraries with `readelf` and does not run target programs on the host. Its `/init` mounts
`proc`, `sys` and `dev`, loads `rp1-mailbox`, `scmi-core`, `scmi-module`,
`scmi_transport_mailbox`, `clk-scmi`, `uio` and `uio_pdrv_genirq of_id=generic-uio` with
`insmod`, and starts a shell on the console (UART10). It decompresses `.ko.xz` and `.ko.zst`
modules on the host and leaves out modules that `modules.builtin` lists. Run it as a user
who can read `ROOTFS` (add `sudo env` otherwise). Then run `bundle.sh` from `$TEMPLATE` with
the CM5 kernel. The output directory must be new.

```bash
INITRAMFS_SA="$WORK/standalone-initramfs.gz"
ROOTFS="$ROOTFS" KERNEL_RELEASE="$KERNEL_RELEASE" CLIENT_BIN="$WORK/clients" \
  OUT="$INITRAMFS_SA" bash "$HAL_PINNED/lab/realos/build-standalone-initramfs.sh"
lsinitramfs "$INITRAMFS_SA" | grep -E '^(init|bin/busybox|usr/local/bin/linux-app)$'
read -erp 'Path to the arm64 kernel Image or Image.gz: ' KERNEL
KERNEL="$KERNEL" INITRAMFS="$INITRAMFS_SA" OUT_DIR="$WORK/standalone-bootset" \
  bash scripts/bundle.sh
```

The script builds and checks the firmware against `budgets.toml`, builds the pinned loader
and packages both with the kernel and initramfs. Its default cmdline is
`console=ttyAMA10,115200 rdinit=/init uio_pdrv_genirq.of_id=generic-uio`.
Stage the generated files alongside the matching stock DTB and `overlays/`. The §4 stock-file
`rsync` command stages them.

**HW · 2026-12-10** (helper at `2aa34d3` and `e25e3cc`; also **HW · 2026-12-09** at `20319b4` and `b165294`, and **HW · 2026-12-08** at `2d1e74d`).
The helper ran as a regular user on the lab root, which an earlier `prepare-rootfs.sh` run had prepared, and wrote the same archive twice.
Booted over TFTP without an NFS root, UART10 showed `bundle ok`,
`Run /init as init process`, `RP1_INITRAMFS_START`, both SCMI lines,
`RP1_INITRAMFS_MODULES ok` and `RP1_INITRAMFS_SHELL` in that order. The check block below
showed only `proc`, `sysfs` and `devtmpfs`, both SCMI lines, the six `rp1:*` names, 10
matching replies with `linux-app exit=0` and one more `rp1:irq` interrupt.
**STATIC** (host tests on a synthetic root). It refuses programs that need `DT_RPATH` or a
library found only through `ld.so.conf` outside the loader's default directories, because
the image has no `ld.so.cache`.

On UART10 the `/init` prints `RP1_INITRAMFS_START`, then `RP1_INITRAMFS_MODULES ok`
(or the modules that failed, each also as `RP1_INITRAMFS_INSMOD_FAIL <module>`) and
`RP1_INITRAMFS_SHELL` before the shell prompt. The image has busybox only, the modules are
already loaded, and step 6's full-root commands (`findmnt`, `modprobe`) do not apply. Check it
from that shell instead:

```sh
grep -v '^rootfs ' /proc/mounts
dmesg | grep -E 'scmi_mailbox_transport|SCMI Protocol'
for d in /sys/class/uio/uio*; do
  name=$(cat "$d/name")
  case "$name" in rp1:*) printf '%s ' "$name"; ls -l "/dev/${d##*/}" ;; esac
done
grep -E '[[:space:]]rp1:irq$' /proc/interrupts
/usr/local/bin/linux-app 10
printf 'linux-app exit=%s\n' "$?"
grep -E '[[:space:]]rp1:irq$' /proc/interrupts
```

Expect only `proc`, `sysfs` and `devtmpfs` besides the root, no `RP1_INITRAMFS_INSMOD_FAIL`,
both SCMI lines, the five `rp1:*` names of step 6, 10 matching replies with
`linux-app exit=0`, and one more `rp1:irq` interrupt. The `RP1_INITRAMFS_*` markers are
console output, not kernel messages: check them in the UART10 log.

**HW · 2026-12-08.** Before this helper existed, one initramfs assembled by hand booted with
template `beaef84` and HAL `ee7a50b` over TFTP without an NFS root. It held busybox as `/init` with its libraries,
the distro `.ko.xz` modules decompressed and loaded with `insmod` in the order above (`of_id`
passed to `uio_pdrv_genirq`), `linux-app` and `linux-status`. UART10 showed `bundle ok`,
`Run /init as init process` and both SCMI lines. `linux-app 10` returned 10 matching replies
and exited 0. This result belongs to that hand-assembled image, not to the helper.

## 4. Network boot with TFTP/NFS

The hardware run used an NFS root that the rootfs helper had already prepared, with an archived
NFS initramfs of that root. The steps below show how to prepare those inputs and stage a new
boot set.

On the isolated network, use a DHCP/TFTP service bound to the CM5 link and an NFSv3 server.
Configure the DHCP lease and TFTP server address for that link. Use the directory where the
bootloader actually requests `config.txt`, including any EEPROM `TFTP_PREFIX`. Export `ROOTFS`
with `rw,no_root_squash` to the CM5's lease address. An existing subnet export can be reused
on a dedicated, isolated link whose only client is the CM5. For a new export with
`ROOTFS=/srv/nfs/cm5` and a CM5 at `192.0.2.25`, use
`/srv/nfs/cm5 192.0.2.25(rw,sync,no_subtree_check,no_root_squash)` in `/etc/exports`.
Apply changes with `sudo exportfs -ra`. Check the path, client and options in `exportfs -v`.

```bash
ip -br addr
read -rp 'NFS server IPv4 address on the CM5 link: ' SERVER
read -erp 'Effective TFTP directory for this CM5: ' TFTP_DIR
TFTP_DIR=$(realpath -e "$TFTP_DIR")
test "$TFTP_DIR" != /
rpcinfo -t "$SERVER" nfs 3
sudo exportfs -v
```

Record the working boot's identity on the CM5 before changing its boot files.

```sh
cat /proc/cmdline
cat /proc/sys/kernel/random/boot_id
findmnt -n -o SOURCE,FSTYPE,OPTIONS /
```

Keep the root offline during staging and rollback so the helpers can change files and
build the initramfs without racing a running system. Unmount the export on all clients
and stop host writes. Keep the CM5 from starting a TFTP boot until staging is done.

If the CM5 uses this root, run `sudo systemctl halt` and wait for the halt on UART10.
Start a maintenance initramfs or fall back to SD. For SD fallback, check the boot order,
keep power on, disconnect Ethernet and reset.
On a powered bench with the `cm5ctl.py` helper, use `./cm5ctl.py force-boot` from its
directory. Use the normal start control if the board is off. In the SD or maintenance
boot, check `findmnt /` and `findmnt -t nfs,nfs4` for a local or RAM root with the export
unmounted.

Keep a backup so you can boot the previous set. The [rootfs helper](../lab/realos/prepare-rootfs.sh)
saves the TFTP tree and the root paths it manages before changing the root. It verifies
and reuses that backup on retries. Keep `WORK` outside both trees and use a new one for
each experiment. Root preparation configures NFS, UIO and root autologin on UART10. With `UIO_RULES` it
also installs the firmware build's udev rules as `/etc/udev/rules.d/70-rp1.rules` and adds the
group they name to the root's `etc/group` (and `etc/gshadow` if the root has one) if it is
missing. It checks the account files and the group ID range before it writes anything, and
the backup records the rules, group and user, so a later run with other values needs
`--restore` first. To let an
existing account of the root use the RP1 nodes, set `UIO_USER` to its name before the block
below (leave it empty for none); for an account the root does not have, the helper prints the
`usermod` command to run on the CM5. Leave `UIO_RULES` empty as well to keep root-only access.
**HW · 2026-12-10** (helpers at `2aa34d3` and `e25e3cc`; also **HW · 2026-12-09** at `20319b4` and `b165294`, and **HW · 2026-12-08** at `2d1e74d`).
With `UIO_RULES` and `UIO_USER=pi` on the exported lab root, taken offline, the helper added `rp1:x:984:pi` (`rp1:!::pi` in
`etc/gshadow`, still 0640 root:shadow) and the rules. After an NFS boot the RP1 nodes were
`root rp1` (`rp1:header` 0440, the others 0660) with no command on the CM5, and `pi` ran
`linux-status` and `linux-app 10`. **STATIC** (host tests): a run without `UIO_USER`, and
`UIO_USER` naming an account the root does not have.

The [initramfs helper](../lab/realos/build-initramfs.sh) runs the offline root's own
`mkinitramfs` in a chroot. On x86, verify the `qemu-aarch64` binfmt entry is enabled and its
flags include `F` in `/proc/sys/fs/binfmt_misc/qemu-aarch64`.

```bash
BACKUP_DIR="$WORK/before"
UIO_USER=${UIO_USER:-}
sudo env ROOTFS="$ROOTFS" TFTP_DIR="$TFTP_DIR" BACKUP_DIR="$BACKUP_DIR" \
  SCMI_MODULES="$SCMI_MODULES" CLIENT_BIN="$WORK/clients" UIO_RULES="$UIO_RULES" \
  UIO_USER="$UIO_USER" bash "$HAL_PINNED/lab/realos/prepare-rootfs.sh"
INITRAMFS="$WORK/initramfs-$KERNEL_RELEASE"
sudo env ROOTFS="$ROOTFS" KERNEL_RELEASE="$KERNEL_RELEASE" OUT="$INITRAMFS" \
  bash "$HAL_PINNED/lab/realos/build-initramfs.sh"
lsinitramfs "$INITRAMFS" | grep -F "lib/modules/$KERNEL_RELEASE/updates/rp1-hal/"
```

Check for all four modules. The initramfs uses `MODULES=list`, `BOOT=nfs` and xz compression.
It loads SCMI before DHCP on `eth0`. Leave `ip=` out of the kernel cmdline so the kernel
does not start IP autoconfiguration before those drivers load. The template's `scripts/bundle.sh`
defaults are for a small standalone initramfs.

The NFS boot set helper runs `cargo-rp1` offline from `$HAL_PINNED`. Fetch its host
dependencies first and check free space for the builds and boot set.

```bash
cargo fetch --locked --manifest-path "$HAL_PINNED/Cargo.toml" \
  --target "$(rustc -vV | sed -n 's/^host: //p')"
ROOTFS="$ROOTFS" KERNEL_RELEASE="$KERNEL_RELEASE" RP1_ELF="$RP1_ELF" \
  RP1BOOT_IMG="$RP1BOOT_IMG" INITRAMFS="$INITRAMFS" NFS_ROOT="$SERVER:$ROOTFS" \
  OUT="$WORK/bootset" RP1_BOARD_CHECK_DTB="$WORK/nfs-board.dtb" \
  bash "$HAL_PINNED/lab/realos/build-bootset.sh"
(cd "$WORK/bootset" && sha256sum -c SHA256SUMS)
```

The [boot set helper](../lab/realos/build-bootset.sh) sets
`root=/dev/nfs nfsroot=<server>:<export>,nfsvers=3 rw` and sets the UART10 and UIO options.
Stage the checked stock DTB, overlay map and selected overlays first, then the generated set.
Verify the served files before booting.

```bash
(cd "$WORK/bootset/boot" && sha256sum config.txt cmdline.txt rp1boot.img rp1-bundle.img rp1.elf manifest.txt) \
  > "$WORK/staged.sha256"
stock_files=()
for f in "${STOCK_DT[@]}"; do stock_files+=("$STOCK_BOOT/./$f"); done
sudo rsync -rtcLO --relative -- "${stock_files[@]}" "$TFTP_DIR/"
sudo rsync -rtcO --delay-updates "$WORK/bootset/boot/" "$TFTP_DIR/"
(cd "$TFTP_DIR" && sha256sum -c "$WORK/stock-dt.sha256")
(cd "$TFTP_DIR" && sha256sum -c "$WORK/staged.sha256")
```

**Hands-on.** Open both serial consoles before starting or resetting the CM5. Use a separate
host terminal for each adapter, or keep an existing capture open on both ports.

```bash
read -erp 'Serial device for this console: ' UART
picocom -b 115200 "$UART"
```

Reconnect the isolated Ethernet link if you disconnected it. On a running Linux console,
use `sudo systemctl reboot`. For a powered bench reset, use the `force-boot` command above.
Check for `Boot mode: NETWORK` and DHCP/TFTP requests for the staged files, then go to step 6.

## 5. Manual SD boot

**HYP.** Neither SD variant was run on hardware with the pinned pair. An earlier build
booted the stock 2712 kernel from SD, mounted ext4 without an initramfs and loaded SCMI
from the SD root (**HW · 2026-11-17**). [Evidence runs](linux-compatibility.md#evidence-runs)

**STATIC.** Run this step in the shell of steps 1 and 3. It uses `$PARTUUID` and `$SD_BOOT`
from "SD only", and `$LINUX_APP`, `$RP1_ELF`, `$RP1BOOT_IMG`, `$BOARD_DTB` and
`$BOARD_REVISION_OVERLAY` from step 3. If you ran step 3 in `nix develop` without
`cargo install`, `cargo rp1` is on `PATH` only inside that shell. The restore block below
assumes the partitions are mounted again at the same `$SD_BOOT` and `$ROOTFS` paths.

If your kernel needs an initramfs to find the SD root, pass a matching local-root initramfs
with `--initramfs`. Use the NFS rootfs helper only for step 4.

For the no-initramfs path, the MMC block, board SDHCI and ext4 drivers must show `=y`.

```bash
grep -E '^CONFIG_(MMC|MMC_BLOCK|MMC_SDHCI|MMC_SDHCI_PLTFM|MMC_SDHCI_BRCMSTB|EXT4_FS)=' \
  "$ROOTFS/boot/config-$KERNEL_RELEASE"
```

The module list loads the clock provider from ext4 and makes the UIO nodes available at login.
Keep the card's `fstab` and normal login. Staging replaces its `config.txt` and `cmdline.txt`.
To keep extra `dtoverlay` or `dtparam` lines, pass them as `--config-extra` and run
`cargo rp1 check --dtb` with the added settings applied to the board tree. Run the commands
below from `$TEMPLATE` so the check finds the template's `budgets.toml`.

```bash
m="$ROOTFS/lib/modules/$KERNEL_RELEASE/updates/rp1-hal"
sudo install -d "$m"
sudo install -m 0644 "$SCMI_MODULES"/{scmi-core,scmi-module,scmi_transport_mailbox,clk-scmi}.ko "$m/"
sudo depmod -b "$ROOTFS" "$KERNEL_RELEASE"
printf '%s\n' rp1-mailbox scmi-core scmi-module scmi_transport_mailbox clk-scmi uio_pdrv_genirq |
  sudo tee "$ROOTFS/etc/modules-load.d/rp1-hal.conf" >/dev/null
printf '%s\n' 'options uio_pdrv_genirq of_id=generic-uio' |
  sudo tee "$ROOTFS/etc/modprobe.d/rp1-hal.conf" >/dev/null
sudo install -D -m 0755 "$LINUX_APP" "$ROOTFS/usr/local/bin/linux-app"
SD_CMDLINE="earlycon=pl011,0x107d001000,115200n8 console=ttyAMA10,115200 root=PARTUUID=$PARTUUID rootfstype=ext4 rootwait rw boot=local uio_pdrv_genirq.of_id=generic-uio systemd.mask=rpi-eeprom-update.service"
cmp "$STOCK_BOOT/$BOARD" "$SD_BOOT/$BOARD"
if [[ -n $BOARD_REVISION_OVERLAY ]]; then
  cmp "$STOCK_BOOT/$BOARD_REVISION_OVERLAY" "$SD_BOOT/$BOARD_REVISION_OVERLAY"
fi
cargo rp1 check "$RP1_ELF" --dtb "$BOARD_DTB" \
  --require-link-wake --budget budgets.toml firmware
test ! -e "$WORK/sd-bootset"
cargo rp1 bundle "$RP1_ELF" --kernel "$ROOTFS/boot/vmlinuz-$KERNEL_RELEASE" \
  --loader "$RP1BOOT_IMG" --cmdline "$SD_CMDLINE" \
  --config-extra device_tree_address=0x20000000 --out "$WORK/sd-bootset"
sudo rsync -rt "$WORK/sd-bootset/" "$SD_BOOT/"
sync
sudo umount "$SD_BOOT" "$ROOTFS"
```

**Hands-on.** With the CM5 off, insert the card. Disconnect the Ethernet link if NETWORK comes
before SD. Start the board and look for `Boot mode: SD` on UART10 after any network link
timeout. Use the card's normal login and check for ext4 at step 6. To restore the spare, power
off, return it to the reader and remount the same partitions. Verify their device names and
PARTUUIDs again before copying the backups back with `--delete`. Reconnect Ethernet if you
disconnected it.

```bash
sudo rsync -rt --delete "$SD_BACKUP/boot/" "$SD_BOOT/"
sudo rsync -aHAX --numeric-ids --one-file-system --delete "$SD_BACKUP/root/" "$ROOTFS/"
sync
sudo umount "$SD_BOOT" "$ROOTFS"
```

## 6. First run and troubleshooting

**HW · TFTP/NFS.** On UART10 look for `bundle ok` with the ID in `cmdline.txt`, then
`jumping to Linux at EL2`. On UART0 expect `proc0: platform ready` followed by
startup diagnostic values, then `proc1: hello`. Once the first Linux client enables
shared memory, proc0 can log the queued value as `proc0: from proc1: 42`. The manifest
sets `log = { sink = "uart0", baudrate = 115200 }`.

On the CM5 Linux console, run these commands as root (use sudo from a normal login).

```sh
uname -r
findmnt /
dmesg | grep -Ei 'scmi_mailbox_transport|SCMI Protocol'
modprobe uio_pdrv_genirq of_id=generic-uio
for d in /sys/class/uio/uio*; do
  [ -r "$d/name" ] || continue
  name=$(cat "$d/name")
  case "$name" in rp1:*) printf '%s ' "$name"; ls -l "/dev/${d##*/}" ;; esac
done
grep -E '[[:space:]]rp1:irq$' /proc/interrupts
/usr/local/bin/linux-app 10
printf 'linux-app exit=%s\n' "$?"
grep -E '[[:space:]]rp1:irq$' /proc/interrupts
```

The TFTP/NFS run showed the kernel release above, an NFS root,
`Using scmi_mailbox_transport` and `SCMI Protocol v2.0 'Natsu-B:rp1-hal'` in the boot log.
Check the mount options for `vers=3` on the NFS path and check for ext4 on the SD path.
The five UIO names used by the client are `rp1:link`, `rp1:header`,
`rp1:shm` (all shared regions), `rp1:doorbell` (Linux to RP1) and
`rp1:irq` (RP1 to Linux). The account running the client needs read access to `rp1:header` and
read/write access to the other four matching `/dev/uioN` nodes. Find them by name after each
boot.

To run the client as a regular user, use the udev rules the firmware build generates
(`$UIO_RULES` from step 3). They name the declaration's `uio_group`, which defaults to `rp1`:

```text
SUBSYSTEM=="uio", ATTR{name}=="rp1:*", GROUP="rp1", MODE="0660"
SUBSYSTEM=="uio", ATTR{name}=="rp1:header", MODE="0440"
```

If the rootfs helper ran with `UIO_RULES` in step 4, the rules and the group are already in
the root and apply from boot. Add the user to the group if the helper did not, then log in
again. **HW · 2026-12-09** (with `UIO_USER`; `runuser -u pi` had the group after boot without
any command on the CM5). Otherwise, for example on the SD
root, copy `$UIO_RULES` to the CM5. As root on the CM5, replace `<user>` and run:

```sh
getent group rp1 || groupadd -r rp1
usermod -aG rp1 <user>
install -m 0644 70-rp1.rules /etc/udev/rules.d/70-rp1.rules
udevadm control --reload
udevadm trigger --action=add --subsystem-match=uio
udevadm settle
```

Everyone in the group can write every shared region: there is no permission per region, so
admit only users who trust each other. A container needs the host's `/dev/uioN` nodes as bind
mounts, because a node made inside it does not share the locks that keep two clients apart.

The new group applies from the user's next login. **HW · 2026-12-08** (these manual commands,
with `groupadd rp1`). Without the rules the nodes were `crw------- root root` and a regular
user got `Permission denied`. After these commands the nodes were owned by group `rp1`,
`rp1:header` was `cr--r-----` and the others `crw-rw----`. The same user then ran
`linux-app 10` with 10 matching replies and exit 0.

Expect `ping 1:` through `ping 10:`, a `ping rtt n=10` summary and
`linux-app exit=0`. The client checks that each reply equals the value it sent. Compare
the total across CPU columns for `rp1:irq` before and after the run.

**STATIC.** The default RP1 panic handler reports `Panicked` through the status page and
parks the core. UART0 carries the template's explicit logs. The Linux client can report
`RP1 proc0 is Panicked (reason 0x0)` while waiting for shared memory and report the terminal
state of a core during RPC. Build `linux-status` from the pinned HAL to inspect the status
directly, including while a client owns the shared-memory session.

```bash
(cd "$HAL_PINNED" &&
  rustup target add aarch64-unknown-linux-musl &&
  cargo build --locked --release --target aarch64-unknown-linux-musl -p linux-status)
```

Install `$HAL_PINNED/target/aarch64-unknown-linux-musl/release/linux-status` on the CM5 as
`/usr/local/libexec/rp1-lab/linux-status`, substituting `CARGO_TARGET_DIR` for
`$HAL_PINNED/target` if set. The rootfs helper installs it there when `CLIENT_BIN` contains
it. Run it as root or as a user with read access to `rp1:link`.

**HW · 2026-12-09** (also 2026-12-08). Before any client opened the link, it printed this
and exited 0. The request count varies.

```text
RP1_STATUS epoch=2 shm=NotEnabled shm_generation=0 pcie=Up scmi=Serving(requests=56)
RP1_CORE core=0 state=Running reason=0 line=0 aux=0x0 beat=0 file=""
RP1_CORE core=1 state=Running reason=0 line=0 aux=0x0 beat=0 file=""
```

After a client had run, the first line read `shm=Ready shm_generation=2` and both cores were
still `Running`. A user in the `rp1` group got the same output as root. During a client
session it printed `shm=Ready shm_generation=2` with both cores `Running` (HW · 2026-12-10,
below).

After a panic, look for an `RP1_CORE` line with `state=Panicked reason=0`. **HW · 2026-12-09**
(`lab/link-wake`, plan `proc0-panic`, not the template): after proc0 panicked, `linux-status`
printed `RP1_CORE core=0 state=Panicked reason=0` with proc1 still `Running`.
The default panic record has `line=0` and `file=""`. Enabling the `rp1-rt` feature
`panic-location` in `firmware/Cargo.toml` and rebuilding records the line and up to the
last 20 bytes of the filename in those fields. The reason remains zero. Recheck the ELF
budget after changing firmware features.

From template `64cf927` on, proc1 stops with a reason when serving `ping` fails, instead of
returning from its loop. `linux-status` then shows `RP1_CORE core=1 state=Stopped` with
reason 1 (`LinkLost`: PERSTn took the link, or the session was lost), 2 (`ReplyFailed`: an
earlier reply was lost) or 3 (other, such as corrupt shared memory), and `linux-app` reports
`RP1 proc1 is Stopped (reason 0x1)` after its `Error: ping N: ` prefix. None of these
recovers in place: restart the CM5 so that RP1 loads the firmware again. This stop path has
not been produced on hardware (**STATIC**); the template's README lists the same reasons.

| Symptom | Check |
|---|---|
| No `rp1boot` banner | Check the selected boot mode, TFTP prefix or FAT root, and the staged `config.txt`, loader and bundle. Read the UART10 bootloader messages. |
| Loader rejects DT or bundle placement | Check the UART10 reason. Match config, cmdline, loader and bundle from one build. Rerun `cargo rp1 check` against the board DTB with the selected overlays. Resolve pin/console conflicts before staging again. |
| `invalid module format` or unknown symbol | Read dmesg and compare `uname -r`, module vermagic, package versions and the stock `Module.symvers`. Rebuild the modules and initramfs together after a kernel update. |
| Clock probe defers before DHCP | Check for all four SCMI modules in the NFS initramfs and a usable RP1 mailbox driver. Verify `BOOT=nfs`, the interface name, the SCMI node and the absence of `ip=` in the cmdline. |
| UIO names missing | Check `uio_pdrv_genirq.of_id=generic-uio` in `/proc/cmdline` and the `device/driver` links under `/sys/class/uio/uio*`. If the driver is an unloaded module, run `modprobe uio_pdrv_genirq of_id=generic-uio` as root and recheck the names. |
| Permission denied | Match the sysfs names to the device nodes above. Run the first check as root. For regular use, install the build's generated `70-rp1.rules` (the path `cargo rp1 build` prints) and add the user to its group (default `rp1`) as described above. The rules set `rp1:header` to 0440 and the other RP1 nodes to 0660. After installing or changing the rules, run `udevadm control --reload` and `udevadm trigger --action=add --subsystem-match=uio` as root. |
| Waiting for shared memory times out | Check `proc0: platform ready` on UART0, proc0's state in `linux-status`, and the `rp1:link` and `rp1:doorbell` UIO nodes. |
| Ping times out or `rp1:irq` stays flat | Check `proc1: hello` on UART0 and both core states in `linux-status`. Verify that `rp1:doorbell` and `rp1:irq` are bound to `uio_pdrv_genirq`, GPIO27 is reserved and the ELF and Linux client come from the same pins. |
| Linux console present, RP1 messages missing | Check the UART0 adapter on GPIO14 and ground at 115200. Linux and loader messages come from UART10. |

To recover the previous NFS boot, take the test root offline as in step 4. Restore to
the same directories. The helper checks the backup first, then verifies the restored
TFTP tree and the saved root paths. It removes files it added, such as a new `linux-app`.
It restores the content, modes, owners and times of the saved paths. Last, it restores the
modification times of the directories that held them before preparation; directories it
created are removed (**STATIC**, host tests). **HW · 2026-12-10** (helpers at `2aa34d3` and `e25e3cc`; also **HW · 2026-12-09** at `20319b4` and `b165294`): no
parent directory of a managed path was left changed. The 2026-12-08 runs predate this and
left those directory times changed.
With `UIO_RULES` it also returns exactly `etc/group`, `etc/gshadow`,
`etc/udev/rules.d/70-rp1.rules` and the helper's staging names `etc/.group.rp1-new` and
`etc/.gshadow.rp1-new` to their saved state: a file that existed (a previous rules file
included) comes back, and one that did not is removed. That removes the group it added.
Changes the CM5 made to these paths after preparation are lost; other account files such as
`etc/passwd` stay as they are. **HW · 2026-12-09** (on the exported lab root, offline): after
`--restore` the account files (`passwd`, `shadow`, `group`, `gshadow`, `subuid`, `subgid`, their
`-` copies and `.pwd.lock`) and the `etc/udev/rules.d` directory matched a listing taken before
preparation to the nanosecond, with no exception, and the rules file and `rp1` group were
gone. In the 2026-12-08 runs only the parent directory times differed.
`--restore` covers only the paths the helper manages and the TFTP tree. Files the booted CM5
writes itself, such as the account recovery copies `etc/group-` and `etc/gshadow-`, lock
files, shell history and network state, are not restored. If the root must return exactly to
its earlier state, snapshot or copy it before booting it.

```bash
sudo env ROOTFS="$ROOTFS" TFTP_DIR="$TFTP_DIR" BACKUP_DIR="$BACKUP_DIR" \
  bash "$HAL_PINNED/lab/realos/prepare-rootfs.sh" --restore
```

Boot the previous set using the reset procedure in step 4. Run the three identity commands
again on UART10. Check for a new boot ID and the original root and command line, including
the original `rp1.bundle=` value when the baseline uses a bundle.

See the [peripheral examples](../examples/peripherals/README.md),
[IRQ RPC and channel example](../examples/linux-ping/README.md) and
[What Linux loses](linux-compatibility.md). Build and declaration details are in
[Build](build.md), [Loader](loader.md) and [Declarations and notes](declaration-and-note.md).

## Evidence

**HW · 2026-12-08.** One CM5 Lite boot of Raspberry Pi OS Lite arm64 (trixie) over TFTP/NFS,
with template `beaef84` and HAL `ee7a50b`. Steps 1–3 and the boot set and staging commands of
step 4 ran as written, with the step 3 build commands in the template's `nix develop` shell.
The four SCMI modules built in step 2 were byte-identical to the modules already installed in
the root. The rootfs and initramfs helpers were not rerun. The boot set used an archived NFS
initramfs of the prepared root.

UART10 showed `bundle ok` with the staged ID, `note v3 ok` and `jumping to Linux at EL2`.
UART0 showed `proc0: platform ready`, `proc1: hello` and, when the client started,
`proc0: from proc1: 42`. The step 6 commands, run as root, showed the kernel release, an NFS
root with `vers=3`, both SCMI lines and the six UIO names. A single client started 20 seconds
after `proc0: platform ready`. All 10 replies matched, the client exited 0 and the all-CPU
`rp1:irq` count rose from 0 to 1. UART0 showed no panic or fault line.

The previous boot set was restored from a copy of the TFTP tree, and the client was removed
from the root. A boot of the restored set showed a new boot ID with the original root and
command line.

**HW · 2026-12-08** (same pair). A second run ran the rootfs helper (without the later
`UIO_RULES` option) and then the initramfs helper on an offline hard-link copy of the prepared
root. It booted the new NFS initramfs
over TFTP/NFS. `linux-status` on the target reported `pcie=Up`, `scmi=Serving` and both
cores `Running`, as root and as a non-root user. Without the generated `70-rp1.rules` that
user got `Permission denied`. With the rules installed, the `rp1` group created and the user
added to it by hand on the CM5, the user ran `linux-app 10` with 10 matching replies and exit 0. A standalone
busybox initramfs, assembled by hand before the standalone helper existed and bundled with
`scripts/bundle.sh`,
booted over TFTP without an NFS root. `linux-app 10` there also returned 10 matching
replies. `prepare-rootfs.sh --restore` restored the TFTP tree and the saved root paths of
the copy, and the restored set booted again.

**HW · 2026-12-08** (template `67d2b79`, whose crates are pinned to HAL `ee7a50b`, built with
`cargo-rp1` and the lab helpers at `2d1e74d`, from a commit made before a rebase; `2d1e74d`
has the same HAL crate sources as `ee7a50b`). `cargo rp1 build` printed the rules line. With
the CM5 running the standalone image, the rootfs helper ran on the exported root with
`UIO_RULES` and `UIO_USER=pi` and added `rp1:x:984:pi`. After an NFS boot the RP1 nodes were
already `root rp1` with `rp1:header` 0440, and `pi` ran `linux-status` (exit 0) and
`linux-app 10` (10 matching replies, exit 0) without any command on the CM5. `--restore`,
run offline again, left the account files byte- and time-identical to a listing taken
before; only parent directory times differed. The standalone initramfs helper's image, built
from the root an earlier `prepare-rootfs.sh` run had prepared, booted over TFTP without an
NFS root, printed its markers in order, and `linux-app 10` returned 10 matching replies.

**HW · 2026-12-08** (template `f4c4ed9`, HAL `2d1e74d`, as written; Nix route without
`cargo install`). `cargo rp1 build` printed the rules line. The rootfs helper ran with
`UIO_RULES` and `UIO_USER=pi` on the exported root, taken offline, and added `rp1:x:984:pi`.
After an NFS boot, UART10 showed `bundle ok` and `jumping to Linux at EL2`, and UART0 showed
`proc0: platform ready`, `proc1: hello` and `proc0: from proc1: 42`. The RP1 nodes were
`root rp1`. `pi` ran `linux-status` (exit 0) and `linux-app 10` (10 matching replies, exit 0,
one more `rp1:irq` interrupt). `--restore` left the account files identical apart from the
modification time of the `etc/udev/rules.d` directory.

**HW · 2026-12-09** (template `3cfd44e`, HAL `b165294`, as written; Nix route with the
`cargo install` command run inside `nix develop`). Every step passed on the first attempt.
`cargo rp1 build` printed the rules line, and the check printed the budget line of step 3
with all four hot-exit counts at 0. The standalone initramfs helper wrote the same archive
twice; booted over TFTP without an NFS root, it printed its markers in order, the check block
showed what step 3 expects, and `linux-app 10` returned 10 matching replies. The rootfs helper
ran with `UIO_RULES` and `UIO_USER=pi` on the exported root, taken offline, and added
`rp1:x:984:pi`. After an NFS boot, UART10 showed `bundle ok` and `jumping to Linux at EL2`,
and UART0 showed `proc0: platform ready`, `proc1: hello` and `proc0: from proc1: 42`. The RP1
nodes were `root rp1` (`rp1:header` 0440, the others 0660). `pi` ran `linux-status`
(`shm=NotEnabled`, exit 0) and `linux-app 10` (10 matching replies, exit 0, one more
`rp1:irq` interrupt); `linux-status` afterwards showed `shm=Ready`. `--restore` left the
account files and the `etc/udev/rules.d` directory identical with no exception, and no parent
directory of a managed path changed.

**HW · 2026-12-09** (template `64cf927`, HAL `20319b4`, as written; Nix route with the
`cargo install` command run inside `nix develop`). Every step passed on the first attempt.
The check printed the budget line of step 3, with the budgets the template re-baselined for
the stop reason (image 25560/25816 B, isram 3672/3928 B) and all four hot-exit counts at 0.
The standalone initramfs helper wrote the same archive twice; booted over TFTP without an NFS
root, it printed its markers in order and `linux-app 10` returned 10 matching replies. The
rootfs helper ran with `UIO_RULES` and `UIO_USER=pi` on the exported root, taken offline, and
added `rp1:x:984:pi`. After an NFS boot, UART10 showed `bundle ok` and `jumping to Linux at
EL2`, and UART0 showed `proc0: platform ready`, `proc1: hello` and `proc0: from proc1: 42`.
The RP1 nodes were `root rp1` (`rp1:header` 0440, the others 0660). `pi` ran `linux-status`
(the block in step 6 line for line, exit 0) and `linux-app 10` (10 matching replies, exit 0,
one more `rp1:irq` interrupt); `linux-status` afterwards showed `shm=Ready` and both cores
`Running reason=0`. The stop path was neither forced nor seen. `--restore` left the account
files identical, and no parent directory of a managed path changed.

**HW · 2026-12-10** (template `ef11d81`, HAL `e25e3cc`, as written; Nix route with the
`cargo install` command run inside `nix develop`). The check printed the budget line of step 3
(image 25336/25584 B and isram 3748/4000 B, the budgets the template re-baselined at this HAL
pin) with all four hot-exit counts at 0. The standalone initramfs helper wrote the same
archive twice; booted over TFTP without an NFS root, `linux-app 10` returned 10 matching
replies. The rootfs helper ran with `UIO_RULES` and `UIO_USER=pi` on the exported root, taken
offline, and added `rp1:x:984:pi`. After an NFS boot, UART10 showed `bundle ok` and `jumping
to Linux at EL2`, and UART0 showed `proc0: platform ready`, `proc1: hello` and `proc0: from
proc1: 42`. The RP1 nodes were `root rp1` (`rp1:header` 0440, the others 0660). `pi` ran
`linux-status` (the block in step 6 line for line, exit 0) and `linux-app 10` (10 matching
replies, exit 0, one more `rp1:irq` interrupt); `linux-status` afterwards showed `shm=Ready`
and both cores `Running reason=0`. The stop path was neither forced nor seen. `--restore` left
the account files identical.

**HW · 2026-12-10** (template `b285465`, HAL `2aa34d3`, as written; Nix route with the
`cargo install` command run inside `nix develop`). The check printed the same budget line as
at `ef11d81`. The standalone initramfs helper wrote the same archive
twice; booted over TFTP without an NFS root, it printed its markers in order and `linux-app 10`
returned 10 matching replies. The rootfs helper ran with `UIO_RULES` and `UIO_USER=pi` on the
exported root, taken offline, and added group `rp1` (gid 984) with `pi`. After an NFS boot,
UART10 showed `bundle ok` and `jumping to Linux at EL2`, and UART0 showed `proc0: platform
ready`, `proc1: hello` and `proc0: from proc1: 42`. The RP1 nodes were `root rp1`
(`rp1:header` 0440, the others 0660). `pi` ran `linux-status` (the block in step 6 line for
line, exit 0) and `linux-app 10` (10 matching replies, exit 0, one more `rp1:irq` interrupt);
`linux-status` afterwards showed `shm=Ready shm_generation=2`. `--restore` left the account
files identical.

**HW · 2026-12-10** (the same pins and route, rebuilt to byte-identical firmware and
`linux-app`; NFS boot of the stock `6.12.75+rpt-rpi-2712` kernel, `SMP PREEMPT`, not a
real-time kernel). As `pi`, `linux-status` ran three times about a second apart while
`linux-app 1000000` was running. Each printed `shm=Ready shm_generation=2 pcie=Up
scmi=Serving(requests=56)` with both cores `Running`, exit 0, and so did a run after the
session. The client completed all 1,000,000 pings (exit 0; min 12.314 µs, p50 13.166 µs, p99
13.574 µs, max 472.315 µs). The single 472 µs maximum cannot be attributed: NFS root and
console traffic ran in the same 13 s. This shows no failed reply and no status error during
the session, not that `linux-status` has no effect on latency.

Not exercised: step 5, `linux-status` after a panic of the template, and
the helpers' refusals (host tests only, **STATIC**). Earlier runs of this guide used
template `333e82c` with HAL `24a428e` (**HW · 2026-12-08**), template `a45681e` with HAL
`85854b6` (**HW · 2026-12-07**) and template `1682519` with HAL `ca2c519` (**HW · 2026-12-04**).
