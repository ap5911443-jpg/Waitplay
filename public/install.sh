#!/usr/bin/env bash
# Vibe Play installer for macOS.
#
#   curl -fsSL https://<your-site>/install.sh | bash
#
# What it does, and nothing else:
#   1. finds the newest release of Vibe Play on GitHub (pre-releases included) and the DMG for this Mac's processor,
#   2. downloads the DMG and the release's SHA256SUMS-macos.txt, and stops if the checksum does not match,
#   3. mounts the DMG, copies VibePlay.app to /Applications (or ~/Applications when that is not writable), unmounts it.
# Files fetched by curl carry no quarantine flag, so macOS Gatekeeper does not show its "cannot be verified" prompt.
# It needs no sudo, changes no system settings and installs nothing else.
#
# Options (environment variables):
#   VIBEPLAY_VERSION=v0.2.0     install this release tag instead of the newest
#   VIBEPLAY_REPO=owner/name    take the release from another GitHub repository
#   VIBEPLAY_DIR=/some/folder   install into this folder instead of /Applications
set -euo pipefail

main() {
  local repo="${VIBEPLAY_REPO:-ap5911443-jpg/Waitplay}"
  local tag="${VIBEPLAY_VERSION:-}"

  [ "$(uname -s)" = "Darwin" ] || { echo "Vibe Play's installer is for macOS. On Windows use the setup.exe from the releases page." >&2; exit 1; }
  local arch
  case "$(uname -m)" in
    arm64) arch=arm64 ;;
    x86_64) arch=x86_64 ;;
    *) echo "Unsupported processor: $(uname -m)" >&2; exit 1 ;;
  esac
  # a Terminal running under Rosetta reports x86_64 on an Apple Silicon Mac: prefer the native build
  if [ "$arch" = "x86_64" ] && [ "$(sysctl -in sysctl.proc_translated 2>/dev/null || echo 0)" = "1" ]; then arch=arm64; fi

  # global on purpose: the EXIT trap runs after main has returned
  work="$(mktemp -d)"
  mnt="$work/mnt"
  mkdir -p "$mnt"
  mounted=0
  cleanup() {
    [ "$mounted" = 0 ] || hdiutil detach "$mnt" -quiet >/dev/null 2>&1 || hdiutil detach "$mnt" -force -quiet >/dev/null 2>&1 || true
    rm -rf "$work"
  }
  trap cleanup EXIT

  if [ -z "$tag" ]; then
    echo "Looking for the newest Vibe Play release..."
    # /releases/latest skips pre-releases, and the unsigned builds are published as pre-releases, so ask for the list
    tag="$(curl -fsSL "https://api.github.com/repos/$repo/releases?per_page=1" | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1)"
    [ -n "$tag" ] || { echo "Could not find a release in $repo. See https://github.com/$repo/releases" >&2; exit 1; }
  fi
  local base="https://github.com/$repo/releases/download/$tag"
  echo "Release $tag, $arch"

  curl -fsSL "$base/SHA256SUMS-macos.txt" -o "$work/SHA256SUMS-macos.txt" \
    || { echo "The release $tag has no SHA256SUMS-macos.txt; refusing to install an unverified file." >&2; exit 1; }
  # the line for this processor: "<sha256>  VibePlay-<version>-<arch>[-UNSIGNED].dmg"
  local line sum file
  line="$(grep -E "VibePlay-[^ ]*-${arch}[^ ]*\.dmg\$" "$work/SHA256SUMS-macos.txt" | head -n 1 || true)"
  [ -n "$line" ] || { echo "The release $tag has no DMG for $arch." >&2; exit 1; }
  sum="$(echo "$line" | awk '{print $1}')"
  file="$(echo "$line" | awk '{print $2}' | sed 's/^\*//')"

  echo "Downloading $file..."
  curl -fL --progress-bar "$base/$file" -o "$work/$file"
  local got
  got="$(shasum -a 256 "$work/$file" | awk '{print $1}')"
  if [ "$got" != "$sum" ]; then
    echo "Checksum mismatch for $file. Expected $sum, got $got. Nothing was installed." >&2
    exit 1
  fi
  echo "Checksum OK ($sum)"

  hdiutil attach -nobrowse -readonly -noverify -mountpoint "$mnt" "$work/$file" >/dev/null
  mounted=1
  [ -d "$mnt/VibePlay.app" ] || { echo "VibePlay.app is not in the DMG." >&2; exit 1; }

  local dest="${VIBEPLAY_DIR:-/Applications}"
  if [ ! -w "$dest" ]; then dest="$HOME/Applications"; mkdir -p "$dest"; fi
  # only an app running from the place we are about to replace
  if pgrep -f "$dest/VibePlay.app/Contents/MacOS/waitplay" >/dev/null 2>&1; then
    echo "Vibe Play is running: quitting it so the new version can be installed."
    osascript -e 'tell application id "com.waitplay.app" to quit' >/dev/null 2>&1 || true
    sleep 2
    pkill -f "$dest/VibePlay.app/Contents/MacOS/waitplay" 2>/dev/null || true
  fi
  rm -rf "$dest/VibePlay.app"
  ditto "$mnt/VibePlay.app" "$dest/VibePlay.app"
  # curl adds no quarantine flag; this only makes sure of it
  xattr -dr com.apple.quarantine "$dest/VibePlay.app" 2>/dev/null || true
  codesign --verify --deep --strict "$dest/VibePlay.app" 2>/dev/null || echo "Warning: the app's signature did not verify." >&2

  echo
  echo "Installed $dest/VibePlay.app ($tag)."
  echo "Open it with:  open \"$dest/VibePlay.app\""
}

# the whole script is one function that runs last, so a download cut short half way never runs half a script
main "$@"
