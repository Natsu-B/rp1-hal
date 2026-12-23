#!/bin/sh
# Run the qualification once, as root on the CM5, right after a cold boot.
#
#   run-boot.sh --subset bar2-keep [--units N --controls N] RUN_DIR
#   run-boot.sh --subset bar2-keep --expect
#
# Needs takeover-q-client, manifest and SHA256SUMS of prepare.py beside it. The log is written to
# normal memory and copied to the new directory RUN_DIR at the end, whatever the result. Smaller
# sizes are a pilot, which never counts. Whatever it prints: cold boot before anything else.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
client=$here/takeover-q-client
usage() { sed -n '4,5s/^#  //p' "$0" >&2; exit 2; }

run_dir='' only_expect=''
sizes='' subset=''
while [ $# -gt 0 ]; do
    case $1 in
        --subset) [ $# -ge 2 ] || usage; subset=$2; shift 2 ;;
        --units | --controls) [ $# -ge 2 ] || usage; sizes="$sizes $1 $2"; shift 2 ;;
        --expect) only_expect=1; shift ;;
        -*) usage ;;
        *) [ -z "$run_dir" ] || usage; run_dir=$1; shift ;;
    esac
done
if [ "$subset" != bar2-keep ]; then
    echo "TQ RESULT run=${subset:-none} verdict=UNQUALIFIED text=not_implemented" >&2
    exit 2
fi
# The sizes are words on purpose.
# shellcheck disable=SC2086
if [ -n "$only_expect" ]; then exec "$client" expect --subset "$subset" $sizes; fi
[ -n "$run_dir" ] || usage
[ "$(id -u)" = 0 ] || { echo "run-boot: not root" >&2; exit 2; }
(cd "$here" && sha256sum -c --quiet --ignore-missing SHA256SUMS) || exit 2
mkdir "$run_dir"

work=$(mktemp -d /dev/shm/takeover-q.XXXXXX)
[ "$(stat -f -c %T "$work")" = tmpfs ] || { echo "run-boot: /dev/shm is not in memory" >&2; exit 2; }
free=$(df -k --output=avail "$work" | tail -n 1)
[ "$free" -ge 32768 ] || { echo "run-boot: /dev/shm has only $free KiB" >&2; exit 2; }
{
    date -u +%FT%TZ
    uname -a
    cat /proc/cmdline
    tr '\0' '\n' < /sys/firmware/devicetree/base/model
    echo "page $(getconf PAGESIZE)"
    grep -H . /sys/class/uio/uio*/name /sys/class/uio/uio*/maps/map0/addr
    cat "$here/SHA256SUMS"
} > "$work/environment.txt"

# Every trial starts the program again. From memory that needs no network, which is behind RP1 too.
cp "$client" "$work/client"
: > "$work/stdout.txt"
: > "$work/stderr.txt"
status=0
# shellcheck disable=SC2046,SC2086
"$work/client" run --subset "$subset" --dir "$work/log" $(cat "$here/manifest") $sizes \
    >> "$work/stdout.txt" 2>> "$work/stderr.txt" &
pid=$!
tail -n +1 -f --pid="$pid" "$work/stdout.txt" "$work/stderr.txt" || true
wait "$pid" || status=$?
echo "$status" > "$work/exit-status"
[ ! -d "$work/log" ] || mv "$work"/log/* "$work"/
rm -rf "$work/log" "$work/client"
# The result is on the console before the first file goes over the network.
tail -n 3 "$work/boot.txt" 2>/dev/null || true
(cd "$work" && sha256sum -- *) > "$work.sha256"
mv "$work.sha256" "$work/LOG.sha256"
cp "$work"/* "$run_dir"/
(cd "$run_dir" && sha256sum -c --quiet LOG.sha256)
sync
echo "TQ SAVED status=$status dir=$run_dir; now a cold boot, then verify.py $subset on the host"
exit "$status"
