import React from "react";
import { Download } from "lucide-react";
import { Eyebrow } from "../ui/Eyebrow";
import { EditorialHeading } from "../ui/EditorialHeading";
import { PrimaryButton } from "../ui/PrimaryButton";
import { HeroProductDemo } from "../interactive/HeroProductDemo";

export const HeroSection: React.FC = () => {
  return (
    <section id="overview" className="w-full pt-32 sm:pt-36 md:pt-40 pb-16 sm:pb-24 px-5 sm:px-8 md:px-12 bg-[#FFFFEB]">
      <div className="max-w-[1240px] mx-auto text-center flex flex-col items-center">
        {/* Eyebrow */}
        <Eyebrow variant="lavender" dot className="mb-6 sm:mb-8">
          VIBE PLAY FOR CODING AGENTS
        </Eyebrow>

        {/* Editorial Headline */}
        <EditorialHeading as="h1" level="hero" className="max-w-[960px] mx-auto mb-6">
          Don’t stare at spinners, <em className="italic font-normal">just play.</em>
        </EditorialHeading>

        {/* Supporting Sans-Serif Copy */}
        <p className="font-sans text-[17px] sm:text-[19px] md:text-[21px] text-[#666666] max-w-[680px] mx-auto leading-[1.5] mb-8 sm:mb-10 font-normal">
          The zero-interruption gaming companion for AI coding agents. Play micro-games while your agent reasons, then seamlessly return to your diffs the millisecond it's done.
        </p>

        {/* CTA Group */}
        <div className="flex flex-col sm:flex-row items-center justify-center gap-3.5 sm:gap-4 w-full max-w-[520px] mb-5">
          <PrimaryButton
            size="lg"
            href="#download"
            icon={<Download className="w-4 h-4" />}
            className="w-full sm:w-auto"
          >
            Download for Free
          </PrimaryButton>
        </div>

        {/* Platform Availability Note */}
        <p className="font-sans text-[13px] sm:text-[14px] text-[#5F5F5F] font-medium mb-4">
          Free for Windows and macOS • Works with Claude Code, Cursor, Codex, OMP and more
        </p>

        {/* Hero Interactive Product Demo */}
        <HeroProductDemo />
      </div>
    </section>
  );
};
