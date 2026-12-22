#!/usr/bin/env bash
# Runs from frozen campaign inputs. The same lifecycle is exercised by the dry run.
set -Eeuo pipefail
export PYTHONDONTWRITEBYTECODE=1
campaign=$(cd "$(dirname "$0")" && pwd)
cd "$campaign"
sets=${PM_PACKAGES:?}
record=${PM_RECORD:?}
root=${CM5_HACK_ROOT:?}
: "${TFTP_DIR:?}" "${ROOTFS:?}" "${KERNEL_RELEASE:?}"
grep -Fxq "campaign=$campaign" "$record/START"
grep -Fxq "inputs_sha256=$(sha256sum < INPUTS.sha256 | cut -c1-64)" "$record/START"
(set -o noclobber; date -Iseconds > STARTED)
sha256sum --strict -c HW-BOUNDS.sha256 INPUTS.sha256 > freeze-verified.txt
exec 8>"$campaign/commands.log"
export BASH_XTRACEFD=8 PS4='+ ${EPOCHREALTIME} ${LINENO}: '
set -x

restore_id=9db702c598ec0518
guest_dir=/usr/local/libexec/$(basename "$campaign")
host_dir=$ROOTFS$guest_dir
backup=$campaign/tftp-before
phase=

disk() { df -PB1 / | awk 'NR == 2 { print; exit ($4 < 1610612736) }'; }
tree() { (cd "$1" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum); }
ports_free() {
    local rc=0
    sudo -n fuser "$LINUX_UART" "$RP1_UART" "$ESP32_PORT" > "$1" 2>&1 || rc=$?
    [[ $rc == 1 && ! -s $1 ]]
}
capture() { "$campaign/capture/phase.sh" "$1" "$phase" 9>&-; }
cm5() { timeout 30s python3 "$campaign/capture/rpc.py" "$phase" cm5 "$1"; }
normalize() {
    python3 - "$campaign" "$1" <<'PY'
import pathlib
import sys
sys.path.insert(0, sys.argv[1])
from verify import clean
sys.stdout.write(clean(pathlib.Path(sys.argv[2]).read_bytes()))
PY
}
wait_for() {
    local file=$1 pattern=$2 seconds=$3 end=$((SECONDS + $3))
    while ((SECONDS < end)); do
        if [[ -f $file ]] && normalize "$file" | grep -aE "$pattern" > /dev/null; then
            return 0
        fi
        sleep 0.25
    done
    printf 'timed out after %s seconds waiting for %s in %s\n' "$seconds" "$pattern" "$file" >&2
    return 1
}
console() {
    local name=$1 seconds=$2 command=$3 rc=0
    timeout "$((seconds + 45))s" python3 "$campaign/capture/sh.py" "$phase" "$seconds" "$command" \
        > "$phase/$name.raw" || rc=$?
    normalize "$phase/$name.raw" > "$phase/$name.txt"
    [[ $rc == 0 && $(grep -acEx 'END_[0-9a-f]{8} rc=0' "$phase/$name.txt") == 1 ]]
}
start_capture() {
    phase=$campaign/$1
    mkdir "$phase"
    ports_free "$phase/ports-before.txt"
    capture start > "$phase/capture-start.txt"
    touch "$phase/capture-started"
}
stop_capture() {
    if [[ -z $phase || -e $phase/capture-stopped ||
        ( ! -e $phase/capture-started && ! -S $phase/capture.sock ) ]]; then
        return 0
    fi
    capture stop > "$phase/capture-stop.txt" || return
    touch "$phase/capture-stopped"
    jq -es 'last | .kind == "capture_stop" and .errors == []' "$phase/continuous/events.jsonl" > "$phase/capture-integrity.txt"
}
boot() {
    cm5 force-boot > "$phase/force-boot.json"
    jq -e '.rc == 0 and .output == "OK\n"' "$phase/force-boot.json" > /dev/null
}
identity() {
    local id=$1 schema=$2
    local uart=$phase/continuous/uart10.raw
    wait_for "$uart" 'jumping to Linux at EL2' 180
    wait_for "$uart" '^root@[^#]+#[[:blank:]]*$' 180
    console boot-id 20 'cat /proc/cmdline && printf "BOOT_ID=" && cat /proc/sys/kernel/random/boot_id && findmnt -n -o SOURCE,FSTYPE -T / && uname -r'
    grep -aEq "rp1\.bundle=$id([[:space:]]|$)" "$phase/boot-id.txt"
    grep -aEq '[[:space:]]nfs$' "$phase/boot-id.txt"
    grep -Fxq "$KERNEL_RELEASE" "$phase/boot-id.txt"
    test "$(grep -acEx 'BOOT_ID=[0-9a-f-]{36}' "$phase/boot-id.txt")" = 1
    sed -n 's/^BOOT_ID=//p' "$phase/boot-id.txt" > "$phase/boot-id"
    normalize "$uart" > "$phase/uart10.clean"
    test "$(grep -acE 'power-on-reset 1' "$phase/uart10.clean")" = 1
    grep -aEq "bundle ok: rp1\.bundle=$id " "$phase/uart10.clean"
    grep -aEq "note v$schema ok" "$phase/uart10.clean"
    grep -aEq 'final-DTB checks passed' "$phase/uart10.clean"
    grep -aEq 'kernel .*sha256 8d9872ada92cae23.*jumping to Linux at EL2' "$phase/uart10.clean"
    console systemd 40 'timeout 30s systemctl is-system-running --wait && systemctl is-active multi-user.target'
}
kernel_clean() {
    console dmesg 25 'dmesg'
    ! grep -aiE 'Kernel panic|Oops:|SError|scmi.*(failed|timed out)|Timeout waiting for a free TX channel' "$phase/dmesg.txt"
}

restore() {
    (cd "$backup" && sha256sum --strict -c "$campaign/backup.sha256") > "$campaign/restore-backup-check.txt"
    rsync -a --checksum --delete --itemize-changes "$backup/" "$TFTP_DIR/" > "$campaign/restore-files.txt"
    tree "$TFTP_DIR" > "$campaign/tftp-restored.sha256"
    cmp "$campaign/tftp-before.sha256" "$campaign/tftp-restored.sha256"
    (cd "$TFTP_DIR" && sha256sum --strict -c "$campaign/restore-tuple.sha256") > "$campaign/restored-tuple.txt"
    start_capture restore-realos
    boot
    identity "$restore_id" 2
    console run-tmpfs 15 'test "$(findmnt -n -o FSTYPE -T /run)" = tmpfs'
    console realos-check 105 'OUTDIR=/run/pm-realos timeout 100s /usr/local/sbin/rp1-realos-check'
    for marker in 'DOORBELL_MODE=polling DOORBELL_RC=0' REALOS_CHECK_END REALOS_CHECK_RESULT=PASS; do
        test "$(grep -aFxc "$marker" "$phase/realos-check.txt")" = 1
    done
    kernel_clean
    stop_capture
}

finish() {
    local rc=$? restore_rc=0
    trap - EXIT INT TERM
    set +e
    stop_capture || rc=1
    if [[ -e $campaign/tftp-touched ]]; then
        (set -e; restore) &
        wait "$!" || restore_rc=$?
        printf '%s\n' "$restore_rc" > "$campaign/restore.rc"
        if ((restore_rc)); then
            phase=$campaign/restore-realos
            stop_capture
            rc=1
        fi
        tree "$TFTP_DIR" > "$campaign/tftp-final.sha256"
        cmp "$campaign/tftp-before.sha256" "$campaign/tftp-final.sha256" || rc=1
        if [[ -s $campaign/diag/boot-id && -s $campaign/restore-realos/boot-id ]]; then
            if cmp -s "$campaign/diag/boot-id" "$campaign/restore-realos/boot-id"; then
                rc=1
            fi
        else
            rc=1
        fi
    fi
    if [[ -e $campaign/guest-staged ]]; then
        sudo -n rm -f -- "$host_dir/pm-rtt" "$host_dir/rtt.txt" || rc=1
        sudo -n rmdir -- "$host_dir" || rc=1
    fi
    if ports_free "$campaign/fuser-after.txt"; then
        timeout 8s "$campaign/capture/cm5ctl.py" status > "$campaign/cm5-after.txt" || rc=1
        grep -aEq '^nrpiboot=release pwr_boot=release( |$)' "$campaign/cm5-after.txt" || rc=1
        grep -aExq 'OK' "$campaign/cm5-after.txt" || rc=1
    else
        rc=1
    fi
    sha256sum --strict -c HW-BOUNDS.sha256 INPUTS.sha256 > freeze-postcheck.txt || rc=1
    printf 'Diagnostic/restore lifecycle rc=%s restore_rc=%s\n' "$rc" "$restore_rc" >> notes.txt
    date -Iseconds > lock-released.txt
    exit "$rc"
}

exec 9>>"${PM_LOCK:?}"
date -Iseconds > lock-requested.txt
flock 9
date -Iseconds > lock-acquired.txt
disk > disk.txt
ports_free fuser-before.txt
systemctl is-active rpi5-netboot-dnsmasq
timeout 8s "$campaign/capture/cm5ctl.py" status > cm5-before.txt
grep -aEq '^nrpiboot=release pwr_boot=release( |$)' cm5-before.txt
grep -aExq 'OK' cm5-before.txt
diff "$campaign/packages.sha256" <(tree "$sets") > package-freeze.txt
tree "$TFTP_DIR" > tftp-before.sha256
cp -al "$TFTP_DIR" "$backup"
tree "$backup" > backup.sha256
cmp tftp-before.sha256 backup.sha256
(cd "$backup" && sha256sum --strict -c "$campaign/restore-tuple.sha256") > backup-tuple.txt
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

sudo -n mkdir "$host_dir"
touch guest-staged
sudo -n install -m755 "$sets/pm-rtt" "$host_dir/pm-rtt"
disk >> disk.txt
touch tftp-touched
rsync -a --checksum --itemize-changes "$sets/set/boot/" "$TFTP_DIR/" > deploy.txt
sed -n 's|^\([0-9a-f]\{64\}  \)\./set/boot/|\1|p' packages.sha256 > served.sha256
test "$(wc -l < served.sha256)" -ge 5
(cd "$TFTP_DIR" && sha256sum --strict -c "$campaign/served.sha256") > served-check.txt
start_capture diag
boot
identity "$(cat "$sets/BUNDLE-ID")" 260
console client-hash 15 "sha256sum '$guest_dir/pm-rtt'"
expected=$(sha256sum < "$sets/pm-rtt" | cut -c1-64)
grep -Fqx "$expected  $guest_dir/pm-rtt" "$phase/client-hash.txt"
console start 25 "timeout 20s '$guest_dir/pm-rtt' start"
wait_for "$phase/continuous/uart0.raw" '^PM_READY core=1$|panic|FAULT' 260
normalize "$phase/continuous/uart0.raw" | grep -aEx 'PM_READY core=1' > /dev/null
measure_rc=0
console measure 135 "timeout 125s '$guest_dir/pm-rtt' measure '$guest_dir/rtt.txt'" || measure_rc=$?
if [[ -f $host_dir/rtt.txt ]]; then
    cp "$host_dir/rtt.txt" "$phase/rtt.txt"
fi
if ((measure_rc == 0)); then
    wait_for "$phase/continuous/uart0.raw" '^PM_END ' 10
fi
kernel_rc=0
kernel_clean || kernel_rc=$?
stop_capture
verify_rc=0
python3 "$campaign/verify.py" "$phase" > "$phase/verify.txt" || verify_rc=$?
cat "$phase/verify.txt"
((measure_rc == 0 && verify_rc == 0 && kernel_rc == 0))
