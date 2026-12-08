#!/usr/bin/env bash
# Exercise the public prepare/restore entry points on unprivileged fixtures.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
test_dir=$(mktemp -d)
trap 'rm -rf -- "$test_dir"' EXIT
mkdir "$test_dir/bin"
cat > "$test_dir/bin/modinfo" <<'EOF'
#!/usr/bin/env bash
echo '6.12-fixture SMP'
EOF
cat > "$test_dir/bin/depmod" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ $1 == -b && $3 == -o ]]
dir=$4/lib/modules/$5
printf 'regenerated\n' > "$dir/modules.dep"
printf 'new index\n' > "$dir/modules.softdep"
if [[ -f $2/lib/modules/$5/updates/rp1-hal/scmi-core.ko ]]; then
    cat "$2/lib/modules/$5/updates/rp1-hal/scmi-core.ko" >> "$dir/modules.dep"
fi
EOF
chmod +x "$test_dir/bin/"*
export PATH="$test_dir/bin:$PATH"

prepare() { bash "$here/realos/prepare-rootfs.sh" "$@"; }
reject() {
    if "$@" > "$test_dir/error.log" 2>&1; then
        printf 'expected failure from %s\n' "$*" >&2
        exit 1
    fi
}

for layout in traditional merged; do
    work=$test_dir/$layout
    export ROOTFS=$work/root BACKUP_DIR=$work/backup
    export SCMI_MODULES=$work/modules CLIENT_BIN=$work/clients CONSOLE_TTY=ttyAMA42
    export TFTP_DIR=$work/tftp
    mkdir -p "$ROOTFS"/{etc/initramfs-tools/{conf.d,hooks},etc/systemd/system,usr/local/sbin} \
        "$TFTP_DIR/empty" "$SCMI_MODULES" "$CLIENT_BIN"
    if [[ $layout == merged ]]; then
        mkdir -p "$ROOTFS/usr/lib"
        ln -s usr/lib "$ROOTFS/lib"
    fi
    release=$ROOTFS/lib/modules/6.12-fixture
    mkdir -p "$release"
    fstab=$ROOTFS/etc/fstab
    client=$ROOTFS/usr/local/bin/linux-app
    check=$ROOTFS/usr/local/sbin/rp1-realos-check
    tty=$ROOTFS/etc/systemd/system/serial-getty@ttyAMA42.service.d
    target=$ROOTFS/etc/systemd/system/default.target
    initramfs=$ROOTFS/etc/initramfs-tools-rp1nfs
    printf 'ID=fixture\n' > "$ROOTFS/etc/os-release"
    # Only the SD root and boot mounts are replaced; a data disk by UUID stays.
    printf '%s\n' 'PARTUUID=fixture / ext4 defaults 0 1' \
        'PARTUUID=fixture-1 /boot/firmware vfat defaults 0 2' \
        'UUID=data /mnt/data ext4 defaults 0 2' \
        'LABEL=usb	/media/usb ext4 nofail 0 2' > "$fstab"
    ln "$fstab" "$fstab.hardlink"
    ln -s /missing/original "$target"
    printf 'old index\n' > "$release/modules.dep"
    printf 'untouched\n' > "$release/modules.custom"
    printf 'old check\n' > "$check"
    chmod 0711 "$check"
    printf 'new module\n' > "$SCMI_MODULES/scmi-core.ko"
    printf 'new app\n' > "$CLIENT_BIN/linux-app"
    printf 'new status client\n' > "$CLIENT_BIN/linux-status"
    printf 'original TFTP\n' > "$TFTP_DIR/Å config"
    ln "$TFTP_DIR/Å config" "$TFTP_DIR/hardlink"
    ln -s 'Å config' "$TFTP_DIR/alias"
    python3 - "$TFTP_DIR/Å config" <<'PY'
import os
import sys
os.setxattr(sys.argv[1], "user.z", b"one")
os.setxattr(sys.argv[1], "user.a", b"two")
PY
    if [[ $layout == merged ]]; then
        mkdir -p "$(dirname "$client")" "$initramfs/hooks"
        printf 'old client\n' > "$client"
        printf 'prior initramfs configuration\n' > "$initramfs/initramfs.conf"
        printf 'prior hook\n' > "$initramfs/hooks/local"
        printf 'older legacy backup\n' > "$fstab.orig-realos"
    fi

    reject env -u BACKUP_DIR bash "$here/realos/prepare-rootfs.sh"
    reject env BACKUP_DIR="$ROOTFS/backup" bash "$here/realos/prepare-rootfs.sh"
    [[ ! -e $ROOTFS/backup && ! -e $release/modules.softdep && -L $target && ! -e $tty ]]
    cmp "$fstab" "$fstab.hardlink"

    LC_ALL=C prepare
    [[ -f $BACKUP_DIR/manifest.json && -f $BACKUP_DIR/manifest.sha256 ]]
    cp "$BACKUP_DIR/manifest.json" "$work/manifest"
    [[ $(readlink "$target") == /usr/lib/systemd/system/multi-user.target ]]
    [[ -f $tty/autologin.conf && $(cat "$client") == 'new app' ]]
    [[ $(cat "$ROOTFS/usr/local/libexec/rp1-lab/linux-status") == 'new status client' ]]
    [[ $(cat "$release/modules.softdep") == 'new index' ]]
    grep -Fxq 'new module' "$release/modules.dep"
    grep -q '^PARTUUID=' "$fstab.hardlink"
    [[ $(grep -c '^#realos# ' "$fstab") == 2 ]]
    grep -Fxq '#realos# PARTUUID=fixture / ext4 defaults 0 1' "$fstab"
    grep -Fxq '#realos# PARTUUID=fixture-1 /boot/firmware vfat defaults 0 2' "$fstab"
    grep -Fxq 'UUID=data /mnt/data ext4 defaults 0 2' "$fstab"
    grep -Fxq $'LABEL=usb\t/media/usb ext4 nofail 0 2' "$fstab"

    rm "$TFTP_DIR/alias" "$TFTP_DIR/Å config" "$TFTP_DIR/hardlink"
    rmdir "$TFTP_DIR/empty"
    mkdir "$TFTP_DIR/alias"
    printf 'staged\n' > "$TFTP_DIR/alias/new"
    printf 'new boot file\n' > "$TFTP_DIR/new"
    printf 'unrelated runtime file\n' > "$ROOTFS/usr/local/bin/runtime"
    printf 'changed outside scope\n' > "$release/modules.custom"
    if [[ $layout == merged ]]; then
        printf 'changed hook\n' > "$initramfs/hooks/local"
    fi

    LC_ALL=C.UTF-8 prepare
    cmp "$work/manifest" "$BACKUP_DIR/manifest.json"
    reject env CONSOLE_TTY=ttyAMA43 bash "$here/realos/prepare-rootfs.sh"
    [[ ! -e $ROOTFS/etc/systemd/system/serial-getty@ttyAMA43.service.d ]]
    mv "$BACKUP_DIR/tftp/alias" "$BACKUP_DIR/tftp/saved-link"
    ln -s wrong "$BACKUP_DIR/tftp/alias"
    reject prepare --restore
    [[ -f $tty/autologin.conf && -f $TFTP_DIR/new ]]
    mv -fT "$BACKUP_DIR/tftp/saved-link" "$BACKUP_DIR/tftp/alias"

    saved_config="$BACKUP_DIR/tftp/Å config"
    python3 -c 'import os, sys; os.setxattr(sys.argv[1], "user.z", b"bad")' "$saved_config"
    reject prepare --restore
    [[ -f $tty/autologin.conf && -f $TFTP_DIR/new ]]
    python3 - "$saved_config" <<'PYTHON'
import os
import sys

path = sys.argv[1]
# Recreate the attributes in the opposite order from the source.
os.removexattr(path, "user.z")
os.removexattr(path, "user.a")
os.setxattr(path, "user.a", b"two")
os.setxattr(path, "user.z", b"one")
PYTHON

    reject env TFTP_DIR="$work" bash "$here/realos/prepare-rootfs.sh" --restore
    [[ -f $tty/autologin.conf && -f $TFTP_DIR/new ]]
    LC_ALL=C.UTF-8 prepare --restore
    LC_ALL=C prepare --restore
    cmp "$work/manifest" "$BACKUP_DIR/manifest.json"
    [[ $(readlink "$target") == /missing/original ]]
    [[ $(cat "$check") == 'old check' && $(stat -c %a "$check") == 711 ]]
    [[ ! -e $tty && ! -e $release/modules.softdep && ! -e $release/updates ]]
    [[ $(cat "$release/modules.dep") == 'old index' ]]
    [[ $(cat "$release/modules.custom") == 'changed outside scope' ]]
    [[ ! -e $ROOTFS/usr/local/libexec && ! -e $ROOTFS/usr/local/sbin/rp1-device-check ]]
    [[ -f $ROOTFS/usr/local/bin/runtime ]]
    cmp "$fstab" "$fstab.hardlink"
    [[ $(readlink "$TFTP_DIR/alias") == 'Å config' && -d $TFTP_DIR/empty ]]
    [[ "$TFTP_DIR/Å config" -ef "$TFTP_DIR/hardlink" && ! -e $TFTP_DIR/new ]]
    if [[ $layout == traditional ]]; then
        [[ ! -e $client && ! -e $initramfs && ! -e $fstab.orig-realos ]]
    else
        [[ $(cat "$client") == 'old client' && $(cat "$initramfs/hooks/local") == 'changed hook' ]]
        [[ $(cat "$initramfs/initramfs.conf") == 'prior initramfs configuration' ]]
        [[ $(cat "$fstab.orig-realos") == 'older legacy backup' ]]
    fi

    # The initramfs builder must reject a persistent output inside the root
    # before it can mount anything or invoke the chroot.
    reject env OUT="$ROOTFS/etc/initramfs" bash "$here/realos/build-initramfs.sh"
    grep -q 'OUT must be outside ROOTFS' "$test_dir/error.log"
done

# Root-only callers use the same transaction without a TFTP directory.
unset TFTP_DIR
export BACKUP_DIR=$work/root-only
prepare
[[ ! -e $BACKUP_DIR/tftp && -f $tty/autologin.conf ]]
prepare --restore
[[ ! -e $tty ]]

# UIO rules: the generated rules file and its group go into the root; --restore takes both out.
uio_fixture() { # uio_fixture <dir>: a minimal root with account files
    export ROOTFS=$1/root BACKUP_DIR=$1/backup SCMI_MODULES=$1/modules
    unset CLIENT_BIN
    mkdir -p "$ROOTFS"/{etc/initramfs-tools,lib/modules/6.12-fixture} "$SCMI_MODULES"
    printf 'ID=fixture\n' > "$ROOTFS/etc/os-release"
    printf '/dev/root / nfs defaults 0 0\n' > "$ROOTFS/etc/fstab"
    printf 'new module\n' > "$SCMI_MODULES/scmi-core.ko"
    printf 'root:x:0:\nshadow:x:42:\ngpio:x:997:pi\npi:x:1000:\n' > "$ROOTFS/etc/group"
    printf 'root:*::\nshadow:*::\ngpio:!::pi\npi:!::\n' > "$ROOTFS/etc/gshadow"
    printf 'root:x:0:0:root:/root:/bin/sh\npi:x:1000:1000::/nonexistent:/bin/sh\n' > "$ROOTFS/etc/passwd"
    printf 'SYS_GID_MIN 100\nSYS_GID_MAX 999\n' > "$ROOTFS/etc/login.defs"
    chmod 0640 "$ROOTFS/etc/gshadow"
    touch -d '2020-01-02 03:04:05' "$ROOTFS"/etc/{group,gshadow}
    stat -c '%n %a %u %g %Y %s' "$ROOTFS"/etc/{group,gshadow} > "$1/accounts.before"
    sha256sum "$ROOTFS"/etc/{group,gshadow} >> "$1/accounts.before"
}
accounts() { stat -c '%n %a %u %g %Y %s' "$ROOTFS"/etc/{group,gshadow}; sha256sum "$ROOTFS"/etc/{group,gshadow}; }
rules=$test_dir/70-rp1.rules
printf '%s\n' 'SUBSYSTEM=="uio", ATTR{name}=="rp1:*", GROUP="rp1", MODE="0660"' \
    'SUBSYSTEM=="uio", ATTR{name}=="rp1:header", MODE="0440"' > "$rules"
uio_fixture "$test_dir/uio"
reject env UIO_USER=pi bash "$here/realos/prepare-rootfs.sh"
printf 'SUBSYSTEM=="uio", MODE="0660"\n' > "$test_dir/nogroup.rules"
reject env UIO_RULES="$test_dir/nogroup.rules" bash "$here/realos/prepare-rootfs.sh"
[[ ! -e $BACKUP_DIR ]]
UIO_RULES=$rules UIO_USER=pi prepare > "$test_dir/uio.log"
cmp "$rules" "$ROOTFS/etc/udev/rules.d/70-rp1.rules"
[[ $(stat -c %a "$ROOTFS/etc/udev/rules.d/70-rp1.rules") == 644 ]]
# groupadd -r: the highest free ID of the system range (997 is taken by gpio).
grep -Fxq 'rp1:x:999:pi' "$ROOTFS/etc/group"
grep -Fxq 'rp1:!::pi' "$ROOTFS/etc/gshadow"
grep -Fxq 'gpio:x:997:pi' "$ROOTFS/etc/group"
[[ $(stat -c %a "$ROOTFS/etc/gshadow") == 640 && ! -e $ROOTFS/etc/group.orig-realos ]]
cp "$ROOTFS/etc/group" "$test_dir/group.prepared"
# A retry with the same options changes nothing and keeps the backup.
UIO_RULES=$rules UIO_USER=pi prepare > "$test_dir/uio-retry.log"
cmp "$ROOTFS/etc/group" "$test_dir/group.prepared"
grep -q 'group rp1 exists' "$test_dir/uio-retry.log"
reject prepare
grep -q 'root paths changed' "$test_dir/error.log"
prepare --restore
[[ ! -e $ROOTFS/etc/udev ]]
diff "$test_dir/uio/accounts.before" <(accounts)

# A user the root does not have is reported, not created; an existing group keeps its ID.
uio_fixture "$test_dir/uio-existing"
printf 'rp1:x:500:\n' >> "$ROOTFS/etc/group"
touch -d '2020-01-02 03:04:05' "$ROOTFS/etc/group"
accounts > "$test_dir/uio-existing/accounts.before"
UIO_RULES=$rules UIO_USER=ghost prepare > "$test_dir/uio-ghost.log"
grep -Fq 'on the target, as root: usermod -aG rp1 ghost' "$test_dir/uio-ghost.log"
grep -Fxq 'rp1:x:500:' "$ROOTFS/etc/group"
grep -Fxq 'rp1:!::' "$ROOTFS/etc/gshadow"
if grep -q ghost "$ROOTFS/etc/group" "$ROOTFS/etc/gshadow" "$ROOTFS/etc/passwd"; then exit 1; fi
prepare --restore
diff "$test_dir/uio-existing/accounts.before" <(accounts)

# The device check records on tmpfs: files on an NFS root would count in its IRQ measurement.
mkdir "$test_dir/devbin"
printf '#!/bin/sh\necho "$@" >> "%s/mkdir.log"\n' "$test_dir" > "$test_dir/devbin/mkdir"
chmod +x "$test_dir/devbin/mkdir"
default_out=$(PATH="$test_dir/devbin:$PATH" bash "$here/realos/check-linux-devices.sh" bogus 2>/dev/null |
    sed -n 's/^DEVCHECK_END .* out=//p' || true)
[[ $default_out == /run/rp1-device-check/* ]] || { echo "device check out dir: $default_out" >&2; exit 1; }
explicit_out=$(OUTDIR=/somewhere/else PATH="$test_dir/devbin:$PATH" \
    bash "$here/realos/check-linux-devices.sh" bogus 2>/dev/null | sed -n 's/^DEVCHECK_END .* out=//p' || true)
[[ $explicit_out == /somewhere/else ]]

# The result line of check-realos.sh is exactly PASS or FAIL; reasons are REALOS_FAIL lines.
printf '#!/bin/sh\nexit 1\n' > "$test_dir/devbin/mkdir"
early=$(PATH="$test_dir/devbin:$PATH" sh "$here/realos/check-realos.sh" 2>&1 || true)
grep -Fxq 'REALOS_FAIL out_dir' <<< "$early"
grep -Fxq 'REALOS_CHECK_RESULT=FAIL' <<< "$early"
# On this host there are no RP1 UIO nodes, so the run ends with failures.
late=$(OUTDIR="$test_dir/realos-out" timeout 120 sh "$here/realos/check-realos.sh" 2>&1 || true)
grep -Fxq 'REALOS_FAIL uio_rp1:link' <<< "$late"
[[ $(grep -c '^REALOS_CHECK_RESULT=' <<< "$late") == 1 ]]
grep -Fxq 'REALOS_CHECK_RESULT=FAIL' <<< "$late"
