#!/usr/bin/env bash
# The campaign directory contains frozen copies of this script and its inputs.
set -Eeuo pipefail
export PYTHONDONTWRITEBYTECODE=1
root=${CM5_HACK_ROOT:?set CM5_HACK_ROOT}
campaign=$(cd "$(dirname "$0")" && pwd)
cd "$campaign"
sha256sum --strict -c HW-BOUNDS.sha256 INPUTS.sha256 > freeze-verified.txt
export CM5_HACK_ROOT="$root"
exec > >(tee "$campaign/transcript.log") 2>&1
exec 8>"$campaign/commands.log"
export BASH_XTRACEFD=8 PS4='+ ${EPOCHREALTIME} ${LINENO}: '
set -x

disk() { df -PB1 "$root" | awk 'NR == 2 {print; exit ($4 < 1610612736)}'; }
tree() { (cd "$1" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum); }
normalize() { python3 "$campaign/console_log.py" "$@"; }
once() { test "$(rg -cx -- "$1" "$2")" = 1; }
rpc() { timeout 30s python3 "$campaign/capture/rpc.py" "$log" "$@"; }
idle_serial() {
    local rc=0
    sudo -n fuser "$RP1_UART" "$LINUX_UART" "$ESP32_PORT" "$UART_PEER" > "$1" 2>&1 || rc=$?
    test "$rc" = 1 && test ! -s "$1"
}
power() { ping -I enp2s0 -c 2 -W 2 192.168.50.25; }
console() {
    python3 "$campaign/capture/sh.py" "$log" "$1" "$2" > "$log/$3.raw"
    normalize "$log/$3.raw" > "$log/$3.txt"
    once 'END_[0-9a-f]{8} rc=0' "$log/$3.txt"
}
start() {
    u0=$log/continuous/uart0.raw
    u10=$log/continuous/uart10.raw
    mkdir "$log"
    idle_serial "$log/fuser-before.txt"
    power > "$log/power-before.txt"
    "$campaign/capture/phase.sh" start "$log" 9>&- | tee "$log/capture-start.txt"
}
stop() {
    if [[ -n ${log:-} && -S "$log/capture.sock" ]]; then
        "$campaign/capture/phase.sh" stop "$log" 9>&- > "$log/capture-stop.txt" || return
    fi
    if [[ -n ${u0:-} && -f "$u0" ]]; then
        normalize "$u0" > "$log/uart0.clean" || return
        normalize "$u10" > "$log/uart10.clean" || return
    fi
}
boot() {
    rpc cm5 force-boot > "$log/force-boot.json"
    jq -e '.rc == 0 and .output == "OK\n"' "$log/force-boot.json" >/dev/null
}
identity() {
    local id=$1
    normalize "$u10" 'jumping to Linux at EL2' 180
    normalize "$u10" '^root@[^#\n]+#[ \t]*$' 180
    console 20 'cat /proc/cmdline && printf "BOOT_ID=" && cat /proc/sys/kernel/random/boot_id && findmnt -n -o SOURCE,FSTYPE -T / && uname -r' boot-id
    rg -q "rp1\.bundle=$id([[:space:]]|$)" "$log/boot-id.txt"
    rg -q '[[:space:]]nfs$' "$log/boot-id.txt"
    once '6\.12\.75\+rpt-rpi-2712' "$log/boot-id.txt"
    once 'BOOT_ID=[0-9a-f-]{36}' "$log/boot-id.txt"
    normalize "$u10" > "$log/uart10.clean"
    test "$(rg -c 'power-on-reset 1' "$log/uart10.clean")" = 1
    rg -q "bundle ok: rp1\.bundle=$id " "$log/uart10.clean"
    rg -q 'note v2 ok' "$log/uart10.clean"
    rg -q 'final-DTB checks passed' "$log/uart10.clean"
    rg -q 'kernel .*sha256 8d9872ada92cae23.*jumping to Linux at EL2' "$log/uart10.clean"
    sed -n 's/^BOOT_ID=//p' "$log/boot-id.txt" >> "$campaign/boot-ids.txt"
}
multi_user() {
    console 40 'timeout 30s systemctl is-system-running --wait && systemctl is-active multi-user.target' systemd
}
deploy() {
    disk >> "$campaign/disk.txt"
    touch "$campaign/tftp-touched"
    rsync -a --checksum --itemize-changes "$campaign/packages/$1/boot/" "$TFTP_DIR/"         > "$campaign/deploy-$1.txt"
    (cd "$TFTP_DIR" && sha256sum --strict -c "$campaign/packages/$1/SHA256SUMS")         >> "$campaign/deploy-$1.txt"
}
id_of() { cat "$campaign/packages/$1/BUNDLE-ID"; }
stats() {
    rpc cm5 debug-status > "$log/$1.json"
    jq -er '.output' "$log/$1.json" > "$log/$1.txt"
    once 'OK' "$log/$1.txt"
}
kernel_clean() {
    console 25 'dmesg' dmesg
    ! rg -in 'Kernel panic|Oops:|SError|scmi.*(failed|timed out)' "$log/dmesg.txt"
}
target_marker() {
    if normalize "$u0" "$1" "$2"; then
        return
    fi
    console 10 "'$guest/linux-status'" target-failure-status || true
    return 1
}
run_hold() {
    local controller=$1 command=$2 release=$3 nonce=$((1200 + $1)) count
    local prefix=$log/hold-$controller
    target_marker "^TARGET_HOLD_AWAIT ctrl=$controller$" 250 || return
    rpc cm5 "obs_arm $nonce 34,4 64" > "$prefix-arm.json" || return
    console 4 "busybox devmem 0x1f0040c028 32 $command" "trigger-hold-$controller" || return
    target_marker "^TARGET_HOLD_DONE ctrl=$controller$" 3 || return
    rpc cm5 "obs_stop $nonce" > "$prefix-stop.json" || return
    count=$(jq -r '.output' "$prefix-stop.json" | sed -n 's/^obs .* count=\([0-9]*\) .*/\1/p')
    [[ $count =~ ^[1-9][0-9]*$ ]] && ((count <= 64)) || return 1
    rpc cm5 "obs_read $nonce 0 $count" > "$prefix-edges.json" || return
    console 4 "busybox devmem 0x1f0040c028 32 $release" "release-hold-$controller"
}
run_target() {
    log=$campaign/cold-$1
    start
    boot
    identity "$(id_of i2c-target)"
    multi_user
    console 20 'for i in 78000 7c000; do d=$(find -L /proc/device-tree -type d -name "i2c@$i"); test -n "$d" && test "$(tr -d "\000" < "$d/status")" = disabled || exit 1; echo "I2C_DT_DISABLED=$i"; done' live-dt
    once 'I2C_DT_DISABLED=78000' "$log/live-dt.txt"
    once 'I2C_DT_DISABLED=7c000' "$log/live-dt.txt"
    normalize "$u0" '^TARGET_AWAIT phase=0$' 10
    console 10 'busybox devmem 0x1f0040c028 32 0x49320001' trigger-idle
    target_marker '^TARGET_DONE phase=0 requests=[0-9]+$' 250
    normalize "$u0" '^TARGET_AWAIT phase=1$' 10
    console 10 "{ nohup '$guest/clock-load.sh' </dev/null >/run/i2c-target-clock-load.log 2>&1 & }" trigger-load
    rpc cm5 obs_caps > "$log/hold-caps.json"
    run_hold 2 0x49320003 0x49320012
    run_hold 3 0x49320004 0x49320013
    target_marker '^TARGET_DONE phase=1 requests=[0-9]+$' 250
    console 15 'touch /run/i2c-target-load-stop; timeout 10s sh -c '"'"'until grep -q "^CLOCK_LOAD_DONE" /run/i2c-target-clock-load.log; do sleep 0.2; done'"'"' && cat /run/i2c-target-clock-load.log' clock-load
    once 'CLOCK_LOAD_BEGIN' "$log/clock-load.txt"
    once 'CLOCK_LOAD_DONE sweeps=[1-9][0-9]+' "$log/clock-load.txt"
    kernel_clean
    stop
}
run_parity() {
    log=$campaign/i2c1-parity
    start
    stats esp32-before
    boot
    normalize "$u0" '^I2C_FMP_BEGIN$' 120
    stats esp32-before-fmp
    identity "$(id_of i2c-parity)"
    normalize "$u0" '^I2C_FIXTURE_END .*' 120
    stats esp32-after
    kernel_clean
    stop
    python3 "$campaign/verify-i2c-parity.py" "$log/uart0.clean" "$log/esp32-before.txt" \
        "$log/esp32-before-fmp.txt" "$log/esp32-after.txt" | tee "$log/verify.txt"
}
run_peripherals() {
    log=$campaign/v7-peripherals
    start
    stats esp32-before
    timeout 90s python3 "$campaign/uart1-peer.py" --port "$UART_PEER"         --uart0 "$u0" --out "$log/uart1-peer.raw" > "$log/uart1-peer.log" 2>&1 9>&- &
    local peer_pid=$!
    normalize "$log/uart1-peer.log" '^UART_PEER_ARMED$' 10
    boot
    wait "$peer_pid"
    identity "$(id_of peripherals)"
    console 20 'test ! -e /dev/ttyAMA1 && ! systemctl is-active --quiet serial-getty@ttyAMA1.service' uart1-linux
    stats esp32-after
    kernel_clean
    stop
    python3 "$campaign/verify-v7.py" peripherals "$log" | tee "$log/verify.txt"
}
run_dual_core() {
    log=$campaign/v7-dual-core
    start
    boot
    identity "$(id_of dual-core)"
    console 20 'if ! grep -qx rp1:link /sys/class/uio/uio*/name 2>/dev/null; then modprobe uio_pdrv_genirq of_id=generic-uio; fi && cat /sys/class/uio/uio*/name' uio
    console 20 "cd '$guest' && sha256sum linux-ping linux-status" client-hashes
    rg '^[0-9a-f]{64}  ' "$log/client-hashes.txt" > "$log/client-hashes.sha256"
    cmp "$campaign/CLIENTS.sha256" "$log/client-hashes.sha256"
    console 35 "timeout 30s '$guest/linux-ping' 1000" rpc
    console 20 "timeout 15s '$guest/linux-ping' --channel" channel
    console 15 "timeout 10s '$guest/linux-status' --health 2200" status
    kernel_clean
    stop
    python3 "$campaign/verify-v7.py" dual-core "$log" | tee "$log/verify.txt"
}
restore() {
    (cd "$backup" && sha256sum --strict -c "$campaign/backup.sha256") > "$campaign/restore-backup-check.txt"
    rsync -a --checksum --delete --itemize-changes "$backup/" "$TFTP_DIR/" > "$campaign/restore.txt"
    tree "$TFTP_DIR" > "$campaign/tftp-restored.sha256"
    cmp "$campaign/tftp-before.sha256" "$campaign/tftp-restored.sha256"
    log=$campaign/restore-realos
    start
    boot
    identity 9db702c598ec0518
    multi_user
    console 15 'test "$(findmnt -n -o FSTYPE -T /run)" = tmpfs' run-tmpfs
    console 105 'OUTDIR=/run/i2c-target-realos timeout 100s /usr/local/sbin/rp1-realos-check' realos-check
    once 'DOORBELL_MODE=polling DOORBELL_RC=0' "$log/realos-check.txt"
    once 'REALOS_CHECK_END' "$log/realos-check.txt"
    once 'REALOS_CHECK_RESULT=PASS' "$log/realos-check.txt"
    kernel_clean
    stop
}
finish() {
    local rc=$?
    trap - EXIT
    set +e
    stop || rc=1
    if [[ -f "$campaign/tftp-touched" ]]; then
        (set -e; restore)
        local restore_rc=$?
        echo "$restore_rc" > "$campaign/restore.rc"
        if ((restore_rc != 0)); then
            rc=1
            log=$campaign/restore-realos
            u0=$log/continuous/uart0.raw
            u10=$log/continuous/uart10.raw
            stop || true
        fi
        tree "$TFTP_DIR" > "$campaign/tftp-final.sha256"
        cmp "$campaign/tftp-before.sha256" "$campaign/tftp-final.sha256" || rc=1
    fi
    if [[ -f "$campaign/nfs-staged" ]]; then
        if (cd "$nfs" && sha256sum --strict -c "$campaign/NFS.sha256") > "$campaign/nfs-cleanup.txt"; then
            sudo -n rm -- "$nfs/clock-load.sh" "$nfs/linux-ping" "$nfs/linux-status"
            sudo -n rmdir -- "$nfs" || rc=1
        else
            rc=1
        fi
    fi
    if power > "$campaign/power-after.txt" && idle_serial "$campaign/fuser-after.txt"; then
        timeout 8s "$root/scripts/cm5ctl.py" status > "$campaign/cm5-after.txt" || rc=1
        once 'OK' "$campaign/cm5-after.txt" || rc=1
        rg -q '^nrpiboot=release pwr_boot=release' "$campaign/cm5-after.txt" || rc=1
    else
        rc=1
    fi
    sort "$campaign/boot-ids.txt" | uniq -c > "$campaign/boot-id-counts.txt"
    if [[ "$MODE" == acceptance ]]; then
        awk 'NR != 0 && $1 != 1 { bad=1 } END { exit (bad || NR != 6) }'             "$campaign/boot-id-counts.txt" || rc=1
    fi
    date -Iseconds > "$campaign/lock-released.txt"
    echo "$rc" > "$campaign/campaign.rc"
    exit "$rc"
}

for required in TFTP_DIR HARDWARE_LOCK RP1_UART LINUX_UART ESP32_PORT UART_PEER MODE; do
    if [[ -z ${!required:-} ]]; then
        printf 'Set %s for the bench.\n' "$required" >&2
        exit 2
    fi
done
[[ "$MODE" == acceptance || "$MODE" == diagnostic ]]
export UART_PEER MODE
exec 9>>"$HARDWARE_LOCK"
date -Iseconds > lock-requested.txt
flock 9
date -Iseconds > lock-acquired.txt
disk > disk.txt
test "$(cat /sys/class/net/enp2s0/carrier)" = 1
systemctl is-active rpi5-netboot-dnsmasq
idle_serial fuser-before.txt
power > power-before.txt
timeout 8s "$root/scripts/cm5ctl.py" status > cm5-before.txt
timeout 8s "$root/scripts/cm5ctl.py" version > cm5-version.txt
timeout 8s "$root/scripts/cm5ctl.py" wiring-status > esp32-wiring.txt
once 'OK' cm5-before.txt
rg -q '^nrpiboot=release pwr_boot=release' cm5-before.txt
rg -q '^wiring=disarmed' esp32-wiring.txt
once 'firmware=cm5-control-trace version=0\.8\.1-rp1-hal-edge-observer' cm5-version.txt
python3 - "$root/scripts/cm5ctl.py" > esp32-observer.txt <<'PYTHON'
import importlib.util
import sys

spec = importlib.util.spec_from_file_location("cm5ctl", sys.argv[1])
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
for command in ("obs_status", "obs_pins"):
    status, lines = module.send_command(command, 4, echo=False)
    print("\n".join(lines))
    if status:
        sys.exit(status)
PYTHON
once 'obs nonce=[0-9]+ active=0 .*' esp32-observer.txt
for pin in 4 34; do
    once "obs_pin pin=$pin ie=1 up=0 down=0 oe=0 rtc=0" esp32-observer.txt
done
udevadm info --query=property --name="$UART_PEER" > uart-peer-udev.txt
rg -q '^ID_MODEL=FT230X_Basic_UART$' uart-peer-udev.txt

backup=$campaign/backup
tree "$TFTP_DIR" > tftp-before.sha256
cmp tftp-before.sha256 reference-full.sha256
cp -a --reflink=auto "$TFTP_DIR" "$backup"
tree "$backup" > backup.sha256
cmp tftp-before.sha256 backup.sha256
(cd "$backup" && sha256sum --strict -c "$campaign/reference-tuple.sha256") > backup-tuple.txt
: > boot-ids.txt
guest=/usr/local/libexec/$(basename "$campaign")
nfs=$root/rootfs$guest
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
sudo -n mkdir "$nfs"
sudo -n install -m755 nfs/* "$nfs/"
touch nfs-staged
(cd "$nfs" && sha256sum --strict -c "$campaign/NFS.sha256") > nfs-verified.txt

deploy i2c-target
ordinals=(1)
if [[ "$MODE" == acceptance ]]; then
    ordinals+=(2)
fi
target_rc=0
for ordinal in "${ordinals[@]}"; do
    run_target "$ordinal"
    python3 "$campaign/verify.py" "$log/uart0.clean" | tee "$log/verify.txt" || target_rc=1
    python3 "$campaign/verify-hold.py" "$log" | tee "$log/verify-hold.txt" || target_rc=1
done
if [[ "$MODE" == acceptance ]]; then
    deploy peripherals
    run_peripherals
    deploy dual-core
    run_dual_core
    deploy i2c-parity
    run_parity
fi
exit "$target_rc"
