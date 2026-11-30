#!/usr/bin/env bash
# Bundle the images of build.sh, one boot set per image, and pin the bundle IDs.
# usage: package.sh IMAGES OUT (OUT must not exist)
# Required: STOCK_BOOT (stock CM5 boot directory), ROOTFS, INITRAMFS, NFS_ROOT
# (see lab/realos/build-bootset.sh).
set -Eeuo pipefail
images=$(realpath -e -- "${1:?usage: package.sh IMAGES OUT}")
out=${2:?usage: package.sh IMAGES OUT}
stock=$(realpath -e -- "${STOCK_BOOT:?set STOCK_BOOT}")
repo=$(git rev-parse --show-toplevel)
test "$(git -C "$repo" rev-parse HEAD)" = "$(cat "$images/SOURCE")"
(cd "$images" && sha256sum --strict -c IMAGES.sha256)
(cd "$images/clients" && sha256sum --strict -c ../CLIENTS.sha256)
mkdir "$out"
out=$(realpath -e -- "$out")
trap 'rc=$?; if ((rc)); then rm -r -- "$out"; fi' EXIT

# Linux owns UART1 except in the peripherals image.
fdtoverlay -i "$stock/bcm2712-rpi-cm5l-cm5io.dtb" -o "$out/board.dtb" "$stock/overlays/bcm2712d0.dtbo"
fdtoverlay -i "$out/board.dtb" -o "$out/uart1-board.dtb" "$stock/overlays/uart1-pi5.dtbo"
for label in dual-core startup-probes legacy peripherals; do
    uart1=1 board=$out/uart1-board.dtb
    if [[ $label == peripherals ]]; then
        uart1=0 board=$out/board.dtb
    fi
    RP1_ELF="$images/$label.elf" RP1BOOT_IMG="$images/rp1boot.img" RP1_BOARD_CHECK_DTB="$board" \
        OUT="$out/$label" LINUX_UART1=$uart1 bash "$repo/lab/realos/build-bootset.sh"
    # The bundle must hold the pinned image, not another build of the same name.
    cmp "$images/$label.elf" "$out/$label/boot/rp1.elf"
    cmp "$images/rp1boot.img" "$out/$label/boot/rp1boot.img"
    awk 'NR == 1 { print substr($2, 1, 16) }' "$out/$label/boot/manifest.txt" > "$out/$label/BUNDLE-ID"
    grep -Eqx '[0-9a-f]{16}' "$out/$label/BUNDLE-ID"
    (cd "$out/$label/boot" && find . -type f -printf '%P\0' | LC_ALL=C sort -z | xargs -0 sha256sum --) \
        > "$out/$label/boot.sha256"
done
if cat "$out"/*/BUNDLE-ID | sort | uniq -d | grep .; then
    echo 'two labels have the same bundle ID' >&2
    exit 1
fi
cp -a "$images/clients" "$images"/{SOURCE,IMAGES.sha256,CLIENTS.sha256} "$out/"
(cd "$out" && find . -type f ! -name INPUTS.sha256 -printf '%P\0' | LC_ALL=C sort -z |
    xargs -0 sha256sum --) > "$out/INPUTS.sha256"
