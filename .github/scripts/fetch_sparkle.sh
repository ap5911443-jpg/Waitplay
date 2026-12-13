#!/usr/bin/env bash
# Downloads the pinned Sparkle release, checks its SHA-256 and unpacks it. Exports SPARKLE_FRAMEWORK (the framework to embed) and
# SPARKLE_BIN (sign_update and friends) through $GITHUB_ENV. Bump the two pins together, after reading Sparkle's release notes.
set -euo pipefail
VERSION="2.10.1"
SHA256="1a856d2a9edb8e628de88121d7be04cf0e2167f8641650b78fca00b14244cf27"
DEST="${RUNNER_TEMP:?RUNNER_TEMP is not set}/sparkle"
mkdir -p "$DEST"
curl -fsSL --retry 3 -o "$DEST/Sparkle.tar.xz" "https://github.com/sparkle-project/Sparkle/releases/download/$VERSION/Sparkle-$VERSION.tar.xz"
echo "$SHA256  $DEST/Sparkle.tar.xz" | shasum -a 256 -c -
tar -xf "$DEST/Sparkle.tar.xz" -C "$DEST"
[ -d "$DEST/Sparkle.framework" ] && [ -x "$DEST/bin/sign_update" ] || { echo "error: the Sparkle archive has an unexpected layout" >&2; exit 1; }
{
  echo "SPARKLE_FRAMEWORK=$DEST/Sparkle.framework"
  echo "SPARKLE_BIN=$DEST/bin"
} >> "${GITHUB_ENV:?GITHUB_ENV is not set}"
echo "Sparkle $VERSION ready"
