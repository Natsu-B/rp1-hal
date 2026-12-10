#!/usr/bin/env bash
# Install the Ubuntu packages a CI job needs: apt-install.sh PACKAGE...
# Packages already on the runner image need no network. A failed update, or an update after
# which a package has no install candidate, is retried a bounded number of times; a package
# that cannot be installed fails the step.
#
# .github/test-apt-install.sh runs this script against stub apt commands: APT_INSTALL_ROOT
# prefixes every file path and APT_INSTALL_SUDO replaces sudo. CI leaves both unset.
set -euo pipefail
[ $# -gt 0 ] || { echo "usage: $0 PACKAGE..." >&2; exit 2; }
root=${APT_INSTALL_ROOT:-}
read -r -a sudo <<< "${APT_INSTALL_SUDO-sudo}"

missing=()
for package; do
  status=$(dpkg-query -W -f '${db:Status-Status}' "$package" 2>/dev/null) || status=
  [ "$status" = installed ] || missing+=("$package")
done
[ ${#missing[@]} -gt 0 ] || { echo "already installed: $*"; exit 0; }

# A timeout bounds each connection and each stall, not the whole download.
apt=("${sudo[@]}" apt-get -o Acquire::http::Timeout=10 -o Acquire::https::Timeout=10)
mirrors=$root/etc/apt/apt-mirrors.txt
azure=http://azure.archive.ubuntu.com/ubuntu/
canonical=http://archive.ubuntu.com/ubuntu/
fallback_mirrors=$root/etc/apt/ci-ubuntu-mirrors.txt
fallback_source=$root/etc/apt/sources.list.d/ci-ubuntu-archive.sources
keyring=$root/usr/share/keyrings/ubuntu-archive-keyring.gpg

# apt-get update exits 0 when an index cannot be fetched, and some runners come up with no
# Ubuntu archive source at all: either leaves a package without an install candidate, which
# install reports only as "Unable to locate package".
no_candidate() {
  local package candidate
  for package in "${missing[@]}"; do
    candidate=$(apt-cache policy "$package" | awk '$1 == "Candidate:" { print $2 }')
    if [ -z "$candidate" ] || [ "$candidate" = "(none)" ]; then echo "$package"; fi
  done
}

# Add the Ubuntu archive as a source of this script's own, failing over from the mirror of the
# Azure runners to Canonical's, signed by the archive key on the image.
add_fallback_source() {
  [ ! -f "$fallback_source" ] || return 0
  if [ ! -f "$keyring" ]; then
    echo "::warning::no Ubuntu archive keyring at $keyring: no fallback source added"
    return 0
  fi
  local codename
  codename=$(. "$root/etc/os-release" && echo "$VERSION_CODENAME")
  printf '%s\tpriority:1\n%s\tpriority:2\n' "$azure" "$canonical" |
    "${sudo[@]}" tee "$fallback_mirrors" > /dev/null
  printf '%s\n' 'Types: deb' "URIs: mirror+file:${fallback_mirrors#"$root"}" \
    "Suites: $codename $codename-updates $codename-security" 'Components: main universe' \
    "Signed-By: ${keyring#"$root"}" | "${sudo[@]}" tee "$fallback_source"
}

attempts=4
for ((n = 1; ; n++)); do
  if "${apt[@]}" update --error-on=any; then
    unlocated=$(no_candidate)
    if [ -z "$unlocated" ]; then
      "${apt[@]}" install -y "${missing[@]}" && exit 0
      echo "::warning::apt attempt $n of $attempts: install failed: ${missing[*]}"
    else
      echo "::warning::apt attempt $n of $attempts: no install candidate after update:" $unlocated
      echo "configured sources:"
      apt-get indextargets --no-release-info --format '$(SITE) $(RELEASE)' | sort -u
      add_fallback_source
      # A retry fetches every index again instead of trusting lists of the failed update.
      "${sudo[@]}" rm -rf "$root/var/lib/apt/lists/"*
    fi
  else
    echo "::warning::apt attempt $n of $attempts: update failed"
  fi
  if ((n == attempts)); then break; fi
  # Runners in AWS list only their regional mirror and the Canonical servers, so a retry also
  # tries the mirror of the Azure runners. apt verifies its signatures like any other mirror's.
  if [ -f "$mirrors" ] && ! grep -qF "$azure" "$mirrors"; then
    printf '%s\tpriority:4\n' "$azure" | "${sudo[@]}" tee -a "$mirrors"
  fi
  sleep $((n * ${APT_INSTALL_BACKOFF:-20}))
done
echo "::error::cannot install: ${missing[*]}"
exit 1
