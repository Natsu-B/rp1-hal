#!/bin/sh
# Wire compatibility between this tree (the candidate) and a pinned commit.
#
#   tools/wire-compat/run.sh check PIN    both directions, plus the checked-in fixtures
#   tools/wire-compat/run.sh regen PIN    rewrite fixtures/wire3 from the pinned tree
#
# PIN must be a full commit id already present in this clone (CI checks out full history).
# The harness source is copied into a detached worktree of PIN and built there, so each
# side parses and emits with its own tree's crates, in its own target directory.
# WIRE_COMPAT_WORK sets the scratch directory (default: a new temporary directory).
set -eu
mode=${1:?usage: run.sh check|regen PIN}
pin=${2:?usage: run.sh check|regen PIN}
root=$(git rev-parse --show-toplevel)
here=$root/tools/wire-compat
fixtures=$here/fixtures/wire3
case $pin in
    *[!0-9a-f]* | "") echo "PIN must be a full lowercase commit id" >&2; exit 2 ;;
esac
[ ${#pin} -eq 40 ] || { echo "PIN must be a full 40-digit commit id" >&2; exit 2; }
git -C "$root" cat-file -e "$pin^{commit}" 2>/dev/null ||
    { echo "commit $pin is not in this clone; fetch full history first" >&2; exit 1; }
work=${WIRE_COMPAT_WORK:-$(mktemp -d)}
mkdir -p "$work"
pintree=$work/pin-tree
git -C "$root" worktree add -q --detach "$pintree" "$pin"
trap 'git -C "$root" worktree remove --force "$pintree"' EXIT
mkdir -p "$pintree/tools/wire-compat"
cp -R "$here/Cargo.toml" "$here/Cargo.lock" "$here/src" "$pintree/tools/wire-compat/"

build() { # TREE SIDE -> path of the harness binary
    CARGO_TARGET_DIR=$work/target-$2 cargo build -q --locked \
        --manifest-path "$1/tools/wire-compat/Cargo.toml" >&2
    echo "$work/target-$2/debug/wire-compat"
}
pinned=$(build "$pintree" pinned)

if [ "$mode" = regen ]; then
    rm -rf "$fixtures"
    "$pinned" emit "$fixtures" "$pin"
    "$pinned" check "$fixtures"
    exit 0
fi
[ "$mode" = check ] || { echo "unknown mode $mode" >&2; exit 2; }
candidate=$(build "$root" candidate)
"$candidate" emit "$work/from-candidate" candidate
"$pinned" emit "$work/from-pinned" "$pin"
echo "== pinned parsers, candidate data"
"$pinned" check "$work/from-candidate"
echo "== candidate parsers, pinned data"
"$candidate" check "$work/from-pinned"
echo "== candidate parsers, checked-in fixtures"
"$candidate" check "$fixtures"
# Wire 3 is unchanged here, so both trees emit the same bytes as the checked-in fixtures.
# A wire change turns this into the expected refusals instead.
for f in "$fixtures"/*.hex; do
    name=$(basename "$f")
    cmp -s "$f" "$work/from-candidate/$name" || { echo "candidate $name differs from the fixture" >&2; exit 1; }
    cmp -s "$f" "$work/from-pinned/$name" || { echo "pinned $name differs from the fixture" >&2; exit 1; }
done
echo "wire-compat: all cases accepted, emitted bytes equal the fixtures"
