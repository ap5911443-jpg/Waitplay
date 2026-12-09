# Changelog

What changed in each Vibe Play release, newest first. The version is `[workspace.package] version` in `Cargo.toml`.

## 0.2.0 (unreleased)

### Added
- **Approve permissions from the island.** A card shows what the agent wants to run or change (the command, or the diff with line
  numbers), with Deny, Allow once, Bypass and "Always allow". Alt+Y / N / A / B (Option on a Mac) answer it from the keyboard while the
  card is up.
- **Questions from the agent** (Claude Code's `AskUserQuestion`) are answered in the island: options with descriptions, free text,
  several picks for a multiple choice.
- **Live usage limits** (Claude 5h / 7d with the time left, Codex) at the left of the session list header.
- **Session rows** read `project · task`, with the agent, model and terminal chips, the age and a jump button; a finished row says so.
- **Collapsed island** says "Working…" (and "3 sessions" when several run) on Windows and macOS.
- **Antigravity**: the IDE's own permission prompt opens an approval card on the island (Windows).
- Agents: Gemini CLI, Qwen Code, Kimi, Grok Build, Hermes, Factory, CodeBuddy, ZCode, Pi, OpenCode and Oh-My-Pi join Claude Code,
  Codex, Cline, Cursor and Antigravity.

### Fixed
- One Oh-My-Pi terminal showed as two sessions (the log watcher and the extension both reported it). The watcher steps aside now.
- Claude Code sessions showed a made-up model name; models are shown only when the agent says them.
- A working directory such as `C:\build\x64` was shown as `C:\buildd`.
- The branch of a session in a worktree subfolder included the subfolder.
- The heartbeat could end a turn early when a tool printed the words "Request interrupted by user".
- An answered permission could be lost to a late tool event, an expired request could still be "allowed", and a delayed poll could
  bring an answered card back.
- A permission card disappeared when one poll was lost.
- Agent text (prompts, questions, paths) was run through the Chinese translation in the island; it is shown as the agent wrote it.
- A custom sound that Windows cannot play (anything but WAV) is refused when chosen instead of failing silently.
- Two Antigravity windows: a prompt could be answered in the wrong workspace's window.

### Security
- Sign-in listens on one of ten fixed local ports (53681-53690) and the Supabase redirect list names each exactly; a wildcard port could be abused with a crafted `a@1234567890` redirect. **Update the Supabase "Redirect URLs" list** (see `docs/AUTH_SETUP.md`).
- Hooks and the app verify that the program on the bridge's port holds the bridge token (a proof answer to `/health`) before they send the token or believe a permission decision. After updating, quit the old bridge so the new one starts.
- Phone relay: pairing lockouts double each time, requests must be addressed by IP or `.local` name, and a foreign `Origin` is refused (no more brute-forcing the code from a web page). Allow on the iPhone lock screen needs unlock.
- The SSH forward for remote machines binds the remote side to 127.0.0.1 only.
- The app's own windows (widget, settings, account) refuse navigation away from their page and file drops.
- Typing a reply into Windows Terminal checks before every batch that the chosen window is still in front.
- `claude` and `codex` helper programs run from a neutral folder, not the folder the app was started in.
- Diagnostics export removes home folder, user name, terminal titles and ssh targets from the log and more fields from the report.
- A hook-supplied terminal name can no longer be a path or an option for macOS `open`.
- Updated `serde_json` (RUSTSEC-2026-0649, 0650, 0659).
- The remote-hook route (`/remote/hook`) no longer starts a heartbeat process or opens the transcript, the file paths or the folder named in the payload on this machine, and it answers at most 20 requests per 10 seconds (429 beyond), on top of the 8 concurrent hooks.
- Deleting an account needs a sign-in from the last 10 minutes and the account's email in the request: a stolen or refreshed token alone can no longer delete it (the app then asks to sign out, sign in again and retry). **Redeploy the `delete-account` Edge Function.**
- Approving an Antigravity prompt from the island is bound to the prompt that was shown: the answer carries a hash of its text and rows and is only pressed while the IDE still shows exactly that prompt (also before each step and keystroke), so a prompt queued behind the one you answered can no longer take your Allow or Always allow.
- A typed reply only goes to a terminal the hook reported or one matched exactly (same terminal device, same tmux pane, same session id); a terminal picked by a shared folder or a window title (anything can set one) is still used to jump to the session but never to type into, and the reply is refused with "answer in the terminal". Applies to Windows and macOS.
- The command line (`waitplay --toggle`, `--open`, `--game`, `--session=`…) obeys the account gate on Windows as it already did on macOS: while nobody is signed in it neither turns automation on nor opens the entertainment window.
- The entertainment window only stays on Instagram, X, YouTube and their sign-in pages (matched by host, dot boundary); any other web link is cancelled in the window and opened in the system browser (https only, at most one per 1.5 s), so a page or ad can no longer show a look-alike sign-in page inside it. `data:` and `blob:` pages are never loaded as the page.
- Sign-in pop-ups are limited to the sign-in pages themselves (`accounts.google.com`, `consent.google.com`, `myaccount.google.com`, `appleid.apple.com`, `idmsa.apple.com`, `account.apple.com`, Facebook/Meta) instead of whole `google.com`, `apple.com` and `icloud.com`, which include user-content sites such as `sites.google.com`.
- A `waitplay-bridge` left running from before an update (it cannot prove the bridge token, so hooks refused it) is ended by the app and replaced by the new one; a program that is not the bridge of this install on the bridge port is never touched, the app shows "Another program is using port N and is not the Vibe Play bridge" instead.
- Phone relay identity: the relay has a random id kept on disk (renewed when you revoke all pairings) that it returns when pairing and announces in its Bonjour record; the iPhone app remembers it and reconnects only to a service that announces it, no longer to any service with the same computer name. Pair the iPhone again after updating (a pairing from an older version keeps working and learns the id on first connect).
- Phone relay proof: before the iPhone app sends its pairing token anywhere it asks `GET /whoami` with a fresh nonce and no token, and only continues when the relay answers with the matching `sha256("vibeplay-relay-proof\0"+token+"\0"+nonce)`, so a program that took over the computer's address no longer receives the token. The link is still plain HTTP on your network (no encryption): the proof stops impersonation, not eavesdropping; use a Wi-Fi you trust.
- The iPhone app keeps its pairing token in the Keychain (this device only, after first unlock) instead of UserDefaults; a token saved there by an older version is moved once.
- Phone approvals no longer hide the end of a long command: a request whose summary was shortened for the phone says so (` … (shortened: answer on your computer)`), is marked `truncated`, shows no Allow on the iPhone, the Watch or the phone web page, and the relay answers an Allow for it with 409 (Deny and question answers still work).

### Known limits
- No automatic updater: the app tells you about a new release and opens its page.
- macOS builds are not notarized (see the download notes: right-click, Open the first time).
- Windows builds are not code-signed (SmartScreen asks once).

## 0.1.0

First public preview: the bridge, the agent hooks, the notch widget with the entertainment window (Instagram, X, YouTube), the
settings window and the optional account.
