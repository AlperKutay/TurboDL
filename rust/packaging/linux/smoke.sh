#!/bin/bash
# The packaged app's smoke test (the Rust version of apps/desktop/scripts/smoke-packaged.mjs); fails on the first
# failed check. Needs python3 (a local web server) and curl.
# Usage: smoke.sh <app program> <turbodl program> <ffmpeg program>
#  - the app --headless on a temp data folder: "listening on", api.json, /v1/info answering with its token;
#  - the packaged ffmpeg: makes a 2-segment HLS stream (MPEG-TS) and joins it from http://localhost (the demuxer loads
#    glibc's gconv modules, the hostname its NSS modules: ffmpeg-static's Linux build crashed on both);
#  - `turbodl get` of that stream through the app: TurboDL reads the playlist, downloads the segments and joins them
#    with its ffmpeg into a playable file;
#  - SIGTERM ends the app with exit code 0.
set -euo pipefail

app="$1"
cli="$2"
ffmpeg="$3"

fail() {
  echo "FAILED: $*" >&2
  exit 1
}

work="$(mktemp -d)"
data="$work/data"
served="$work/served"
downloads="$work/downloads"
mkdir -p "$data" "$served" "$downloads"
pids=()
cleanup() {
  for pid in "${pids[@]}"; do kill "$pid" 2> /dev/null || true; done
  rm -rf "$work"
}
trap cleanup EXIT

echo "== the app, --headless on $data"
TURBODL_USER_DATA="$data" "$app" --headless --port 0 > "$work/app.out" 2> "$work/app.err" &
app_pid=$!
pids+=("$app_pid")
for _ in $(seq 1 60); do
  grep -q "listening on" "$work/app.out" && [ -s "$data/api.json" ] && break
  kill -0 "$app_pid" 2> /dev/null || break
  sleep 0.5
done
cat "$work/app.out" "$work/app.err"
kill -0 "$app_pid" 2> /dev/null || fail "the app is not running"
grep -q "listening on" "$work/app.out" || fail "no listening line"
port="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["port"])' "$data/api.json")"
token="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["token"])' "$data/api.json")"
info="$(curl -fsS -H "Authorization: Bearer $token" "http://127.0.0.1:$port/v1/info")" || fail "/v1/info"
echo "/v1/info: $info"
"$cli" --version

echo "== ffmpeg: an HLS stream made, served and joined from http://localhost"
"$ffmpeg" -hide_banner -version | head -1
(cd "$served" && "$ffmpeg" -hide_banner -loglevel error -nostdin -y \
  -f lavfi -i testsrc=size=320x240:rate=25 -f lavfi -i sine=frequency=440:sample_rate=44100 -t 2 \
  -c:v libx264 -preset ultrafast -pix_fmt yuv420p -g 25 -c:a aac \
  -f hls -hls_time 1 -hls_playlist_type vod -hls_segment_filename 'sample%d.ts' sample.m3u8) || fail "ffmpeg made no HLS"
[ "$(ls "$served"/*.ts | wc -l)" -ge 2 ] || fail "fewer than 2 segments"
web_port="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')"
python3 -m http.server "$web_port" --bind 127.0.0.1 --directory "$served" > /dev/null 2>&1 &
pids+=("$!")
for _ in $(seq 1 20); do curl -fsS -o /dev/null "http://127.0.0.1:$web_port/sample.m3u8" && break; sleep 0.25; done
"$ffmpeg" -hide_banner -loglevel error -nostdin -y -i "http://localhost:$web_port/sample.m3u8" -c copy "$work/direct.mp4" ||
  fail "ffmpeg could not join the stream from http://localhost"
[ -s "$work/direct.mp4" ] || fail "ffmpeg wrote nothing"

echo "== turbodl get of the stream, through the app"
TURBODL_USER_DATA="$data" "$cli" get -d "$downloads" "http://127.0.0.1:$web_port/sample.m3u8" || fail "turbodl get"
ls -l "$downloads"
file="$(find "$downloads" -type f -name '*.mp4' | head -1)"
[ -n "$file" ] || fail "no .mp4 in $downloads"
"$ffmpeg" -hide_banner -loglevel error -nostdin -i "$file" -f null - || fail "the joined file doesn't play"
streams="$("$ffmpeg" -hide_banner -nostdin -i "$file" 2>&1 | grep -c 'Stream #' || true)"
[ "$streams" -ge 2 ] || fail "the joined file has $streams streams, not video and audio"

echo "== SIGTERM"
kill -TERM "$app_pid"
code=0
wait "$app_pid" || code=$?
[ "$code" = 0 ] || fail "exit code $code after SIGTERM"
echo "Smoke test passed."
