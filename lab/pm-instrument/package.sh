#!/usr/bin/env bash
# Host-only. Bundle one clean HEAD under the task's build lock and target directory.
set -Eeuo pipefail
repo=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
cd "$repo"
: "${PM_TASK:?}" "${CARGO_TARGET_DIR:?}" "${STOCK_BOOT:?}"
: "${ROOTFS:?}" "${INITRAMFS:?}" "${NFS_ROOT:?}"
export CARGO_BUILD_JOBS=2
test -z "$(git status --porcelain)"
head=$(git rev-parse HEAD)
sets=$PM_TASK/packages-$head
disk() { df -PB1 / | awk 'NR == 2 { print; exit ($4 < 1610612736) }'; }
disk
if [[ -d $sets ]]; then
    (cd "$sets" && sha256sum --strict --quiet -c MANIFEST.sha256)
    test "$(cat "$sets/SOURCE")" = "$head"
    cmp "$sets/pm-instrument.elf" "$sets/set/boot/rp1.elf"
    python3 lab/pm-instrument/check-sampler.py "$sets/pm-instrument.elf"
    printf 'package verified %s\n' "$sets"
    exit 0
fi
stage=$(mktemp -d "$PM_TASK/package-XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
build() {
    disk
    flock /tmp/rp1-build.lock "$@"
}

build cargo rp1 build --locked -p pm-instrument --target thumbv7m-none-eabi --release
cp "$CARGO_TARGET_DIR/thumbv7m-none-eabi/release/pm-instrument" "$stage/pm-instrument.elf"
python3 lab/pm-instrument/check-sampler.py "$stage/pm-instrument.elf" > "$stage/sampler-check.txt"
build cargo rp1 check "$stage/pm-instrument.elf" --require-source "$head" --require-schema 3 --require-link-irq --require-link-wake > "$stage/elf-check.txt"
build cargo build --locked -p rp1boot --target aarch64-unknown-none-softfloat --release
llvm-objcopy -O binary "$CARGO_TARGET_DIR/aarch64-unknown-none-softfloat/release/rp1boot" "$stage/rp1boot.img"
build cargo build --locked -p ping-client --bin pm-rtt --target aarch64-unknown-linux-musl --release
install -m755 "$CARGO_TARGET_DIR/aarch64-unknown-linux-musl/release/pm-rtt" "$stage/"
fdtoverlay -i "$STOCK_BOOT/bcm2712-rpi-cm5l-cm5io.dtb" -o "$stage/board.dtb" "$STOCK_BOOT/overlays/bcm2712d0.dtbo"
fdtoverlay -i "$stage/board.dtb" -o "$stage/uart1-board.dtb" "$STOCK_BOOT/overlays/uart1-pi5.dtbo"
RP1_ELF="$stage/pm-instrument.elf" RP1BOOT_IMG="$stage/rp1boot.img" \
    RP1_BOARD_CHECK_DTB="$stage/uart1-board.dtb" OUT="$stage/set" LINUX_UART1=1 \
    build bash lab/realos/build-bootset.sh
cmp "$stage/pm-instrument.elf" "$stage/set/boot/rp1.elf"
cmp "$stage/rp1boot.img" "$stage/set/boot/rp1boot.img"
awk 'NR == 1 { print substr($2, 1, 16) }' "$stage/set/boot/manifest.txt" > "$stage/BUNDLE-ID"
grep -Eqx '[0-9a-f]{16}' "$stage/BUNDLE-ID"
printf '%s\n' "$head" > "$stage/SOURCE"
(cd "$stage" && find . -type f ! -name MANIFEST.sha256 -print0 |
    LC_ALL=C sort -z | xargs -0 sha256sum > MANIFEST.sha256)
test ! -e "$sets"
mv -T "$stage" "$sets"
printf 'packaged %s\n' "$sets"
