# Vibe Play for macOS: handoff for a Mac session

You are picking this up on a **real Mac**. Everything below was written and type-checked on Windows (`cargo check --target aarch64-apple-darwin`
with a stubbed C compiler). **Nothing in the "ported" list has ever run on macOS.** Your job: build it, run every check in section 4, fix what
fails, finish the items in section 5, and push.

- Repo: `https://github.com/ap5911443-jpg/Waitplay.git`, branch `main`. The macOS port is in commit `3b8fb8f` and the hover change in `fe6bec7`.
- Product: Vibe Play opens Instagram / YouTube / X in a small window while an AI coding agent works, with a notch-style widget, a settings
  window, an optional cloud account (Supabase) and agent hooks. One Rust workspace (`crates/`), one executable `waitplay` per platform.
- Never put a Supabase `service_role` / `sb_secret_` key anywhere. The app ships only the publishable key (see `docs/AUTH_SETUP.md`).
- Do not use `git add -A`; commit only files you changed. Do not force-push.

## 1. Set up the Mac

```sh
xcode-select --install                       # Apple command line tools
curl https://sh.rustup.rs -sSf | sh          # Rust (stable)
git clone https://github.com/ap5911443-jpg/Waitplay.git && cd Waitplay
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo test --workspace                       # all tests must pass on macOS (~150 in waitplay-app alone)
cargo build --release --workspace            # builds waitplay, waitplay-bridge, waitplay-hook
WAITPLAY_BUILD=$(git rev-parse --short HEAD) bash packaging/macos/build_app.sh aarch64-apple-darwin   # -> dist/<target>/WaitPlay.app + .dmg
```

Useful commands while testing (all on the same binary):

| Command | What it does |
|---|---|
| `target/release/waitplay --widget` | Start the menu-bar app (tray, widget, settings). Normal way to run it. |
| `waitplay` with no args while it runs | Asks the running app to show its settings window. |
| `waitplay --open` / `--game --site=instagram` | Open the entertainment window (site = `instagram`, `x`, `youtube`). |
| `waitplay --logins` | Helper: check which sites are signed in, write `vibeplay-logins.json`, exit. |
| `waitplay --logout=x` | Helper: delete that site's cookies, rewrite the answer, exit. |
| `waitplay --toggle` | Flip automation on/off. |
| `waitplay-hook claude-code start` (etc.) | Simulate an agent event (see `docs/EVENT_PROTOCOL.md`, `waitplay-hook simulate`). |

State and logs on macOS (everything under the user's own folders):

| What | Path |
|---|---|
| Log | `~/Library/Logs/WaitPlay/waitplay.log` |
| Settings | `~/Library/Application Support/WaitPlay/settings.json` |
| Setup-guide marker | `~/Library/Application Support/WaitPlay/onboarded` (delete it to see the guide again) |
| Which account's browser data is active | `.../WaitPlay/active-account` (`-` = signed out) and `.../WaitPlay/profile-owner` |
| Account cache / device id | `.../WaitPlay/account.json`, `.../WaitPlay/device.json` |
| Site login answer | `.../WaitPlay/webview2/vibeplay-logins.json` (`{"at":..,"instagram":true,"x":false,"youtube":true}`; for a non-owner account the folder is `.../WaitPlay/profiles/<account id>/webview2`) |
| Session token | macOS login Keychain (generic password, written by `waitplay-auth`; never in a file) |
| Hand-off files | `$TMPDIR/waitplay/` |

## 2. What was built (so you know what to read)

Windows was the reference implementation and was run end to end there. macOS must end up behaving the same way, minus the Windows-only
widget details listed in section 3.

### 2.1 Account-first product flow
1. **An account is required** (in builds with the account service, which is the default). While nobody is signed in: automation is off
   (`state::set_enabled(false)`), the widget title says "Sign in to continue", the tray toggle and "Open entertainment" do nothing, and the
   settings window shows only a full-window sign-in screen (`#gate` in `settings.html`).
2. **Setup guide** (`#onb` in `settings.html`, opened automatically while `onboarded` is missing): Welcome -> Sign in (required, "Next" is
   disabled until signed in, "Skip setup" hidden, moves on by itself after sign-in) -> Preferences -> Instagram/YouTube/X sign-in (per-site
   "Sign in" / "Log out", auto-detected) -> "Which coding agent do you use most?" -> "Connect <agent>" (other agents under "Other agents I
   use") -> Done. Finishing it writes `onboarded` and turns **Launch at login** on (LaunchAgent).
3. **The account keeps**: (a) *preferences* in Supabase `user_preferences` (synced keys listed in `account_sync.rs::SYNCED_KEYS`; saved 3 s
   after every change; restored on sign-in; at app start this machine's settings win unless the account has none yet); (b) the *plan* from
   `entitlements` (all accounts are Free; there is no payment provider); (c) the *Instagram/YouTube/X logins, on this Mac only* (one browser
   data store per account; never uploaded, because a session cookie is as good as a password).
4. **Settings pages**: Account (name, email, sign-in method, plan, devices, Sign out, Delete account; no name editing), Plans & Billing
   (Free / Pro "Planned" / Teams cards), General (the Account row shows the signed-in name + email with "Manage..."). The account window
   (`assets/account.html`, `account_ui.rs`) **closes by itself** after a successful sign-in (not while a sign-up waits for its emailed code,
   not for account management).
5. **Look**: the Wispr Flow design (`design.md` was the spec): cream canvas, rounded panel, EB Garamond headings + Figtree (both embedded as
   base64 in `settings.html`), ink buttons, lavender primary buttons in the guide, forest-green accents. Default appearance for new installs is
   **Light**. The real Vibe Play logo (pixel-art window with `</>` and a play triangle, from `assets/vibeplay.ico`) is embedded as a PNG.
6. **One settings page for both apps**: `crates/waitplay-app/assets/settings.html` (the old `win_settings.html` was deleted). It branches on
   `IS_MAC = /Macintosh|Mac OS X/.test(navigator.userAgent)`: macOS keeps the **Permissions pane**, the **Show Dock icon** switch, the
   transparent-title-bar drag area (`body.mac .dragzone`, `data-drag` -> `drag` / `zoom` IPC), Finder/Mac wording and the Command/Option symbols.
   The Permissions step was removed from the guide on both platforms.

### 2.2 Code map (macOS side)

| Area | Where |
|---|---|
| Mac app (tray/menu bar, widget, settings window, IPC) | `crates/waitplay-app/src/mac/app.rs`. New this round: `account_gate`, `watch_account`, `fetch_prefs`, `save_prefs`, `on_prefs`, `open_site`, `settings_default_size`, IPC arms `watchLogins`, `logoutSite`, `openSite`, `finishOnboarding`, `restartOnboarding`, `setName`/`signOut`/`signOutOthers`/`revokeDevice`, event `Ev::Prefs`. |
| Shared account helpers | `src/account_sync.rs` (onboarding marker, `synced_prefs`, `restore_patch`), `src/account_ui.rs` (account window, `user_id()`, `service()`, closes on sign-in), `crates/waitplay-auth` (Supabase client, Keychain store, `fetch_preferences` / `save_preferences`). |
| Per-account browser data | `src/profile.rs`: `set_active`, `resolve`, **`store_id()`** (16-byte WebKit data-store id; `None` = default store), `companion/webview2.rs::with_store` applies `with_data_store_identifier` on macOS. Used by the entertainment window (`companion/mod.rs`) and the login helper. |
| Login detection | `src/logins.rs`: `detect` (cookie names only), `write_state`, `run_helper` (`--logins` / `--logout=`), `Logins::{state,log_out,pause}` (tray side only reads the file). The open entertainment window also writes the file every 3 s (`companion/mod.rs::report_logins`). |
| Widget page (shared with Windows) | `assets/mac_widget.html`. Hover: `pointerenter` -> `peek` class after 120 ms (grows 5% from the top edge) -> expands after 200 ms; `pointerleave` -> collapses after 220 ms. Windows-only parts are behind `S.clip` (clip-region morph, drag, spring easing `.vn`). |
| Settings page | `assets/settings.html` |
| Packaging | `packaging/macos/build_app.sh`, `smoke.sh`, `verify_release.sh`, `Info.plist.in` (`LSMinimumSystemVersion` 11.0, `LSUIElement` true), `.github/workflows/macos.yml`, `docs/MACOS.md`, `docs/RELEASE_SIGNING.md`. |

## 3. Windows-only on purpose (do not port unless asked)
- The Venu-style fused notch with concave shoulders, spring easing and the Rust-animated window clip (`S.clip`, `win/native.rs::NotchShape`).
  macOS keeps its own widget: an opaque black shape with the moving edge light, sized to the real camera notch (`platform::notch_size`).
  Note: `mac/app.rs` still attaches a native `NSVisualEffectView` (`platform::Glass`) and has a `shape` handler for it, but the page never
  sends `shape` messages (the page header says nothing depends on macOS blur), and `docs/MACOS.md` still describes a "Liquid Glass bar".
  Verify on the Mac whether the native view shows anything; either feed it the shell rectangle or remove it and fix the doc.
- Per-account profile *folders* (`profile::account_dir`): macOS uses WebKit data stores instead.
- Windows Credential Manager, Run-key login item, fullscreen-app hiding, tray left-click = settings.

## 4. Test plan: run each, record pass/fail, fix failures

Prerequisite for all: a test Google account and (optionally) an email/password account. Use a fresh state for A-series:
`pkill waitplay; rm -rf ~/Library/Application\ Support/WaitPlay ~/Library/Logs/WaitPlay` then sign out/delete the Keychain item for the app.
Run with `target/release/waitplay --widget` from Terminal so you can see stderr, and `tail -f ~/Library/Logs/WaitPlay/waitplay.log`.

### A. Account gate and sign-in
| ID | Steps | Expected | If it fails, look at |
|---|---|---|---|
| A1 | Fresh start, nobody signed in | Settings window opens by itself on the Welcome screen of the guide; widget title "Sign in to continue"; log has no "automation enabled"; `waitplay --toggle` prints enabled False or the tray toggle does nothing | `mac/app.rs` `init` / `account_gate` |
| A2 | Guide -> "Get started" -> "Sign in or create account" | Account window opens; "Next" in the guide stays disabled | `account_ui.rs::open`, `settings.html` `buildOnb` |
| A3 | Sign in with Google (system browser -> loopback `http://127.0.0.1:<port>/auth/callback/<nonce>`) | Account window **closes by itself**; guide moves to Preferences; log "account changed: signed in"; Keychain item exists | `account_ui.rs` `__done` branch; `waitplay-auth` (`service.rs`, `callback.rs`). The Supabase redirect allow-list must contain `http://127.0.0.1:*/auth/callback/*` |
| A4 | Same with email + password; and a sign-up that needs the emailed code | Password sign-in closes the window; the code step stays open until verified, then closes | same |
| A5 | Settings -> Account | Shows name (or "Not set"), email, Verified pill, "Signed in with", initials avatar, Plan Free, **no name fields / Save**, devices list with exactly one "This device" (a duplicate row with the same name is hidden) | `settings.html` `buildAccount` |
| A6 | General -> account row | Title = name (else email), second line email, button "Manage..." | `paneGeneral` |
| A7 | Account -> Sign out | Full-window sign-in screen appears over Settings; widget "Sign in to continue"; entertainment windows closed; automation off; `active-account` contains `-` | `watch_account` |
| A8 | Quit and relaunch while signed in / while signed out | Signed in: no guide, no gate (cached login, even offline). Signed out: gate again | `init` |
| A9 | Delete account (disposable account only) | Confirmation requires typing the email; afterwards signed out and local data removed | `account.html`, `service.rs::delete_account` |

### B. Setup guide and settings page (WKWebView rendering)
| ID | Steps | Expected |
|---|---|---|
| B1 | Open every settings pane in Light and Dark appearance | Cream (light) / warm-dark (dark) Flow look, EB Garamond headings, no layout overflow, no console errors (enable Safari Web Inspector if needed). **Check `color-mix()` pills** (green/orange/red/accent): if they render untinted on your macOS version, replace `color-mix(in srgb, X N%, transparent)` with explicit `rgba()` fallbacks in `settings.html` |
| B2 | Window chrome | Window opens at about 1380x850 (max 92% of the screen, min 760x540); the traffic lights do not overlap the "Vibe Play" brand (`body.mac .dragzone` is 40 px); dragging the sidebar top / title area moves the window; double-click zooms |
| B3 | Sidebar | Account, Plans & Billing, General, Sessions, Entertainment, AI Agents, Widget, Sounds & Alerts, Insights, Shortcuts, **Permissions**, About. General has the **Show Dock icon** switch |
| B4 | Guide step Preferences | Site toggles, "Open first", widget position (Notch / Top right / Bottom right / Bottom left), "When the agent finishes", Notifications, Sounds. **No "Start with Windows/Mac" switch** (launch at login is on by default) |
| B5 | Guide step coding agent | Agent cards (detected first) -> "Connect <agent>" with a Connect button; Claude Code writes hooks into `~/.claude/settings.json`; Cursor/Antigravity show their manual hook commands |
| B6 | Finish the guide | `onboarded` written; `settings.json` has `"launchAtLogin": true`; `~/Library/LaunchAgents/com.waitplay.app.plist` exists (`mac/login_item.rs`); log "login item installed" |
| B7 | About | Real logo, version, Website/Support, "Check for updates", Quit; **no** "Show log file" or "Run setup again" buttons (the Agents pane still has "Show log file in Finder") |
| B8 | Permissions pane | Accessibility / Screen Recording cards open the right System Settings pane (`mac/permissions.rs`) |

### C. Per-account site logins (the riskiest new logic)
Needs **macOS 14+** for isolation (check `sw_vers`). On macOS 13 and earlier every account shares one store; document that.
| ID | Steps | Expected |
|---|---|---|
| C1 | Account 1 signs in, signs in to Instagram in the entertainment window (`waitplay --game --site=instagram`), quits | `profile-owner` = account 1's id; the default WebKit store holds the Instagram cookie (so logins from before this update survive) |
| C2 | Sign out, sign back in with account 1 | Instagram still signed in; `active-account` toggles `-` then the id |
| C3 | Sign out, sign in with **account 2** | Entertainment window shows Instagram signed **out**; account 2 gets its own store (`store_id()` non-nil); signing in to a site as account 2 does not affect account 1 |
| C4 | Guide "sites" step | Rows show "Signed in ✓ / Sign in" automatically (no "I'm signed in" button); signing in inside the window flips the row within ~3 s |
| C5 | "Log out" on a site | `waitplay --logout=<site>` runs; row flips to "Sign in"; cookies are gone in the entertainment window |
| C6 | Open a site window **while** the guide's sites step is showing | The window renders normally (no blank/black page) and no second web view fights it. (On Windows an earlier version opened a second web view on the same profile and every site window turned black; the tray app must never open a web view on the entertainment store; it only reads `vibeplay-logins.json` and starts the helper when no window is open) |
| C7 | Helper process | `waitplay --logins` exits by itself, shows no Dock icon, and writes a fresh `vibeplay-logins.json`. **Unknown:** whether a `WKWebView` inside an `ActivationPolicy::Prohibited` process can load `about:blank` and return cookies. If not, switch the helper to `Accessory`, or read cookies from the tray process behind a `pause` window, or read the WebKit cookie file directly |
| C8 | Cross-process cookie freshness | Sign in to X in the window, check the file within 3-6 s. The window process writes it itself, so it should be right; the helper process may see stale cookies until WebKit flushes. If stale, add a short wait/`WKHTTPCookieStore` flush before `detect` |

### D. Preferences sync
| ID | Steps | Expected |
|---|---|---|
| D1 | Change widget position / sounds / appearance | 3 s later the log has no "preferences could not be saved"; Supabase `user_preferences.data` row for the user updated (dashboard) |
| D2 | Sign out and in again, or sign in on another machine (Windows build works) | Preferences restored; log "restoring N saved preferences"; widget moves to the saved position |
| D3 | Settings that must NOT sync | `launchAtLogin`, `soundCustomFile`, `watchers`, `showDockIcon` are not in the saved row |
| D4 | Cross-platform | A Windows-saved `widgetPosition` of `top-center` shows as "Notch" on Mac and works with and without a camera notch |

### E. Widget and hover
| ID | Steps | Expected | Notes |
|---|---|---|---|
| E1 | Move the pointer slowly onto the closed widget | After ~120 ms it grows ~5% (top-centre: from the top edge), after ~200 ms it expands to the panel; leaving collapses it ~220 ms later and removes the grow | **Hover no longer depends on WebKit pointer events.** `mac/app.rs::on_pointer` (`Ev::Pointer`, every 50 ms) reads `platform::cursor_logical()` and calls `wpWidget.pointer(x, y)` while the pointer is over the widget window (and `pointer(-1,-1)` once when it leaves); the page then ignores DOM enter/leave. Tested only in a browser page with a simulated feed, plus type-check. If it fails on a Mac, check `cursor_logical()` against `outer_position()` (both logical, top-left origin) before anything else. Also check CPU at idle (50 ms wake-up) |
| E2 | Fast pass over the widget | No grow, no expansion | |
| E3 | Click toggles expansion; Escape closes | | |
| E8 | Start the app; toggle the widget off and on | The notch drops in from above the screen edge (~300 ms spring) and leaves upward; the floating pill fades and rises | Entry/exit CSS: `#shell.hide` (applied instantly), `.hide.out` (animated exit via `wpWidget.fadeOut`). Verified in a browser page only |
| E9 | In Terminal.app (or iTerm2) run `claude`, give it a prompt that needs a permission (e.g. `rm` something in a temp folder) | The island opens by itself with "Claude Code asks to use Bash", the command, **Allow / Deny / Ask in terminal**. Allow/Deny answer Claude without touching the terminal; Ask (or 55 s of silence) shows Claude's own prompt | Needs the hook reinstalled once (Settings → AI Agents → Reconnect) so `PermissionRequest` is in `~/.claude/settings.json`. Works end to end on Windows with the real binaries; on a Mac only the bridge/hook/page parts are unit tested. Setting: Sounds & Alerts → "Approve from the island" |
| E10 | Open two Terminal.app windows, run `claude` in each (different folders), select a session row in the island, press **Jump to this session** | The right terminal window/tab comes to the front (Terminal.app and iTerm2 select the tab by tty via AppleScript; VS Code/Cursor/Windsurf/Zed/JetBrains reopen the folder; other apps just activate). Rows show `Claude Code  <folder>` | `jump_service.rs` (the `TerminalJumpService` port, with `JumpEnv` fakes; shared dispatch with Windows) is unit tested; the AppleScript for iTerm2 (`select w`, `tell w to select t`, `select s`) is not verified. macOS may ask for Automation permission for Terminal/iTerm. More terminals: rows E-J1 to E-J8 |
| E11 | Make Terminal.app (or iTerm2 / VS Code) full screen on its own Space, then give an agent a prompt | The island stays and the entertainment window opens over the full-screen app, on that Space, without switching desktops. A full-screen video (QuickTime) still hides the widget | `platform::allow_over_fullscreen` (collection behavior `CanJoinAllSpaces | FullScreenAuxiliary`) on the widget and the companion window; `is_work_app` decides which full-screen apps do not hide the widget. Unverified on a real Mac |
| E-J1 | iTerm2: open two tabs and one split pane, run `claude` in each (same folder), select a row, **Jump to this session** | The exact tab and split pane is selected (matched by `$ITERM_SESSION_ID`'s GUID = the session `id`, or by its tty) | The AppleScript (`id of s` / `tty of s` / `select w`, `tell w to select t`, `select s`) follows iTerm2's scripting dictionary and was never run. Automation permission prompt expected |
| E-J2 | Ghostty (1.3+, AppleScript on): two tabs or splits in the same folder, `claude` in each, prompt in one, then jump from the island while another tab is in front | The tab/split that received the prompt is focused. The hook asks Ghostty for `id of focused terminal of selected tab of front window` only on the prompt event (1 s cap, `common::ghostty_focused_terminal`); the jump matches that `id`, then `working directory` | Needs Ghostty's AppleScript support (`macos-applescript` on). Unverified: terminal `id` format, `activate window`, `select tab`, `focus` command names. Without an id the folder is matched, so two splits in one folder may pick the wrong one |
| E-J3 | tmux inside Terminal.app / iTerm2 / Ghostty / VS Code: `tmux new -s a`, `claude` in pane 1, split, switch to another window and another terminal tab, then jump | tmux selects the window and pane (`select-window`/`select-pane -t %N`, pointing the attached client at the session first with `switch-client -c <client tty>` when it shows another one) and the terminal tab that owns the **client** tty comes forward (Terminal.app / iTerm2 by tty; others just activate) | The app is found from the client's tty with `ps -t` and its parent chain (`MacHost::host_of_tty`). iTerm2 started with `tmux -CC`, and a GUI-launched app without Homebrew in the usual place, are not covered. tmux socket comes from `$TMUX` |
| E-J4 | Zellij (`zellij`, `claude` in a pane of tab 2, stay on tab 1), jump | Zellij switches to tab 2 (`zellij --session <name> action list-panes --json --tab` then `go-to-tab`) and the terminal that hosts it (from `__CFBundleIdentifier`/`TERM_PROGRAM` of the pane) comes forward | `list-panes --json` needs a recent Zellij; older ones only get the terminal activated. Unverified |
| E-J5 | WezTerm: two panes/tabs, `claude` in one, jump | `wezterm cli activate-pane --pane-id $WEZTERM_PANE`, then WezTerm comes forward (also Kaku through its own `kaku cli`) | Binary looked up in `/Applications/WezTerm.app/Contents/MacOS/wezterm`, `~/Applications`, Homebrew paths. Unverified |
| E-J6 | kitty with `allow_remote_control socket-only` and `listen_on unix:/tmp/kitty`, `claude` in a window, jump from the island | `kitten @ --to <KITTY_LISTEN_ON> focus-window --match id:<KITTY_WINDOW_ID>` focuses the window, then kitty comes forward. Without remote control it only activates kitty | Unverified; `kitten` looked up in `/Applications/kitty.app/Contents/MacOS` and Homebrew |
| E-J7 | cmux: `claude` in a surface, jump | cmux's local socket gets `surface.focus` for `$CMUX_SURFACE_ID`, then cmux comes forward. Socket: `$CMUX_SOCKET_PATH`, `/tmp/cmux-last-socket-path`, `~/Library/Application Support/cmux/cmux.sock`, `/tmp/cmux.sock` | JSON-RPC request shape taken from cmux's behaviour as observed, never run against a real cmux |
| E-J8 | Warp and Zed/JetBrains: `claude` in a Warp tab; `claude` in the integrated terminal of Zed / IntelliJ | Warp: only Warp comes forward (it has no way to pick a tab from outside without the Accessibility permission, which Vibe Play does not ask for). Zed / JetBrains / VS Code family: the window that has the project folder opens in front (`open -b <bundle> <folder>`) | Known limit, by design |
| E-J9 | Jump right after a hook fired (within ~2 s of starting `claude` in Ghostty / iTerm2 / Terminal.app / tmux / Zellij / kitty / VS Code, before the monitor has resolved the session), then again 10 s later | Both jumps reach the exact place. The first uses `jump_service::target_from_env` (hook environment + terminal device + process tree; for `$TMUX_PANE` it asks tmux `display-message -p -t %N` and `TmuxPaneResolver::host_terminal_app`), the second the target `jump_resolver` stored. A session whose host is unknown just brings the host window forward (no Finder window opens). Log line `jump: ...` names what was done | `jump_service.rs::target_from_env`, `platform/macos.rs::jump_to_session` |
| E-F1 | With `Suppress notifications for the frontmost terminal` on, run `claude` in two Ghostty / iTerm2 / Terminal.app tabs of ONE window, keep tab 1 in front, finish a task in tab 2, then in tab 1 | Tab 2 (not in front) announces its finish, tab 1 stays quiet. The first decision after a session appears uses the window only; from the second one on the tab is asked (osascript, 1 s timeout, on the `wp-foreground` thread, answers cached 1.5 s) | `foreground_probe.rs::sessions_in_front`, `mac/app.rs::quiet_sessions` |
| E-T2 | A session found by looking at the processes (started before Vibe Play, no hook environment) in tmux / Ghostty / iTerm2 / Terminal.app, finished | The reply box is offered and the reply arrives: the text goes to the tmux pane / Ghostty terminal / iTerm2 session / Terminal tab that `jump_resolver` stored in the session's jump target (`text_send::with_jump_target`) | `text_send.rs`, `island_adapter.rs` |
| E-Q | In Terminal.app (or iTerm2) run `claude` and ask it something that makes it call its question tool (e.g. "ask me which of two databases to use before you start"); then ask it to plan a change in plan mode and let it finish the plan | The island opens by itself with "Claude Code has a question", the question text and one button per option (plus **Ask in terminal**); picking one answers Claude without touching the terminal and it continues with that choice. A plan shows **Approve plan / Keep planning / Ask in terminal**. Questions with several questions or several answers are left to the terminal on purpose | Needs the hook reinstalled once. Bridge, hook output JSON and page are unit tested / checked in a browser tab; the real `AskUserQuestion` / `ExitPlanMode` round trip is verified only if you can run it on the Mac |
| E-U | Open Settings → **Usage**. With Claude Code installed and no status line of your own, press **Enable**, then run `claude`, send one message, press **Refresh**. Also run `codex`, send one message, **Refresh** | Claude Code shows 5-hour and 7-day bars with the reset time (Pro/Max plans only; otherwise "Not available" with the reason); Codex shows its two windows. `~/.claude/settings.json` gained a `statusLine` whose command is `'<app>/Contents/MacOS/waitplay-hook' statusline` (a `.waitplay-backup` copy exists). If you already had a `statusLine`, it is untouched and the pane says so | Parsers, settings writer and file lookup are unit tested with fixtures on Windows; the single-quoted command runs under `/bin/sh` and the `~/.codex/sessions/**/rollout-*.jsonl` layout is unverified on a Mac. Last readings are cached in `~/Library/Application Support/WaitPlay/usage-cache.json`; the status line numbers land in `claude-rate-limits.json` next to it. Claude Code must be restarted for a newly added status line |
| E-D | Open 3 terminals (Terminal.app, iTerm2, VS Code's terminal), run `claude` in two of them and `codex` in the third, **before** launching Vibe Play (or quit and relaunch it). Hover the notch and expand the list | Within ~10 s the three show as **Idle** rows (agent name, project folder, "Open, waiting for your prompt"), none counted as working, the notch stays in its idle look. Send a prompt in one: only that one turns Working. Quit one `claude`: its row disappears within ~10 s. Selecting a row and pressing **Jump to this session** brings that terminal forward (tty is taken from `ps`) | Scan = `/bin/ps -Ao pid=,ppid=,tty=,command=` plus one `/usr/sbin/lsof -a -d cwd -Fn -p <pids>` for the folders (3 s timeout each); parsing, recognition and merging are unit tested with captured-format fixtures on Windows, the two commands were never run on a Mac. Check that the Claude **desktop app** (`/Applications/Claude.app`) does not appear as a session and that a `node …/codex.js` launcher plus its `codex` child show once |
| E-R | With the three sessions above open and one of them finished a task, quit Vibe Play from the menu (or `kill` the `waitplay-bridge` process) and start it again | The bridge log says `Sessions restored: N`; the rows come back at once as Idle/Done with project and terminal, **never as Working**; rows whose terminal you closed in between disappear after the first scan (~10 s). `~/Library/Application Support/WaitPlay/sessions.json` exists, holds no prompt text, and is rewritten within a few seconds of a change | Persistence logic is unit tested; the path is `app_support_dir()/sessions.json` |
| E-T | In a tmux pane, iTerm2, Ghostty (1.3+, AppleScript on) and Terminal.app run `claude`, finish a task (row turns Done) or leave it asking in the terminal, open the island, select the row and type a reply, press **Send** (also: the question card's "Or type a reply into the terminal" box) | The reply plus Enter appears in the terminal of exactly that session: tmux `send-keys -t %N -l -- <text>` then `Enter` (any terminal, no window moves); iTerm2 `write text` to the session matched by `$ITERM_SESSION_ID`/tty; Terminal.app `do script <text> in <tab matched by tty>`; Ghostty `input text` + `send key "enter"` to the terminal matched by its `id` only (never by folder). Other Mac terminals (Warp, kitty, WezTerm without a pane, editors) show no reply box. WezTerm with a pane: `wezterm cli send-text --pane-id N` (paste) then `--no-paste "\r"` | `text_send::plan` (`crates/waitplay-app/src/text_send.rs`, shared with Windows) is unit tested, the AppleScript and tmux/WezTerm calls were never run on a Mac. Unverified: `do script` into a tab whose foreground process is `claude` types into it instead of starting a new command; iTerm2 `write text` with line breaks; Ghostty `input text`/`send key` names; tmux `-l --` and the `\;` escape for a text ending in `;`. Automation permission prompt expected. A line break inside the reply is sent as a literal line feed to these terminals |
| E-A1 | Settings → AI Agents with any of Gemini CLI, Qwen Code, Kimi CLI, Grok Build, Hermes Agent, Factory, CodeBuddy, ZCode or Pi installed (their folder `~/.gemini`, `~/.qwen`, `~/.kimi` or `~/.kimi-code`, `~/.grok`, `~/.hermes`, `~/.factory`, `~/.codebuddy`, `~/.zcode`, `~/.pi` exists) | The pane lists all 16 agents; each present one shows **Detected** and a **Connect** button; after Connect it shows "Connected through <file>", and **Remove** takes only Vibe Play's entries out again. Files: `~/.gemini/settings.json`, `~/.qwen/settings.json`, `~/.codebuddy/settings.json`, `~/.factory/settings.json` (or `hooks.json` for events that file already defines), `~/.zcode/cli/config.json` (`hooks.enabled` becomes true), `~/.grok/hooks/waitplay.json`, `~/.kimi/config.toml` and `~/.kimi-code/config.toml` (`[[hooks]]` blocks behind a `# vibe-play` marker comment), `~/.hermes/config.yaml` (entries under `hooks:`), `~/.pi/agent/extensions/waitplay.ts`. A `.waitplay-backup` copy of each edited file exists; a file that is not valid JSON/UTF-8 is reported and left alone | Installers are unit tested with temp-dir fixtures on Windows (idempotent, keep the user's own entries, moved-app detection, refusal on unreadable files); the macOS side differs only in the hook command quoting (`'…/waitplay-hook' <agent>`, POSIX single quotes) and the Mac folder names. Hermes honours `$HERMES_HOME`. Never run against a real agent on a Mac |
| E-A2 | In Terminal.app run `gemini` (also `qwen`, `kimi`, `grok`, `hermes`, `droid`, `codebuddy`, `pi`, ZCode) after Connect, send a prompt that needs a tool, then let it finish | The island shows the agent by name (Gemini CLI, Qwen Code, Kimi CLI, Grok Build, Hermes Agent, Factory, CodeBuddy, ZCode, Pi) as Working while it runs, Waiting when it asks for permission (Gemini `Notification`, Qwen/CodeBuddy/Factory `permission_prompt`, Hermes `pre_approval_request` and the `clarify` question) and Done at the end; Jump to this session works from the row. Esc during a turn ends it at once for Grok (`StopCancelled`) and Factory (`idle_prompt`); the others have no cancel hook, so the heartbeat helper stops after 8 min of silence and the bridge completes the row 20 s later | Payload field names and event names follow the agents' public hook docs; each mapping is unit tested with fixture payloads (`waitplay-hooks/src/agents.rs`). Never run against a real agent on a Mac. Hermes asks once to approve the new hooks; CodeBuddy may ask you to review them in its `/hooks` panel; Pi must be restarted to load the extension |
| E-A3 | Qwen Code: Connect, run `qwen`, ask it to run a shell command that needs approval | The island opens with "Qwen Code asks to use run_shell_command" and **Allow / Deny / Ask in terminal**; Allow/Deny answer Qwen without touching the terminal (the hook prints `hookSpecificOutput.decision.behavior`), Ask or 55 s of silence shows Qwen's own prompt | Qwen's `PermissionRequest` hook is the only one of the nine whose answer format is documented; Gemini, Kimi, Grok, Hermes, Factory, CodeBuddy, ZCode and Pi are report-only. Unverified against a real Qwen Code |
| E-A4 | Codex (CLI or Codex.app): Settings → AI Agents → Codex shows "follows Codex's session files"; press **Connect**, then run `codex` and ask it to run a command that needs approval | `~/.codex/hooks.json` (or `$CODEX_HOME`) holds four `waitplay-hook codex-hook` hooks (SessionStart, UserPromptSubmit, PermissionRequest, Stop) marked "Managed by Vibe Play", `config.toml` has `hooks = true` (`codex_hooks` for Codex older than 0.130) and a `.waitplay-backup` copy of each file that existed; the island opens with the permission card and Allow/Deny answer Codex without the terminal prompt, Ask or 55 s of silence shows Codex's own prompt; **Remove** takes the four hooks and the flag Vibe Play switched on away again; moving the app shows a Repair banner | Unverified on a Mac: `codex features list` / `--version` is asked through `env codex`, `/Applications/Codex.app/Contents/Resources/codex` and Homebrew; the `PermissionRequest` answer format is the one Open Island prints |
| E4 | Camera-notch Mac vs external display / pre-2021 Mac | Camera notch: shape starts exactly the size of the hardware notch (`platform::notch_size`), flush with the display top; no notch: floating capsule under the menu bar | Check the 5% grow does not clip at the screen edge (`PAD_X`/`PAD_B` in the page) |
| E5 | Status states | Idle / Working (timer, bars) / Waiting / Done / Error colours; toasts; session list; mascot | |
| E7 | Native glass view | Look closely behind the widget: is there any blur/tint from the attached `NSVisualEffectView`? If not (expected), decide: feed it (`reportShape`-style message from the page) or delete `platform::Glass` and update `docs/MACOS.md` | |
| E6 | Corner positions | Top right / Bottom right / Bottom left pills render and expand; (drag is Windows-only, see 5.5) | |
| E-L1 | Settings → General → Language: pick 简体中文, 繁體中文, English, then System (with macOS set to Chinese / English) | Menu-bar menu, Settings page and widget switch immediately, no restart; System follows `NSLocale.preferredLanguages` (`macos_display.rs::system_language_tag`); a reopened Settings window starts in the language (`pages::localized_page`) | |
| E-D1 | Settings → Widget → Display: Automatic, Main display, Display with the pointer, Display of the active window, then each listed display (needs 2 displays, ideally one with a camera notch) | Automatic picks the notch display, else the main one; pointer/active modes move the widget after ~1 s on the other display (`FollowDebounce`, no flicker); the list shows display names and pixel sizes; ids are `CGDisplayCreateUUIDFromDisplayID` UUIDs (`macos_display.rs`, UNVERIFIED), the notch test is `has_notch` | |
| E-D2 | Choose the external display, unplug it, replug it | While unplugged the widget moves to the automatic display and the list keeps the display as "Unavailable" under its old name; on replug the widget goes back to it | |
| E-I1 | Run `claude`, give it a prompt that needs a permission. Do not touch the mouse | The island opens by itself with the approval card (headline, "You: …" line, command box, Allow / Deny / Ask in terminal, the agent's "always allow" buttons, "Deny and stop Claude"); the card stays while the pointer is on it, closes when the request is answered; a second request waits and shows after the first (`island_adapter::Host::announce`, `island_surface::Coordinator`) | UNVERIFIED on a Mac |
| E-I2 | Finish a task while the island is closed (terminal not in front) | A completion card opens (what the agent answered, a reply box when the terminal can be typed into), closes by itself after the card time (Settings → Sounds & Alerts → Island cards, default 10 s) unless the pointer is on it; with the terminal in front and "Skip notifications for the terminal in front" on, no card | The card timer runs on the 1 s tick |
| E-I3 | Hover the closed island, move away; click it open, move away; open a card, press Esc; turn "Keep the island open until I decide" on with a request pending and try Esc / click / leaving | Hover-opened closes on leaving; click-opened closes on leaving (the page cannot see clicks outside its window); a pending request blocks all of them with the switch on (`should_block_dismiss`); "Open when the pointer rests on it" off disables hover opening | |
| E-I4 | A question card with several questions / a multiple choice / an "Other" option, then Submit; and a typed reply | Picks light up (state is `QuestionForm` in Rust); Submit stays disabled until every question has an answer and a picked "Other" has text; a typed reply answers every question; the answers reach the agent | Typing needs the window key: the page sends `inputFocus`, the app calls `set_focusable(true)` + `set_focus()` — UNVERIFIED on macOS (it was `with_focusable(false)`) |
| E-I5 | Settings → Widget → Island / Session list; change Right side (count / agents), Centre label, Fill, State marker, Group by, Order by, fold time | Closed island shows the count or one tile per agent in its right ear; the label replaces the status text (beside the mascot on a camera-notch Mac); rows are grouped / ordered / marked as chosen; usage chips (Cl 5h / 7d) show in the opened island | Two profiles (notch / floating pill): the rows edit the one the widget position uses |
| E-I6 | Settings → About → Island debug tools on, then each scenario | The island shows the made-up sessions (closed, list, approval, question, completion, long completion); answering a made-up card posts nothing; "Back to the real island" ends it | |
| E-P1 | Open the widget with `claude` / `codex` running in Terminal, iTerm2 or Ghostty; watch `waitplay.log` / the bridge | `process_monitor` posts a `ProcessReport` ~4 s after start, every 2 s while the startup resolution lasts, then every 60 s with a live session (300 s without); it never blocks the UI (worker thread `wp-monitor`); quit the agent: the session leaves the island 2 polls later | UNVERIFIED on a Mac |
| E-P2 | Open and quit Codex.app, Claude desktop, Cursor, Conductor, OpenCode desktop with a session of each | `probe_apps` (one `NSWorkspace.runningApplications` listing from the worker thread, bundle ids `com.openai.codex`, `com.anthropic.claudefordesktop`, `com.todesktop.230313mzl4w4u92`, `com.conductor.app`, `ai.opencode.desktop`) keeps those sessions alive while the app runs; a Codex.app launch / quit is reported within ~2 s | `runningApplications` off the main thread is documented thread safe but only refreshes while the main run loop runs: UNVERIFIED |
| E-TP1 | Ghostty (1.3+), Terminal.app and iTerm2 each with `claude` / `codex` in two tabs; close one tab; watch the session rows | `terminal_probe::session_resolution_report` runs the three AppleScripts (`osascript -e`, 1 s cap): the closed tab's session goes Stale (then Detached after 15 min), the open one stays Attached with its jump target corrected to the tab's Ghostty id / tty; a script that fails or times out leaves the app's grace windows (120 s live, 15 min stale) in charge and the report non-authoritative | Matching logic is unit tested with Open Island's fixtures on Windows; the AppleScripts (`ghostty_script`, `terminal_script`, `iterm_script`) are copied from Open Island and never ran from Rust. UNVERIFIED: Ghostty's `terminals` / `working directory` / `name` properties need its AppleScript support on; the first call asks for Automation permission per app |
| E-TP2 | Put Ghostty, Terminal.app, then iTerm2 in front with the session's tab selected; look at the "Skip notifications for the terminal in front" behaviour | `foreground_probe::matches_jump_target`: `NSWorkspace.frontmostApplication.bundleIdentifier` picks the app, one AppleScript asks the focused terminal id (Ghostty) / tty (Terminal) / id + tty (iTerm2) and it is compared with the session's jump target; any other frontmost app is "not in front" | UNVERIFIED on a Mac (same Automation permission prompts) |
| E-JR1 | Ghostty (1.3+), Terminal.app, WezTerm, tmux (Homebrew) each with `claude` running; let the monitor post a `ProcessReport` and look at the session's jump target in the bridge (`GET /sessions`) | `jump_resolver::resolve_jump_targets` fills in the Ghostty terminal id / cwd / title (AppleScript over `osascript -e`, 3 s cap), the Terminal.app tab tty + custom title, the WezTerm pane id + cwd + tty (`wezterm cli list --format json`, `file://` cwd decoded), the tmux `session:window.pane` + tty (`list-panes -a`, `<\|>`-separated); a terminal that is not running yields nothing | Matching and correcting are unit tested; the scripts are copied from Open Island and never ran from Rust. `NSRunningApplication.runningApplicationsWithBundleIdentifier` (objc2) and the 3 s caps are UNVERIFIED |
| E-JR2 | Warp: `claude` in a Warp tab (Warp 0.2025+ stable, Group Container database), two tabs in the same folder | `tmux_pane` / `warp_sqlite`: `warp_sqlite::default_warp_pane_resolver` walks `ps` up to the `.../Warp.app/... terminal-server` helper, takes the shell's index among `pgrep -P <terminal-server>` and maps it to the pane uuid in `warp.sqlite` (opened `SQLITE_OPEN_READONLY`, 60 ms busy timeout); without that it matches the folder (`terminal_panes.cwd`, then the `cd <dir>` command history). The session's jump target gets `warpPaneUUID` | Queries and fixtures are Open Island's, tested on Windows against synthetic databases; never run against a real Warp. Warp's Group Container path is sandbox-protected: reading it may need Full Disk Access. UNVERIFIED |
| E-JR3 | tmux inside iTerm2 and inside VS Code's terminal at once, an agent in each | `tmux_pane::TmuxPaneResolver::host_terminal_app`: `list-clients -t <session>` -> client tty -> `ps -t <tty> -o pid=` -> climbs `ps -o ppid=` until a command line contains `iTerm.app/.../iTerm2`, `Visual Studio Code.app`, ... and names the host app per session | Pure walk is unit tested with canned chains; the real `ps` output shape is UNVERIFIED |

### F. Agent integration end to end (smoke, per agent you have)
Install Claude Code hooks from the guide, then run a real prompt: the notch shows "<Agent> is working" with a timer, the entertainment window opens on the preferred site, hides/closes when the agent finishes (per "When the agent finishes"). Also run `waitplay-hook simulate` and `bash packaging/macos/smoke.sh` (see 5.1; it needs the fix there first).

### G. Build, install, update
`build_app.sh` produces `.app` + `.dmg` for both architectures; install the DMG on a clean user account; Gatekeeper behaviour (unsigned: right-click Open); LaunchAgent starts the app at login and the app starts silently into the menu bar; installing a newer build over the old one keeps settings, logins and account. Keychain access prompts after an update are expected for ad-hoc signed builds.

## 5. Work left to complete (do these, then re-run section 4)

1. **Fix the macOS smoke test / CI (it will break).** `packaging/macos/smoke.sh` starts the app and expects a prompt to open the
   entertainment window and a widget at `bottom-right`. The app now starts **signed out**, so the gate keeps automation off and the guide
   opens. Add a test-only bypass: in the `test-hooks` feature build only (`crates/waitplay-app/Cargo.toml`: `test-hooks = []`), make
   `account_gate()` return false and skip the gate in `init` when `WAITPLAY_TEST_SKIP_ACCOUNT=1` (do the same in `win/app.rs`), have
   `smoke.sh`'s `new_env` create `.../WaitPlay/onboarded`, and set the env var. Re-check the smoke expectations against current defaults
   (the default widget position is the notch / `top-center`, not `bottom-right`; the settings window is larger; screenshots 02/06 changed).
   Update `.github/workflows/macos.yml` accordingly. Keep a shipped binary unable to skip the gate.
2. **Rename macOS artifacts to Vibe Play.** `build_app.sh`, `verify_release.sh`, `.github/workflows/macos.yml`, `docs/MACOS.md`,
   `docs/RELEASING.md`, `docs/RELEASE_SIGNING.md`: `WaitPlay.app` -> `VibePlay.app` (keep the bundle id `com.waitplay.app` and the data
   folder `WaitPlay`, which hold users' logins) and `WaitPlay-<version>-<arch>.dmg` -> `VibePlay-<version>-<arch>.dmg`. Windows already
   ships `VibePlay-<version>-windows-x64-setup.exe`. Check `mac/login_item.rs` (LaunchAgent label) and `Info.plist.in` display name.
3. **Fix whatever section 4 finds**, most likely E1 (hover), C7/C8 (login helper), B1 (`color-mix`), C3 (store isolation).
4. **macOS < 14**: `with_data_store_identifier` does not exist, so accounts share one store. Decide: raise `LSMinimumSystemVersion` to 14,
   or keep 11 and show a note in Settings -> Account ("Sites stay signed in for everyone who uses this Mac"), or implement a
   cookie-swap fallback. Do not claim isolation where it does not exist.
5. **Parity gaps that predate this work:** corner-pill dragging (the page enables drag only with `S.clip`; implement macOS drag via
   `window.drag_window()`/`drag` IPC and a saved anchor like `win/app.rs` does), hide the widget over native-fullscreen apps (Windows:
   `native::fullscreen_app_active`), a Permissions step in the guide (macOS has real permissions: Accessibility, Screen Recording).
6. **Signing / notarization** (needs the Apple Developer ID the owner does not have yet): follow `docs/RELEASE_SIGNING.md`. Until then
   builds are ad-hoc signed `*-UNSIGNED.dmg`. "Sign in with Apple" stays disabled (`appleEnabled: false`).
7. **Not Mac-specific but still open:** no payment provider (Pro/Teams cards are "Planned" and Upgrade is disabled), real-email flows
   (sign-up code, password reset) never run with real mail, no updater.

## 6. Definition of done
- `cargo test --workspace` green on macOS; `cargo build --release --workspace` for both targets; `build_app.sh` produces a DMG.
- Every row in section 4 passes, or has a documented, intentional limitation in `docs/MACOS.md`.
- `smoke.sh` passes in CI with the bypass; shipped binary cannot bypass the gate.
- Artifacts renamed; docs updated (`docs/MACOS.md`, `docs/RELEASING.md`); changes pushed to `main` in small commits.
- No secrets committed; no changes to the Windows behaviour (re-run `cargo test --workspace` and `cargo check` for the Windows target if you
  can, or leave Windows files alone).
