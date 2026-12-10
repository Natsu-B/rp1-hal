#!/usr/bin/env bash
# Build the control image of one unobserved-hw scenario: this package's source, unchanged,
# built against the last main commit before that scenario's fix, with that commit's own
# `cargo rp1`. See README.md.
#
# usage: build-control.sh SCENARIO OUT
#   SCENARIO  1 (RingRx::wait), 2 (wait_any, receive ticket) or 3 (wait_any, reply credit)
#   OUT       directory for `unobserved-hw-control-SCENARIO.elf` and its build log
#
# The commit is checked out in a temporary git worktree, removed afterwards. The build uses
# CONTROL_TARGET_DIR if set (one per scenario: a target directory shared with another tree
# reuses stale artifacts), otherwise a target directory inside the temporary worktree.
set -euo pipefail

usage() { echo "usage: $0 SCENARIO(1|2|3) OUT" >&2; exit 2; }
[ $# -eq 2 ] || usage
case "$1" in
  # Before 3119e2fa "fix(rp1-link): re-arm a receive ticket spent without data".
  1) rev=8b50c957388507650a826b993bd34449c9953c3c ;;
  # Before 60b86716 "fix(link): re-arm a service ticket spent without data in wait_any".
  2) rev=57f54accb7eba3d87ddf551f1a68e1b45c8c00cf ;;
  # Before 3380b231 "fix(rp1-link): re-arm a spent reply credit ticket in wait_any".
  3) rev=383dbdfebc2b03e36a4c159cc30511986281499a ;;
  *) usage ;;
esac
scenario=$1
mkdir -p "$2"
out=$(cd "$2" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
repo=$(git -C "$here" rev-parse --show-toplevel)
tree=$(mktemp -d)
cleanup() { git -C "$repo" worktree remove --force "$tree" >/dev/null 2>&1 || rm -rf "$tree"; }
trap cleanup EXIT

git -C "$repo" worktree add --detach "$tree" "$rev" >/dev/null
mkdir -p "$tree/lab/unobserved-hw"
cp -r "$here/Cargo.toml" "$here/build.rs" "$here/src" "$tree/lab/unobserved-hw/"
# Join the old workspace; its lock file gains only this path package.
sed -i 's|"lab/ticket-rearm", |&"lab/unobserved-hw", |; t; s|"boot/rp1boot"\]|"lab/unobserved-hw", &|' "$tree/Cargo.toml"
grep -q '"lab/unobserved-hw"' "$tree/Cargo.toml" || { echo "could not add the package to $rev's workspace" >&2; exit 1; }

export CARGO_TARGET_DIR=${CONTROL_TARGET_DIR:-$tree/target}
log="$out/unobserved-hw-control-$scenario.build"
echo "control scenario=$scenario rev=$rev" > "$log"
(cd "$tree" && cargo rp1 build -p unobserved-hw --target thumbv7m-none-eabi --release) >> "$log" 2>&1
cp "$CARGO_TARGET_DIR/thumbv7m-none-eabi/release/unobserved-hw" "$out/unobserved-hw-control-$scenario.elf"
echo "built $out/unobserved-hw-control-$scenario.elf from $rev"
