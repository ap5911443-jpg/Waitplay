# Vibe Play on iPhone and Apple Watch

`apps/ios/` is an Xcode project with two apps (a port of Open Island's `ios/`, GPL-3.0):

| Target | Bundle id | What it does |
|---|---|---|
| `VibePlayMobile` (iPhone, iOS 17+) | `com.vibeplay.mobile` | Finds your computer by Bonjour (or `host:port`), pairs with a 4-digit code, listens to the event stream, posts local notifications with **Allow / Deny** buttons (permission requests) and one button per option (questions), shows completion notices, sends your answer back, relays everything to the Watch. Settings screen (what to notify about, unpair, connection state) and an event detail view. |
| `VibePlayWatch` (watchOS 10+) | `com.vibeplay.mobile.watchkitapp` | Event cards with haptics, **Allow / Deny** and option buttons; answers go through the iPhone (WatchConnectivity). Embedded in the iPhone app. |

The computer side is the phone relay in `crates/waitplay-bridge/src/watch.rs` (switch it on under **Settings > Watch** in Vibe Play) and the Bonjour
announcement in `crates/waitplay-bridge/src/bonjour.rs`. The same relay serves a plain web page for phones without the app (`http://<computer>:3151/`).

## Build it (on a Mac)

1. Xcode 15 or newer. Open `apps/ios/VibePlayMobile.xcodeproj`.
2. Select the project, then for **each** target (`VibePlayMobile`, `VibePlayWatch`) open *Signing & Capabilities*, tick *Automatically manage signing* and choose
   your **Team**. The project ships without a team on purpose.
3. If `com.vibeplay.mobile` is taken for your team, change it on the iPhone target and make the Watch target's bundle id `<iphone id>.watchkitapp` and its
   `INFOPLIST_KEY_WKCompanionAppBundleIdentifier` build setting equal to the iPhone id (all three must agree).
4. Choose the `VibePlayMobile` scheme and your iPhone (paired with the Watch you want to use) as the destination, then *Run*. Xcode builds the Watch app and
   embeds it; the Watch app installs from the Watch app on the iPhone (*My Watch > Available Apps*) the first time.
5. Allow notifications and **Local Network** access when the iPhone asks. Without the second one Bonjour finds nothing.

## Pair

1. In Vibe Play on the computer: **Settings > Watch**, switch *Watch Notifications* on. The pane shows a 4-digit pairing code (valid two minutes; a new one
   follows every pairing or on *Refresh Code*), and the address (`http://192.168.x.x:3151`).
2. On the iPhone (same Wi-Fi as the computer) open Vibe Play, tap **Connect**, pick the computer in the list, enter the code.
   If the list stays empty (hotspot, a network that isolates clients): *Enter an IP address* and type the address and port from the pane.
3. When an agent asks for a permission, asks a question or finishes, the iPhone (and the Watch, with a tap on the wrist) shows it. Answer from the notification
   buttons, the event detail view or the Watch card; the same prompt on the computer closes by itself.
4. *Revoke All Pairings* in the Watch pane (or *Disconnect and unpair* in the app's settings) ends access.

Defaults you may need to know: the relay listens on port **3151** (the next 7 ports when taken; `WAITPLAY_WATCH_PORT` changes the first one) and announces
`_vibeplay-watch._tcp` on the port it really bound. `WAITPLAY_WATCH_BONJOUR=0` turns the announcement off. On Windows the firewall asks once to allow
`waitplay` on private networks; Bonjour itself needs UDP 5353 inbound.

## The wire contract (iPhone app <-> relay)

| | |
|---|---|
| Discovery | Bonjour `_vibeplay-watch._tcp` (Swift: `BonjourDiscovery.serviceType`, `NSBonjourServices` in `Info.plist`; Rust: `bonjour::SERVICE_TYPE`). The instance name is the computer's name; the port is the relay's; TXT `app=vibeplay`, `v=1`, `name=<computer>`, `id=<server id>`. IPv4 only, no virtual adapters. |
| `POST /pair` `{"code":"1234"}` | 200 `{"token","serverId"}`, 403 wrong code, 410 expired (code regenerated), 429 too many wrong codes (`Retry-After`). `serverId` is the relay's identity (32 hex digits). |
| `GET /whoami` (header `x-relay-nonce`, no token) | 200 `{"serverId"}` and header `x-relay-proof`: comma-separated `sha256("vibeplay-relay-proof\0" + token + "\0" + nonce)` in hex, one per paired token (none when nobody is paired). 400 without a nonce (16 to 128 letters, digits, `-`, `_`). `GET /events` with the header answers it too, for the token it was opened with. |
| `GET /events` (`Authorization: Bearer <token>`) | SSE: `: connected`, then the requests still waiting, then `event: permissionRequested | questionAsked | sessionCompleted | actionableStateResolved` with one-line JSON; `: keep-alive` every 15 s. 401 on a bad token, 503 at 8 streams. `permissionRequested` carries `truncated` (bool). |
| `POST /resolution` `{"requestID","action"}` | `action` is `allow` / `deny` (any case) for a permission, one of the options for a question. 200 `{"status":"accepted"}`, 404 already answered or unknown, 409 not an option, or an Allow for a request whose summary was shortened (`truncated`), 401. |
| `GET /status` | `{"connected":bool,"activeSessionCount":n}` (token needed). |

## Security model

- **The traffic is plain HTTP and is not encrypted.** Anyone on the same network who can capture packets can read the events (commands, file names) and the token. Use the relay on a Wi-Fi you trust, not on a shared or public one; switch it off (*Watch Notifications* in Settings) when you do not need it.
- **The relay proves who it is, so the token is not given to an impostor.** The relay has a random id (`serverId`, kept in `phone-relay-id` in the app's data folder, owner-only; a new one is made when you *Revoke All Pairings*). The app stores it with the pairing and connects only to a Bonjour service whose TXT `id` is that id (a service that merely has the same name is ignored). Before the token goes anywhere (the event stream, an answer) the app calls `GET /whoami` with a fresh nonce and **no token**, and goes on only if the answer carries `sha256("vibeplay-relay-proof\0" + token + "\0" + nonce)`: only a relay that was paired with this phone can compute it. That stops impersonation; it does not stop eavesdropping.
- During the very first pairing the code you type goes to the service you picked, as before; if that service announced an id (Bonjour), the pairing is refused when the relay answers with another one.
- The token is kept in the iOS **Keychain** (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`: this device only, no backup). A token an older version left in `UserDefaults` is moved there once. A pairing from before ids existed learns the id on its first connect, from a relay that proved it knows the token.
- **A long command cannot hide its end.** The phone gets the first part of a request only (200 characters). When the summary was shortened the event says `"truncated":true`, the text ends with ` … (shortened: answer on your computer)`, the iPhone and the Watch offer **Deny only** (notification category `PERMISSION_REQUEST_TRUNCATED`, no Allow button; the detail view and the Watch card hide Allow too), and the relay answers an Allow for it with 409. Deny and answers to questions are never blocked.

`crates/waitplay-bridge/tests/remote_and_phone_routes.rs` pins both ends: it reads `apps/ios` for the service type, the event names and the JSON fields the app
decodes and compares them with what the relay sends, and checks that every path in `project.pbxproj` exists.

## What differs from Open Island's iOS app

- Names: targets, bundle ids, `UserDefaults` keys (`vibeplay.*`), log subsystems, display name "Vibe Play", Bonjour type.
- The relay is Rust (Windows and macOS), so the app says "computer" where Open Island said "Mac", and its default manual port is 3151.
- English is the source language, with Simplified and Traditional Chinese in `Localizable.xcstrings` (Open Island's iPhone app was Chinese only).
- `NSAllowsLocalNetworking` so a typed `*.local` host name works over plain HTTP; no signing team; `INFOPLIST_KEY_WKApplication` on the Watch target.
- Reconnection: the stream is torn down before a new one is made (the original could leave a stale stream behind and deliver every event twice), the reconnect
  loop ends when the relay accepts the stream, every third failed attempt browses for the computer again (its address may have changed), the address is
  remembered across launches, a saved pairing reconnects at launch, events a reconnect announces again are not shown twice, 404/429 from the relay have
  their own messages.
- Accent colour is the mascot's blue (`#4FBAFF`); the app icon is the existing Vibe Play icon art (`packaging/macos/icon_1024.png`, cropped, opaque).

## Not verified

Nothing in `apps/ios` has been compiled or run: it was written and checked on Windows, where there is no Swift toolchain. What *was* checked: the Rust relay and
Bonjour code (unit and integration tests; a throwaway probe on Windows registered the service with `bonjour.rs` and browsed it back with a second mDNS
responder: instance, host, port, TXT and the Wi-Fi address resolved), the JSON field and event names the Swift code decodes, the service type in the Swift
source and `Info.plist`, brace balance of every Swift file, and that every path in the project exists. Where to look first when it does not build or work:

- `project.pbxproj` was edited by hand (the Open Island one, renamed; two `Localizable.xcstrings` entries added; `DEVELOPMENT_TEAM` removed). If Xcode reports a
  damaged project, re-create the two targets and drag the folders in; the sources do not depend on the project file.
- `Localizable.xcstrings` is hand-written JSON (needs Xcode 15+). `String(localized:)` with interpolations (`Server error (%lld)`, `%@ - Task completed`) relies
  on the key spelling in the catalog.
- Watch embedding: *Embed Watch Content*, `INFOPLIST_KEY_WKApplication`, `WKCompanionAppBundleIdentifier`. A mismatch shows as "Watch app not installable".
- `SWIFT_STRICT_CONCURRENCY = complete` (Swift 5 mode): expect concurrency warnings, not errors.
- mDNS between a real iPhone and the Windows or Mac relay has not been tried. If the list is empty but manual entry works, look at the firewall (UDP 5353),
  client isolation on the router, and the *Local Network* permission. Bonjour needs a physical device for a reliable test.
- iOS suspends a backgrounded app and the relay has no push service: events arrive while the app is open or just left; there is no APNs path (as in Open Island).
- Notification actions (Allow / Deny / options) post from the background; whether iOS gives the app enough time on a locked phone is device behaviour to confirm.
- The hand-written Traditional Chinese strings have not been reviewed by a native speaker.
- The identity and proof code (`TokenKeychain`, `RelayProof` with CryptoKit, `/whoami` before the first token use, `NWBrowser.Descriptor.bonjourWithTXTRecord` to read the TXT `id`) and the Deny-only notification category are Swift that has not been compiled or run. The Rust side computes the same proof and is tested; the expected hash of a fixed token and nonce is pinned in `watch.rs` so the Swift `RelayProof.make` can be compared against it on a Mac.
- The phone web page (`GET /`) is served by the relay itself and does not run the proof; use the app (or a network you trust) for anything beyond a quick look.
