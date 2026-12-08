# Launch copy (drafts)

Edit freely. Replace `{site}` with your URL and `{releases}` with the releases page. Keep claims to what the app does today; add a
real screenshot or screen recording to every post (the OG image is `public/og-image.png`).

## One-liners

- Vibe Play is a free companion for AI coding agents: approve permissions from your notch, see every session at a glance, and enjoy the wait.
- When your agent thinks, you play.
- Zero analytics, no account needed, works with Claude Code, Cursor, Codex, OMP and more. Windows and macOS.

## Product Hunt

**Name:** Vibe Play
**Tagline (60 chars):** Approve your coding agent's requests from the notch
**Description (260 chars):** Vibe Play watches your AI coding agents. See every session in one island, approve a permission with the diff in front of you (Alt+Y), and open Instagram, X or YouTube in a small window while the agent works. Free, local, no account needed.
**First comment:**
> Hi, I'm {your name}. I built Vibe Play because I kept alt-tabbing to check whether my agent was waiting for me, and because permission prompts in a terminal give you no picture of what you are allowing.
> What it does today: one island for every session (Claude Code, Cursor, Codex, OMP, Gemini and more), a permission card with the command or diff and Allow / Deny / Bypass / Always allow on Alt+Y / N / B / A, questions answered in place, live usage limits, and an optional entertainment window.
> What it does not do: no analytics, no telemetry, nothing about your code leaves your machine. Windows and macOS builds are unsigned for now, so the first launch needs one extra click (the Help page shows where).
> I would love to know which agent you use and what the island is missing.

## Hacker News (Show HN)

**Title:** Show HN: Vibe Play – approve coding-agent permissions from the notch (free, local)

> I run several coding agents at once and kept losing track of which one was waiting for me. Vibe Play is a small desktop app (Rust, Windows and macOS) that listens to the agents' hooks on a loopback bridge, shows every session in an island at the top of the screen, and lets you answer a permission request with the diff or command visible, from the keyboard.
> It is GPL-3.0 (parts are ported from Open Island, credited in NOTICE.md). No analytics or telemetry; the privacy policy lists every network connection. Builds are not code-signed yet.
> Repo: {repo} · Download: {releases}. Feedback on the approval card and on which agents to support next would help most.

## Reddit (r/ClaudeAI, r/cursor, r/LocalLLaMA-style dev subs: read each sub's self-promotion rules first)

**Title:** I made a free notch/island app that shows all my coding-agent sessions and lets me approve permissions with a shortcut

> Disclosure: I'm the author. It is free and open source (GPL-3.0). It shows each agent session (Claude Code, Cursor, Codex, OMP…), the permission request with the actual diff or command, and Allow / Deny / Bypass on Alt+Y/N/B. No account, no analytics. Windows + macOS, unsigned builds for now. {site}
> Happy to answer questions, and I'd like to hear which agents or features you'd want.

## X / Twitter thread

1. I built Vibe Play: a free island for your AI coding agents. See every session, approve permissions with the diff in front of you, and enjoy the wait. {site}
2. [screen recording: permission card appears, press Alt+Y, agent continues]
3. One island for Claude Code, Cursor, Codex, OMP, Gemini and more. "Working…" while it runs, a card when it needs you.
4. Private by design: no analytics, no telemetry, no account needed. The privacy policy lists every connection. {site}/privacy
5. Windows and macOS, free, GPL-3.0. Builds are unsigned for now (first-launch steps: {site}/help). Feedback welcome: {site}/help

## Share visuals checklist

- [ ] 15-second screen recording of a permission card being approved with the keyboard (record on the real app, not the browser mock)
- [ ] Screenshot of the island with three sessions and the usage strip
- [ ] Screenshot of the diff card
- [ ] The OG image (`public/og-image.png`), 1200x630

## Before posting

- [ ] Smoke test in `docs/LAUNCH_CHECKLIST.md` is green
- [ ] A release with installers and `SHA256SUMS` is published (not a draft)
- [ ] `/help` install steps match the installer you shipped
- [ ] Someone is free to answer comments for the first six hours
