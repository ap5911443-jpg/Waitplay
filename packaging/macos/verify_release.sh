#!/usr/bin/env bash
# Verifies a release DMG the way a user's Mac will: Developer ID signature, Hardened Runtime on every executable, a stapled
# notarization ticket and a Gatekeeper "accepted" verdict. Fails (non-zero) on anything less.
#
#   bash packaging/macos/verify_release.sh path/to/VibePlay-<version>-<arch>.dmg
set -euo pipefail

DMG="${1:?usage: verify_release.sh <dmg>}"
MNT="$(mktemp -d)"
trap 'hdiutil detach "$MNT" -quiet >/dev/null 2>&1 || true; rmdir "$MNT" 2>/dev/null || true' EXIT

fail() { echo "FAIL: $*" >&2; exit 1; }

codesign --verify --strict --verbose=2 "$DMG" || fail "the DMG is not signed"
if [ "${SIGNING_KIND:-developer-id}" = "self-signed" ]; then
  # a self-signed build has no Developer ID, no Hardened Runtime and no notarization: what can be checked is the signature, and that
  # the updater's key and feed are in place
  hdiutil attach -nobrowse -readonly -mountpoint "$MNT" "$DMG" >/dev/null
  APP="$MNT/VibePlay.app"
  codesign --verify --deep --strict --verbose=2 "$APP" || fail "the app signature is invalid"
  PLIST="$APP/Contents/Info.plist"
  /usr/libexec/PlistBuddy -c "Print :SUPublicEDKey" "$PLIST" >/dev/null || fail "SUPublicEDKey is missing"
  [[ "$(/usr/libexec/PlistBuddy -c "Print :CFBundleVersion" "$PLIST")" =~ ^[0-9]+$ ]] || fail "CFBundleVersion is not an integer"
  echo "OK: self-signed (stable identity, not notarized): $DMG"
  exit 0
fi
xcrun stapler validate "$DMG" || fail "no valid notarization ticket is stapled to the DMG"
spctl --assess --type open --context context:primary-signature --verbose=2 "$DMG" || fail "Gatekeeper rejects the DMG"

hdiutil attach -nobrowse -readonly -mountpoint "$MNT" "$DMG" >/dev/null
APP="$MNT/VibePlay.app"
codesign --verify --deep --strict --verbose=2 "$APP" || fail "the app signature is invalid"
spctl --assess --type execute --verbose=2 "$APP" || fail "Gatekeeper rejects the app"
# every executable of the bundle, Sparkle's helpers included: one unsigned or differently signed binary fails notarization
FILES=("$APP" "$APP"/Contents/MacOS/*)
for fw in "$APP"/Contents/Frameworks/*.framework; do
  [ -e "$fw" ] || continue
  FILES+=("$fw" "$fw"/Versions/B/Autoupdate "$fw"/Versions/B/Updater.app)
done
for f in "${FILES[@]}"; do
  [ -e "$f" ] || continue
  info="$(codesign -dv --verbose=4 "$f" 2>&1)"
  echo "$info" | grep -q "Authority=Developer ID Application" || fail "$f is not signed with a Developer ID Application certificate"
  echo "$info" | grep -q "flags=.*runtime" || fail "$f has no Hardened Runtime"
  echo "$info" | grep -q "^Timestamp=" || fail "$f has no secure timestamp"
done
# an app with Sparkle must carry the key and the per-architecture feed the updater depends on
if [ -d "$APP/Contents/Frameworks/Sparkle.framework" ]; then
  PLIST="$APP/Contents/Info.plist"
  /usr/libexec/PlistBuddy -c "Print :SUPublicEDKey" "$PLIST" >/dev/null || fail "Sparkle is embedded but SUPublicEDKey is missing"
  /usr/libexec/PlistBuddy -c "Print :SUFeedURL" "$PLIST" | grep -q '^https://.*appcast-.*\.xml$' || fail "SUFeedURL is not an https appcast URL"
  [[ "$(/usr/libexec/PlistBuddy -c "Print :CFBundleVersion" "$PLIST")" =~ ^[0-9]+$ ]] || fail "CFBundleVersion is not an integer (Sparkle compares it)"
fi
echo "OK: Developer ID signed, hardened, notarized and stapled: $DMG"
