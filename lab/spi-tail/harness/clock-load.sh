#!/bin/sh
# Keep trace output off UART while the timed loop is running.
set -eu
base=/sys/kernel/tracing
trace=$base/instances/spi25
clock=/sys/kernel/debug/clk/clk_summary
trigger=${1:?trigger word required}
out=${2:?output directory required}
mkdir "$out"
test -r "$clock"
mountpoint -q "$base" || mount -t tracefs tracefs "$base"
mkdir "$trace"
trap 'echo 0 > "$trace/tracing_on"; rmdir "$trace"' EXIT
echo 0 > "$trace/tracing_on"
echo global > "$trace/trace_clock"
echo 4096 > "$trace/buffer_size_kb"
echo 1 > "$trace/events/scmi/scmi_xfer_begin/enable"
echo 1 > "$trace/events/scmi/scmi_xfer_end/enable"
echo 1 > "$trace/tracing_on"
busybox devmem 0x1f0040c028 32 "$trigger"
i=0
while test "$i" -lt 100; do
    cat "$clock" > "$out/clk_summary"
    test -s "$out/clk_summary"
    i=$((i + 1))
    sleep 0.7
done
echo 0 > "$trace/tracing_on"
cat "$trace/trace" > "$out/events"
cat "$trace"/per_cpu/cpu*/stats > "$out/stats"
echo "$i" > "$out/done"
