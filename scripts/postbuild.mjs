// After `vite build`: turns dist/ into a deployable static site.
//   - one real HTML file per page (dist/privacy/index.html ...) with its own title, description and canonical URL
//   - dist/404.html (hosts serve it for any unknown path)
//   - sitemap.xml, robots.txt, .well-known/security.txt
//   - JSON-LD FAQ block on the home page, built from src/data/faqs.ts
// Needs VITE_SITE_URL (the public address) and VITE_CONTACT_EMAIL; without them it stops, so a site is never published with
// placeholder addresses. `ALLOW_UNCONFIGURED=1` builds a local preview with localhost values instead.
import fs from "node:fs";
import path from "node:path";

const dist = "dist";
const unconfigured = process.env.ALLOW_UNCONFIGURED === "1";
let site = (process.env.VITE_SITE_URL ?? "").replace(/\/$/, "");
let email = process.env.VITE_CONTACT_EMAIL ?? "";
if (!unconfigured && (!/^https:\/\/[^/\s]+$/.test(site) || !/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(email))) {
  console.error("postbuild: set VITE_SITE_URL (https://your-domain, no path) and VITE_CONTACT_EMAIL (a real mailbox) before building the site.");
  console.error("          For a local preview only: ALLOW_UNCONFIGURED=1");
  process.exit(1);
}
if (unconfigured) {
  site ||= "http://localhost:4173";
  email ||= "preview@localhost.invalid";
}

const esc = (s) => s.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;");
const pages = [
  { path: "/", title: "Vibe Play — A companion for AI coding agents", description: null, priority: "1.0" },
  { path: "/help", title: "Help — install, fix and contact · Vibe Play", description: "Install Vibe Play on Windows or macOS, fix the usual problems, remove it, and reach a person.", priority: "0.6" },
  { path: "/changelog", title: "Changelog · Vibe Play", description: "What changed in each Vibe Play release.", priority: "0.5" },
  { path: "/privacy", title: "Privacy policy · Vibe Play", description: "What Vibe Play handles, where it goes, and what it never sees: no analytics, no telemetry, account optional.", priority: "0.4" },
  { path: "/terms", title: "Terms of service · Vibe Play", description: "The terms for using the Vibe Play apps, website and optional account.", priority: "0.3" },
];

const template = fs.readFileSync(path.join(dist, "index.html"), "utf8").replaceAll("__SITE_URL__", site);
const setMeta = (html, p) => {
  let out = html;
  out = out.replace(/<title>.*?<\/title>/s, `<title>${esc(p.title)}</title>`);
  out = out.replace(/(<link rel="canonical" href=")[^"]*(")/, `$1${site}${p.path === "/" ? "/" : p.path}$2`);
  out = out.replace(/(<meta property="og:url" content=")[^"]*(")/, `$1${site}${p.path === "/" ? "/" : p.path}$2`);
  out = out.replace(/(<meta property="og:title" content=")[^"]*(")/, `$1${esc(p.title)}$2`);
  out = out.replace(/(<meta name="twitter:title" content=")[^"]*(")/, `$1${esc(p.title)}$2`);
  if (p.description) {
    for (const re of [/(<meta name="description" content=")[^"]*(")/, /(<meta property="og:description" content=")[^"]*(")/, /(<meta name="twitter:description" content=")[^"]*(")/]) {
      out = out.replace(re, `$1${esc(p.description)}$2`);
    }
  }
  return out;
};

// the FAQ the home page shows, as structured data (the text is the same as on the page)
const { FAQS } = await import(new URL("../src/data/faqs.ts", import.meta.url));
const faqLd = {
  "@context": "https://schema.org",
  "@type": "FAQPage",
  mainEntity: FAQS.map((f) => ({ "@type": "Question", name: f.question, acceptedAnswer: { "@type": "Answer", text: f.answer } })),
};
const faqTag = `<script type="application/ld+json">${JSON.stringify(faqLd).replaceAll("<", "\\u003c")}</script>\n  </head>`;

for (const p of pages) {
  let html = setMeta(template, p);
  if (p.path === "/") html = html.replace("</head>", faqTag);
  const file = p.path === "/" ? path.join(dist, "index.html") : path.join(dist, p.path, "index.html");
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, html);
}

// 404: not indexed, no canonical, same app (it draws the "not here" page for any path it does not know)
let nf = template.replace(/<title>.*?<\/title>/s, "<title>Page not found · Vibe Play</title>");
nf = nf.replace(/\s*<link rel="canonical"[^>]*>/, "").replace(/<meta name="robots" content="[^"]*"/, '<meta name="robots" content="noindex"');
nf = nf.replace(/<script type="application\/ld\+json">.*?<\/script>\s*/s, "");
fs.writeFileSync(path.join(dist, "404.html"), nf);

const today = new Date().toISOString().slice(0, 10);
fs.writeFileSync(
  path.join(dist, "sitemap.xml"),
  `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n` +
    pages.map((p) => `  <url><loc>${site}${p.path === "/" ? "/" : p.path}</loc><lastmod>${today}</lastmod><priority>${p.priority}</priority></url>`).join("\n") +
    `\n</urlset>\n`
);
fs.writeFileSync(path.join(dist, "robots.txt"), `User-agent: *\nAllow: /\n\nSitemap: ${site}/sitemap.xml\n`);

const expires = new Date(Date.now() + 365 * 24 * 3600 * 1000).toISOString().replace(/\.\d+Z$/, "Z");
fs.mkdirSync(path.join(dist, ".well-known"), { recursive: true });
fs.writeFileSync(
  path.join(dist, ".well-known", "security.txt"),
  [
    `Contact: mailto:${email}`,
    `Contact: https://github.com/ap5911443-jpg/waitplay-website/security/advisories/new`,
    `Expires: ${expires}`,
    `Preferred-Languages: en`,
    `Canonical: ${site}/.well-known/security.txt`,
    `Policy: https://github.com/ap5911443-jpg/waitplay-website/blob/main/SECURITY.md`,
    "",
  ].join("\n")
);
console.log(`postbuild: ${pages.length} pages, 404.html, sitemap.xml, robots.txt, security.txt for ${site}`);
