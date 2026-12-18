#!/bin/bash
# Run as root inside a bare distribution container (never on a real system): the Electron TurboDL's .deb (0.13.0),
# then this package over it, then its removal. Fails on the first failed check.
# Usage: check-upgrade.sh <electron deb> <new deb>
#  - after the upgrade: /usr/bin/turbodl-app resolves to /opt/TurboDL/turbodl-app (Electron's postrm removed the
#    alternative after the new files were unpacked; postinst put it back); nothing of Electron's is left in /opt/TurboDL
#    (chrome-sandbox, resources/, its libraries); `dpkg -L turbodl` lists only this package's files;
#  - after `apt-get remove`: no /opt/TurboDL, no /usr/bin/turbodl-app, no alternative, no warning from the scripts;
#  - the user's data (~/.config/TurboDL, seeded as the Electron app leaves it) byte-equal after both.
# A failed apt-get ends the script (errexit and pipefail).
set -euo pipefail
old="$1"
new="$2"
export DEBIAN_FRONTEND=noninteractive

fail() {
  echo "FAILED: $*" >&2
  exit 1
}

echo "::group::the Electron package"
apt-get update -qq
apt-get install -y -q --no-install-recommends "$old" || fail "installing the Electron package"
echo "::endgroup::"
[ -e /opt/TurboDL/chrome-sandbox ] || fail "the Electron package did not install as expected"
[ "$(readlink -f /usr/bin/turbodl-app)" = /opt/TurboDL/turbodl-app ] || fail "Electron's /usr/bin/turbodl-app"
# the user's data folder, as the Electron app leaves it: packages never touch it
data="$HOME/.config/TurboDL"
mkdir -p "$data"
printf '{"baseDir":"/root/Downloads/TurboDL","maxConnections":8}\n' > "$data/settings.json"
printf '{"version":1,"downloads":[]}\n' > "$data/state.json"
sums="$(cd "$data" && sha256sum settings.json state.json)"
data_kept() {
  [ "$(cd "$data" && sha256sum settings.json state.json 2> /dev/null)" = "$sums" ] || fail "the data folder changed $1"
}

echo "::group::this package over it"
apt-get install -y -q --no-install-recommends "$new" 2>&1 | tee /tmp/upgrade.log
echo "::endgroup::"
dpkg -s turbodl | grep -E '^(Status|Version):'
[ "$(readlink -f /usr/bin/turbodl-app)" = /opt/TurboDL/turbodl-app ] || fail "/usr/bin/turbodl-app after the upgrade"
[ -x /opt/TurboDL/turbodl-app ] || fail "no /opt/TurboDL/turbodl-app"
echo "/opt/TurboDL: $(ls /opt/TurboDL | tr '\n' ' ')"
expected="LICENSE.NotoSansSymbols2.txt LICENSE.ffmpeg.txt extension ffmpeg ffmpeg.LICENSE turbodl turbodl-app "
[ "$(ls /opt/TurboDL | sort | tr '\n' ' ')" = "$expected" ] || fail "/opt/TurboDL holds more than this package's files"
outside="$(dpkg -L turbodl | grep -vE '^/(\.|opt|opt/TurboDL(/.*)?|usr|usr/share|usr/share/applications(/turbodl-app\.desktop)?|usr/share/icons(/hicolor(/512x512(/apps(/turbodl-app\.png)?)?)?)?|usr/share/doc(/turbodl(/copyright)?)?)$' || true)"
[ -z "$outside" ] || fail "unexpected files in the package: $outside"
/opt/TurboDL/turbodl --version
data_kept "with the upgrade"

echo "::group::apt-get remove turbodl"
apt-get remove -y -q turbodl 2>&1 | tee /tmp/remove.log
echo "::endgroup::"
[ ! -e /opt/TurboDL ] || fail "/opt/TurboDL is left: $(ls -A /opt/TurboDL)"
[ ! -e /usr/bin/turbodl-app ] && [ ! -L /usr/bin/turbodl-app ] || fail "/usr/bin/turbodl-app is left"
if update-alternatives --list turbodl-app > /dev/null 2>&1; then fail "the alternative is left"; fi
if grep -iE 'update-alternatives: (warning|error)' /tmp/remove.log; then fail "the removal warned"; fi
data_kept "with the removal"
echo "All checks passed."
