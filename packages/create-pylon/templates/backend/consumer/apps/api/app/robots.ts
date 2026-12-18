import type { Robots } from "@pylonsync/react";

// app/robots.ts → served at /robots.txt.
const SITE = process.env.SITE_URL ?? "http://localhost:4321";

export default function robots(): Robots {
  return {
    rules: { userAgent: "*", allow: "/", disallow: ["/api/", "/internal/"] },
    sitemap: `${SITE}/sitemap.xml`,
  };
}
