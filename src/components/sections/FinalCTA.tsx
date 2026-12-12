import React from "react";
import { Download } from "lucide-react";
import { SITE } from "../../site";
import { EditorialHeading } from "../ui/EditorialHeading";
import { PrimaryButton } from "../ui/PrimaryButton";
import { Eyebrow } from "../ui/Eyebrow";

export const FinalCTA: React.FC = () => {
  return (
    <section id="download" className="w-full py-20 sm:py-28 px-5 sm:px-8 bg-[#0A0A0C] border-t border-[rgba(255,255,255,0.08)] select-none">
      <div className="max-w-[1080px] mx-auto text-center flex flex-col items-center">
        <Eyebrow variant="orange" dot className="mb-6">
          GET STARTED IN SECONDS
        </Eyebrow>

        <EditorialHeading level="hero" className="max-w-[900px] mb-6">
          Coding agent running? <em className="italic font-normal">Make waiting fun.</em>
        </EditorialHeading>

        <p className="font-sans text-[17px] sm:text-[20px] text-[#A1A1A6] max-w-[620px] mx-auto leading-[1.6] mb-8 font-normal">
          Join developers around the world reclaiming deep focus. Download Vibe Play free for macOS — it runs on your computer and needs no account.
        </p>

        {/* CTA buttons */}
        <div className="flex flex-col sm:flex-row items-center justify-center gap-4 w-full max-w-[560px] mb-6">
          <PrimaryButton
            size="lg"
            href={SITE.releasesUrl}
            icon={<Download className="w-4 h-4" />}
            className="w-full sm:w-auto"
          >
            Download Vibe Play Free
          </PrimaryButton>
          <a href="/help" className="w-full sm:w-auto px-5 py-3.5 rounded-[12px] bg-[#1C1C1E] border border-[rgba(255,255,255,0.18)] hover:border-[rgba(255,255,255,0.35)] text-[15px] font-medium text-[#F5F5F7] transition-all">
            Install help
          </a>
        </div>

        {/* Trust Badges */}
        <div className="flex flex-wrap items-center justify-center gap-4 sm:gap-6 text-[13px] text-[#A1A1A6] font-medium pt-4">
          <span className="flex items-center gap-1.5">
            <span className="w-1.5 h-1.5 rounded-full bg-[#034F46]" />
            Free & open source (GPL-3.0)
          </span>
          <span className="flex items-center gap-1.5">
            <span className="w-1.5 h-1.5 rounded-full bg-[#034F46]" />
            Localhost Loopback Only
          </span>
          <span className="flex items-center gap-1.5">
            <span className="w-1.5 h-1.5 rounded-full bg-[#034F46]" />
            Zero Data Telemetry
          </span>
          <span className="flex items-center gap-1.5">
            <span className="w-1.5 h-1.5 rounded-full bg-[#034F46]" />
            Account Optional, No Analytics
          </span>
        </div>
      </div>
    </section>
  );
};
