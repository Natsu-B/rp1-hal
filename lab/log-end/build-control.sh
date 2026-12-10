#!/usr/bin/env bash
# Build the control image of one log-end variant: this package's source, unchanged, built
# against the commit before the log release at a core's end (plus the fixture's read-only
# witness function), with that commit's own `cargo rp1`.
# See README.md.
#
# usage: build-control.sh VARIANT OUT
#   VARIANT  thread-stop, handler-panic or display-fault
#   OUT      directory for `log-end-control-VARIANT.elf` and its build log
#
# The commit is checked out in a temporary git worktree, removed afterwards. The build uses
# CONTROL_TARGET_DIR if set (one per tree: a target directory shared with another tree reuses
# stale artifacts), otherwise a target directory inside the temporary worktree.
set -euo pipefail

usage() { echo "usage: $0 VARIANT(thread-stop|handler-panic|display-fault) OUT" >&2; exit 2; }
[ $# -eq 2 ] || usage
case "$1" in
  thread-stop) features=() ;;
  handler-panic) features=(--features handler-panic) ;;
  display-fault) features=(--features display-fault) ;;
  *) usage ;;
esac
variant=$1
# The parent of "fix(rp1-rt)!: release a log claim cut by the end of its core".
rev=bfbebca7a4cdf3c50c6753f9e1f0e4d7f058cd60
mkdir -p "$2"
out=$(cd "$2" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
repo=$(git -C "$here" rev-parse --show-toplevel)
if [ -n "${CONTROL_TARGET_DIR:-}" ]; then
  mkdir -p "$CONTROL_TARGET_DIR"
  CONTROL_TARGET_DIR=$(cd "$CONTROL_TARGET_DIR" && pwd)
fi
tree=$(mktemp -d)
cleanup() { git -C "$repo" worktree remove --force "$tree" >/dev/null 2>&1 || rm -rf "$tree"; }
trap cleanup EXIT

git -C "$repo" worktree add --detach "$tree" "$rev" >/dev/null
mkdir -p "$tree/lab/log-end"
cp -r "$here/Cargo.toml" "$here/build.rs" "$here/src" "$tree/lab/log-end/"
# The witness the fixture reads (`rp1_hal::logging::__in_log`, a read of IN_LOG behind
# test-hooks) is newer than the control's commit: add the same function, nothing else.
grep -q 'fn __in_log' "$tree/rp1-hal/src/logging.rs" || cat >> "$tree/rp1-hal/src/logging.rs" <<'RS'

/// lab/log-end's witness, added by its build-control.sh.
#[cfg(feature = "test-hooks")]
#[doc(hidden)]
pub fn __in_log() -> bool {
    IN_LOG.load(Ordering::Relaxed)
}
RS
# Join the old workspace; its lock file gains only this path package.
sed -i 's|"lab/ticket-rearm", |&"lab/log-end", |' "$tree/Cargo.toml"
grep -q '"lab/log-end"' "$tree/Cargo.toml" || { echo "could not add the package to $rev's workspace" >&2; exit 1; }

export CARGO_TARGET_DIR=${CONTROL_TARGET_DIR:-$tree/target}
log="$out/log-end-control-$variant.build"
echo "control variant=$variant rev=$rev" > "$log"
(cd "$tree" && cargo rp1 build -p log-end --target thumbv7m-none-eabi --release "${features[@]}") >> "$log" 2>&1
elf="$out/log-end-control-$variant.elf"
cp "$CARGO_TARGET_DIR/thumbv7m-none-eabi/release/log-end" "$elf"
# The image records the commit it was built from (the NOTE's source record): it must be the
# control's, and it must not hold the release hook.
if ! python3 -c 'import sys; sys.exit(bytes.fromhex(sys.argv[2]) not in open(sys.argv[1], "rb").read())' "$elf" "$rev"; then
  rm -f "$elf"
  echo "the image does not record $rev: not the control" >&2
  exit 1
fi
if grep -q __rp1_log_end "$elf"; then
  rm -f "$elf"
  echo "the control image holds __rp1_log_end: not the control" >&2
  exit 1
fi
echo "built $elf from $rev (source commit checked)"
