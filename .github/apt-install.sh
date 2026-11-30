#!/usr/bin/env bash
# Install the Ubuntu packages a CI job needs: apt-install.sh PACKAGE...
# Packages already on the runner image need no network. An unreachable archive is retried a
# bounded number of times; a package that cannot be installed fails the step.
set -euo pipefail
[ $# -gt 0 ] || { echo "usage: $0 PACKAGE..." >&2; exit 2; }

missing=()
for package; do
  status=$(dpkg-query -W -f '${db:Status-Status}' "$package" 2>/dev/null) || status=
  [ "$status" = installed ] || missing+=("$package")
done
[ ${#missing[@]} -gt 0 ] || { echo "already installed: $*"; exit 0; }

# A timeout bounds each connection and each stall, not the whole download.
apt=(sudo apt-get -o Acquire::http::Timeout=10 -o Acquire::https::Timeout=10)
attempts=4
for ((n = 1; ; n++)); do
  if "${apt[@]}" update && "${apt[@]}" install -y "${missing[@]}"; then exit 0; fi
  echo "::warning::apt attempt $n of $attempts failed: ${missing[*]}"
  if ((n == attempts)); then break; fi
  # Runners in AWS list only their regional mirror and the Canonical servers, so a retry also
  # tries the mirror of the Azure runners. apt verifies its signatures like any other mirror's.
  mirrors=/etc/apt/apt-mirrors.txt
  azure=http://azure.archive.ubuntu.com/ubuntu/
  if [ -f "$mirrors" ] && ! grep -qF "$azure" "$mirrors"; then
    printf '%s\tpriority:4\n' "$azure" | sudo tee -a "$mirrors"
  fi
  sleep $((n * 20))
done
echo "::error::cannot install: ${missing[*]}"
exit 1
