#!/bin/bash
# Run as root inside a bare Ubuntu 22.04 container (never on a real system): the Electron TurboDL's .deb (0.13.0),
# started under Xvfb on its data folder, then this package installed over it while it runs.
#  - while Electron runs (its SingletonSocket answers): the installed app, started as an installed run (no
#    TURBODL_USER_DATA, so the folder is ~/.config/TurboDL), refuses to start (D10) and leaves the folder as it was:
#    no marker, no electron-backup, settings.json, state.json and the browser launchers unchanged;
#  - once Electron is gone (killed, its SingletonSocket link left behind): the same start takes the folder over (marker, electron-backup, Electron's launchers
#    gone, any browser manifest naming /opt/TurboDL/turbodl-app) and ends cleanly on SIGTERM.
# Usage: check-live-electron.sh <electron deb> <new deb>
set -euo pipefail
old="$1"
new="$2"
export DEBIAN_FRONTEND=noninteractive

fail() {
  echo "FAILED: $*" >&2
  exit 1
}

echo "::group::the Electron package, xvfb, python3"
apt-get update -qq
apt-get install -y -q --no-install-recommends "$old" xvfb python3-minimal
echo "::endgroup::"
Xvfb :99 -screen 0 1280x800x24 > /dev/null 2>&1 &
export DISPLAY=:99
sleep 2

data="$HOME/.config/TurboDL"
socket="$data/SingletonSocket"
answers() {
  python3 -c 'import socket,sys;s=socket.socket(socket.AF_UNIX);s.connect(sys.argv[1])' "$socket" 2> /dev/null
}
/opt/TurboDL/turbodl-app --no-sandbox > /tmp/electron.log 2>&1 &
electron=$!
for _ in $(seq 1 90); do
  answers && break
  sleep 1
done
answers || { tail -20 /tmp/electron.log; fail "Electron's SingletonSocket doesn't answer"; }
# its first writes (settings, the api file, the browser launchers)
sleep 5
echo "Electron's data folder: $(ls "$data" | tr '\n' ' ')"

echo "::group::this package over the running Electron"
apt-get install -y -q --no-install-recommends "$new"
echo "::endgroup::"
kill -0 "$electron" || fail "Electron stopped during the upgrade"
answers || fail "Electron's SingletonSocket stopped answering during the upgrade"

snapshot() {
  (cd "$data" && sha256sum settings.json state.json 2> /dev/null; ls -A native-host bin 2> /dev/null) || true
}
before="$(snapshot)"
echo "::group::the installed app beside the running Electron"
set +e
timeout 60 /opt/TurboDL/turbodl-app --headless --port 0 > /tmp/refused.out 2> /tmp/refused.err
code=$?
set -e
cat /tmp/refused.out /tmp/refused.err
echo "::endgroup::"
[ "$code" = 1 ] || fail "the installed app beside Electron exited $code, not 1"
grep -q "The old TurboDL is still running" /tmp/refused.err || fail "it didn't say the old TurboDL is still running"
[ ! -e "$data/rust-migrated.json" ] || fail "it took the folder over (rust-migrated.json)"
[ ! -e "$data/electron-backup" ] || fail "it made electron-backup"
[ "$(snapshot)" = "$before" ] || fail "the data folder changed: $(snapshot)"
kill -0 "$electron" || fail "Electron stopped"
answers || fail "Electron's SingletonSocket stopped answering"

echo "::group::Electron quits, then the installed app takes the folder over"
# it may not end on SIGTERM here; killed, it leaves its SingletonSocket link behind with nothing listening
kill -TERM "$electron"
for _ in $(seq 1 15); do
  kill -0 "$electron" 2> /dev/null || break
  sleep 1
done
kill -KILL "$electron" 2> /dev/null || true
wait "$electron" 2> /dev/null || true
answers && fail "Electron's SingletonSocket still answers"
had_launcher=no
[ -e "$data/native-host/turbodl-host.sh" ] && had_launcher=yes
/opt/TurboDL/turbodl-app --headless --port 0 > /tmp/app.out 2> /tmp/app.err &
app=$!
for _ in $(seq 1 60); do
  grep -q '^listening on' /tmp/app.out && break
  kill -0 "$app" 2> /dev/null || break
  sleep 1
done
cat /tmp/app.out /tmp/app.err
echo "::endgroup::"
grep -q '^listening on' /tmp/app.out || fail "the installed app didn't start after Electron quit"
[ -e "$data/rust-migrated.json" ] || fail "no rust-migrated.json"
[ -d "$data/electron-backup" ] || fail "no electron-backup"
if [ "$had_launcher" = yes ] && [ -e "$data/native-host/turbodl-host.sh" ]; then
  fail "Electron's browser launcher is still there"
fi
found=0
for manifest in "$HOME"/.config/*/NativeMessagingHosts/com.turbodl.host.json "$HOME"/.mozilla/native-messaging-hosts/com.turbodl.host.json; do
  [ -e "$manifest" ] || continue
  found=$((found + 1))
  grep -q '"path": *"/opt/TurboDL/turbodl-app"' "$manifest" || fail "$manifest names another program: $(cat "$manifest")"
done
# (a bare container has no browser folders: none may be there)
echo "browser manifests, each naming /opt/TurboDL/turbodl-app: $found"
kill -TERM "$app"
set +e
wait "$app"
code=$?
set -e
[ "$code" = 0 ] || fail "the installed app ended $code on SIGTERM"
echo "All checks passed."
