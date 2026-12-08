/**
 * Everything about the deployed site that is not in the code: set these in the build environment (see docs/LAUNCH_CHECKLIST.md).
 * `scripts/postbuild.mjs` refuses to build a production site without `SITE_URL` and `CONTACT_EMAIL`.
 */
const env = import.meta.env as Record<string, string | undefined>;

export const SITE = {
  name: "Vibe Play",
  /** The public address of the site, no trailing slash (`https://vibeplay.app`). Pages read it only for display; the build writes it into canonical URLs and the sitemap. */
  url: (env.VITE_SITE_URL ?? "").replace(/\/$/, ""),
  /** The support / privacy / security contact shown on the legal pages. */
  email: env.VITE_CONTACT_EMAIL ?? "",
  /** Where the installers are published (GitHub Releases). */
  releasesUrl: env.VITE_RELEASES_URL ?? "https://github.com/ap5911443-jpg/waitplay-website/releases",
  repoUrl: env.VITE_REPO_URL ?? "https://github.com/ap5911443-jpg/waitplay-website",
  issuesUrl: (env.VITE_REPO_URL ?? "https://github.com/ap5911443-jpg/waitplay-website") + "/issues/new/choose",
} as const;
