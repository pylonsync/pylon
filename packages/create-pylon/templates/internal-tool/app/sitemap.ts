import type { Sitemap } from "@pylonsync/react";

// app/sitemap.ts → served at /sitemap.xml. Point SITE_URL at your domain in
// production.
const SITE = process.env.SITE_URL ?? "http://localhost:4321";

export default function sitemap(): Sitemap {
  // Every page of this app is for the team only and marked noindex. The
  // sign-in screen at "/" is the one public entry.
  return [{ url: `${SITE}/`, changeFrequency: "yearly", priority: 0.3 }];
}
