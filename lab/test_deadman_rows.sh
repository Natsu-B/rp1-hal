#!/usr/bin/env bash
set -euo pipefail

lab=$(cd -- "$(dirname -- "$0")" && pwd)
temp=$(mktemp -d)
trap 'rm -rf -- "$temp"' EXIT
rustc --edition=2024 --test "$lab/pio-deadman/src/campaign.rs" -o "$temp/test-deadman-rows"
"$temp/test-deadman-rows"
