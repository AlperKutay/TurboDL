#!/bin/bash
# Signs TurboDL.app, has Apple notarize it, and builds TurboDL-<version>-<arch>.dmg around it.
# Usage: package.sh <version> <out dir> <arm64|x64>, after bundle.sh made <out dir>/TurboDL.app.
#
# With the Developer ID certificate (MAC_CERT_P12: the .p12 in base64, MAC_CERT_PASSWORD) the programs are signed with
# the hardened runtime (no entitlements needed), in a keychain of this script's own, deleted when it ends. With
# Apple's API key too (APPLE_API_KEY_P8, APPLE_API_KEY_ID, APPLE_API_ISSUER) it is notarized in this order:
#   1. the app, zipped, notarized; its ticket stapled to the app (so the app inside the dmg carries it);
#   2. the dmg made from that app, signed, notarized, its ticket stapled.
# Without the certificate the app is signed ad hoc and nothing is notarized (as the Electron app's local builds).
# Never prints a secret.
set -euo pipefail

version="$1"
out="$2"
arch="$3"
app="$out/TurboDL.app"
dmg="$out/TurboDL-$version-$arch.dmg"
work="$(mktemp -d)"
keychain=""

cleanup() {
  if [ -n "$keychain" ]; then
    security delete-keychain "$keychain" > /dev/null 2>&1 || true
  fi
  rm -rf "$work"
}
trap cleanup EXIT

: "${MAC_CERT_P12:=}" "${MAC_CERT_PASSWORD:=}" "${APPLE_API_KEY_P8:=}" "${APPLE_API_KEY_ID:=}" "${APPLE_API_ISSUER:=}"

# --- sign ---
if [ -n "$MAC_CERT_P12" ] && [ -n "$MAC_CERT_PASSWORD" ]; then
  keychain="$work/turbodl-signing.keychain-db"
  keychain_password="$(openssl rand -hex 24)"
  security create-keychain -p "$keychain_password" "$keychain"
  security set-keychain-settings -lut 21600 "$keychain"
  security unlock-keychain -p "$keychain_password" "$keychain"
  printf '%s' "$MAC_CERT_P12" | base64 -D > "$work/cert.p12"
  security import "$work/cert.p12" -k "$keychain" -P "$MAC_CERT_PASSWORD" -T /usr/bin/codesign > /dev/null
  rm -f "$work/cert.p12"
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$keychain_password" "$keychain" > /dev/null
  # shellcheck disable=SC2046
  security list-keychains -d user -s "$keychain" $(security list-keychains -d user | tr -d '"')
  line="$(security find-identity -v -p codesigning "$keychain" | grep 'Developer ID Application' | head -1)"
  identity="$(echo "$line" | awk '{print $2}')"
  if [ -z "$identity" ]; then
    echo "The certificate holds no Developer ID Application identity" >&2
    exit 1
  fi
  echo "Signing with $(echo "$line" | sed 's/^[^"]*"//; s/"$//')"
  sign() { codesign --force --timestamp --options runtime --keychain "$keychain" --sign "$identity" "$@"; }
  developer_id=yes
else
  echo "No certificate (MAC_CERT_P12, MAC_CERT_PASSWORD): signing ad hoc, not notarizing"
  sign() { codesign --force --sign - "$@"; }
  developer_id=no
fi
# inside out: the programs next to the app's own, then the bundle (which signs turbodl-app and seals Resources)
sign --identifier com.turbodl.app.ffmpeg "$app/Contents/MacOS/ffmpeg"
sign --identifier com.turbodl.app.turbodl "$app/Contents/MacOS/turbodl"
sign "$app"
codesign -dvv "$app" 2>&1 | grep -E '^(Identifier|Format|Authority|TeamIdentifier|CodeDirectory)'

notarize=no
if [ "$developer_id" = yes ] && [ -n "$APPLE_API_KEY_P8" ] && [ -n "$APPLE_API_KEY_ID" ] && [ -n "$APPLE_API_ISSUER" ]; then
  notarize=yes
  printf '%s' "$APPLE_API_KEY_P8" > "$work/AuthKey.p8"
elif [ "$developer_id" = yes ]; then
  echo "No notarization key (APPLE_API_KEY_P8, APPLE_API_KEY_ID, APPLE_API_ISSUER): signed, not notarized"
fi

# Submits a file and waits; prints Apple's log; fails unless it was accepted.
notarize_file() {
  local file="$1" result id status
  SECONDS=0
  result="$(xcrun notarytool submit "$file" --key "$work/AuthKey.p8" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER" --wait --output-format json)" || true
  id="$(printf '%s' "$result" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("id",""))' 2> /dev/null || true)"
  status="$(printf '%s' "$result" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("status",""))' 2> /dev/null || true)"
  echo "Notarization of $(basename "$file"): ${status:-no answer} in ${SECONDS}s"
  if [ -n "$id" ]; then
    xcrun notarytool log "$id" --key "$work/AuthKey.p8" --key-id "$APPLE_API_KEY_ID" --issuer "$APPLE_API_ISSUER" || true
  else
    echo "$result"
  fi
  [ "$status" = "Accepted" ]
}

# --- 1. the app ---
if [ "$notarize" = yes ]; then
  ditto -c -k --keepParent "$app" "$work/TurboDL.zip"
  notarize_file "$work/TurboDL.zip"
  xcrun stapler staple "$app"
fi

# --- 2. the dmg: the app and a link to Applications ---
stage="$work/dmg/TurboDL"
mkdir -p "$stage"
ditto "$app" "$stage/TurboDL.app"
ln -s /Applications "$stage/Applications"
rm -f "$dmg"
hdiutil create -volname TurboDL -srcfolder "$stage" -ov -format UDZO "$dmg"
if [ "$developer_id" = yes ]; then
  codesign --force --timestamp --keychain "$keychain" --sign "$identity" "$dmg"
fi
if [ "$notarize" = yes ]; then
  notarize_file "$dmg"
  xcrun stapler staple "$dmg"
fi
ls -l "$dmg"
# for check.sh: whether the tickets and Gatekeeper's verdict can be checked
echo "$notarize" > "$out/notarized"
echo "notarized=$notarize"
