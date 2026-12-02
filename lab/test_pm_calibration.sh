#!/usr/bin/env bash
set -euo pipefail

lab=$(cd -- "$(dirname -- "$0")" && pwd)
temp=$(mktemp -d)
trap 'rm -rf -- "$temp"' EXIT
rustc --edition=2024 --test "$lab/pm-instrument/src/edge.rs" -o "$temp/test-pm-calibration"
"$temp/test-pm-calibration"
