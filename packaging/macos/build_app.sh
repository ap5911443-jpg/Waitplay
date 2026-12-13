#!/usr/bin/env bash
# Builds dist/<target>/VibePlay.app and VibePlay-<version>-<arch>.dmg from an already built `cargo build --release --target <t>`.
#
#   bash packaging/macos/build_app.sh [target-triple]        (default aarch64-apple-darwin)
#
# Signing is optional so local builds never need an Apple account (they get an ad-hoc signature):
#   APPLE_SIGNING_IDENTITY   "Developer ID Application: Name (TEAMID)"  -> Developer ID signature, Hardened Runtime, secure timestamp
#                            any other identity name (e.g. a free self-signed "VibePlay Self-Signed" code-signing certificate from
#                            Keychain Access) -> SELF-SIGNED mode: stable code identity across updates (so Keychain stops re-asking),
#                            no timestamp server, no Hardened Runtime, never notarized. Gatekeeper still warns on first launch.
#   APPLE_NOTARY_PROFILE     name of a `notarytool store-credentials` keychain profile -> notarize, staple, validate, Gatekeeper-assess
#   WAITPLAY_NOTARIZE=0      sign with the identity but skip notarization
#   APPLE_KEYCHAIN           keychain file holding the identity and the profile (CI uses a temporary one)
#   WAITPLAY_PLAIN_DMG=1     skip the styled DMG window (background, icon positions); the default styles it through Finder
#   WAITPLAY_BIN_DIR         directory with the three built binaries (default target/<triple>/release)
#   WAITPLAY_BUILD_NUMBER    integer that only ever grows from release to release: CFBundleVersion, which Sparkle compares
#                            (CI: the workflow run number; default: the number of commits)
#   SPARKLE_FRAMEWORK        path of an unpacked Sparkle.framework (2.x); with SPARKLE_PUBLIC_ED_KEY the app is built with automatic
#                            updates (docs/RELEASING.md); without either it has none and keeps the release-page check
#   SPARKLE_PUBLIC_ED_KEY    the base64 public EdDSA key that update archives must be signed with (`generate_keys -p`)
#   SPARKLE_FEED_BASE        where appcast-<arch>.xml is published (default: the latest release of the repository)
set -euo pipefail

TARGET="${1:-aarch64-apple-darwin}"
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"
BUILD="${WAITPLAY_BUILD:-$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo dev)}"
BUILD_NUMBER="${WAITPLAY_BUILD_NUMBER:-$(git -C "$ROOT" rev-list --count HEAD 2>/dev/null || echo 1)}"
case "$BUILD_NUMBER" in ''|*[!0-9]*) echo "error: WAITPLAY_BUILD_NUMBER must be an integer, got '$BUILD_NUMBER'" >&2; exit 1 ;; esac
SPARKLE_FEED_BASE="${SPARKLE_FEED_BASE:-https://github.com/ap5911443-jpg/Waitplay/releases/latest/download}"
case "$TARGET" in aarch64-*) ARCH=arm64 ;; x86_64-*) ARCH=x86_64 ;; *) ARCH="$TARGET" ;; esac
BIN="${WAITPLAY_BIN_DIR:-$ROOT/target/$TARGET/release}"
OUT="$ROOT/dist/$TARGET"
APP="$OUT/VibePlay.app"
DMG="$OUT/VibePlay-$VERSION-$ARCH.dmg"

for b in waitplay waitplay-bridge waitplay-hook; do
  [ -f "$BIN/$b" ] || { echo "missing $BIN/$b: run cargo build --release --workspace --target $TARGET first" >&2; exit 1; }
done

rm -rf "$OUT"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
for b in waitplay waitplay-bridge waitplay-hook; do cp "$BIN/$b" "$APP/Contents/MacOS/$b"; done
sed -e "s/@VERSION@/$VERSION/" -e "s/@BUILDNUMBER@/$BUILD_NUMBER/" -e "s/@BUILD@/$BUILD/" "$HERE/Info.plist.in" > "$APP/Contents/Contents.tmp" && mv "$APP/Contents/Contents.tmp" "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"

# Sparkle: each architecture has its own appcast, so an Intel Mac is never offered the arm64 build (and the other way round)
SPARKLE=0
if [ -n "${SPARKLE_FRAMEWORK:-}" ] && [ -n "${SPARKLE_PUBLIC_ED_KEY:-}" ]; then
  [ -d "$SPARKLE_FRAMEWORK" ] || { echo "error: SPARKLE_FRAMEWORK $SPARKLE_FRAMEWORK is not a directory" >&2; exit 1; }
  SPARKLE=1
  mkdir -p "$APP/Contents/Frameworks"
  ditto "$SPARKLE_FRAMEWORK" "$APP/Contents/Frameworks/Sparkle.framework"
  # the app is not sandboxed, so Sparkle needs none of its XPC services: fewer signed binaries, fewer things to notarize
  rm -rf "$APP/Contents/Frameworks/Sparkle.framework/XPCServices" "$APP/Contents/Frameworks/Sparkle.framework/Versions/B/XPCServices"
  PB=/usr/libexec/PlistBuddy
  PLIST="$APP/Contents/Info.plist"
  "$PB" -c "Add :SUFeedURL string $SPARKLE_FEED_BASE/appcast-$ARCH.xml" "$PLIST"
  "$PB" -c "Add :SUPublicEDKey string $SPARKLE_PUBLIC_ED_KEY" "$PLIST"
  # Vibe Play's own switch (Settings, About) turns checks on or off; Sparkle's first-run question must never appear
  "$PB" -c "Add :SUEnableAutomaticChecks bool false" "$PLIST"
  "$PB" -c "Add :SUScheduledCheckInterval integer 86400" "$PLIST"
  "$PB" -c "Add :SUEnableSystemProfiling bool false" "$PLIST"
  "$PB" -c "Add :SUVerifyUpdateBeforeExtraction bool true" "$PLIST"
  install_name_tool -add_rpath @executable_path/../Frameworks "$APP/Contents/MacOS/waitplay" 2>/dev/null || true
fi

ICONSET="$OUT/WaitPlay.iconset"
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s "$HERE/icon_1024.png" --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s * 2)) $((s * 2)) "$HERE/icon_1024.png" --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/WaitPlay.icns"
rm -rf "$ICONSET"

IDENTITY="${APPLE_SIGNING_IDENTITY:--}"
MODE=adhoc
case "$IDENTITY" in
  -) MODE=adhoc ;;
  "Developer ID Application:"*) MODE=developer-id ;;
  *) MODE=self-signed ;;
esac
KEYCHAIN_ARGS=()
[ -z "${APPLE_KEYCHAIN:-}" ] || KEYCHAIN_ARGS=(--keychain "$APPLE_KEYCHAIN")
if [ "$MODE" = "adhoc" ]; then
  SIGN=(--force --sign -)
elif [ "$MODE" = "self-signed" ]; then
  # the secure timestamp contacts Apple's server and Hardened Runtime needs a real Developer ID: neither applies here
  SIGN=(--force --sign "$IDENTITY" ${KEYCHAIN_ARGS[@]+"${KEYCHAIN_ARGS[@]}"})
else
  SIGN=(--force --timestamp --options runtime --entitlements "$HERE/entitlements.plist" --sign "$IDENTITY" ${KEYCHAIN_ARGS[@]+"${KEYCHAIN_ARGS[@]}"})
fi
if [ "$SPARKLE" = "1" ]; then
  # inside out, never --deep: Sparkle's helpers, then its framework, all with the app's identity (Hardened Runtime refuses a library
  # signed by anybody else), and without the app's entitlements
  NESTED=("${SIGN[@]}")
  if [ "$MODE" = "developer-id" ]; then NESTED=(--force --timestamp --options runtime --sign "$IDENTITY" ${KEYCHAIN_ARGS[@]+"${KEYCHAIN_ARGS[@]}"}); fi
  FW="$APP/Contents/Frameworks/Sparkle.framework"
  for item in "$FW"/Versions/B/Autoupdate "$FW"/Versions/B/Updater.app; do codesign "${NESTED[@]}" "$item"; done
  codesign "${NESTED[@]}" "$FW"
fi
for b in waitplay-bridge waitplay-hook waitplay; do codesign "${SIGN[@]}" "$APP/Contents/MacOS/$b"; done
codesign "${SIGN[@]}" "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"
if [ "$MODE" = "developer-id" ]; then
  # Hardened Runtime must be on for every executable, or notarization rejects the app
  for f in "$APP" "$APP"/Contents/MacOS/* "$APP"/Contents/Frameworks/*.framework; do
    [ -e "$f" ] || continue
    codesign -dv "$f" 2>&1 | grep -q "flags=.*runtime" || { echo "error: Hardened Runtime is not enabled on $f" >&2; exit 1; }
  done
fi

STAGE="$OUT/dmg"
mkdir -p "$STAGE/.background"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
STYLED=0
if [ "${WAITPLAY_PLAIN_DMG:-0}" != "1" ]; then
  # one retina-aware background: 660x400 points, with the 2x picture inside the same TIFF
  sips -z 400 660 "$HERE/dmg_background.png" --out "$OUT/bg1x.png" >/dev/null
  tiffutil -cathidpicheck "$OUT/bg1x.png" "$HERE/dmg_background.png" -out "$STAGE/.background/background.tiff" 2>/dev/null && STYLED=1
  rm -f "$OUT/bg1x.png"
fi
if [ "$STYLED" = "1" ]; then
  RW="$OUT/layout.dmg"
  hdiutil create -volname "Vibe Play" -srcfolder "$STAGE" -ov -format UDRW -fs HFS+ "$RW" >/dev/null
  MNT="$(hdiutil attach -readwrite -noverify -noautoopen "$RW" | sed -n 's|.*\(/Volumes/.*\)$|\1|p' | tail -1)"
  VOL="$(basename "$MNT")"
  # Finder stores the window, the icon positions and the background in the volume's .DS_Store. It needs a login session: when it is not
  # there (or Finder refuses), the DMG is still made, just without the layout
  if ! osascript >/dev/null 2>&1 <<OSA
tell application "Finder"
  tell disk "$VOL"
    open
    set current view of container window to icon view
    set toolbar visible of container window to false
    set statusbar visible of container window to false
    set the bounds of container window to {200, 120, 860, 542}
    set opts to the icon view options of container window
    set arrangement of opts to not arranged
    set icon size of opts to 128
    set text size of opts to 13
    set background picture of opts to file ".background:background.tiff"
    set position of item "VibePlay.app" of container window to {180, 190}
    set position of item "Applications" of container window to {480, 190}
    update without registering applications
    delay 2
    close
  end tell
end tell
OSA
  then
    echo "warning: Finder could not style the DMG window; the DMG has no custom layout" >&2
  fi
  sync
  for _ in 1 2 3 4 5; do hdiutil detach "$MNT" >/dev/null 2>&1 && break; sleep 2; done
  hdiutil detach "$MNT" -force >/dev/null 2>&1 || true
  hdiutil convert "$RW" -format UDZO -imagekey zlib-level=9 -ov -o "$DMG" >/dev/null
  rm -f "$RW"
else
  rm -rf "$STAGE/.background"
  hdiutil create -volname "Vibe Play" -srcfolder "$STAGE" -ov -format UDZO "$DMG"
fi
rm -rf "$STAGE"
[ "$MODE" != "self-signed" ] || codesign --force --sign "$IDENTITY" ${KEYCHAIN_ARGS[@]+"${KEYCHAIN_ARGS[@]}"} "$DMG"
[ "$MODE" != "developer-id" ] || codesign --force --timestamp --sign "$IDENTITY" ${KEYCHAIN_ARGS[@]+"${KEYCHAIN_ARGS[@]}"} "$DMG"

if [ "$MODE" = "self-signed" ]; then
  echo "note: self-signed with \"$IDENTITY\" (stable code identity, not Developer ID, not notarized): Gatekeeper still asks to confirm the first launch"
elif [ "$MODE" = "adhoc" ]; then
  echo "note: ad-hoc signed development build (not Developer ID signed, not notarized): Gatekeeper asks to confirm the first launch"
elif [ "${WAITPLAY_NOTARIZE:-1}" = "0" ]; then
  echo "note: signed with Developer ID but NOT notarized (WAITPLAY_NOTARIZE=0)"
else
  # Credentials live in a notarytool keychain profile (see docs/RELEASE_SIGNING.md); no password ever appears on a command line.
  [ -n "${APPLE_NOTARY_PROFILE:-}" ] || { echo "error: signing with a Developer ID needs APPLE_NOTARY_PROFILE (a notarytool keychain profile); set WAITPLAY_NOTARIZE=0 to skip notarization" >&2; exit 1; }
  NOTARY=(--keychain-profile "$APPLE_NOTARY_PROFILE")
  [ -z "${APPLE_KEYCHAIN:-}" ] || NOTARY+=(--keychain "$APPLE_KEYCHAIN")
  xcrun notarytool submit "$DMG" "${NOTARY[@]}" --wait
  xcrun stapler staple "$DMG"
  xcrun stapler validate "$DMG"
  # the final gate: what Gatekeeper will say on a user's Mac
  spctl --assess --type open --context context:primary-signature --verbose=2 "$DMG"
fi
echo "built: $APP"
echo "built: $DMG"
