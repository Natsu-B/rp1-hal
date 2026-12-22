#!/bin/sh
# Wire compatibility between this tree (the candidate) and a pinned commit.
#
#   tools/wire-compat/run.sh check PIN    both directions, plus the checked-in fixtures
#   tools/wire-compat/run.sh regen PIN    rewrite fixtures/wire3 from the pinned tree
#
#   tools/wire-compat/run.sh regen-candidate PIN    refresh fixtures/wire4
#
# PIN must be a full commit id already present in this clone (CI checks out full history).
# The harness source is copied into a detached worktree of PIN and built there, so each
# side parses and emits with its own tree's crates, in its own target directory.
# WIRE_COMPAT_WORK names a parent for the per-run scratch directory (default: TMPDIR or /tmp).
# The harness needs dtc (device-tree-compiler) for the final-DTB input.
set -eu
mode=${1:?usage: run.sh check|regen|regen-candidate PIN}
pin=${2:?usage: run.sh check|regen|regen-candidate PIN}
root=$(git rev-parse --show-toplevel)
here=$root/tools/wire-compat
fixtures=$here/fixtures/wire3
case $pin in
    *[!0-9a-f]* | "") echo "PIN must be a full lowercase commit id" >&2; exit 2 ;;
esac
[ ${#pin} -eq 40 ] || { echo "PIN must be a full 40-digit commit id" >&2; exit 2; }
git -C "$root" cat-file -e "$pin^{commit}" 2>/dev/null ||
    { echo "commit $pin is not in this clone; fetch full history first" >&2; exit 1; }
# Every run gets its own scratch directory (under WIRE_COMPAT_WORK when set), so no run reuses
# another run's binaries or inputs; the pinned worktree and the scratch go on exit.
parent=${WIRE_COMPAT_WORK:-${TMPDIR:-/tmp}}
mkdir -p "$parent"
work=$(mktemp -d "$parent/wire-compat.XXXXXX")
pintree=$work/pin-tree
cleanup() {
    git -C "$root" worktree remove --force "$pintree" 2>/dev/null || true
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP
git -C "$root" worktree add -q --detach "$pintree" "$pin"
mkdir -p "$pintree/tools/wire-compat"
cp -R "$here/Cargo.toml" "$here/Cargo.lock" "$here/src" "$pintree/tools/wire-compat/"

build() { # TREE SIDE -> path of the harness binary
    CARGO_TARGET_DIR=$work/target-$2 cargo build -q --locked \
        --manifest-path "$1/tools/wire-compat/Cargo.toml" >&2
    echo "$work/target-$2/debug/wire-compat"
}
pinned=$(build "$pintree" pinned)

if [ "$mode" = regen ]; then
    # Stage and check the new fixtures before they replace the checked-in ones.
    "$pinned" emit "$work/regen" "$pin"
    "$pinned" check "$work/regen"
    rm -rf "$fixtures"
    mkdir -p "$fixtures"
    cp "$work/regen/MANIFEST" "$work/regen"/*.hex "$fixtures/"
    exit 0
fi
candidate=$(build "$root" candidate)
wire4=$here/fixtures/wire4
"$candidate" emit "$work/from-candidate" candidate
"$candidate" check "$work/from-candidate"
if [ "$mode" = regen-candidate ]; then
    mkdir -p "$wire4"
    cp "$work/from-candidate/MANIFEST" "$work/from-candidate/"*.hex "$wire4/"
    exit 0
fi
[ "$mode" = check ] || { echo "unknown mode $mode" >&2; exit 2; }
"$pinned" emit "$work/from-pinned" "$pin"
"$pinned" check "$work/from-pinned"
"$pinned" check "$fixtures"
"$candidate" check "$wire4"
for f in "$fixtures"/*.hex; do
    name=$(basename "$f")
    cmp "$f" "$work/from-pinned/$name"
    cmp "$wire4/$name" "$work/from-candidate/$name"
done
echo "== pinned parsers, candidate data"
"$pinned" cross "$work/from-pinned" "$work/from-candidate"
echo "== candidate parsers, pinned data"
"$candidate" cross "$work/from-candidate" "$work/from-pinned"
echo "wire-compat: both trees match their fixtures and refuse the other wire"
