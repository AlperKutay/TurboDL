#!/bin/bash
# Run as root inside a bare distribution container (never on a real system: it installs the package): the .deb
# installed with its Depends only (no Recommends) must give a working app. Fails on the first failed check.
# Usage: check-deb.sh <deb> [smoke]
#  - apt installs it; the alternative /usr/bin/turbodl-app points at /opt/TurboDL/turbodl-app; no program misses a
#    library at link time;
#  - the app --headless (temp data folder) listens, writes api.json and ends with exit code 0 on SIGTERM;
#  - with DISPLAY set (the host's Xvfb), the app with its window does the same, still running 8 s later: what it
#    loads at run time (GL, xkbcommon, X11) came with the Depends;
#  - with "smoke", python3 and curl are installed afterwards and smoke.sh runs against the installed programs.
set -euo pipefail
deb="$1"
mode="${2:-}"
here="$(cd "$(dirname "$0")" && pwd)"
export DEBIAN_FRONTEND=noninteractive

fail() {
  echo "FAILED: $*" >&2
  exit 1
}

echo "::group::apt-get install --no-install-recommends $deb"
apt-get update -qq
apt-get install -y -q --no-install-recommends "$deb" || fail "apt-get install"
echo "::endgroup::"
dpkg -s turbodl | grep -E '^(Version|Depends|Recommends):'
[ "$(readlink -f /usr/bin/turbodl-app)" = /opt/TurboDL/turbodl-app ] || fail "/usr/bin/turbodl-app"
for program in /opt/TurboDL/turbodl-app /opt/TurboDL/turbodl /opt/TurboDL/ffmpeg; do
  if ldd "$program" | grep 'not found'; then fail "$program misses libraries"; fi
done
/opt/TurboDL/turbodl --version
/opt/TurboDL/ffmpeg -hide_banner -version | head -1

# Starts the app, waits for "listening on" and api.json (and `settle` seconds more), SIGTERMs it: it must have
# listened, written api.json and still run then, and end with exit 0.
start() {
  local label="$1" settle="$2"
  shift 2
  local data
  data="$(mktemp -d)"
  echo "== $label"
  TURBODL_USER_DATA="$data" /opt/TurboDL/turbodl-app "$@" > "$data.out" 2> "$data.err" &
  local pid=$!
  for _ in $(seq 1 60); do
    grep -q "listening on" "$data.out" && [ -s "$data/api.json" ] && break
    kill -0 "$pid" 2> /dev/null || break
    sleep 0.5
  done
  sleep "$settle"
  local running=no
  if kill -0 "$pid" 2> /dev/null; then
    running=yes
    echo "shared libraries it loaded:"
    grep -oE '/[^ ]+\.so[^ ]*' "/proc/$pid/maps" | sort -u | sed 's/^/  /'
    kill -TERM "$pid"
  fi
  local code=0
  wait "$pid" || code=$?
  cat "$data.out" "$data.err"
  grep -q "listening on" "$data.out" || fail "$label: not listening"
  [ -s "$data/api.json" ] || fail "$label: no api.json"
  [ "$running" = yes ] || fail "$label: not running"
  [ "$code" = 0 ] || fail "$label: exit code $code after SIGTERM"
}

start "headless start" 0 --headless --port 0
if [ -n "${DISPLAY:-}" ]; then
  start "window start on $DISPLAY" 8 --port 0
fi

if [ "$mode" = smoke ]; then
  echo "::group::python3 and curl for the smoke test"
  apt-get install -y -q --no-install-recommends python3 curl > /dev/null
  echo "::endgroup::"
  bash "$here/smoke.sh" /opt/TurboDL/turbodl-app /opt/TurboDL/turbodl /opt/TurboDL/ffmpeg
fi
echo "All checks passed."
