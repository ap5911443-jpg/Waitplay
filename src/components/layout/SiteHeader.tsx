import React, { useState, useEffect } from "react";
import { Download, Menu, X, Github } from "lucide-react";
import { PrimaryButton } from "../ui/PrimaryButton";

export const SiteHeader: React.FC = () => {
  const [scrolled, setScrolled] = useState(false);
  const [mobileMenuOpen, setMobileMenuOpen] = useState(false);

  useEffect(() => {
    const handleScroll = () => {
      setScrolled(window.scrollY > 20);
    };
    window.addEventListener("scroll", handleScroll, { passive: true });
    return () => window.removeEventListener("scroll", handleScroll);
  }, []);

  const navLinks = [
    { label: "Overview", href: "/#overview" },
    { label: "Speed", href: "/#speed" },
    { label: "How It Works", href: "/#how-it-works" },
    { label: "Personalize", href: "/#personalize" },
    { label: "Security", href: "/#security" },
    { label: "FAQ", href: "/#faq" },
  ];

  return (
    <header className="fixed top-0 left-0 right-0 z-50 px-4 sm:px-6 lg:px-8 py-3.5 transition-all duration-200">
      <div
        className={`max-w-[1240px] mx-auto rounded-[14px] transition-all duration-300 mac-toolbar ${
          scrolled ? "py-2 px-4 sm:px-5" : "py-2.5 px-4 sm:px-5"
        }`}
      >
        <div className="flex items-center justify-between">
          {/* Brand Logo & Wordmark */}
          <a href="/" className="flex items-center gap-3 group">
            <span className="hidden sm:flex items-center gap-1.5 mr-1" aria-hidden="true">
              <span className="w-3 h-3 rounded-full bg-[#FF5F57]" />
              <span className="w-3 h-3 rounded-full bg-[#FEBC2E]" />
              <span className="w-3 h-3 rounded-full bg-[#28C840]" />
            </span>
            <img src="/logo.png" alt="" width={32} height={32} className="w-8 h-8 transition-transform duration-200 group-hover:scale-105" />
            <div className="flex items-baseline gap-1">
              <span className="font-serif text-[21px] font-normal tracking-tight text-[#F5F5F7]">
                Vibe<span className="font-sans font-semibold text-[19px] text-[#5FD4B8]"> Play</span>
              </span>
              <span className="w-1.5 h-1.5 rounded-full bg-[#FFA946] animate-pulse ml-0.5" />
            </div>
          </a>

          {/* Desktop Navigation Links */}
          <nav className="hidden md:flex items-center gap-1">
            {navLinks.map((link) => (
              <a
                key={link.label}
                href={link.href}
                className="font-sans text-[13.5px] font-medium text-[#F5F5F7]/75 hover:text-[#F5F5F7] hover:bg-white/10 px-3 py-1.5 rounded-lg transition-colors"
              >
                {link.label}
              </a>
            ))}
          </nav>

          {/* Right Action Buttons */}
          <div className="hidden sm:flex items-center gap-3">
            <a
              href="https://github.com/ap5911443-jpg/waitplay-website"
              target="_blank"
              rel="noreferrer"
              className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-[13px] font-medium text-[#A1A1A6] hover:text-[#F5F5F7] hover:bg-white/10 transition-colors"
            >
              <Github className="w-4 h-4" />
              <span>GitHub</span>
            </a>

            <PrimaryButton
              size="sm"
              href="/#download"
              icon={<Download className="w-3.5 h-3.5" />}
              className="text-[13.5px] py-2 px-4"
            >
              Download for Mac
            </PrimaryButton>
          </div>

          {/* Mobile Menu Toggle */}
          <button
            onClick={() => setMobileMenuOpen(!mobileMenuOpen)}
            className="md:hidden p-2 rounded-lg text-[#F5F5F7] hover:bg-white/10 transition-colors focus:outline-none"
            aria-label="Toggle menu"
          >
            {mobileMenuOpen ? <X className="w-5 h-5" /> : <Menu className="w-5 h-5" />}
          </button>
        </div>

        {/* Mobile Dropdown Menu */}
        {mobileMenuOpen && (
          <div className="md:hidden mt-3 pt-3 border-t border-white/10 flex flex-col gap-3 pb-2 animate-fadeIn">
            {navLinks.map((link) => (
              <a
                key={link.label}
                href={link.href}
                onClick={() => setMobileMenuOpen(false)}
                className="font-sans text-[15px] font-medium text-[#F5F5F7] py-1.5 px-2 rounded-md hover:bg-white/10 transition-colors"
              >
                {link.label}
              </a>
            ))}
            <div className="pt-2 border-t border-white/10 flex flex-col gap-2">
              <PrimaryButton
                size="md"
                href="/#download"
                icon={<Download className="w-4 h-4" />}
                onClick={() => setMobileMenuOpen(false)}
                className="w-full"
              >
                Download for Mac
              </PrimaryButton>
            </div>
          </div>
        )}
      </div>
    </header>
  );
};
