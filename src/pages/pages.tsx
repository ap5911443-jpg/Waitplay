import React from "react";
import { Doc } from "./Doc";
import { SITE } from "../site";
import privacy from "../../docs/PRIVACY.md?raw";
import terms from "../../docs/TERMS.md?raw";
import changelog from "../../CHANGELOG.md?raw";
import installScript from "../../public/install.sh?raw";
import { SiteHeader } from "../components/layout/SiteHeader";
import { SiteFooter } from "../components/layout/SiteFooter";

// the first heading of each file is the page title: the page draws its own, so it is cut from the text
const body = (md: string) => md.replace(/^# [^\n]*\n/, "");

export const PrivacyPage: React.FC = () => <Doc title="Privacy policy" markdown={body(privacy)} />;
export const TermsPage: React.FC = () => <Doc title="Terms of service" markdown={body(terms)} />;
export const ChangelogPage: React.FC = () => <Doc title="Changelog" markdown={body(changelog)} />;

const contact = SITE.email ? `[${SITE.email}](mailto:${SITE.email})` : "the address on the [GitHub project page](" + SITE.repoUrl + ")";

const help = `Vibe Play runs on your computer; this page is for getting it installed, fixing the usual problems, and reaching a person.

## Install on Windows

Download the **setup.exe** (or the portable .zip) from the [releases page](${SITE.releasesUrl}). SmartScreen may say "Windows protected your PC" because the file is not code-signed yet: choose *More info*, then *Run anyway*.

## Install on a Mac

Vibe Play for Mac is **not notarized by Apple yet**, so macOS shows a warning the first time you open an app you downloaded in a browser. The app is the same; there are three ways in. The first one shows no warning at all.

### 1. One line in Terminal (no warning)

\`\`\`sh
curl -fsSL ${SITE.url || "https://<this site>"}/install.sh | bash
\`\`\`

It looks up the newest release, downloads the right DMG for your Mac (Apple Silicon or Intel), **checks its SHA-256 checksum against the release's \`SHA256SUMS-macos.txt\` and stops if it does not match**, copies *VibePlay.app* to *Applications* and unmounts the DMG. It needs no \`sudo\` and changes nothing else. Files downloaded by \`curl\` are not marked as "from the internet", so macOS does not show the warning. Read the whole script below before you run it, or download it first (\`curl -fsSL ${SITE.url || "https://<this site>"}/install.sh -o install.sh\`), open it, then run \`bash install.sh\`.

### 2. The DMG from the releases page

1. Download the **.dmg** for your Mac from the [releases page](${SITE.releasesUrl}) (*arm64* is Apple Silicon, *x86_64* is Intel), open it and drag *VibePlay* to *Applications*.
2. **macOS 14 Sonoma and earlier:** in *Applications*, right-click *VibePlay*, choose *Open*, then *Open* in the dialog.
3. **macOS 15 Sequoia and later:** right-click *Open* no longer skips the check. Double-click *VibePlay* once and dismiss the message. Then open *System Settings, Privacy & Security*, scroll down to the line saying *VibePlay* was blocked, choose *Open Anyway* and confirm with your password or Touch ID.
4. Or in Terminal, once: \`xattr -dr com.apple.quarantine /Applications/VibePlay.app\`, then open the app normally.

You do this only the first time. Check the file against the \`SHA256SUMS-macos.txt\` of the same release first: \`shasum -a 256 <file>.dmg\`.

### What the script does

\`\`\`sh
${installScript}
\`\`\`

## After installing

Open Vibe Play, follow the setup guide, and connect your coding agent under *Settings, AI Agents*.

## It does not start when my agent works

- Open *Settings, AI Agents* and look for a warning next to your agent. *Connect* installs its hook again.
- The status shown in the menu bar or tray says whether automation is on. Turn it on there.
- Restart your agent after connecting it: agents read their hooks when they start.

## The permission card does not appear

- Turn on *Settings, Approve from the island*. Claude Code asks the island only while Vibe Play is running.
- If another program uses Alt+Y, Alt+N, Alt+A or Alt+B (Option on a Mac), that key will not answer the card; the buttons still do.

## Remove it

Windows: *Settings, Apps*, uninstall Vibe Play (or run \`uninstall.cmd\` from the portable zip). macOS: quit Vibe Play from the menu bar, then drag *VibePlay* to the Trash. To delete your account and its data, use *Account, Delete account* in the app.

## Talk to us

- A bug or an idea: [open an issue](${SITE.issuesUrl}) (please say your system, the Vibe Play version from *Settings, About* and what you expected).
- Privacy or account questions, and anything else: ${contact}.
- A security problem: do not open a public issue; follow [/.well-known/security.txt](/.well-known/security.txt).
- What changed lately: the [changelog](/changelog).
`;

export const HelpPage: React.FC = () => <Doc title="Help" markdown={help} />;

export const NotFoundPage: React.FC = () => (
  <div className="min-h-screen bg-[#0A0A0C] text-[#F5F5F7] font-sans antialiased flex flex-col justify-between">
    <SiteHeader />
    <main className="flex-1 w-full pt-40 pb-24 px-5 sm:px-8 text-center">
      <p className="font-mono text-[13px] text-[#A1A1A6] mb-4">404</p>
      <h1 className="font-serif text-[44px] sm:text-[60px] leading-[1.1] tracking-tight mb-5">That page is not here.</h1>
      <p className="text-[17px] text-[#A1A1A6] max-w-[520px] mx-auto mb-8">The link may be old or mistyped. These will get you going again:</p>
      <div className="flex flex-wrap items-center justify-center gap-3 text-[15px]">
        <a className="px-4 py-2.5 rounded-[12px] bg-[#034F46] text-[#FFFFEB] font-medium" href="/">Home</a>
        <a className="px-4 py-2.5 rounded-[12px] border border-[rgba(255,255,255,0.2)] bg-white" href="/#download">Download</a>
        <a className="px-4 py-2.5 rounded-[12px] border border-[rgba(255,255,255,0.2)] bg-white" href="/help">Help</a>
        <a className="px-4 py-2.5 rounded-[12px] border border-[rgba(255,255,255,0.2)] bg-white" href="/changelog">Changelog</a>
      </div>
    </main>
    <SiteFooter />
  </div>
);
