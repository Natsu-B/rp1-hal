#!/bin/bash
# prepare.sh reuses diagnostic packages only if they are the frozen ones and hold today's images.
set -eu
lab=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
scratch=$(mktemp -d)
trap 'chmod -R u+w "$scratch"; rm -rf "$scratch"' EXIT
cd "$scratch"
mkdir -p repo/lab/v7 repo/examples/peripherals root/logs target/debug bin images/clients \
    reference/{scripts,restore-realos,inputs} templates/{peripherals,dual-core}/boot broker
cp -r "$lab/i2c-target" repo/lab/
cp "$lab/v7/verify.py" repo/lab/v7/
touch repo/lab/verify-i2c-parity.py repo/examples/peripherals/uart1-peer.py reference/scripts/console_log.py \
    reference/restore-realos/reference-{full,tuple}.sha256 broker/{phase.sh,capture.py,rpc.py,sh.py,stamp.py} wiring
for template in templates/*/boot; do
    echo 'root=x rp1.bundle=0123456789abcdef' > "$template/cmdline.txt"
    echo 'dtoverlay=x' > "$template/config.txt"
done
cat > target/debug/cargo-rp1 <<'STUB'
#!/bin/bash
set -eu
[[ $2 == bundle ]] || exit 0
elf=$3
while [[ $1 != --loader ]]; do shift; done
loader=$2
while [[ $1 != --out ]]; do shift; done
mkdir "$2"
cp "$elf" "$2/rp1.elf"
cp "$loader" "$2/rp1boot.img"
echo "bundle of $(cat "$elf")" > "$2/rp1-bundle.img"
(cd "$2" && { echo "bundle-id $(sha256sum < rp1.elf | cut -c1-64)"; sha256sum rp1.elf rp1-bundle.img; } > manifest.txt)
STUB
printf '#!/bin/sh\necho rustc\n' > bin/rustc
chmod +x target/debug/cargo-rp1 bin/rustc
for pkg in i2c-target i2c-parity peripherals dual-core startup-probes; do
    echo "elf $pkg" > "images/$pkg.elf"
done
echo loader > images/rp1boot.img
echo client | tee images/clients/linux-ping images/clients/lab-word > images/clients/linux-status
(cd repo && git init -q && git add -A && git -c user.name=t -c user.email=t@t commit -qm t &&
    git rev-parse HEAD > ../images/SOURCE)
pin() {
    (cd images && sha256sum -- *.elf rp1boot.img > IMAGES.sha256 && cd clients && sha256sum -- * > ../CLIENTS.sha256)
}
pin
export PATH="$scratch/bin:$PATH" CM5_HACK_ROOT=$scratch/root CARGO_TARGET_DIR=$scratch/target \
    IMAGES=$scratch/images REALOS_INPUTS=$scratch/reference BOOT_TEMPLATES=$scratch/templates \
    CAPTURE_TOOLS=$scratch/broker BENCH_WIRING=$scratch/wiring
run() { (cd repo && "$@" bash lab/i2c-target/prepare.sh); }
reject() {
    if run env MODE=acceptance REUSE_PACKAGES="$diag" "$@" > reject.log 2>&1; then
        echo "accepted: $1" >&2
        exit 1
    fi
    # Directory names carry whole seconds.
    sleep 1.1
}
diag=$(run env MODE=diagnostic | tail -1)
test -s "$diag/INPUTS.sha256"
sleep 1.1
reused=$(run env MODE=acceptance REUSE_PACKAGES="$diag" | tail -1)
cmp "$diag/packages/startup-probes/SHA256SUMS" "$reused/packages/startup-probes/SHA256SUMS"
sleep 1.1

# A hard-linked package file belongs to both campaigns, so each case restores its own change.
bad=$diag/packages/dual-core/boot/rp1-bundle.img
cp "$bad" saved
echo changed > "$bad.new" && mv "$bad.new" "$bad"
reject
grep -q 'rp1-bundle.img: FAILED' "$(ls -td root/logs/* | head -1)/reuse-verified.txt"
cp saved "$bad"
touch "$diag/packages/dual-core/boot/extra"
reject
rm "$diag/packages/dual-core/boot/extra"
echo rebuilt > images/dual-core.elf
pin
reject
grep -q 'rp1.elf' reject.log
echo 'elf dual-core' > images/dual-core.elf
echo other > images/rp1boot.img
pin
reject
grep -q 'rp1boot.img' reject.log
echo loader > images/rp1boot.img
pin
chmod u+w "$diag/HW-BOUNDS.md"
echo looser >> "$diag/HW-BOUNDS.md"
reject
