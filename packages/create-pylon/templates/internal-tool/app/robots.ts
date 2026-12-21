import type { Robots } from "@pylonsync/react";

// app/robots.ts → served at /robots.txt. The default export may also be async.
const SITE = process.env.SITE_URL ?? "http://localhost:4321";

export default function robots(): Robots {
  return {
    // The app is for one team. Keep its pages and the API out of the index.
    rules: { userAgent: "*", disallow: "/" },
    sitemap: `${SITE}/sitemap.xml`,
  };
}
