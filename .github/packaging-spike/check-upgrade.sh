#!/bin/bash
# Packaging spike, run inside a bare distribution container: the Electron app's .deb (0.13.0), then the Rust one over
# it (its postrm runs after the new files are unpacked), then removal. Prints what is left at each step.
# Usage: check-upgrade.sh <electron deb> <rust deb>
set -u
old="$1"
new="$2"
export DEBIAN_FRONTEND=noninteractive

state() {
  echo "== $1"
  echo "/usr/bin/turbodl-app -> $(readlink -f /usr/bin/turbodl-app 2> /dev/null || echo missing)"
  update-alternatives --display turbodl-app 2>&1 | head -3
  echo "/opt/TurboDL:"
  ls /opt/TurboDL 2>&1 | sed 's/^/  /'
  ls /etc/apparmor.d/turbodl-app 2>&1
  dpkg -s turbodl 2>&1 | grep -E '^(Status|Version):'
}

echo "::group::install the Electron package"
apt-get update -qq
apt-get install -y -q --no-install-recommends "$old"
echo "::endgroup::"
state "after the Electron package"

echo "::group::install the Rust package over it"
apt-get install -y -q --no-install-recommends "$new"
echo "install exit code $?"
echo "::endgroup::"
state "after the upgrade"
echo "files of the package:"
dpkg -L turbodl | sed 's/^/  /'
echo "leftovers of the Electron app: $(ls -d /opt/TurboDL/resources /opt/TurboDL/chrome-sandbox /opt/TurboDL/*.so 2> /dev/null | tr '\n' ' ')"
/opt/TurboDL/turbodl --version

echo "::group::apt-get remove turbodl"
apt-get remove -y -q turbodl
echo "remove exit code $?"
echo "::endgroup::"
state "after removal"
