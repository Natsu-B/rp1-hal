# Wire-4 refusal witness (STATIC)

The NOTE stays at wire 4 layout 1 (260) in all three images. The two feature builds
change only the live ABI advertised to the clients. proc0 samples the fixed words,
LAB and both doorbell force registers without serving requests.

## Build

From the repository root, use an empty output directory and a separate build of the
wire-3 client at `2178cacc`, the same pin as `tools/wire-compat`.

```bash
set -eu
out=$(mktemp -d)
target=${CARGO_TARGET_DIR:-"$PWD/target"}
arch=aarch64-unknown-linux-musl
mkdir "$out/clients" "$out/wire3"
cargo build --locked --release --target "$arch" -p shm-linux -p ping-client --bins
cp "$target/$arch/release/"{shm-linux,lab-word,witness-r24} "$out/clients/"
git archive 2178cacc0f3dc413c8390a5d8f1948c03c5a605e | tar -x -C "$out/wire3"
(cd "$out/wire3" && CARGO_TARGET_DIR="$out/pin" cargo build --locked --release --target "$arch" -p shm-linux)
cp "$out/pin/$arch/release/shm-linux" "$out/clients/shm-linux-v3"
for mode in normal live-abi-2 live-abi-3; do
    features=()
    if [ "$mode" != normal ]; then features=(--features "$mode"); fi
    cargo rp1 build --locked -p wire-witness --release --target thumbv7m-none-eabi "${features[@]}"
    cp "$target/thumbv7m-none-eabi/release/wire-witness" "$out/$mode.elf"
    cargo rp1 check "$out/$mode.elf" --require-note-version 0x104 --hot-exits 0
done
```

Make a [RealOS boot set](../realos/README.md) for each ELF with the matching
`rp1boot`. Stage the four clients together and check their hashes on the guest.

## One capture per cold boot

Run the control on `normal` first, then `normal`, `live-abi-2`, `live-abi-3` in order
twice. Capture both UARTs continuously from before reset. Keep the raw byte streams
as `LOG/continuous/uart0.raw` and `uart10.raw` and record each received chunk in
`LOG/continuous/timestamps.jsonl` with integer fields `port` (0 for UART0, 1 for
UART10), `offset` (first byte in that stream) and `monotonic_ns` (host receive time).

After a power cut, NULs or a partial line from the previous boot can precede
`WITNESS_START`. Look for the marker anywhere on the line. The merger timestamps
it at the marker's first byte and discards the prefix. Keep both raw streams intact.

On UART10 as root, run the following as a Bash script in the client directory with
the row name as its argument. Wait for `WITNESS_START`, `ARMED` and a quiet
`WITNESS` report on UART0 before starting. Check that UIO lists `rp1:link`.

```bash
set -eu
modprobe uio_pdrv_genirq of_id=generic-uio
grep -H . /sys/class/uio/uio*/name
printk=$(cut -f1 /proc/sys/kernel/printk)
trap 'dmesg -n "$printk"' EXIT
dmesg -n 1
step() {
    local name=$1 rc=0
    shift
    echo "W_BEGIN $name"
    "$@" 2>&1 || rc=$?
    echo "W_END $name rc=$rc"
    sleep 1
}
sleep 1
case "$1" in
    control) step check ./lab-word check
             step write ./lab-word write command 0xa55a5aa5
             step read ./lab-word read command ;;
    normal) step r11 ./shm-linux-v3 ready ;;
    live-abi-2) step r9 ./shm-linux ready
                step r24 ./witness-r24
                step labword ./lab-word write command 1 ;;
    live-abi-3) step r10 ./shm-linux ready ;;
    *) exit 2 ;;
esac
```

Keep capturing for two more seconds. On the host, set `LOG` to this boot's directory
and `mode` to the row name. Require both commands to succeed where applicable.

```sh
python3 lab/wire-witness/merge.py "$LOG" "$LOG/excerpt.txt" || exit 1
if [ "$mode" != control ]; then
    python3 lab/verify-wire-witness.py "$mode" "$LOG/excerpt.txt"
fi
```

- Control requires three zero `W_RC` values, `0x3ec0 0x104` and a positive epoch,
  readback `0xA55A5AA5`, an initial quiet report and a final report of
  `WITNESS changed=1 first=0x3ec8 old=0x0 new=0xa55a5aa5 force0=0 force1=0 doorbells=0 requests=0`.
- For refusals require `VERIFY_WIRE_WITNESS_PASS` and nonzero `W_RC` for each
  `shm-linux` variant and `labword`. Require `W_RC r24 0` because the adapter checks
  three independent ABI refusals (fixture, force and IRQ). Reject report gaps over 1 s.
- R23 is corroborated if the loader saw nonzero LAB before clearing it. The control
  word can disappear across power loss, so `not-shown` leaves R23 to the loader host test.
