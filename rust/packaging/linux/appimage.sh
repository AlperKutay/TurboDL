#!/bin/bash
# Builds TurboDL-<version>-x86_64.AppImage with appimagetool.
# Usage: appimage.sh <version> <tools dir> <out dir>, run from the checkout's root after the release build,
# `node scripts/fetch-ffmpeg.mjs`, the extension's build and fetch-appimagetool.sh <tools dir>. The extension goes
# next to the exe (usr/bin/extension), where the app looks for it. appimagetool runs extracted (no FUSE needed to
# build) and embeds the pinned runtime from <tools dir>, never one it would download.
set -euo pipefail

version="$1"
tools="$2"
out="$3"
here="$(cd "$(dirname "$0")" && pwd)"
appdir="$out/TurboDL.AppDir"

rm -rf "$appdir"
mkdir -p "$appdir/usr/bin" "$appdir/usr/share/applications" "$appdir/usr/share/icons/hicolor/512x512/apps"
cp rust/target/release/turbodl-app rust/target/release/turbodl build/ffmpeg-linux/ffmpeg "$appdir/usr/bin/"
chmod +x "$appdir/usr/bin/"*
cp -R apps/extension/dist "$appdir/usr/bin/extension"
cp "$here/LICENSE.ffmpeg.txt" build/ffmpeg-linux/ffmpeg.LICENSE "$appdir/usr/bin/"
cp rust/crates/app/assets/fonts/OFL.txt "$appdir/usr/bin/LICENSE.NotoSansSymbols2.txt"

# the AppImage's own desktop entry starts the program inside it
sed 's|^Exec=.*|Exec=turbodl-app %U|' "$here/turbodl-app.desktop" > "$appdir/turbodl-app.desktop"
cp "$appdir/turbodl-app.desktop" "$appdir/usr/share/applications/"
cp "$here/turbodl-app.png" "$appdir/turbodl-app.png"
cp "$here/turbodl-app.png" "$appdir/usr/share/icons/hicolor/512x512/apps/turbodl-app.png"
ln -s turbodl-app.png "$appdir/.DirIcon"
ln -s usr/bin/turbodl-app "$appdir/AppRun"

image="$out/TurboDL-$version-x86_64.AppImage"
rm -f "$image"
ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 VERSION="$version" "$tools/appimagetool" --runtime-file "$tools/runtime-x86_64" \
  "$appdir" "$image"
rm -rf "$appdir"
ls -l "$image"
