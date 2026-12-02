#!/usr/bin/env bash
# The durable key includes mode, the full Git object ID and the full bounds digest.
set -Eeuo pipefail
src=$(cd "$(dirname "$0")" && pwd)
repo=$(git -C "$src" rev-parse --show-toplevel)
: "${PM_TASK:?}" "${PM_CAPTURE:?}" "${PM_RESTORE_TUPLE:?}" "${CM5_HACK_ROOT:?}"
: "${TFTP_DIR:?}" "${ROOTFS:?}" "${KERNEL_RELEASE:?}"
mode=${1:?diagnostic or dry-run}
[[ $# == 1 && ( $mode == diagnostic || $mode == dry-run ) ]]
campaign_name=pm-$mode
if [[ $mode == dry-run ]]; then
    : "${PM_DRY_ROOT:?}" "${PM_DRY_STUBS:?}"
    [[ $(realpath "$CM5_HACK_ROOT") == "$(realpath "$PM_DRY_ROOT")" &&
        $(realpath "$TFTP_DIR") == "$CM5_HACK_ROOT/tftp" &&
        $(realpath "$ROOTFS") == "$CM5_HACK_ROOT/rootfs" &&
        $(realpath "$PM_CAPTURE") == "$CM5_HACK_ROOT/capture" ]]
    export PATH="$PM_DRY_STUBS:$PATH"
    export PM_LOCK="$CM5_HACK_ROOT/hardware.lock"
    export LINUX_UART="$CM5_HACK_ROOT/uart10" RP1_UART="$CM5_HACK_ROOT/uart0" ESP32_PORT="$CM5_HACK_ROOT/esp32"
else
    : "${PM_LOCK:?}" "${LINUX_UART:?}" "${RP1_UART:?}" "${ESP32_PORT:?}"
    campaign_name+=${PM_DIAGNOSTIC_ROUND:-}
    [[ $campaign_name =~ ^pm-diagnostic[0-9]*$ ]]
fi
head=$(git -C "$repo" rev-parse HEAD)
test -z "$(git -C "$repo" status --porcelain)"
(cd "$PM_TASK" && sha256sum --strict --quiet -c HW-BOUNDS.sha256)
bounds=$(sha256sum < "$PM_TASK/HW-BOUNDS.md" | cut -c1-64)
sets=$PM_TASK/packages-$head
test "$(cat "$sets/SOURCE")" = "$head"
test -z "$(find "$sets" ! -type f ! -type d)"
(cd "$sets" && sha256sum --strict --quiet -c MANIFEST.sha256)
tree() { (cd "$1" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum); }
if [[ $mode == diagnostic ]]; then
    dry_proof=$PM_TASK/dry-pass-$head-$bounds
    manifest=$(sha256sum < "$sets/MANIFEST.sha256" | cut -c1-64)
    if [[ ! -f $dry_proof ]] || ! grep -Fxq "manifest_sha256=$manifest" "$dry_proof"; then
        printf 'launch refused: no successful dry run of these packages and bounds\n' >&2
        exit 3
    fi
fi

ledger=$PM_TASK/ledger
mkdir -p "$ledger"
record=$ledger/$mode-$head-$bounds
if [[ -e $record ]]; then
    printf 'launch refused: existing record %s\n' "$record" >&2
    exit 3
fi
# Claim the whole single-boot diagnostic before any bench access.
if [[ $mode == diagnostic ]] && ! mkdir "$ledger/diagnostic.claim"; then
    printf 'launch refused: the diagnostic was already started\n' >&2
    exit 3
fi
mkdir "$record"
campaign=$CM5_HACK_ROOT/logs/$(date +%Y%m%d-%H%M%S)-$campaign_name
mkdir "$campaign"
cp "$src"/{launch.sh,package.sh,run.sh,verify.py} "$PM_TASK"/{HW-BOUNDS.md,HW-BOUNDS.sha256,PM-DESIGN.md} "$campaign/"
mkdir "$campaign/capture"
for helper in phase.sh capture.py rpc.py sh.py stamp.py cm5ctl.py; do
    if [[ -f $PM_CAPTURE/$helper ]]; then
        cp -p "$PM_CAPTURE/$helper" "$campaign/capture/"
    fi
done
cp "$PM_RESTORE_TUPLE" "$campaign/restore-tuple.sha256"
tree "$sets" > "$campaign/packages.sha256"
tree "$campaign" > "$record/INPUTS.sha256"
cp "$record/INPUTS.sha256" "$campaign/INPUTS.sha256"
chmod a-w "$record/INPUTS.sha256" "$campaign/INPUTS.sha256"
printf 'time=%s\nmode=%s\nhead=%s\nbounds_sha256=%s\ncampaign=%s\ninputs_sha256=%s\n' \
    "$(date -Iseconds)" "$mode" "$head" "$bounds" "$campaign" \
    "$(sha256sum < "$campaign/INPUTS.sha256" | cut -c1-64)" > "$record/START"
chmod a-w "$record/START"
printf '%s HEAD %s bounds %s\n' "$mode" "$head" "$bounds" > "$campaign/notes.txt"
printf '%s\n' "$campaign"
rc=0
PM_PACKAGES=$sets PM_RECORD=$record bash "$campaign/run.sh" > "$campaign/runner.stdout" 2>&1 || rc=$?
{
    printf 'time=%s\nrc=%s\n' "$(date -Iseconds)" "$rc"
    sed -n 's/^PM_VERIFY /verdict=/p' "$campaign/diag/verify.txt" 2>/dev/null || true
    printf 'restore_rc=%s\n' "$(cat "$campaign/restore.rc" 2>/dev/null || echo missing)"
} > "$record/RESULT"
chmod a-w "$record/RESULT"
exit "$rc"
