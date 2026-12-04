#!/bin/sh
# Run on the V7 Linux guest with both clients in the same directory.
set -eu
dir=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

timeout 30s "$dir/linux-ping" 1000
timeout 15s "$dir/linux-ping" --channel
timeout 10s "$dir/linux-status" --health 2200
