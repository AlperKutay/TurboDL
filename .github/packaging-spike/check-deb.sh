#!/bin/bash
# Packaging spike, run inside a bare distribution container: installs the .deb with its Depends only (no Recommends),
# then starts the app --headless and, on the host's Xvfb (DISPLAY), with its window, and prints what it loaded.
# Usage: check-deb.sh <deb>
set -u
deb="$1"
export DEBIAN_FRONTEND=noninteractive

echo "::group::apt-get install --no-install-recommends $deb"
apt-get update -qq
apt-get install -y -q --no-install-recommends "$deb"
echo "install exit code $?"
echo "::endgroup::"
dpkg -s turbodl | grep -E '^(Version|Depends|Recommends):'

echo "== libraries the dynamic linker can't find (link time)"
for file in /opt/TurboDL/turbodl-app /opt/TurboDL/turbodl /opt/TurboDL/ffmpeg; do
  echo "$file: $(ldd "$file" | grep -c 'not found') missing"
  ldd "$file" | grep 'not found'
done
echo "== ldd /opt/TurboDL/turbodl-app"
ldd /opt/TurboDL/turbodl-app
echo "== versions"
/opt/TurboDL/ffmpeg -hide_banner -version | head -1
/opt/TurboDL/turbodl --version
echo "/usr/bin/turbodl-app -> $(readlink -f /usr/bin/turbodl-app)"

# start, wait for the "listening on" line, list the shared libraries it has mapped, SIGTERM, report the exit code
run() {
  local label="$1"
  shift
  local data
  data="$(mktemp -d)"
  echo "== $label: TURBODL_USER_DATA=$data turbodl-app $*"
  TURBODL_USER_DATA="$data" /opt/TurboDL/turbodl-app "$@" > "$data.out" 2> "$data.err" &
  local pid=$!
  for _ in $(seq 1 30); do
    grep -q "listening on" "$data.out" && break
    kill -0 "$pid" 2> /dev/null || break
    sleep 1
  done
  # a window needs a few seconds more to come up
  sleep "${SETTLE:-0}"
  if kill -0 "$pid" 2> /dev/null; then
    echo "running after start; shared libraries mapped:"
    grep -oE '/[^ ]+\.so[^ ]*' "/proc/$pid/maps" | sort -u | sed 's/^/  /'
    kill -TERM "$pid"
  else
    echo "NOT RUNNING after start"
  fi
  wait "$pid"
  echo "exit code $?"
  echo "-- stdout"
  cat "$data.out"
  echo "-- stderr"
  cat "$data.err"
  echo "-- data folder"
  ls "$data"
}

run "headless start" --headless --port 0
if [ -n "${DISPLAY:-}" ]; then
  SETTLE=8 run "window start on $DISPLAY" --port 0
fi
