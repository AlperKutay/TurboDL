#!/bin/bash
# Downloads appimagetool and the AppImage runtime it embeds, both pinned to a dated release and checked against
# their SHA-256 (GitHub's asset digests), into <dir>/appimagetool and <dir>/runtime-x86_64.
# Usage: fetch-appimagetool.sh <dir>
set -euo pipefail

dir="$1"
TOOL_URL="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"
TOOL_SHA256="ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"
RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64"
RUNTIME_SHA256="2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"

mkdir -p "$dir"
get() {
  local url="$1" sha="$2" file="$3"
  curl -fsSL --retry 3 -o "$file" "$url"
  echo "$sha  $file" | sha256sum -c - || {
    echo "SHA-256 mismatch for $url" >&2
    exit 1
  }
}
get "$TOOL_URL" "$TOOL_SHA256" "$dir/appimagetool"
get "$RUNTIME_URL" "$RUNTIME_SHA256" "$dir/runtime-x86_64"
chmod +x "$dir/appimagetool"
