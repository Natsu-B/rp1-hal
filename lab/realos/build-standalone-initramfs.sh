#!/usr/bin/env bash
# Build a standalone initramfs (no NFS root) from an offline arm64 root prepared by
# prepare-rootfs.sh: busybox and its libraries, the RP1 mailbox, SCMI and UIO modules, the
# client programs and an /init that loads the modules and starts a shell on the console.
# Runs as a user that can read ROOTFS; nothing runs in the root or on the target.
#
# /init loads rp1-mailbox, scmi-core, scmi-module, scmi_transport_mailbox, clk-scmi, uio and
# uio_pdrv_genirq (of_id=generic-uio) with insmod, after the dependencies modules.dep lists.
# Modules listed in modules.builtin are left out; .ko.xz, .ko.zst and .ko.gz are decompressed
# on the host. Shared libraries are found with readelf, never by running target programs.
# It prints RP1_INITRAMFS_START, RP1_INITRAMFS_INSMOD_FAIL <module> for each failed module,
# RP1_INITRAMFS_MODULES ok (or the failed names) and RP1_INITRAMFS_SHELL on the console.
#
# Required: ROOTFS, CLIENT_BIN (directory of Linux-side programs; linux-status goes to
#           usr/local/libexec/rp1-lab, others to usr/local/bin), OUT (output file outside ROOTFS).
# Optional: KERNEL_RELEASE (default: the only release prepared in ROOTFS), BUSYBOX (path in
#           ROOTFS, default bin/busybox), READELF (default readelf), SOURCE_DATE_EPOCH (default 0).
set -euo pipefail
root=$(realpath -e -- "${ROOTFS:?set ROOTFS to the root file system copy}")
if [[ $root -ef / ]]; then
    echo "ROOTFS must be an offline copy, not the running root file system" >&2
    exit 1
fi
out=${OUT:?set OUT to the output initramfs path}
parent=$(realpath -e -- "$(dirname -- "$out")")
out=$parent/$(basename -- "$out")
if [[ $out == "$root" || $out == "$root/"* ]]; then
    echo "OUT must be outside ROOTFS" >&2
    exit 1
fi
here=$(cd "$(dirname "$0")" && pwd)
# Read the root only while no preparation or rollback is running.
exec {root_lock}<"$root"
flock -n "$root_lock"
shopt -s nullglob
release=${KERNEL_RELEASE:-}
if [[ -z $release ]]; then
    prepared=("$root"/lib/modules/*/updates/rp1-hal/)
    if (( ${#prepared[@]} != 1 )); then
        echo "expected one prepared kernel release in ROOTFS; set KERNEL_RELEASE" >&2
        exit 1
    fi
    release=${prepared[0]%/updates/rp1-hal/}
    release=${release##*/}
fi
[[ -n $release && $release != */* ]] || { echo "invalid kernel release" >&2; exit 1; }
clients=("${CLIENT_BIN:?set CLIENT_BIN to the directory of the client programs}"/*)
(( ${#clients[@]} )) || { echo "CLIENT_BIN $CLIENT_BIN has no files" >&2; exit 1; }
for f in "${clients[@]}"; do
    [[ -f $f ]] || { echo "not a file: $f" >&2; exit 1; }
done
command -v "${READELF:-readelf}" >/dev/null || { echo "readelf is required" >&2; exit 1; }

# Stage beside OUT so the final rename can replace it atomically.
tmp=$(mktemp -- "${out}.XXXXXX")
trap 'rm -f -- "$tmp"' EXIT
python3 "$here/standalone-initramfs.py" "$root" "$release" "/${BUSYBOX:-bin/busybox}" "$tmp" "${clients[@]}"
chmod 0644 -- "$tmp"
mv -fT -- "$tmp" "$out"
ls -l -- "$out"
sha256sum -- "$out"
