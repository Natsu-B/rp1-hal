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
    touch -d '2020-01-02 03:04:05.123456789' "$ROOTFS"/etc/{group,gshadow}
}
accounts() { # stat to the nanosecond and sha256 of the account files and the rules (absent ones listed)
    local f
    for f in etc/group etc/gshadow etc/.group.rp1-new etc/.gshadow.rp1-new etc/udev/rules.d/70-rp1.rules; do
        if [[ -e $ROOTFS/$f ]]; then
            stat -c '%n %a %u %g %y %s' "$ROOTFS/$f"
            sha256sum < "$ROOTFS/$f"
        else
            echo "absent $f"
        fi
    done
    [[ -e $ROOTFS/etc/udev ]] && echo "etc/udev present" || echo "etc/udev absent"
}
untouched() { # nothing was written: no backup, no rules, same account files
    [[ ! -e $BACKUP_DIR ]]
    diff "$1" <(accounts)
}
rules=$test_dir/70-rp1.rules
printf '%s\n' 'SUBSYSTEM=="uio", ATTR{name}=="rp1:*", GROUP="rp1", MODE="0660"' \
    'SUBSYSTEM=="uio", ATTR{name}=="rp1:header", MODE="0440"' > "$rules"
rules_named() { # rules_named <group>: a rules file for another group
    sed "s/GROUP=\"rp1\"/GROUP=\"$1\"/" "$rules" > "$test_dir/rules-$1"
    printf '%s\n' "$test_dir/rules-$1"
}

uio_fixture "$test_dir/uio"
before=$test_dir/uio/accounts.before
accounts > "$before"
# Refusals before any write.
reject env UIO_USER=pi bash "$here/realos/prepare-rootfs.sh"
printf 'SUBSYSTEM=="uio", MODE="0660"\n' > "$test_dir/nogroup.rules"
reject env UIO_RULES="$test_dir/nogroup.rules" bash "$here/realos/prepare-rootfs.sh"
reject env UIO_RULES="$(rules_named Bad-Name)" bash "$here/realos/prepare-rootfs.sh"
grep -q 'invalid group name' "$test_dir/error.log"
untouched "$before"

UIO_RULES=$rules UIO_USER=pi prepare > "$test_dir/uio.log"
cmp "$rules" "$ROOTFS/etc/udev/rules.d/70-rp1.rules"
[[ $(stat -c %a "$ROOTFS/etc/udev/rules.d/70-rp1.rules") == 644 ]]
# groupadd -r: the highest free ID of the system range (997 is taken by gpio).
grep -Fxq 'rp1:x:999:pi' "$ROOTFS/etc/group"
grep -Fxq 'rp1:!::pi' "$ROOTFS/etc/gshadow"
grep -Fxq 'gpio:x:997:pi' "$ROOTFS/etc/group"
[[ $(stat -c %a "$ROOTFS/etc/gshadow") == 640 && ! -e $ROOTFS/etc/group.orig-realos ]]
[[ ! -e $ROOTFS/etc/.group.rp1-new && ! -e $ROOTFS/etc/.gshadow.rp1-new ]]
accounts > "$test_dir/uio/accounts.prepared"
# A retry with the same options leaves the account files alone (the rules file is installed
# again like every installed file); other options need --restore first.
UIO_RULES=$rules UIO_USER=pi prepare > "$test_dir/uio-retry.log"
diff <(grep -v 70-rp1 "$test_dir/uio/accounts.prepared") <(accounts | grep -v 70-rp1)
grep -q 'group rp1 exists' "$test_dir/uio-retry.log"
for change in "UIO_RULES=$rules UIO_USER=root" "UIO_RULES=$rules" "UIO_RULES=$(rules_named other)" ""; do
    reject env $change bash "$here/realos/prepare-rootfs.sh"
    grep -q 'root paths or settings changed' "$test_dir/error.log"
done
diff <(grep -v 70-rp1 "$test_dir/uio/accounts.prepared") <(accounts | grep -v 70-rp1)
# Guest-style edits after preparation: an account change, a same-second mtime change.
printf 'guest:x:1001:\n' >> "$ROOTFS/etc/group"
touch -d '2020-01-02 03:04:05.5' "$ROOTFS/etc/gshadow"
prepare --restore
diff "$before" <(accounts)

# A run stopped between the two renames: etc/group published, etc/gshadow still staged.
UIO_RULES=$rules UIO_USER=pi prepare > /dev/null
cp -a "$ROOTFS/etc/gshadow" "$ROOTFS/etc/.gshadow.rp1-new"
cp -a "$BACKUP_DIR/root/etc/gshadow" "$ROOTFS/etc/gshadow"
prepare --restore
diff "$before" <(accounts)

# Absent gshadow stays absent and is recorded: one created later is removed on restore.
# A rules file that existed is restored.
export BACKUP_DIR=$test_dir/uio/backup-2
rm "$ROOTFS/etc/gshadow"
mkdir -p "$ROOTFS/etc/udev/rules.d"
printf 'prior rules\n' > "$ROOTFS/etc/udev/rules.d/70-rp1.rules"
accounts > "$before"
UIO_RULES=$rules UIO_USER=pi prepare > /dev/null
[[ ! -e $ROOTFS/etc/gshadow ]] && grep -Fxq 'rp1:x:999:pi' "$ROOTFS/etc/group"
printf 'guest:!::\n' > "$ROOTFS/etc/gshadow"
prepare --restore
diff "$before" <(accounts)
[[ $(cat "$ROOTFS/etc/udev/rules.d/70-rp1.rules") == 'prior rules' ]]

# Account files that are links or unusable are refused before any write.
uio_fixture "$test_dir/uio-bad"
for case in gshadow-link passwd-link defs-link malformed duplicate; do
    cp -a "$ROOTFS/etc" "$test_dir/uio-bad/etc.saved"
    case $case in
        gshadow-link) mv "$ROOTFS/etc/gshadow" "$test_dir/uio-bad/gshadow"; ln -s "$test_dir/uio-bad/gshadow" "$ROOTFS/etc/gshadow" ;;
        passwd-link) rm "$ROOTFS/etc/passwd"; ln -s /etc/passwd "$ROOTFS/etc/passwd" ;;
        defs-link) rm "$ROOTFS/etc/login.defs"; ln -s /etc/login.defs "$ROOTFS/etc/login.defs" ;;
        malformed) printf 'rp1:!:\n' >> "$ROOTFS/etc/gshadow" ;;
        duplicate) printf 'rp1:x:5:\nrp1:x:6:\n' >> "$ROOTFS/etc/group" ;;
    esac
    accounts > "$test_dir/uio-bad/before"
    reject env UIO_RULES="$rules" UIO_USER=pi bash "$here/realos/prepare-rootfs.sh"
    untouched "$test_dir/uio-bad/before"
    rm -rf "$ROOTFS/etc"; mv "$test_dir/uio-bad/etc.saved" "$ROOTFS/etc"
done

# GID policy: no SYS_GID_MAX means GID_MIN - 1; the default floor is 101.
uio_fixture "$test_dir/uio-gid"
printf 'GID_MIN 500\n' > "$ROOTFS/etc/login.defs"
printf 'top:x:499:\n' >> "$ROOTFS/etc/group"
UIO_RULES=$rules prepare > /dev/null
grep -Fxq 'rp1:x:498:' "$ROOTFS/etc/group"
prepare --restore
export BACKUP_DIR=$test_dir/uio-gid/backup-2
printf 'GID_MIN 103\n' > "$ROOTFS/etc/login.defs"
printf 'a:x:101:\nb:x:102:\n' >> "$ROOTFS/etc/group"
accounts > "$test_dir/uio-gid/before"
reject env UIO_RULES="$rules" bash "$here/realos/prepare-rootfs.sh"
grep -q 'no free system group ID in 101..102' "$test_dir/error.log"
untouched "$test_dir/uio-gid/before"

# A user the root does not have is reported, not created; an existing group keeps its ID, and
# its missing gshadow row starts from its final member list. A name rp1-build allows starting
# with a digit is accepted.
uio_fixture "$test_dir/uio-existing"
printf '1abc:x:500:pi\n' >> "$ROOTFS/etc/group"
touch -d '2020-01-02 03:04:05' "$ROOTFS/etc/group"
accounts > "$test_dir/uio-existing/accounts.before"
UIO_RULES=$(rules_named 1abc) UIO_USER=ghost prepare > "$test_dir/uio-ghost.log"
grep -Fq 'on the target, as root: usermod -aG 1abc ghost' "$test_dir/uio-ghost.log"
grep -Fxq '1abc:x:500:pi' "$ROOTFS/etc/group"
grep -Fxq '1abc:!::pi' "$ROOTFS/etc/gshadow"
if grep -q ghost "$ROOTFS/etc/group" "$ROOTFS/etc/gshadow" "$ROOTFS/etc/passwd"; then exit 1; fi
prepare --restore
diff "$test_dir/uio-existing/accounts.before" <(accounts)

# Pre-existing directories that hold managed paths get their mtimes back, to the nanosecond;
# directories the helper created are removed as before.
uio_fixture "$test_dir/uio-dirs"
mkdir -p "$ROOTFS/etc/udev/rules.d" "$ROOTFS/etc/modprobe.d"
printf 'keyboard\n' > "$ROOTFS/etc/udev/rules.d/99-keyboard.rules"
dirs=(etc etc/udev/rules.d etc/modprobe.d lib/modules/6.12-fixture)
touch -d '2021-02-03 04:05:06.123456789' "${dirs[@]/#/$ROOTFS/}"
dir_times() { local d; for d in "${dirs[@]}"; do stat -c "$d %y" "$ROOTFS/$d"; done; }
dir_times > "$test_dir/uio-dirs/before"
UIO_RULES=$rules prepare > /dev/null
[[ -f $ROOTFS/etc/udev/rules.d/70-rp1.rules && -f $ROOTFS/etc/modprobe.d/rp1-hal.conf ]]
# The test is meaningful: preparation changed them.
[[ $(stat -c %y "$ROOTFS/etc/udev/rules.d") != *'.123456789 '* ]]
[[ $(stat -c %y "$ROOTFS/etc/modprobe.d") != *'.123456789 '* ]]
prepare --restore
diff "$test_dir/uio-dirs/before" <(dir_times)
[[ ! -e $ROOTFS/etc/udev/rules.d/70-rp1.rules && ! -e $ROOTFS/etc/modprobe.d/rp1-hal.conf ]]
[[ ! -e $ROOTFS/etc/systemd ]]
# A backup written before directory times were recorded is still accepted; its directories
# keep their current times.
UIO_RULES=$rules prepare > /dev/null
python3 - "$BACKUP_DIR" <<'PY'
import hashlib, json, pathlib, sys
backup = pathlib.Path(sys.argv[1])
manifest = json.loads((backup / "manifest.json").read_text())
del manifest["dir_mtimes"]
data = (json.dumps(manifest, indent=2) + "\n").encode()
(backup / "manifest.json").write_bytes(data)
(backup / "manifest.sha256").write_text(hashlib.sha256(data).hexdigest() + "\n")
PY
prepare --restore
[[ ! -e $ROOTFS/etc/udev/rules.d/70-rp1.rules ]]
[[ $(stat -c %y "$ROOTFS/etc/udev/rules.d") != *'.123456789 '* ]]

# Entry points refuse an empty root, a root without etc/os-release (here: the current
# directory) and a TFTP tree that is a host system directory, before any backup.
mkdir "$test_dir/cwd"
for root_arg in "" .; do
    reject bash -c 'cd "$1" && python3 "$2/realos/rootfs-group.py" check "$3" rp1' _ "$test_dir/cwd" "$here" "$root_arg"
    grep -Eq 'root argument is empty|not an offline root' "$test_dir/error.log"
    reject bash -c 'cd "$1" && python3 "$2/realos/rootfs-backup.py" validate "$3" "" "$1/backup"' _ "$test_dir/cwd" "$here" "$root_arg"
    grep -Eq 'ROOTFS is empty|not an offline root' "$test_dir/error.log"
done
reject python3 "$here/realos/rootfs-group.py" apply "$test_dir/cwd" rp1
uio_fixture "$test_dir/uio-tftp"
for tftp in /etc /var/lib; do
    reject env TFTP_DIR="$tftp" bash "$here/realos/prepare-rootfs.sh"
    grep -q 'is / or a host system directory' "$test_dir/error.log"
    reject env TFTP_DIR="$tftp" bash "$here/realos/prepare-rootfs.sh" --restore
    grep -q 'is / or a host system directory' "$test_dir/error.log"
done
reject bash -c 'cd / && TFTP_DIR=usr/share bash "$1/realos/prepare-rootfs.sh"' _ "$here"
grep -q 'is / or a host system directory' "$test_dir/error.log"
[[ ! -e $BACKUP_DIR && ! -e $ROOTFS/etc/systemd ]]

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
