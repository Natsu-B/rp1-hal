#!/usr/bin/env bash
# Freeze one set of images and procedures. The checkout and bench inputs are explicit.
set -Eeuo pipefail
root=${CM5_HACK_ROOT:?set CM5_HACK_ROOT}
mode=${MODE:?set MODE to acceptance or diagnostic}
[[ "$mode" == acceptance || "$mode" == diagnostic ]]
target=${CARGO_TARGET_DIR:?set CARGO_TARGET_DIR to the completed builds}
images=$(realpath "${IMAGES:?set IMAGES to the output of lab/v7/build.sh OUT i2c-target i2c-parity}")
reference=$(realpath "${REALOS_INPUTS:?set REALOS_INPUTS to a verified REALOS candidate}")
templates=$(realpath "${BOOT_TEMPLATES:?set BOOT_TEMPLATES to the prior boot templates}")
broker=$(realpath "${CAPTURE_TOOLS:?set CAPTURE_TOOLS to the known-good UART broker}")
wiring=$(realpath "${BENCH_WIRING:?set BENCH_WIRING to the fixture wiring record}")
repo=$(git rev-parse --show-toplevel)
procedure=$repo/lab/i2c-target
suffix=i2c-target-final-hw
if [[ "$mode" == diagnostic ]]; then
    suffix=i2c-target-final-diagnostic-hw
fi
campaign=$root/logs/$(date +%Y%m%d-%H%M%S)-$suffix
board=bcm2712-rpi-cm5l-cm5io.dtb
check=$target/debug/cargo-rp1

disk() { df -PB1 "$root" | awk 'NR == 2 {print; exit ($4 < 1610612736)}'; }
disk
test "$(cat "$images/SOURCE")" = "$(git rev-parse HEAD)"
(cd "$images" && sha256sum --strict -c IMAGES.sha256)
(cd "$images/clients" && sha256sum --strict -c ../CLIENTS.sha256)
mkdir "$campaign"
trap 'printf "%s\n" "$campaign"' EXIT
cp "$procedure"/{run.sh,verify.py,HW-BOUNDS.md} "$campaign/"
cp "$repo/lab/v7/verify.py" "$campaign/verify-v7.py"
cp "$reference/scripts/console_log.py" "$repo/lab/verify-i2c-parity.py" \
    "$repo/examples/peripherals/uart1-peer.py" "$campaign/"
cp "$reference/restore-realos"/reference-{full,tuple}.sha256 "$campaign/"
cp "$wiring" "$campaign/bench-wiring.md"
printf '%s\n' "$mode" > "$campaign/MODE"
mkdir "$campaign/capture" "$campaign/nfs" "$campaign/packages"
cp "$broker"/{phase.sh,capture.py,rpc.py,sh.py,stamp.py} "$campaign/capture/"
install "$procedure/clock-load.sh" "$campaign/nfs/"
install "$images/clients"/{linux-ping,linux-status,lab-word} "$campaign/nfs/"
(cd "$campaign/nfs" && sha256sum clock-load.sh linux-ping linux-status lab-word) > "$campaign/NFS.sha256"
(cd "$campaign/nfs" && sha256sum linux-ping linux-status) > "$campaign/CLIENTS.sha256"
git -C "$repo" rev-parse HEAD > "$campaign/source.txt"
git -C "$repo" diff --binary HEAD > "$campaign/source.diff"
rustc -Vv > "$campaign/rustc.txt"

prepare_package() {
    local pkg=$1 template dest cmdline previous image directive
    local -a config
    disk
    case "$pkg" in
        i2c-target|i2c-parity|peripherals) template=$templates/peripherals/boot;;
        dual-core|startup-probes) template=$templates/dual-core/boot;;
    esac
    dest=$campaign/packages/$pkg
    mkdir "$dest"
    cmdline=$(sed -E 's/ rp1\.bundle=[[:xdigit:]]+//' "$template/cmdline.txt")
    config=(--config-extra 'device_tree_address=0x20000000')
    if [[ "$pkg" != i2c-target ]]; then
        while IFS= read -r directive; do
            config+=(--config-extra "$directive")
        done < <(sed -n '/^\(dtoverlay\|dtparam\)=/p' "$template/config.txt")
    fi
    "$check" rp1 check "$images/$pkg.elf" --dtb "${BOARD_DTB:-$template/$board}" > "$dest/check.txt"
    "$check" rp1 bundle "$images/$pkg.elf" --kernel "$reference/inputs/realos-vmlinuz" \
        --initramfs "$reference/inputs/realos-initrd.img" --loader "$campaign/rp1boot.img" \
        --cmdline "$cmdline" "${config[@]}" --out "$dest/boot" > "$dest/bundle.txt"
    cmp "$dest/boot/rp1.elf" "$images/$pkg.elf"
    cmp "$dest/boot/rp1boot.img" "$campaign/rp1boot.img"
    rm -- "$dest/boot/rp1boot.img"
    ln "$campaign/rp1boot.img" "$dest/boot/rp1boot.img"
    for image in rp1-bundle.img rp1.elf; do
        previous=$template/$image
        if cmp -s "$previous" "$dest/boot/$image"; then
            ln -fL "$previous" "$dest/boot/$image"
        fi
    done
    # The stock firmware files remain in the backed-up TFTP tree.
    (cd "$dest/boot" && tail -n +2 manifest.txt | sha256sum --strict -c) > "$dest/verified.txt"
    (cd "$dest/boot" && sha256sum *) > "$dest/SHA256SUMS"
    awk 'NR == 1 { print substr($2, 1, 16) }' "$dest/boot/manifest.txt" > "$dest/BUNDLE-ID"
}

packages=(i2c-target i2c-parity peripherals dual-core startup-probes)
if [[ -n ${REUSE_PACKAGES:-} ]]; then
    [[ "$mode" == acceptance && $(cat "$REUSE_PACKAGES/MODE") == diagnostic ]]
    cmp "$REUSE_PACKAGES/source.txt" "$campaign/source.txt"
    cmp "$REUSE_PACKAGES/source.diff" "$campaign/source.diff"
    cmp "$REUSE_PACKAGES/HW-BOUNDS.md" "$campaign/HW-BOUNDS.md"
    (cd "$REUSE_PACKAGES" && sha256sum --strict -c HW-BOUNDS.sha256 INPUTS.sha256) > "$campaign/reuse-verified.txt"
    # Nothing was added to the frozen packages, and they hold today's images.
    diff <(sed -n 's|^[0-9a-f]\{64\}  \./packages/||p' "$REUSE_PACKAGES/INPUTS.sha256" | LC_ALL=C sort) \
        <(cd "$REUSE_PACKAGES/packages" && find . ! -type d -printf '%P\n' | LC_ALL=C sort)
    for pkg in "${packages[@]}"; do
        cmp "$REUSE_PACKAGES/packages/$pkg/boot/rp1.elf" "$images/$pkg.elf"
        cmp "$REUSE_PACKAGES/packages/$pkg/boot/rp1boot.img" "$images/rp1boot.img"
    done
    cp -al "$REUSE_PACKAGES/packages/." "$campaign/packages/"
else
    cp "$images/rp1boot.img" "$campaign/"
    for pkg in "${packages[@]}"; do
        prepare_package "$pkg"
    done
fi

cd "$campaign"
sha256sum HW-BOUNDS.md > HW-BOUNDS.sha256
find . -type f ! -name HW-BOUNDS.sha256 ! -name INPUTS.sha256 -print0 |
    LC_ALL=C sort -z | xargs -0 sha256sum > INPUTS.sha256
cp HW-BOUNDS.md notes.txt
printf '\nFirmware source commit %s.\n' "$(cat source.txt)" >> notes.txt
printf '\nFrozen at %s. All package images and tools are in INPUTS.sha256.\n' "$(date -Iseconds)" >> notes.txt
