import React from "react";
import { marked } from "marked";
import { SiteHeader } from "../components/layout/SiteHeader";
import { SiteFooter } from "../components/layout/SiteFooter";

/** A page of the site that is a document: the shared header and footer around Markdown text from this repository (trusted: it is built from our own files). */
export const Doc: React.FC<{ title: string; markdown: string; children?: React.ReactNode }> = ({ title, markdown, children }) => {
  const html = marked.parse(markdown, { async: false }) as string;
  return (
    <div className="min-h-screen bg-[#FFFFEB] text-[#1A1A1A] font-sans antialiased flex flex-col justify-between">
      <SiteHeader />
      <main className="flex-1 w-full pt-32 pb-20 px-5 sm:px-8">
        <article className="max-w-[820px] mx-auto">
          <h1 className="font-serif text-[40px] sm:text-[52px] leading-[1.1] tracking-tight mb-8">{title}</h1>
          {children}
          <div className="doc" dangerouslySetInnerHTML={{ __html: html }} />
        </article>
      </main>
      <SiteFooter />
    </div>
  );
};
