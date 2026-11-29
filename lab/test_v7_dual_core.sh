#!/bin/sh
set -eu
lab=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cp "$lab/ping/v7-dual-core.sh" "$scratch/"

cat >"$scratch/linux-ping" <<'EOF'
#!/bin/sh
printf 'ping %s\n' "$*"
exit "${PING_RC:-0}"
EOF
cat >"$scratch/linux-status" <<'EOF'
#!/bin/sh
printf 'status %s\n' "$*"
EOF
chmod +x "$scratch/linux-ping" "$scratch/linux-status"

gate=$scratch/v7-dual-core.sh
test "$("$gate")" = 'ping 1000
ping --channel
status --health 2200'
test "$("$gate" --legacy)" = 'ping --legacy 1000
ping --legacy --channel
status --health 2200'

rc=0
result=$(PING_RC=1 "$gate") || rc=$?
test "$rc" = 1
test "$result" = 'ping 1000'
