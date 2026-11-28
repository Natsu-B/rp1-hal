#!/usr/bin/env bash
# Stage the detached fixture without changing the production source tree.
set -euo pipefail
if [[ $# != 1 ]]; then
    echo "usage: $0 NEW_DIRECTORY" >&2
    exit 2
fi
repo=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
mkdir -- "$1"
stage=$(cd "$1" && pwd)
mkdir "$stage"/{source,harness}
git -C "$repo" archive HEAD | tar -x -C "$stage/source"
(
    cd "$stage/source"
    GIT_CEILING_DIRECTORIES=$stage git apply lab/spi-tail/detached.patch
    cp lab/spi-tail/harness/* "$stage/harness/"
    cp lab/verify-irq.py "$stage/harness/verify_irq.py"
)
(cd "$stage/harness" && sha256sum -- * > SHA256SUMS)
