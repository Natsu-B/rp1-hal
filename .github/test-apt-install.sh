#!/usr/bin/env bash
# Run apt-install.sh against stub dpkg-query, apt-get and apt-cache: no network, no root.
set -euo pipefail
script=$(cd "$(dirname "$0")" && pwd)/apt-install.sh
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The stubs read the scenario from files in $STATE:
#   installed       packages dpkg-query reports as installed
#   update-fails    number of updates that still fail (decremented by each failing update)
#   candidates      "always", "never" or "fallback" (only once the fallback source exists)
mkdir -p "$work/bin"
cat > "$work/bin/dpkg-query" <<'EOF'
#!/usr/bin/env bash
grep -qxF "${!#}" "$STATE/installed" && printf installed || exit 1
EOF
cat > "$work/bin/apt-cache" <<'EOF'
#!/usr/bin/env bash
case $(cat "$STATE/candidates") in
  always) c=1.0 ;;
  fallback) [ -f "$APT_INSTALL_ROOT/etc/apt/sources.list.d/ci-ubuntu-archive.sources" ] && c=1.0 || c='(none)' ;;
  *) c='(none)' ;;
esac
printf '%s:\n  Installed: (none)\n  Candidate: %s\n' "${!#}" "$c"
EOF
cat > "$work/bin/apt-get" <<'EOF'
#!/usr/bin/env bash
echo "apt-get $*" >> "$STATE/log"
case " $* " in
  *" update "*)
    n=$(cat "$STATE/update-fails")
    if ((n > 0)); then echo $((n - 1)) > "$STATE/update-fails"; exit 100; fi
    touch "$APT_INSTALL_ROOT/var/lib/apt/lists/fetched" ;;
  *" indextargets "*) echo "https://packages.example/prod resolute" ;;
esac
EOF
chmod +x "$work/bin/"*

failures=0
# run NAME EXPECTED_STATUS INSTALLED UPDATE_FAILS CANDIDATES KEYRING
run() {
  local name=$1 expected=$2 status=0
  export STATE=$work/$name APT_INSTALL_ROOT=$work/$name/root
  mkdir -p "$STATE" "$APT_INSTALL_ROOT"/{etc/apt/sources.list.d,var/lib/apt/lists,usr/share/keyrings}
  printf '%s\n' $3 > "$STATE/installed"
  echo "$4" > "$STATE/update-fails"
  echo "$5" > "$STATE/candidates"
  echo VERSION_CODENAME=resolute > "$APT_INSTALL_ROOT/etc/os-release"
  printf 'http://regional.example/ubuntu/\tpriority:1\n' > "$APT_INSTALL_ROOT/etc/apt/apt-mirrors.txt"
  [ "$6" = no ] || touch "$APT_INSTALL_ROOT/usr/share/keyrings/ubuntu-archive-keyring.gpg"
  touch "$STATE/log"
  PATH=$work/bin:$PATH APT_INSTALL_SUDO= APT_INSTALL_BACKOFF=0 "$script" dtc binutils \
    > "$STATE/out" 2>&1 || status=$?
  if [ "$status" != "$expected" ]; then
    echo "FAIL $name: exit $status, expected $expected"; sed 's/^/  /' "$STATE/out"
    failures=$((failures + 1))
  fi
}
check() {
  if ! eval "$2"; then echo "FAIL $1: $2"; sed 's/^/  /' "$STATE/out"; failures=$((failures + 1)); fi
}

run installed 0 "dtc binutils" 0 never yes
check installed '! grep -qw update "$STATE/log"'

run plain 0 "dtc" 0 always yes
check plain 'grep -q "apt-get .* update --error-on=any" "$STATE/log"'
check plain 'grep -q "install -y binutils$" "$STATE/log"'

# A failed update is retried, and the retry adds the Azure mirror to the runner's list.
run update-fails 0 "" 2 always yes
check update-fails '[ $(grep -cw update "$STATE/log") = 3 ]'
check update-fails 'grep -qF azure.archive.ubuntu.com "$APT_INSTALL_ROOT/etc/apt/apt-mirrors.txt"'

# A runner without an Ubuntu archive source: the update succeeds, no candidate exists, the
# script lists the sources, adds its own and clears the lists before the retry.
run no-source 0 "" 0 fallback yes
s=$APT_INSTALL_ROOT/etc/apt/sources.list.d/ci-ubuntu-archive.sources
check no-source 'grep -qx "Suites: resolute resolute-updates resolute-security" "$s"'
check no-source 'grep -qx "URIs: mirror+file:/etc/apt/ci-ubuntu-mirrors.txt" "$s"'
check no-source 'grep -qx "Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg" "$s"'
check no-source 'grep -q "no install candidate after update: dtc binutils" "$STATE/out"'
check no-source 'grep -q "https://packages.example/prod resolute" "$STATE/out"'
check no-source '[ $(grep -cw update "$STATE/log") = 2 ]'

# Without the archive key no source is added, and the step fails after the last attempt.
run no-key 1 "" 0 fallback no
check no-key '[ ! -e "$APT_INSTALL_ROOT/etc/apt/sources.list.d/ci-ubuntu-archive.sources" ]'
check no-key '[ $(grep -cw update "$STATE/log") = 4 ]'
check no-key 'grep -q "::error::cannot install: dtc binutils" "$STATE/out"'
check no-key '! grep -q "install -y" "$STATE/log"'

# A package that no source provides fails the step.
run never 1 "" 0 never yes
check never 'grep -q "::error::cannot install" "$STATE/out"'

[ $failures = 0 ] && echo "apt-install.sh: all cases pass" || exit 1
