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

### Known limits
- No automatic updater: the app tells you about a new release and opens its page.
- macOS builds are not notarized (see the download notes: right-click, Open the first time).
- Windows builds are not code-signed (SmartScreen asks once).

## 0.1.0

First public preview: the bridge, the agent hooks, the notch widget with the entertainment window (Instagram, X, YouTube), the
settings window and the optional account.
