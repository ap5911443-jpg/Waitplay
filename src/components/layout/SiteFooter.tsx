import React from "react";
import { Github, Shield } from "lucide-react";

export const SiteFooter: React.FC = () => {
  return (
    <footer className="w-full bg-[#2C2C2E]/60 border-t border-[rgba(255,255,255,0.12)] pt-16 pb-12 text-[#F5F5F7]">
      <div className="max-w-[1240px] mx-auto px-5 sm:px-8 md:px-12">
        <div className="grid grid-cols-2 md:grid-cols-5 gap-8 sm:gap-10 pb-12 border-b border-[rgba(255,255,255,0.1)]">
          {/* Brand Col */}
          <div className="col-span-2">
            <a href="/" className="flex items-center gap-2.5 mb-4 group">
              <img src="/logo.png" alt="" width={32} height={32} className="w-8 h-8" />
              <span className="font-serif text-[22px] font-normal tracking-tight text-[#F5F5F7]">
                Vibe<span className="font-sans font-semibold text-[20px] text-[#5FD4B8]"> Play</span>
              </span>
            </a>
            <p className="font-sans text-[14.5px] text-[#A1A1A6] leading-[1.6] max-w-[320px] mb-5">
              The zero-interruption gaming companion for AI coding agents. Play micro-games while your agent reasons, then seamlessly return to code diffs.
            </p>
            <div className="flex items-center gap-3 text-[#A1A1A6]">
              <a
                href="https://github.com/ap5911443-jpg/waitplay-website"
                target="_blank"
                rel="noreferrer"
                className="w-8 h-8 rounded-full border border-[rgba(255,255,255,0.15)] flex items-center justify-center hover:text-[#F5F5F7] hover:border-[rgba(255,255,255,0.3)] transition-colors"
                aria-label="GitHub Repository"
              >
                <Github className="w-4 h-4" />
              </a>
              <span className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-[11px] font-semibold bg-[#034F46]/10 text-[#5FD4B8] border border-[#034F46]/20">
                <Shield className="w-3 h-3" />
                100% Loopback Only
              </span>
            </div>
          </div>

          {/* Product Links */}
          <div className="flex flex-col gap-2.5">
            <h2 className="font-sans font-semibold text-[13px] uppercase tracking-wider text-[#A1A1A6] mb-1">
              Product
            </h2>
            <a href="/#overview" className="text-[14px] text-[#A1A1A6] hover:text-[#F5F5F7] transition-colors">
              Desktop Widget
            </a>
            <a href="/#speed" className="text-[14px] text-[#A1A1A6] hover:text-[#F5F5F7] transition-colors">
              Speed Comparison
            </a>
            <a href="/#how-it-works" className="text-[14px] text-[#A1A1A6] hover:text-[#F5F5F7] transition-colors">
              How It Works
            </a>
            <a href="/#personalize" className="text-[14px] text-[#A1A1A6] hover:text-[#F5F5F7] transition-colors">
              Micro-Game Library
            </a>
            <a href="/changelog" className="text-[14px] text-[#A1A1A6] hover:text-[#F5F5F7] transition-colors">
              Changelog
            </a>
          </div>

          {/* Integrations Links */}
          <div className="flex flex-col gap-2.5">
            <h2 className="font-sans font-semibold text-[13px] uppercase tracking-wider text-[#A1A1A6] mb-1">
              Agents
            </h2>
            <span className="text-[14px] text-[#A1A1A6]">Claude Code</span>
            <span className="text-[14px] text-[#A1A1A6]">Cursor</span>
            <span className="text-[14px] text-[#A1A1A6]">OpenAI Codex</span>
            <span className="text-[14px] text-[#A1A1A6]">Oh-My-Pi (OMP)</span>
            <span className="text-[14px] text-[#A1A1A6]">Cline & OpenCode</span>
            <span className="text-[14px] text-[#A1A1A6]">MCP Protocol</span>
          </div>

          {/* Resources & Open Source */}
          <div className="flex flex-col gap-2.5">
            <h2 className="font-sans font-semibold text-[13px] uppercase tracking-wider text-[#A1A1A6] mb-1">
              Resources
            </h2>
            <a href="https://github.com/ap5911443-jpg/waitplay-website/blob/main/docs/ARCHITECTURE.md" className="text-[14px] text-[#A1A1A6] hover:text-[#F5F5F7] transition-colors">
              Architecture Spec
            </a>
            <a href="https://github.com/ap5911443-jpg/waitplay-website/blob/main/docs/EVENT_PROTOCOL.md" className="text-[14px] text-[#A1A1A6] hover:text-[#F5F5F7] transition-colors">
              Event Protocol
            </a>
            <a href="https://github.com/ap5911443-jpg/waitplay-website/blob/main/docs/GETTING_STARTED.md" className="text-[14px] text-[#A1A1A6] hover:text-[#F5F5F7] transition-colors">
              Getting Started
            </a>
            <a href="/#faq" className="text-[14px] text-[#A1A1A6] hover:text-[#F5F5F7] transition-colors">
              FAQ
            </a>
            <a href="/#security" className="text-[14px] text-[#A1A1A6] hover:text-[#F5F5F7] transition-colors">
              Security Model
            </a>
          </div>
        </div>

        {/* Bottom row */}
        <div className="pt-8 flex flex-col sm:flex-row items-center justify-between gap-4 text-[13px] text-[#A1A1A6]">
          <p>© {new Date().getFullYear()} Vibe Play. Open source under the GNU GPL v3.</p>
          <div className="flex items-center gap-6">
            <a href="/#security" className="hover:text-[#F5F5F7] transition-colors">
              Security Guarantee
            </a>
            <a href="/privacy" className="hover:text-[#F5F5F7] transition-colors">
              Privacy Policy
            </a>
            <a href="/terms" className="hover:text-[#F5F5F7] transition-colors">
              Terms
            </a>
            <a href="/help" className="hover:text-[#F5F5F7] transition-colors">
              Help
            </a>
          </div>
        </div>
      </div>
    </footer>
  );
};
