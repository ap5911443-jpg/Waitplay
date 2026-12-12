# Releasing Vibe Play

Release files (the version comes from `version` in the workspace `Cargo.toml`; every name below uses it):

| Platform | Files | Built by |
|---|---|---|
| macOS (Apple Silicon) | `VibePlay-<version>-arm64.dmg` | `.github/workflows/macos.yml` |
| macOS (Intel) | `VibePlay-<version>-x86_64.dmg` | `.github/workflows/macos.yml` |
| Windows | `VibePlay-<version>-windows-x64-setup.exe` (installer), `VibePlay-<version>-windows-x64.zip` (portable) | `.github/workflows/windows.yml` |
| Both | `SHA256SUMS-macos.txt`, `SHA256SUMS-windows.txt`, build-provenance attestations | the `release` jobs |

Without an Apple Developer ID (current state) the DMGs are ad-hoc signed and published as `*-UNSIGNED.dmg` pre-releases; the Windows
files are never code-signed yet. See `docs/RELEASE_SIGNING.md` for the Apple setup.

## Public release (CI, recommended)

```sh
# 1. bump the version once, in Cargo.toml ([workspace.package] version), commit, push, wait for the macOS and Windows workflows to pass
# 2. tag it: the `release` jobs build nothing, they publish what the green builds produced, with checksums and attestations
git tag v0.2.0 && git push website v0.2.0
```

## Build the files yourself

macOS (on a Mac, per architecture; unsigned/ad-hoc unless `APPLE_SIGNING_IDENTITY` is set, see `docs/RELEASE_SIGNING.md`):

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
for t in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --release --workspace --target $t
  WAITPLAY_BUILD=$(git rev-parse --short HEAD) bash packaging/macos/build_app.sh $t
done
# -> dist/<target>/VibePlay-<version>-<arch>.dmg
```

Windows (PowerShell, on Windows):

```powershell
$env:WAITPLAY_BUILD = (git rev-parse --short HEAD)
cargo build --release --workspace
powershell -ExecutionPolicy Bypass -File packaging\windows\build_installer.ps1
# -> dist\windows\VibePlay-<version>-windows-x64-setup.exe, ...-x64.zip, SHA256SUMS-windows.txt
```

## Without an Apple Developer account

- Publish as a **pre-release** (the `release` job already does when no signed DMGs exist) with `SHA256SUMS-macos.txt`. Keep the `sign`
  job off (`APPLE_SIGNING_ENABLED` unset); its code is the upgrade path once there is a Developer ID.
- For a stable code identity across updates, build with `APPLE_SIGNING_IDENTITY="VibePlay Self-Signed" WAITPLAY_NOTARIZE=0` (see
  `docs/MACOS.md`).
- `public/install.sh` is served by the site at `/install.sh`. It reads the newest release's `SHA256SUMS-macos.txt`, so the DMG names
  (`VibePlay-<v>-<arch>[-UNSIGNED].dmg`) must stay in that file. It takes releases from `VIBEPLAY_REPO` (default
  `ap5911443-jpg/Waitplay`); the site's `releasesUrl` currently points at `waitplay-website`, so make both name the repository that
  actually holds the release assets.
- `vite build` empties `dist/`, which is also where `build_app.sh` writes `dist/<target>/`. Build the site first, or copy the DMGs out.

## What users see without signing

- **macOS**: Gatekeeper says the app "cannot be verified". Via `install.sh` there is no prompt. From a downloaded DMG: macOS 14 and
  earlier, right-click the app, *Open*, *Open*; macOS 15 and later, double-click once, then *System Settings > Privacy & Security >
  Open Anyway*; or `xattr -dr com.apple.quarantine /Applications/VibePlay.app`.
- **Windows**: SmartScreen shows "Windows protected your PC / unknown publisher"; choose *More info*, then *Run anyway*.

Verify a download: `shasum -a 256 <file>` / `Get-FileHash <file>` against the `SHA256SUMS-*.txt` of the same release, and for CI-built
files `gh attestation verify <file> --repo ap5911443-jpg/waitplay-website`.

## Updates

Vibe Play has **no automatic updater**: it never downloads or installs anything. It has an **update check** (`waitplay_core::update`,
`crates/waitplay-app/src/updater.rs`): about once a day, and on *Settings, About, Check for updates*, it asks
`https://api.github.com/repos/ap5911443-jpg/Waitplay/releases/latest` (no token; conditional request, so an unchanged release costs
nothing against GitHub's rate limit; it backs off for 15 min to 2 h when GitHub says the limit is reached). If the release's tag is a
newer version than the running app, About says so and *View release* opens the release page in the browser; one quiet notice appears in
the island, once per version. The switch is Settings, About, *Check for updates automatically*.

What a release must look like for the check to work:

- the tag is the version with a leading `v` (`v0.3.0`; `0.3.0` also works), newer than `[workspace.package] version` in `Cargo.toml`;
- the release is **published** (not a draft) and not marked pre-release (`releases/latest` skips both);
- its page is on `github.com/ap5911443-jpg/Waitplay/releases` (the app opens nothing else).

Users update by installing the newer DMG or setup file over the old one. If a real updater is ever added it must use HTTPS only and
verify a signature before installing (Sparkle with EdDSA on macOS; a signed installer on Windows), and `docs/PRIVACY.md` must be
updated at the same time.
