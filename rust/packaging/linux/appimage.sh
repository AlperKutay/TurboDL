#!/bin/bash
# Builds TurboDL-<version>-x86_64.AppImage with appimagetool (draft from the packaging spike, cutover Task 6).
# Usage: appimage.sh <version> <appimagetool> <out dir>, run from the checkout's root after the release build,
# `node scripts/fetch-ffmpeg.mjs`, the extension's build and an icon at <out dir>/turbodl-app.png (512 px).
# The extension goes next to the exe (usr/bin/extension), where the app looks for it.
set -euo pipefail

version="$1"
tool="$2"
out="$3"
here="$(cd "$(dirname "$0")" && pwd)"
appdir="$out/TurboDL.AppDir"

rm -rf "$appdir"
mkdir -p "$appdir/usr/bin" "$appdir/usr/share/applications" "$appdir/usr/share/icons/hicolor/512x512/apps"
cp rust/target/release/turbodl-app rust/target/release/turbodl build/ffmpeg-linux/ffmpeg "$appdir/usr/bin/"
chmod +x "$appdir/usr/bin/"*
cp -R apps/extension/dist "$appdir/usr/bin/extension"
cp .github/rust-preview/LICENSE.ffmpeg.txt "$appdir/usr/bin/"
cp rust/crates/app/assets/fonts/OFL.txt "$appdir/usr/bin/LICENSE.NotoSansSymbols2.txt"

# the AppImage's own desktop entry starts the program inside it
sed 's|^Exec=.*|Exec=turbodl-app %U|' "$here/turbodl-app.desktop" > "$appdir/turbodl-app.desktop"
cp "$appdir/turbodl-app.desktop" "$appdir/usr/share/applications/"
cp "$out/turbodl-app.png" "$appdir/turbodl-app.png"
cp "$out/turbodl-app.png" "$appdir/usr/share/icons/hicolor/512x512/apps/turbodl-app.png"
ln -s turbodl-app.png "$appdir/.DirIcon"
ln -s usr/bin/turbodl-app "$appdir/AppRun"

ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 VERSION="$version" "$tool" "$appdir" "$out/TurboDL-$version-x86_64.AppImage"
ls -l "$out/TurboDL-$version-x86_64.AppImage"
