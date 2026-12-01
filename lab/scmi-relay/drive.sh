#!/bin/sh
# On the guest, as root: write lab/scmi-relay's command words to the link page and wait until the
# firmware cleared each one (at most 5 s), with GAP seconds between them.
#   drive.sh LINK_PA GAP WORD...    e.g. drive.sh 0x1f0040c000 0.2 0x52420314 0x52420314
set -u
word=$(printf '0x%x' $(($1 + 0x28)))
gap=$2
shift 2
for value in "$@"; do
    busybox devmem "$word" 32 "$value"
    i=0
    while [ "$(busybox devmem "$word" 32)" != 0x00000000 ]; do
        i=$((i + 1))
        if [ "$i" -gt 500 ]; then
            echo "DRIVE_STALL $value"
            exit 1
        fi
        sleep 0.01
    done
    echo "DRIVE_DONE $value"
    sleep "$gap"
done
