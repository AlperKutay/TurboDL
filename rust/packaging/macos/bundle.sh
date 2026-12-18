#!/bin/bash
# Builds TurboDL.app from the release build.
# Usage: bundle.sh <version> <out dir> <arm64|x86_64>, run from the checkout's root after `cargo build --release -p turbodl-app`,
# `pnpm install` (ffmpeg-static) and the extension's build. Code goes in Contents/MacOS, everything else in
# Contents/Resources (codesign would sign other files in MacOS as code, into extended attributes a dmg can lose).
set -euo pipefail

version="$1"
out="$2"
arch="$3"
here="$(cd "$(dirname "$0")" && pwd)"
app="$out/TurboDL.app"

rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

cp rust/target/release/turbodl-app rust/target/release/turbodl "$app/Contents/MacOS/"
cp node_modules/ffmpeg-static/ffmpeg "$app/Contents/MacOS/ffmpeg"
chmod +x "$app/Contents/MacOS/"*
# ffmpeg-static fetches the build for the machine's CPU: every program must be for the package's
for program in "$app/Contents/MacOS/"*; do
  archs="$(lipo -archs "$program")"
  if [ "$archs" != "$arch" ]; then
    echo "$program is for $archs, not $arch" >&2
    exit 1
  fi
done
cp -R apps/extension/dist "$app/Contents/Resources/extension"
# ffmpeg-static only warns when it could not fetch these: the package must not ship without them
cp node_modules/ffmpeg-static/ffmpeg.LICENSE node_modules/ffmpeg-static/ffmpeg.README "$app/Contents/Resources/"
cp rust/crates/app/assets/fonts/OFL.txt "$app/Contents/Resources/LICENSE.NotoSansSymbols2.txt"

sed "s/@VERSION@/$version/g" "$here/Info.plist.in" > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
printf 'APPL????' > "$app/Contents/PkgInfo"

# the icon: every size iconutil wants, from the 1024 px PNG
iconset="$(mktemp -d)/icon.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$here/icon-1024.png" --out "$iconset/icon_${size}x${size}.png" > /dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$here/icon-1024.png" --out "$iconset/icon_${size}x${size}@2x.png" > /dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/icon.icns"

echo "Built $app:"
find "$app" -maxdepth 3 | sed "s|^$out/||"
