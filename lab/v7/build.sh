#!/usr/bin/env bash
# Build the V7 images from a clean checkout into a new directory and pin each ELF.
# usage: build.sh OUT [extra firmware package]...
# dual-core is the example. startup-probes is ping-startup-probes.
set -Eeuo pipefail
out=$(realpath -m -- "${1:?usage: build.sh OUT [extra firmware package]...}")
shift
cd "$(git rev-parse --show-toplevel)"
test -z "$(git status --porcelain)" || { echo 'commit the checkout first' >&2; exit 1; }
head=$(git rev-parse HEAD)
target=$(cargo metadata --locked --no-deps --format-version 1 | jq -er .target_directory)
mkdir "$out"
trap 'rc=$?; if ((rc)); then rm -r -- "$out"; fi' EXIT

# image LABEL PACKAGE "CHECK..." [build arguments]: copy the ELF before a later build replaces it.
image() {
    local label=$1 package=$2 checks=$3
    shift 3
    cargo rp1 build --locked -p "$package" --target thumbv7m-none-eabi --release "$@"
    cp "$target/thumbv7m-none-eabi/release/$package" "$out/$label.elf"
    # shellcheck disable=SC2086 # the checks are words
    cargo rp1 check "$out/$label.elf" --require-source "$head" $checks
}
image dual-core dual-core '--require-note-version 0x204 --require-link-wake --budget budgets.toml dual-core'
image startup-probes ping-startup-probes '--require-note-version 0x204 --require-link-wake'
image peripherals peripherals '--require-note-version 0x204 --budget budgets.toml peripherals'
for package; do
    image "$package" "$package" ''
done

cargo build --locked --release -p rp1boot --target aarch64-unknown-none-softfloat
llvm-objcopy -O binary "$target/aarch64-unknown-none-softfloat/release/rp1boot" "$out/rp1boot.img"
cargo build --locked --release --target aarch64-unknown-linux-musl -p linux-ping -p linux-status -p ping-client
mkdir "$out/clients"
install -m755 "$target/aarch64-unknown-linux-musl/release/"{linux-ping,linux-status,lab-word} "$out/clients/"

cd "$out"
sha256sum -- *.elf rp1boot.img > IMAGES.sha256
(cd clients && sha256sum -- *) > CLIENTS.sha256
if cut -c1-64 IMAGES.sha256 | sort | uniq -d | grep .; then
    echo 'two labels hold the same image' >&2
    exit 1
fi
echo "$head" > SOURCE
