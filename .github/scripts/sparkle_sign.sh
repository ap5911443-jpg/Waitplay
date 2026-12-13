#!/usr/bin/env bash
# Signs a finished (stapled) DMG with the Sparkle EdDSA key and writes the three facts the appcast needs next to it:
#   <dmg>.sparkle   one line:  <edSignature> <length> <CFBundleVersion>
# The private key comes from SPARKLE_ED_PRIVATE_KEY (the output of `generate_keys -x`), is passed on stdin and never touches the disk.
# Used only by the `sign` job, after notarization and stapling: stapling changes the bytes, so a signature made earlier would not match.
set -euo pipefail
DMG="${1:?usage: sparkle_sign.sh <dmg>}"
: "${SPARKLE_BIN:?SPARKLE_BIN is not set}" "${SPARKLE_ED_PRIVATE_KEY:?SPARKLE_ED_PRIVATE_KEY is not set}"
OUT="$(printf '%s' "$SPARKLE_ED_PRIVATE_KEY" | "$SPARKLE_BIN/sign_update" --ed-key-file - "$DMG")"
SIG="$(printf '%s' "$OUT" | sed -n 's/.*sparkle:edSignature="\([^"]*\)".*/\1/p')"
LEN="$(printf '%s' "$OUT" | sed -n 's/.*length="\([0-9]*\)".*/\1/p')"
[ -n "$SIG" ] && [ -n "$LEN" ] || { echo "error: sign_update gave no signature" >&2; exit 1; }
MNT="$(mktemp -d)"
trap 'hdiutil detach "$MNT" -quiet >/dev/null 2>&1 || true' EXIT
hdiutil attach -nobrowse -readonly -mountpoint "$MNT" "$DMG" >/dev/null
BUILD="$(/usr/libexec/PlistBuddy -c "Print :CFBundleVersion" "$MNT/VibePlay.app/Contents/Info.plist")"
echo "$SIG $LEN $BUILD" > "$DMG.sparkle"
echo "signed $(basename "$DMG"): length $LEN, build $BUILD"
