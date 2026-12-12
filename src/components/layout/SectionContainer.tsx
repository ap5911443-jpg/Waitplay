import React from "react";

interface SectionContainerProps {
  children: React.ReactNode;
  className?: string;
  id?: string;
  bleed?: boolean;
  bg?: "canvas" | "canvas-muted" | "forest" | "white";
}

export const SectionContainer: React.FC<SectionContainerProps> = ({
  children,
  className = "",
  id,
  bleed = false,
  bg = "canvas",
}) => {
  const bgClasses = {
    canvas: "bg-[#0A0A0C] text-[#F5F5F7]",
    "canvas-muted": "bg-[#131315] text-[#F5F5F7]",
    forest: "bg-[#034F46] text-[#FFFFEB]",
    white: "bg-[#161618] text-[#F5F5F7]",
  };

  return (
    <section id={id} className={`w-full ${bgClasses[bg]} transition-colors duration-300`}>
      <div
        className={`${
          bleed ? "w-full" : "max-w-[1280px] mx-auto"
        } px-5 sm:px-8 md:px-12 lg:px-16 py-16 sm:py-20 md:py-24 lg:py-28 ${className}`}
      >
        {children}
      </div>
    </section>
  );
};
