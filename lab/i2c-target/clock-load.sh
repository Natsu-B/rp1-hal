#!/bin/sh
# Runs on the NFS-booted board. The host stops it after the loaded phase.
set -eu
summary=/sys/kernel/debug/clk/clk_summary
test -r "$summary"
busybox rm -f /run/i2c-target-load-stop
taskset -c 1 sh -c 'while :; do :; done' &
cpu1=$!
taskset -c 2 sh -c 'while :; do :; done' &
cpu2=$!
trap 'kill "$cpu1" "$cpu2"; wait "$cpu1" || true; wait "$cpu2" || true' EXIT
trap 'exit 1' HUP INT TERM
cat "$summary" > /dev/null
"$(dirname "$0")/lab-word" write command 0x49320002
n=1
echo CLOCK_LOAD_BEGIN
while test ! -e /run/i2c-target-load-stop; do
    cat "$summary" > /dev/null
    n=$((n + 1))
done
printf 'CLOCK_LOAD_DONE sweeps=%s\n' "$n"
