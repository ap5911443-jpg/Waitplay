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

### macOS: Sparkle

The macOS app embeds Sparkle 2 (`Contents/Frameworks/Sparkle.framework`, loaded at run time by `crates/waitplay-app/src/mac/sparkle.rs`).
It checks about once a day and on *Settings, About, Check for updates*, downloads in the background (setting *Download updates in
the background*), verifies the EdDSA signature and the code signature, shows the version, release notes and progress, and installs
and relaunches only when the user chooses *Install and Relaunch*; *Remind Me Later* postpones. Settings, the account and the Keychain
item live outside the bundle and are untouched; Keychain access continues as long as the code identity stays the same (see
`docs/RELEASE_SIGNING.md`). *Check for updates automatically* turns the scheduled checks off; the button still works.

- Each architecture has its own feed, `appcast-arm64.xml` and `appcast-x86_64.xml`, published as assets of the release and read through
  `releases/latest/download/` (so only the latest **signed** release is ever offered; unsigned pre-releases are not).
- `CFBundleVersion` is an integer that only grows (the workflow run number); the git hash is in `WaitPlayBuild`. Never reuse or lower it.
- The pipeline: `sign` job builds with Sparkle, signs inside out, notarizes, staples, then signs the DMG for Sparkle
  (`.github/scripts/sparkle_sign.sh`); the `release` job writes the appcasts (`make_appcast.sh`) from the release notes (Markdown).
- A build without the framework or without `SUPublicEDKey` (dev builds, `cargo run`, the unsigned CI DMGs) has no Sparkle and uses
  the release-page check below. Installed versions older than the first Sparkle release need one manual DMG install.
- Not verified on a real Mac yet: install N, sign in, update to N+1, check settings, login and Keychain survive and the bridge
  restarts from the new bundle.

### Windows and macOS builds without Sparkle

Vibe Play has **no automatic updater** there: it never downloads or installs anything. It has an **update check** (`waitplay_core::update`,
`crates/waitplay-app/src/updater.rs`): about once a day, and on *Settings, About, Check for updates*, it asks
`https://api.github.com/repos/ap5911443-jpg/Waitplay/releases/latest` (no token; conditional request, so an unchanged release costs
nothing against GitHub's rate limit; it backs off for 15 min to 2 h when GitHub says the limit is reached). If the release's tag is a
newer version than the running app, About says so and *View release* opens the release page in the browser; one quiet notice appears in
the island, once per version. The switch is Settings, About, *Check for updates automatically*.

What a release must look like for the check to work:

- the tag is the version with a leading `v` (`v0.3.0`; `0.3.0` also works), newer than `[workspace.package] version` in `Cargo.toml`;
- the release is **published** (not a draft) and not marked pre-release (`releases/latest` skips both);
- its page is on `github.com/ap5911443-jpg/Waitplay/releases` (the app opens nothing else).

Users there update by installing the newer DMG or setup file over the old one. A Windows updater, if added, must use HTTPS only and
verify a signature before installing, and `docs/PRIVACY.md` must be updated at the same time.
