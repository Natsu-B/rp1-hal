#!/bin/sh
# On the guest, as root: write lab/scmi-relay's command words to the link page and wait until the
# firmware cleared each one (at most 5 s), with GAP seconds between them.
#   drive.sh GAP WORD...    e.g. drive.sh 0.2 0x52420314 0x52420314
set -u
gap=$1
shift
for value in "$@"; do
    lab-word write command "$value" || exit 1
    i=0
    while :; do
        word=$(lab-word read command) || exit 1
        [ "$word" = 0x00000000 ] && break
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
