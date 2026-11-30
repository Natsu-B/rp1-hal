#!/bin/bash
# build.sh and package.sh of lab/v7 with stub tools: every image is copied before the next
# build replaces it, checked, distinct, and packaged byte for byte.
set -eu
lab=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
repo=$scratch/repo stubs=$scratch/stubs
mkdir -p "$repo/lab/realos" "$stubs" "$scratch/stock/overlays"
touch "$scratch/stock/bcm2712-rpi-cm5l-cm5io.dtb" "$scratch/stock/overlays/"{bcm2712d0,uart1-pi5}.dtbo

cat >"$stubs/cargo" <<'STUB'
#!/bin/bash
set -eu
target=$SCRATCH/target
printf '%s\n' "$*" >> "$SCRATCH/cargo.log"
case "$1 ${2:-}" in
    metadata*) printf '{"target_directory":"%s"}\n' "$target" ;;
    'rp1 build')
        shift 2
        while [[ $1 != -p ]]; do shift; done
        mkdir -p "$target/thumbv7m-none-eabi/release"
        # The content names the package and features, as two ELFs of one package would differ.
        echo "$*" | sed "${SAME_IMAGE:+s/ --features.*//}" > "$target/thumbv7m-none-eabi/release/$2"
        ;;
    'rp1 check') [[ -z ${FAIL_CHECK:-} || $3 != *"$FAIL_CHECK"* ]] ;;
    build*)
        mkdir -p "$target"/{aarch64-unknown-none-softfloat,aarch64-unknown-linux-musl}/release
        echo loader > "$target/aarch64-unknown-none-softfloat/release/rp1boot"
        for client in linux-ping linux-status; do
            echo "$client" > "$target/aarch64-unknown-linux-musl/release/$client"
        done
        ;;
esac
STUB
printf '#!/bin/sh\ncp "$3" "$4"\n' >"$stubs/llvm-objcopy"
printf '#!/bin/sh\ntouch "$4"\n' >"$stubs/fdtoverlay"
chmod +x "$stubs"/*
cat >"$repo/lab/realos/build-bootset.sh" <<'STUB'
set -eu
mkdir -p "$OUT/boot"
cp "${WRONG_ELF:-$RP1_ELF}" "$OUT/boot/rp1.elf"
cp "$RP1BOOT_IMG" "$OUT/boot/"
printf 'bundle-id %s\n' "$(sha256sum < "$RP1_ELF" | cut -c1-64)" > "$OUT/boot/manifest.txt"
STUB
cd "$repo"
git init -q
git add -A
git -c user.name=t -c user.email=t@t commit -qm t
export SCRATCH=$scratch PATH="$stubs:$PATH" STOCK_BOOT=$scratch/stock ROOTFS=r INITRAMFS=i NFS_ROOT=n

reject() {
    if "$@" >"$scratch/reject.log" 2>&1; then
        echo "accepted: $*" >&2
        exit 1
    fi
}
build=$lab/v7/build.sh package=$lab/v7/package.sh
bash "$build" "$scratch/out" i2c-target >/dev/null
grep -qx -- '-p ping-firmware --target thumbv7m-none-eabi --release' "$scratch/out/startup-probes.elf"
grep -qx -- '-p ping-firmware .* --features legacy' "$scratch/out/legacy.elf"
grep -qx -- '-p dual-core --target thumbv7m-none-eabi --release' "$scratch/out/dual-core.elf"
test -f "$scratch/out/i2c-target.elf"
head=$(git rev-parse HEAD)
for label in dual-core startup-probes legacy peripherals i2c-target; do
    grep -q -- "check $scratch/out/$label.elf --require-source $head" "$scratch/cargo.log"
done
grep -q -- 'legacy.elf .* --require-schema 2 --require-link-irq$' "$scratch/cargo.log"
for label in dual-core startup-probes; do
    grep -q -- "$label.elf .* --require-schema 3 --require-link-wake" "$scratch/cargo.log"
done
bash "$package" "$scratch/out" "$scratch/sets" >/dev/null
test "$(cat "$scratch/sets/"*/BUNDLE-ID | sort -u | wc -l)" = 4
(cd "$scratch/sets" && sha256sum --strict --quiet -c INPUTS.sha256)

# Failures leave no output behind.
reject env FAIL_CHECK=legacy bash "$build" "$scratch/bad"
test ! -e "$scratch/bad"
reject env SAME_IMAGE=1 bash "$build" "$scratch/bad"
grep -q 'two labels hold the same image' "$scratch/reject.log"
reject env WRONG_ELF="$scratch/out/startup-probes.elf" bash "$package" "$scratch/out" "$scratch/bad"
test ! -e "$scratch/bad"
cp "$scratch/out/startup-probes.elf" "$scratch/out/dual-core.elf"
reject bash "$package" "$scratch/out" "$scratch/bad"
touch dirty
reject bash "$build" "$scratch/bad"
grep -q 'commit the checkout first' "$scratch/reject.log"
