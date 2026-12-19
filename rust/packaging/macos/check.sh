#!/bin/bash
# Checks the macOS package; fails on the first check that fails.
# Usage: check.sh <out dir> <dmg> <notarized: yes|no>
#  - the app and the app inside the mounted dmg: signature valid (deep, strict); when notarized, its ticket stapled
#    and Gatekeeper accepting it as a notarized Developer ID app; the dmg's ticket and Gatekeeper's verdict on it;
#  - the bundle's layout (programs in MacOS, everything else in Resources) and Info.plist's identity;
#  - the packaged app started --headless on a temp data folder: listening, api.json, /v1/info answering with the
#    token, the packaged turbodl and ffmpeg running, and SIGTERM ending it with exit code 0.
set -euo pipefail

out="$1"
dmg="$2"
notarized="$3"
app="$out/TurboDL.app"

step() { echo "== $*"; }
fail() {
  echo "FAILED: $*" >&2
  exit 1
}

# spctl's verdict on a file must be "accepted" as a notarized Developer ID one
gatekeeper() {
  local target="$1" verdict
  shift
  verdict="$(spctl --assess "$@" --verbose=4 "$target" 2>&1)" || fail "Gatekeeper on $target: $verdict"
  echo "$verdict"
  case "$verdict" in
    *"source=Notarized Developer ID"*) ;;
    *) fail "Gatekeeper on $target: not a notarized Developer ID" ;;
  esac
}

checks_on() {
  local target="$1"
  codesign --verify --deep --strict --verbose=2 "$target" || fail "codesign --verify $target"
  if [ "$notarized" = yes ]; then
    xcrun stapler validate "$target" || fail "stapler validate $target"
    gatekeeper "$target" --type execute
  fi
}

step "layout and Info.plist"
for file in MacOS/turbodl-app MacOS/turbodl MacOS/ffmpeg Resources/icon.icns Resources/extension/manifest.json \
  Resources/ffmpeg.LICENSE Resources/ffmpeg.README Resources/LICENSE.NotoSansSymbols2.txt Info.plist; do
  [ -e "$app/Contents/$file" ] || fail "missing Contents/$file"
done
[ "$(ls "$app/Contents/MacOS" | sort | tr '\n' ' ')" = "ffmpeg turbodl turbodl-app " ] || fail "only the programs belong in Contents/MacOS"
[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Contents/Info.plist")" = com.turbodl.app ] || fail "bundle id"
[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")" = turbodl-app ] || fail "executable"

step "signature, ticket, Gatekeeper: the app"
checks_on "$app"
step "the dmg"
if [ "$notarized" = yes ]; then
  xcrun stapler validate "$dmg" || fail "stapler validate $dmg"
  gatekeeper "$dmg" --type open --context context:primary-signature
fi
mnt="$(mktemp -d)"
hdiutil attach -nobrowse -readonly -mountpoint "$mnt" "$dmg" > /dev/null
trap 'hdiutil detach "$mnt" > /dev/null 2>&1 || true' EXIT
[ -L "$mnt/Applications" ] || fail "the dmg has no Applications link"
step "the app inside the dmg"
checks_on "$mnt/TurboDL.app"

step "the packaged app, --headless on a temp data folder"
bin="$mnt/TurboDL.app/Contents/MacOS"
"$bin/turbodl" --version
"$bin/ffmpeg" -hide_banner -version | head -1
data="$(mktemp -d)"
TURBODL_USER_DATA="$data" "$bin/turbodl-app" --headless --port 0 > "$data.out" 2> "$data.err" &
pid=$!
for _ in $(seq 1 60); do
  grep -q "listening on" "$data.out" && [ -s "$data/api.json" ] && break
  kill -0 "$pid" 2> /dev/null || break
  sleep 0.5
done
cat "$data.out" "$data.err"
kill -0 "$pid" 2> /dev/null || fail "the app is not running"
api_port="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["port"])' "$data/api.json")"
token="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["token"])' "$data/api.json")"
info="$(curl -fsS -H "Authorization: Bearer $token" "http://127.0.0.1:$api_port/v1/info")" || fail "/v1/info"
echo "/v1/info: $info"
kill -TERM "$pid"
code=0
wait "$pid" || code=$?
[ "$code" = 0 ] || fail "exit code $code after SIGTERM"
echo "All checks passed."
