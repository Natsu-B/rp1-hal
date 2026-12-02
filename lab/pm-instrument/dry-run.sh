#!/usr/bin/env bash
# Exercise the production package and launch scripts with only the bench I/O replaced.
set -Eeuo pipefail
src=$(cd "$(dirname "$0")" && pwd)
: "${PM_TASK:?}" "${PM_RESTORE_BOOT:?}" "${PM_RESTORE_TUPLE:?}"
"$src/package.sh"
task=$PM_TASK
head=$(git -C "$src" rev-parse HEAD)
case ${1:-pass} in
    pass|bad-wake) outcome=${1:-pass} ;;
    *) exit 2 ;;
esac
bench=$(mktemp -d "$task/pm-dry-$outcome-XXXXXXXX")
trap 'printf "dry-run evidence %s\n" "$bench"' EXIT

export CM5_HACK_ROOT=$bench PM_DRY_ROOT=$bench PM_DRY_STUBS=$bench/bin
export TFTP_DIR=$bench/tftpboot ROOTFS=$bench/rootfs PM_CAPTURE=$bench/capture
export PM_TASK=$bench/task PM_SRC=$src PM_DRY_OUTCOME=$outcome
mkdir -p "$bench/logs" "$ROOTFS/usr/local/libexec" "$PM_CAPTURE" "$PM_DRY_STUBS" "$PM_TASK"
cp -al "$PM_RESTORE_BOOT" "$TFTP_DIR"
cp -al "$task/packages-$head" "$PM_TASK/"
cp "$task"/{HW-BOUNDS.md,HW-BOUNDS.sha256,PM-DESIGN.md} "$PM_TASK/"
for name in rpc.py sh.py; do
    cp "$src/dry-run/bench.py" "$PM_CAPTURE/$name"
done
cat > "$PM_CAPTURE/phase.sh" <<'STUB'
#!/usr/bin/env bash
set -eu
python3 "$CM5_HACK_ROOT/capture/rpc.py" "$2" "phase-$1"
STUB
cat > "$PM_CAPTURE/cm5ctl.py" <<'STUB'
#!/usr/bin/env bash
set -eu
[[ $# == 1 && $1 == status ]]
printf 'nrpiboot=release pwr_boot=release\nOK\n'
STUB
cat > "$PM_DRY_STUBS/systemctl" <<'STUB'
#!/usr/bin/env bash
set -eu
[[ $# == 2 && $1 == is-active && $2 == rpi5-netboot-dnsmasq ]]
echo active
STUB
cat > "$PM_DRY_STUBS/sudo" <<'STUB'
#!/usr/bin/env bash
set -eu
[[ $1 == -n ]]
shift
case "$1" in
    fuser) [[ $2 == "$CM5_HACK_ROOT/uart10" && $3 == "$CM5_HACK_ROOT/uart0" && $4 == "$CM5_HACK_ROOT/esp32" ]]; exit 1 ;;
    mkdir|install|rm|rmdir)
        for arg in "${@:2}"; do
            [[ $arg == -* || $arg == "$CM5_HACK_ROOT/"* ]]
        done
        exec "$@" ;;
    *) exit 2 ;;
esac
STUB
chmod +x "$PM_CAPTURE"/{phase.sh,cm5ctl.py} "$PM_DRY_STUBS"/*
rc=0
"$src/launch.sh" dry-run || rc=$?
record=("$PM_TASK"/ledger/dry-run-*)
[[ ${#record[@]} == 1 && -f ${record[0]}/RESULT ]]
campaign=$(sed -n 's/^campaign=//p' "${record[0]}/START")
grep -Fxq 'restore_rc=0' "${record[0]}/RESULT"
grep -Fxq 'REALOS_CHECK_RESULT=PASS' "$campaign/restore-realos/realos-check.txt"
cmp "$campaign/tftp-before.sha256" "$campaign/tftp-final.sha256"
test "$(wc -l < "$bench/boots")" = 2
case "$outcome" in
    pass)
        [[ $rc == 0 ]]
        grep -q '^verdict=result=PASS .*scope=diagnostic$' "${record[0]}/RESULT" ;;
    bad-wake)
        [[ $rc != 0 ]]
        grep -Fxq 'verdict=result=FAIL detail=RTT idle sample 0' "${record[0]}/RESULT" ;;
esac
rc=0
"$src/launch.sh" dry-run > "$bench/duplicate.stdout" 2>&1 || rc=$?
[[ $rc == 3 ]]
test "$(wc -l < "$bench/boots")" = 2
printf 'PM_DRY_RUN result=PASS scenario=%s fake_boots=2 duplicate=REFUSED\n' "$outcome"

if [[ $outcome == pass ]]; then
    bounds=$(sha256sum < "$task/HW-BOUNDS.md" | cut -c1-64)
    manifest=$(sha256sum < "$task/packages-$head/MANIFEST.sha256" | cut -c1-64)
    printf 'manifest_sha256=%s\nevidence=%s\n' "$manifest" "$bench" > "$task/dry-pass-$head-$bounds"
fi
