import React from "react";
import ReactDOM from "react-dom/client";
import { App } from "./App";
import "@fontsource/eb-garamond/latin-400.css";
import "@fontsource/eb-garamond/latin-500.css";
import "@fontsource/eb-garamond/latin-600.css";
import "@fontsource/eb-garamond/latin-400-italic.css";
import "@fontsource/eb-garamond/latin-500-italic.css";
import "@fontsource/figtree/latin-300.css";
import "@fontsource/figtree/latin-400.css";
import "@fontsource/figtree/latin-500.css";
import "@fontsource/figtree/latin-600.css";
import "@fontsource/figtree/latin-700.css";
import "@fontsource/figtree/latin-400-italic.css";
import "./index.css";

// One static page per path (`scripts/postbuild.mjs` writes `<path>/index.html` for each), so a path needs no server rewrite.
// the document pages carry the Markdown renderer: they load only when asked for, so the home page does not pay for them
const lazyPage = (name: "PrivacyPage" | "TermsPage" | "ChangelogPage" | "HelpPage" | "NotFoundPage") =>
  React.lazy(() => import("./pages/pages").then((m) => ({ default: m[name] })));
const PrivacyPage = lazyPage("PrivacyPage");
const TermsPage = lazyPage("TermsPage");
const ChangelogPage = lazyPage("ChangelogPage");
const HelpPage = lazyPage("HelpPage");
const NotFoundPage = lazyPage("NotFoundPage");

const PAGES: Record<string, React.ComponentType> = {
  "/": App,
  "/privacy": PrivacyPage,
  "/terms": TermsPage,
  "/changelog": ChangelogPage,
  "/help": HelpPage,
};
const path = window.location.pathname.replace(/\/index\.html$/, "").replace(/(.)\/$/, "$1") || "/";
const Page = PAGES[path] ?? NotFoundPage;

const rootElement = document.getElementById("root");
if (rootElement) {
  ReactDOM.createRoot(rootElement).render(
    <React.StrictMode>
      <React.Suspense fallback={null}>
        <Page />
      </React.Suspense>
    </React.StrictMode>
  );
}
