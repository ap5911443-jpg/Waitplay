import React from "react";
import { Doc } from "./Doc";
import { SITE } from "../site";
import privacy from "../../docs/PRIVACY.md?raw";
import terms from "../../docs/TERMS.md?raw";
import changelog from "../../CHANGELOG.md?raw";
import { SiteHeader } from "../components/layout/SiteHeader";
import { SiteFooter } from "../components/layout/SiteFooter";

// the first heading of each file is the page title: the page draws its own, so it is cut from the text
const body = (md: string) => md.replace(/^# [^\n]*\n/, "");

export const PrivacyPage: React.FC = () => <Doc title="Privacy policy" markdown={body(privacy)} />;
export const TermsPage: React.FC = () => <Doc title="Terms of service" markdown={body(terms)} />;
export const ChangelogPage: React.FC = () => <Doc title="Changelog" markdown={body(changelog)} />;

const contact = SITE.email ? `[${SITE.email}](mailto:${SITE.email})` : "the address on the [GitHub project page](" + SITE.repoUrl + ")";

const help = `Vibe Play runs on your computer; this page is for getting it installed, fixing the usual problems, and reaching a person.

## Install

1. Download the installer for your system from the [releases page](${SITE.releasesUrl}): the **setup.exe** (or the portable .zip) for Windows, the **.dmg** for macOS.
2. **Windows:** SmartScreen may say "Windows protected your PC" because the file is not code-signed yet. Choose *More info*, then *Run anyway*.
3. **macOS:** the app is not notarized yet, so Gatekeeper says it cannot be verified. Right-click *VibePlay* in Applications, choose *Open*, then *Open* again. You only do this the first time. On newer macOS you may have to allow it under *System Settings, Privacy & Security*.
4. Open Vibe Play, follow the setup guide, and connect your coding agent under *Settings, AI Agents*.

Check a download against the \`SHA256SUMS\` file of the same release (\`Get-FileHash <file>\` on Windows, \`shasum -a 256 <file>\` on macOS).

## It does not start when my agent works

- Open *Settings, AI Agents* and look for a warning next to your agent. *Connect* installs its hook again.
- The status shown in the menu bar or tray says whether automation is on. Turn it on there.
- Restart your agent after connecting it: agents read their hooks when they start.

## The permission card does not appear

- Turn on *Settings, Approve from the island*. Claude Code asks the island only while Vibe Play is running.
- If another program uses Alt+Y, Alt+N, Alt+A or Alt+B (Option on a Mac), that key will not answer the card; the buttons still do.

## Remove it

Windows: *Settings, Apps*, uninstall Vibe Play (or run \`uninstall.cmd\` from the portable zip). macOS: drag *VibePlay* to the Trash. To delete your account and its data, use *Account, Delete account* in the app.

## Talk to us

- A bug or an idea: [open an issue](${SITE.issuesUrl}) (please say your system, the Vibe Play version from *Settings, About* and what you expected).
- Privacy or account questions, and anything else: ${contact}.
- A security problem: do not open a public issue; follow [/.well-known/security.txt](/.well-known/security.txt).
- What changed lately: the [changelog](/changelog).
`;

export const HelpPage: React.FC = () => <Doc title="Help" markdown={help} />;

export const NotFoundPage: React.FC = () => (
  <div className="min-h-screen bg-[#FFFFEB] text-[#1A1A1A] font-sans antialiased flex flex-col justify-between">
    <SiteHeader />
    <main className="flex-1 w-full pt-40 pb-24 px-5 sm:px-8 text-center">
      <p className="font-mono text-[13px] text-[#5F5F5F] mb-4">404</p>
      <h1 className="font-serif text-[44px] sm:text-[60px] leading-[1.1] tracking-tight mb-5">That page is not here.</h1>
      <p className="text-[17px] text-[#666666] max-w-[520px] mx-auto mb-8">The link may be old or mistyped. These will get you going again:</p>
      <div className="flex flex-wrap items-center justify-center gap-3 text-[15px]">
        <a className="px-4 py-2.5 rounded-[12px] bg-[#034F46] text-[#FFFFEB] font-medium" href="/">Home</a>
        <a className="px-4 py-2.5 rounded-[12px] border border-[rgba(26,26,26,0.2)] bg-white" href="/#download">Download</a>
        <a className="px-4 py-2.5 rounded-[12px] border border-[rgba(26,26,26,0.2)] bg-white" href="/help">Help</a>
        <a className="px-4 py-2.5 rounded-[12px] border border-[rgba(26,26,26,0.2)] bg-white" href="/changelog">Changelog</a>
      </div>
    </main>
    <SiteFooter />
  </div>
);
